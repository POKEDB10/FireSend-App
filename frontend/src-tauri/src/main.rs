#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        Arc,
    },
};

use firesend_desktop::{
    app_db, archive, auto_sync, commands, connection_state, deep_link, desktop_shell, edit_external, file_windows, mcp,
    progress_batcher::ProgressBatcher, ssh, state, state::AppState, stats, sync_plan, terminal, updater, viewer,
};
use tauri::Manager;

fn init_sentry() -> Option<sentry::ClientInitGuard> {
    let dsn = std::env::var("SENTRY_DSN").ok()?;
    if dsn.trim().is_empty() {
        return None;
    }
    Some(sentry::init((
        dsn,
        sentry::ClientOptions {
            release: sentry::release_name!(),
            environment: Some(std::borrow::Cow::Owned(
                std::env::var("SENTRY_ENV").unwrap_or_else(|_| "production".to_string()),
            )),
            ..Default::default()
        },
    )))
}

fn crash_log_path() -> PathBuf {
    let base = dirs::data_local_dir()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .join("FireSendDesktop");
    app_db::ensure_private_data_dir(&base);
    base.join("startup-crash.log")
}

fn append_startup_log(message: &str) {
    let timestamp = chrono::Utc::now().to_rfc3339();
    let line = format!("[{timestamp}] {message}\n");
    let path = crash_log_path();
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(target_os = "linux")]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    app_db::make_private_file(&path);
    if let Ok(mut file) = options.open(&path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Redact `key=value` pairs where `key` matches a sensitive keyword.
/// Uses a character-walk so we can target the *value* without a regex dep.
/// Truncates the output to 512 chars to prevent log flooding.
fn scrub_panic_payload(raw: &str) -> String {
    const SENSITIVE: &[&str] = &[
        "password", "passphrase", "private_key", "secret", "token", "key",
    ];
    let lower = raw.to_ascii_lowercase();
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;

    'outer: while i < bytes.len() {
        // Try to match a sensitive keyword starting at position i.
        for &kw in SENSITIVE {
            if lower[i..].starts_with(kw) {
                let after_kw = i + kw.len();
                // Skip optional whitespace, then look for '='.
                let mut j = after_kw;
                while j < bytes.len() && bytes[j] == b' ' { j += 1; }
                if j < bytes.len() && bytes[j] == b'=' {
                    // Emit the keyword and '=', then skip the value.
                    out.push_str(&raw[i..=j]); // key=
                    out.push_str("[REDACTED]"  );
                    // Advance past the value (non-whitespace, non-comma token).
                    j += 1;
                    while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b',' && bytes[j] != b'}' { j += 1; }
                    i = j;
                    continue 'outer;
                }
            }
        }
        // No keyword matched — emit this byte as-is.
        out.push(raw[i..].chars().next().unwrap_or('\0'));
        i += raw[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
    }

    // Truncate at 512 Unicode scalar values.
    out.chars().take(512).collect()
}

fn install_panic_logger() {
    std::panic::set_hook(Box::new(|panic_info| {
        let location = panic_info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
            .unwrap_or_else(|| "unknown-location".to_string());
        let payload = panic_info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic_info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic payload".to_string());
        append_startup_log(&format!("panic at {location}: {}", scrub_panic_payload(&payload)));
    }));
}

fn app_data_dir(app: &tauri::AppHandle) -> PathBuf {
    // 1. Explicit override via env var
    if let Ok(custom_dir) = std::env::var("FIRESEND_DATA_DIR") {
        if !custom_dir.trim().is_empty() {
            let p = PathBuf::from(custom_dir.trim());
            app_db::ensure_private_data_dir(&p);
            return p;
        }
    }

    // 2. Portable executable check: store data directly in ./data next to the exe
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            let local_data = exe_dir.join("data");
            if local_data.is_dir() {
                return local_data;
            }

            let is_in_program_files = exe_dir.to_string_lossy().to_ascii_lowercase().contains("program files");
            let has_uninstaller = updater::installed_in(exe_dir);
            let is_portable = !has_uninstaller && !is_in_program_files;

            if is_portable {
                let test_file = exe_dir.join(".fs_write_test");
                if std::fs::write(&test_file, b"1").is_ok() {
                    let _ = std::fs::remove_file(&test_file);
                    app_db::ensure_private_data_dir(&local_data);

                    // If local portable DB is fresh, copy from installed app data if available
                    let local_db = local_data.join("firesend-desktop.sqlite");
                    if !local_db.exists() {
                        if let Ok(installed_data) = app.path().app_data_dir() {
                            let installed_db = installed_data.join("firesend-desktop.sqlite");
                            if installed_db.exists() {
                                let _ = std::fs::copy(&installed_db, &local_db);
                            }
                        }
                    }
                    return local_data;
                }
            }
        }
    }

    // 3. Installed mode: default standard app_data_dir
    let default_data = app.path()
        .app_data_dir()
        .unwrap_or_else(|_| {
            dirs::data_local_dir()
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
                .join("FireSendDesktop")
        });
    app_db::ensure_private_data_dir(&default_data);
    default_data
}

fn build_state(app: &tauri::AppHandle) -> Result<Arc<AppState>, String> {
    let data_dir = app_data_dir(app);
    app_db::ensure_private_data_dir(&data_dir);
    let db_path = data_dir.join("firesend-desktop.sqlite");
    app_db::init(&db_path)?;
    if let Err(err) = ssh::migrate_proxy_password_to_keyring(&db_path) {
        append_startup_log(&format!("proxy password left in settings, keyring unavailable: {err}"));
    }
    if let Err(err) = app_db::migrate_taskbar_progress_once(&db_path) {
        append_startup_log(&format!("taskbar progress migration failed: {err}"));
    }
    if let Err(err) = app_db::remove_stale_one_off_profiles(&db_path) {
        append_startup_log(&format!("left-over one-off CLI profiles not checked: {err}"));
    }
    let desktop_settings = app_db::get_desktop_settings(&db_path).unwrap_or_default();
    let transfer_settings = app_db::saved_transfer_settings(&db_path);
    ssh::apply_connect_settings(&transfer_settings);

    Ok(Arc::new(AppState {
        db_path,
        started_at: chrono::Utc::now().timestamp_millis(),
        sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
        session_pools: std::sync::Mutex::new(std::collections::HashMap::new()),
        active_session_id: std::sync::Mutex::new(None),
        active_profile_id: std::sync::Mutex::new(None),
        secondary_session_id: std::sync::Mutex::new(None),
        active_transfers: std::sync::Mutex::new(std::collections::HashMap::new()),
        queue_enqueue_lock: std::sync::Mutex::new(()),
        auto_sync_jobs: std::sync::Mutex::new(std::collections::HashMap::new()),
        active_terminals: std::sync::Mutex::new(std::collections::HashMap::new()),
        active_transfer_count: std::sync::atomic::AtomicUsize::new(0),
        is_quitting: AtomicBool::new(false),
        close_to_tray_when_idle: AtomicBool::new(desktop_settings.close_to_tray_when_idle),
        default_transfer_settings: std::sync::Mutex::new(transfer_settings),
        transfer_autotune: std::sync::Mutex::new(state::TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(std::sync::Mutex::new((std::time::Instant::now(), 0))),
        global_upload_limiter: Arc::new(std::sync::Mutex::new((std::time::Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    }))
}

fn main() {
    firesend_desktop::share_memory_pools();
    // WebKitGTK's DMA-BUF renderer gives a blank window on some GPU/driver setups (NVIDIA). Off unless the user set the
    // variable (WEBKIT_DISABLE_DMABUF_RENDERER=0 turns it back on). Set first, before any thread exists.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    install_panic_logger();
    append_startup_log("boot: entered main()");
    let _sentry_guard = init_sentry();
    append_startup_log("boot: sentry initialized (if configured)");
    if let Ok(exe_path) = std::env::current_exe() {
        append_startup_log(&format!("boot: current exe path = {}", exe_path.display()));
        updater::remove_left_overs(&exe_path, &std::env::temp_dir(), std::time::SystemTime::now());
    }

    let run_result = tauri::Builder::default()
        // First, before deep-link: a second start (Windows/Linux open a firesend:// link that way) exits at once and its
        // arguments reach this instance; with the `deep-link` feature a link goes on to `deep_link::forward_arrivals`.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            desktop_shell::show_main_window(app);
        }))
        .plugin(desktop_shell::stay_in_app())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_deep_link::init())
        .on_window_event(desktop_shell::handle_window_event)
        .setup(|app| {
            append_startup_log("boot: tauri setup start");
            let data_dir = app_data_dir(app.handle());
            viewer::init_viewer_cache_dir(data_dir.join("viewer_cache"));
            viewer::remove_stale_temp(std::time::Duration::from_secs(3600));
            if let Err(error) = viewer::allow_temp_root_for_assets(app.handle()) {
                append_startup_log(&format!("viewer: {error}"));
            }
            let state = build_state(app.handle())
                .map_err(std::io::Error::other)?;
            append_startup_log("boot: state built");
            commands::initialize_recovery(app.handle(), Arc::clone(&state));
            // Watching a big folder takes time (one watch per subfolder on Linux): never on the window's thread.
            let (watch_app, watch_state) = (app.handle().clone(), Arc::clone(&state));
            std::thread::spawn(move || {
                let _ = app_db::prune_history_operations(&watch_state.db_path);
                auto_sync::resume_watchers(&watch_app, watch_state);
            });
            // PERF: Start the 50ms progress batcher ticker.
            // Must be called after AppHandle is available and before app.manage().
            Arc::clone(&state.progress_batcher).start_ticker(app.handle().clone());
            connection_state::emit_to(app.handle().clone());
            stats::start_sampler(app.handle(), Arc::clone(&state));
            let mcp_ctx = mcp::init_gui_mcp_bridge(app.handle().clone(), Arc::clone(&state));
            app.manage(mcp_ctx);
            app.manage(state);
            // Wire firesend:// deep links: forward every arrival (cold-start
            // and warm) to the frontend as a `firesend://deep-link` event.
            deep_link::forward_arrivals(app.handle());
            file_windows::tell_the_setup(false);
            desktop_shell::setup(app.handle())?;
            append_startup_log("boot: tauri setup complete");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::desktop_me,
            commands::app_platform,
            desktop_shell::window_zoom,
            commands::dragged_file_paths,
            file_windows::editor_unsaved,
            file_windows::app_quit,
            file_windows::files_open,
            file_windows::files_take,
            file_windows::files_close,
            file_windows::files_title,
            file_windows::files_unsaved,
            commands::desktop_settings_get,
            commands::desktop_settings_set,
            commands::desktop_backup_export,
            commands::desktop_backup_import,
            commands::desktop_factory_reset,
            commands::transfer_settings_get,
            commands::transfer_settings_set,
            commands::transfer_settings_reset_defaults,
            commands::system_stats,
            commands::stats_summary,
            commands::updater_status,
            commands::updater_check,
            commands::updater_open_page,
            commands::updater_install,
            commands::profiles_list,
            commands::profiles_save,
            commands::profiles_delete,
            commands::folder_create,
            commands::folder_rename,
            commands::folder_move,
            commands::folder_delete,
            commands::profile_set_folder,
            commands::profile_set_tags,
            commands::tags_list,
            commands::profile_tree_get,
            commands::ssh_config_scan,
            commands::ssh_config_import,
            commands::profile_secret_store,
                commands::profile_secret_load,
            commands::connection_test,
            commands::connection_probe,
            commands::connection_open,
            commands::connection_open_secondary,
            commands::connection_close,
            commands::connection_close_secondary,
            commands::connection_active,
            commands::connection_alive,
            commands::connection_reconnect,
            commands::connection_active_secondary,
            commands::known_host_trust,
            commands::known_host_details,
            commands::known_hosts_list,
            commands::known_host_remove,
            commands::local_list,
            commands::local_stat,
            commands::local_dir_size,
            commands::local_search,
            commands::local_create_path,
            commands::local_rename,
            commands::local_delete,
            commands::local_read_file,
            commands::local_write_file,
            commands::local_open_system,
            commands::remote_list,
            commands::remote_stat,
            commands::remote_dir_size,
            commands::remote_search,
            commands::remote_read_text,
            commands::remote_write_text,
            commands::sftp_read_file,
            commands::sftp_write_file,
            commands::remote_mkdir,
            commands::remote_rename,
            commands::remote_set_permissions,
            commands::remote_delete,
            commands::delete_enqueue,
            commands::delete_job_status,
            commands::remote_exec,
            commands::transfer_enqueue_upload,
            commands::transfer_enqueue_download,
            commands::transfer_enqueue_download_batch,
            commands::transfer_enqueue_download_zip,
            commands::archive_open,
            commands::archive_extract,
            commands::archive_create,
            commands::archive_update,
            commands::archive_read_entry,
            commands::viewer_open,
            commands::viewer_read_range,
            commands::viewer_read_range_bin,
            commands::viewer_materialize_temp,
            commands::viewer_save,
            commands::viewer_cleanup_temp,
            commands::viewer_edit_external,
            commands::viewer_open_with,
            commands::viewer_edit_external_stop,
            commands::transfer_enqueue_remote_copy,
            commands::transfer_enqueue_remote_relay,
            commands::transfer_enqueue_remote_url,
            commands::transfer_remote_url_probe,
            commands::transfer_list,
            commands::transfer_queue_summary,
            commands::transfer_list_completed,
            commands::transfer_pause,
            commands::transfer_resume,
            commands::transfer_cancel,
            commands::transfer_retry,
            commands::transfer_remove,
            commands::transfer_bulk_action,
            commands::transfer_clear_completed,
            commands::transfer_recheck_integrity,
            commands::transfer_recheck_stop,
            commands::wizard_prepare_scaffold,
            commands::dialog_pick_upload_files,
            commands::dialog_pick_upload_folder,
            commands::dialog_pick_download_folder,
            commands::reveal_in_folder,
            commands::open_path,
            terminal::terminal_open,
            terminal::terminal_is_console,
            terminal::terminal_write,
            terminal::terminal_resize,
            terminal::terminal_close,
            auto_sync::auto_sync_start,
            auto_sync::auto_sync_stop,
            auto_sync::auto_sync_list,
            auto_sync::auto_sync_dry_run,
            sync_plan::sync_plan_start,
            sync_plan::sync_plan_page,
            sync_plan::sync_get_plan_page,
            sync_plan::sync_apply,
            sync_plan::sync_preserve_download_mtimes,
            sync_plan::sync_plan_cancel,
            viewer::sync_preview_file_diff,
            commands::history_list,
            commands::history_prune,
            commands::activity_log_record,
            commands::activity_log_list,
            commands::activity_log_clear,
            commands::activity_log_export,
            commands::snapshot_save,
            commands::snapshot_list,
            commands::snapshot_restore,
            commands::snapshot_delete,
            commands::mcp_get_bridge_status,
            commands::mcp_install_client_config,
            commands::mcp_get_profile_policy,
            commands::mcp_set_profile_policy,
            commands::mcp_get_global_policy,
            commands::mcp_set_global_policy,
        ])
        .build(tauri::generate_context!())
        .map(|app| {
            app.run(|_, event| {
                if let tauri::RunEvent::Exit = event {
                    edit_external::stop_all();
                    archive::forget_downloaded();
                    mcp::remove_gui_bridge_socket();
                }
            })
        });

    if let Err(error) = run_result {
        viewer::cleanup_all_temp();
        append_startup_log(&format!("runtime error: {error}"));
        eprintln!("FireSend desktop runtime error: {error}");
    } else {
        viewer::cleanup_all_temp();
        append_startup_log("runtime exited cleanly");
    }
}
