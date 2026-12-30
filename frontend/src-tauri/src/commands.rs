use std::sync::Arc;
use std::process::Command;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

use serde::Serialize;
use tauri::{AppHandle, Runtime, State, Emitter};

use crate::{
    app_db, archive, delete_engine, local_fs, stats, viewer,
    models::{
        ApiResponse, ArchiveCreatePayload, ArchiveCreateRequest, ArchiveExtractPayload, ArchiveExtractRequest,
        ArchiveOpenPayload, ArchiveOpenRequest, ArchiveReadEntryPayload, ArchiveReadEntryRequest,
        ConnectionOpenInput, ConnectionProbePayload, ConnectionTestInput, DeleteJobStatusRequest,
        DesktopSettings, DownloadArchiveRequest, DownloadBatchRequest, DownloadRequest, HostKeyTrustInput,
        LocalCreatePathRequest, LocalDeleteRequest,
        LocalPathRequest, LocalRenameRequest, LocalSearchRequest,
        ProfileInput, RemoteCopyRequest, RemoteDeleteJobRequest, RemoteDeleteRequest, RemoteExecRequest,
        RemoteMkdirRequest, RemotePathRequest, RemoteRelayRequest,
        RemoteRenameRequest, RemoteSearchRequest, RemoteUrlProbeResponse, RemoteUrlUploadRequest, RemoteWriteRequest, SecretInput, SftpReadFileRequest,
        SftpWriteFileRequest, StatsSummaryPayload, SystemStatsPayload, TransferSettingsPatch,
        TransferCommandRequest, UploadRequest, ViewerCleanupTempRequest, ViewerMaterializeTempPayload,
        ViewerMaterializeTempRequest, ViewerOpenPayload, ViewerOpenRequest, ViewerReadRangePayload,
        ViewerReadRangeRequest, ViewerSaveRequest, WizardScaffoldRequest,
    },
    ssh,
    state::AppState,
    transfer, transfer_observer::TauriTransferObserver, updater, wizard,
};

type CommandResult<T> = Result<ApiResponse<T>, String>;

fn worker_error<T: Serialize>(label: &str, err: impl std::fmt::Display) -> ApiResponse<T> {
    ApiResponse::err(format!("{label}: {err}"))
}

fn normalize_conflict_policy(value: Option<String>) -> Option<String> {
    match value
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| v.to_ascii_lowercase())
    {
        Some(policy) if matches!(policy.as_str(), "overwrite" | "rename" | "skip") => Some(policy),
        _ => None,
    }
}

fn clamp_setting(value: i64, min: i64, max: i64) -> i64 {
    value.clamp(min, max)
}

fn normalize_optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(crate) fn validate_local_open_path(raw_path: &str) -> Result<std::path::PathBuf, String> {
    // The name as listed: spaces at its ends belong to it.
    if raw_path.trim().is_empty() {
        return Err("Path is required.".into());
    }
    if raw_path.contains('\0') {
        return Err("Path contains invalid characters.".into());
    }
    local_fs::refuse_lossy_path(raw_path)?;
    let candidate = std::path::PathBuf::from(raw_path);
    if !candidate.exists() {
        // SECURITY: Refuse shell-open requests for non-existent targets to reduce command-surface abuse.
        return Err("Path does not exist.".into());
    }
    candidate.canonicalize().map_err(|err| err.to_string())
}

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(target_os = "windows")]
fn hide_process_window(command: Command) -> Command {
    let mut command = command;
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(not(target_os = "windows"))]
fn hide_process_window(command: Command) -> Command {
    command
}

/// Explorer splits its command line at commas; `Command` quotes a path only for its spaces, so "a,b.txt" was not found.
#[cfg(target_os = "windows")]
fn explorer(option: &str, path: &str) -> Command {
    let mut command = hide_process_window(Command::new("explorer"));
    // A drive root ends in a backslash, which would escape the quote; it holds no comma.
    command.raw_arg(if path.ends_with('\\') { format!("{option}{path}") } else { format!("{option}\"{path}\"") });
    command
}

#[cfg(target_os = "windows")]
pub(crate) fn normalize_windows_path_for_ui(path: std::path::PathBuf) -> String {
    let raw = path.to_string_lossy().to_string();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{}", rest);
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    if let Some(rest) = raw.strip_prefix(r"\?\UNC\") {
        return format!(r"\\{}", rest);
    }
    if let Some(rest) = raw.strip_prefix(r"\?\") {
        return rest.to_string();
    }
    raw
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn normalize_windows_path_for_ui(path: std::path::PathBuf) -> String {
    path.to_string_lossy().to_string()
}

#[tauri::command]
pub fn desktop_me() -> ApiResponse<serde_json::Value> {
    ApiResponse::ok(serde_json::json!({
        "role": "owner",
        "username": "Desktop",
    }))
}

/// The OS the app runs on: `std::env::consts::OS` ("windows", "linux", "macos", ...).
#[tauri::command]
pub fn app_platform() -> ApiResponse<String> {
    ApiResponse::ok(std::env::consts::OS.to_string())
}

/// The paths of the files dragged over the window last, for the page's drop handlers (Linux; empty elsewhere).
#[tauri::command]
pub fn dragged_file_paths() -> ApiResponse<Vec<String>> {
    ApiResponse::ok(crate::desktop_shell::dragged_files())
}

#[tauri::command]
pub fn desktop_settings_get(state: State<'_, Arc<AppState>>) -> ApiResponse<DesktopSettings> {
    match app_db::get_desktop_settings(&state.db_path) {
        Ok(settings) => ApiResponse::ok(settings),
        Err(err) => ApiResponse::err(err),
    }
}

#[tauri::command]
pub fn desktop_settings_set(
    state: State<'_, Arc<AppState>>,
    mut settings: DesktopSettings,
) -> ApiResponse<DesktopSettings> {
    // None keeps the stored proxy password, "" removes it; it is never echoed back.
    if let Some(password) = settings.proxy_password.take() {
        if let Err(err) = ssh::set_proxy_password(&password) {
            return ApiResponse::err(format!("Could not save the proxy password to the system keyring: {err}"));
        }
    }
    match app_db::set_desktop_settings(&state.db_path, &settings) {
        Ok(_) => {
            state
                .close_to_tray_when_idle
                .store(settings.close_to_tray_when_idle, std::sync::atomic::Ordering::SeqCst);
            ApiResponse::ok(settings)
        }
        Err(err) => ApiResponse::err(err),
    }
}

#[tauri::command(async)]
pub fn desktop_backup_export(
    state: State<'_, Arc<AppState>>,
) -> ApiResponse<crate::models::DesktopBackupPayload> {
    match app_db::export_backup(&state.db_path) {
        Ok(payload) => ApiResponse::ok(payload),
        Err(err) => ApiResponse::err(err),
    }
}

#[tauri::command(async)]
pub fn desktop_backup_import(
    state: State<'_, Arc<AppState>>,
    payload: crate::models::DesktopBackupPayload,
    strategy: Option<crate::models::ImportStrategy>,
) -> ApiResponse<crate::models::ImportSummary> {
    let strat = strategy.unwrap_or(crate::models::ImportStrategy::Merge);
    let summary = match app_db::import_backup(&state.db_path, &payload, strat) {
        Ok(summary) => summary,
        Err(err) => return ApiResponse::err(err),
    };
    state.close_to_tray_when_idle.store(payload.settings.close_to_tray_when_idle, std::sync::atomic::Ordering::SeqCst);
    // Through the settings' own command: it checks the numbers and applies them.
    let limits = payload.transfer_settings.and_then(|saved| serde_json::to_value(saved).ok()).and_then(|saved| serde_json::from_value(saved).ok());
    if let Some(patch) = limits {
        if let Some(err) = transfer_settings_set(state, patch).error {
            return ApiResponse::err(format!("The connections and settings were loaded, but not the transfer settings: {err}"));
        }
    }
    ApiResponse::ok(summary)
}

#[tauri::command(async)]
pub fn desktop_factory_reset(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> ApiResponse<bool> {
    stop_everything(TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher)), state.inner());
    let reset = crate::ssh::factory_reset(&state.db_path);
    if let Ok(mut settings) = state.default_transfer_settings.lock() {
        *settings = crate::models::TransferSettings::app_defaults();
    }
    let defaults = DesktopSettings::app_defaults();
    state.close_to_tray_when_idle.store(defaults.close_to_tray_when_idle, std::sync::atomic::Ordering::SeqCst);
    match combine_factory_reset_results(reset, crate::ssh::set_proxy_password("")) {
        Ok(_) => ApiResponse::ok(true),
        Err(err) => ApiResponse::err(err),
    }
}

/// Before a reset: watched folders, transfers and connections stop. One left running would go on copying files of a
/// connection that no longer exists, and write its row into the emptied database.
fn stop_everything(observer: Arc<dyn crate::transfer_observer::TransferObserver>, state: &Arc<AppState>) {
    if let Ok(mut watchers) = state.auto_sync_jobs.lock() {
        for (_, watcher) in watchers.drain() {
            watcher.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    transfer::bulk_action(observer, Arc::clone(state), "cancelAll", None);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.active_transfers.lock().is_ok_and(|workers| !workers.is_empty()) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    ssh::connection_close_secondary(state);
    ssh::connection_close(state);
}

/// The proxy password is cleared whatever the reset returned; the error names every part that failed.
/// After a successful settings reset the message keeps the prefix the UI uses to finish the reset.
fn combine_factory_reset_results(reset: Result<(), String>, proxy: Result<(), String>) -> Result<(), String> {
    match (reset, proxy) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(err), Ok(())) => Err(err),
        (Ok(()), Err(proxy_err)) => Err(format!(
            "Settings and connections were reset, but the proxy password could not be removed from the system credential store: {proxy_err}"
        )),
        (Err(err), Err(proxy_err)) => Err(format!(
            "{} The proxy password could not be removed from the system credential store either: {proxy_err}",
            err.trim_end()
        )),
    }
}

#[cfg(test)]
mod factory_reset_tests {
    use super::combine_factory_reset_results as combine;

    const PREFIX: &str = "Settings and connections were reset, but";

    #[test]
    fn names_every_part_that_failed_and_keeps_the_ui_prefix() {
        let partial = || Err(format!("{PREFIX} 2 saved password(s) could not be removed from the system credential store."));
        let proxy_failed = || Err("keyring locked".to_string());

        assert_eq!(combine(Ok(()), Ok(())), Ok(()));
        assert_eq!(combine(partial(), Ok(())), partial());

        let only_proxy = combine(Ok(()), proxy_failed()).unwrap_err();
        assert!(only_proxy.starts_with(PREFIX), "{only_proxy}");
        assert!(only_proxy.contains("proxy password") && only_proxy.contains("keyring locked"), "{only_proxy}");

        let both = combine(partial(), proxy_failed()).unwrap_err();
        assert!(both.starts_with(PREFIX), "{both}");
        assert!(both.contains("2 saved password(s)") && both.contains("proxy password"), "{both}");
        assert!(both.contains("keyring locked"), "{both}");

        // A reset that failed outright must not look like the partial case to the UI.
        let hard = combine(Err("database is locked".into()), proxy_failed()).unwrap_err();
        assert!(!hard.starts_with(PREFIX) && hard.contains("database is locked") && hard.contains("proxy password"), "{hard}");
    }
}

#[tauri::command]
pub fn transfer_settings_get(state: State<'_, Arc<AppState>>) -> ApiResponse<crate::models::TransferSettings> {
    match state.default_transfer_settings.lock() {
        Ok(settings) => ApiResponse::ok(settings.clone()),
        Err(_) => ApiResponse::err("Transfer settings unavailable"),
    }
}

#[tauri::command]
pub fn transfer_settings_set(
    state: State<'_, Arc<AppState>>,
    patch: TransferSettingsPatch,
) -> ApiResponse<crate::models::TransferSettings> {
    match state.default_transfer_settings.lock() {
        Ok(mut settings) => {
            let before = settings.clone();
            if let Some(value) = patch.max_parallel_files {
                settings.max_parallel_files = Some(clamp_setting(value, 1, 128));
            }
            if let Some(value) = patch.max_parallel_downloads {
                settings.max_parallel_downloads = Some(clamp_setting(value, 0, 128)); // 0: no limit of their own
            }
            if let Some(value) = patch.max_parallel_uploads {
                settings.max_parallel_uploads = Some(clamp_setting(value, 0, 128));
            }
            if let Some(value) = patch.session_pool_size {
                settings.session_pool_size = Some(clamp_setting(value, 1, 64));
            }
            if let Some(value) = patch.max_connections_per_server {
                settings.max_connections_per_server = Some(clamp_setting(value, 1, 64));
            }
            if let Some(value) = patch.keepalive_interval_secs {
                settings.keepalive_interval_secs = Some(clamp_setting(value, 2, 120));
            }
            if let Some(value) = patch.connect_timeout_secs {
                settings.connect_timeout_secs = Some(clamp_setting(value, 3, 120));
            }
            if let Some(value) = patch.status_timeout_secs {
                settings.status_timeout_secs = Some(clamp_setting(value, 10, 900));
            }
            if let Some(value) = patch.sftp_request_kib {
                settings.sftp_request_kib = Some(clamp_setting(value, 16, 16 * 1024));
            }
            if let Some(value) = patch.pipeline_depth {
                settings.pipeline_depth = Some(clamp_setting(value, 1, 128));
            }
            if let Some(value) = patch.large_file_parallel_threshold_mb {
                settings.large_file_parallel_threshold_mb = Some(clamp_setting(value, 8, 16 * 1024));
            }
            if let Some(value) = patch.large_file_streams {
                settings.large_file_streams = Some(clamp_setting(value, 1, 32));
            }
            if let Some(value) = patch.tcp_buffer_size_kb {
                settings.tcp_buffer_size_kb = Some(clamp_setting(value, 16, 8192));
            }
            if let Some(value) = patch.retry_cap {
                settings.retry_cap = Some(clamp_setting(value, 1, 50));
            }
            if let Some(value) = patch.retry_backoff_ms {
                settings.retry_backoff_ms = Some(clamp_setting(value, 100, 60_000));
            }
            if let Some(value) = patch.max_retry_delay_secs {
                settings.max_retry_delay_secs = Some(clamp_setting(value, 1, 600));
            }
            if let Some(value) = patch.resume_on_restart {
                settings.resume_on_restart = Some(value);
            }
            if let Some(value) = patch.upload_bandwidth_limit_kbps {
                settings.upload_bandwidth_limit_kbps = if value <= 0 { None } else { Some(value) };
            }
            if let Some(value) = patch.download_bandwidth_limit_kbps {
                settings.download_bandwidth_limit_kbps = if value <= 0 { None } else { Some(value) };
            }
            if let Some(value) = patch.alt_rate_limits_enabled {
                settings.alt_rate_limits_enabled = Some(value);
            }
            if let Some(value) = patch.alt_upload_bandwidth_limit_kbps {
                settings.alt_upload_bandwidth_limit_kbps = if value <= 0 { None } else { Some(value) };
            }
            if let Some(value) = patch.alt_download_bandwidth_limit_kbps {
                settings.alt_download_bandwidth_limit_kbps = if value <= 0 { None } else { Some(value) };
            }
            if patch.alt_rate_schedule_from.is_some() {
                settings.alt_rate_schedule_from = normalize_optional_text(patch.alt_rate_schedule_from);
            }
            if patch.alt_rate_schedule_to.is_some() {
                settings.alt_rate_schedule_to = normalize_optional_text(patch.alt_rate_schedule_to);
            }
            if patch.alt_rate_schedule_days.is_some() {
                settings.alt_rate_schedule_days = normalize_optional_text(patch.alt_rate_schedule_days);
            }
            if patch.default_download_dir.is_some() {
                settings.default_download_dir = normalize_optional_text(patch.default_download_dir);
            }
            if let Some(value) = patch.preserve_temp_files_on_failure {
                settings.preserve_temp_files_on_failure = Some(value);
            }
            if let Some(value) = patch.enable_experimental_multistream {
                settings.enable_experimental_multistream = Some(value);
            }
            if let Some(value) = patch.show_hidden_files {
                settings.show_hidden_files = Some(value);
            }
            if patch.upload_conflict_policy.is_some() {
                settings.upload_conflict_policy = normalize_conflict_policy(patch.upload_conflict_policy);
            }
            if patch.download_conflict_policy.is_some() {
                settings.download_conflict_policy = normalize_conflict_policy(patch.download_conflict_policy);
            }
            if let Some(value) = patch.case_sensitive_collision_check {
                settings.case_sensitive_collision_check = Some(value);
            }
            if let Some(value) = patch.sanitize_windows_filenames {
                settings.sanitize_windows_filenames = Some(value);
            }
            if patch.exclude_file_masks.is_some() {
                settings.exclude_file_masks = normalize_optional_text(patch.exclude_file_masks);
            }
            if patch.include_file_masks.is_some() {
                settings.include_file_masks = normalize_optional_text(patch.include_file_masks);
            }
            if let Some(value) = patch.skip_zero_byte_files {
                settings.skip_zero_byte_files = Some(value);
            }
            if let Some(value) = patch.mask_match_case_sensitive {
                settings.mask_match_case_sensitive = Some(value);
            }
            if let Some(value) = patch.preserve_timestamps {
                settings.preserve_timestamps = Some(value);
            }
            if let Some(value) = patch.preserve_permissions {
                settings.preserve_permissions = Some(value);
            }
            if let Some(value) = patch.preserve_owner_group {
                settings.preserve_owner_group = Some(value);
            }
            if let Some(value) = patch.calculate_directory_sizes_before_transfer {
                settings.calculate_directory_sizes_before_transfer = Some(value);
            }
            if let Some(value) = patch.integrity_verify_sha256 {
                settings.integrity_verify_sha256 = Some(value);
            }
            if let Some(value) = patch.quick_verify_size_mtime_first {
                settings.quick_verify_size_mtime_first = Some(value);
            }
            if let Some(value) = patch.fail_fast_on_hash_mismatch {
                settings.fail_fast_on_hash_mismatch = Some(value);
            }
            if patch.auto_clear_completed.is_some() {
                settings.auto_clear_completed = normalize_optional_text(patch.auto_clear_completed);
            }
            if let Some(value) = patch.tcp_keepalive_time_secs {
                settings.tcp_keepalive_time_secs = Some(clamp_setting(value, 1, 7200));
            }
            if let Some(value) = patch.rate_limit_lan_peers {
                settings.rate_limit_lan_peers = Some(value);
            }
            if let Some(value) = patch.sftp_posix_rename_enabled {
                settings.sftp_posix_rename_enabled = Some(value);
            }
            if let Some(value) = patch.sftp_fsync_before_close {
                settings.sftp_fsync_before_close = Some(value);
            }
            if patch.temp_download_directory.is_some() {
                settings.temp_download_directory = normalize_optional_text(patch.temp_download_directory);
            }
            if patch.temp_download_file_extension.is_some() {
                settings.temp_download_file_extension = normalize_optional_text(patch.temp_download_file_extension);
            }
            if patch.text_transfer_mode_newline.is_some() {
                settings.text_transfer_mode_newline = normalize_optional_text(patch.text_transfer_mode_newline);
            }
            if patch.text_transfer_encoding.is_some() {
                settings.text_transfer_encoding = normalize_optional_text(patch.text_transfer_encoding);
            }
            if patch.text_transfer_extensions.is_some() {
                settings.text_transfer_extensions = normalize_optional_text(patch.text_transfer_extensions);
            }
            if let Some(value) = patch.pause_on_metered_network {
                settings.pause_on_metered_network = Some(value);
            }
            if let Some(value) = patch.pause_on_battery_power {
                settings.pause_on_battery_power = Some(value);
            }
            if let Some(value) = patch.pause_on_cpu_threshold {
                settings.pause_on_cpu_threshold = Some(clamp_setting(value, 10, 100));
            }
            if patch.sync_mode_policy.is_some() {
                settings.sync_mode_policy = normalize_optional_text(patch.sync_mode_policy);
            }
            if let Some(value) = patch.sync_delete_extraneous_files {
                settings.sync_delete_extraneous_files = Some(value);
            }
            if patch.sync_comparison_criteria.is_some() {
                settings.sync_comparison_criteria = normalize_optional_text(patch.sync_comparison_criteria);
            }
            if patch.sync_preserve_symlinks.is_some() {
                settings.sync_preserve_symlinks = normalize_optional_text(patch.sync_preserve_symlinks);
            }
            let updated = settings.clone();
            drop(settings);
            if let Err(err) = app_db::set_transfer_settings(&state.db_path, &updated) {
                return ApiResponse::err(format!("Transfer settings apply until restart but were not saved: {err}"));
            }
            apply_transfer_settings_change(state.inner(), &before, &updated);
            ApiResponse::ok(updated)
        }
        Err(_) => ApiResponse::err("Transfer settings unavailable"),
    }
}

/// Drop pooled sessions and restart autotune from the new limits after the transfer settings change.
fn apply_transfer_settings_change(
    state: &AppState,
    before: &crate::models::TransferSettings,
    updated: &crate::models::TransferSettings,
) {
    ssh::apply_connect_settings(updated);
    if changes_pool_shape(before, updated) {
        ssh::reset_all_session_pools(state);
    }
    if let Ok(mut autotune) = state.transfer_autotune.lock() {
        autotune.current_parallel_limit = updated.max_parallel_files.unwrap_or(24).clamp(1, 128) as usize;
        autotune.current_session_pool_size = updated.session_pool_size.unwrap_or(12).clamp(1, 64) as usize;
        autotune.last_sample_at = None;
        autotune.last_bytes_per_sec = 0;
        autotune.last_retry_pressure = 0;
        autotune.plateau_windows = 0;
    }
}

/// The settings `ssh::create_session_pool` bakes into a pool; changing any other one keeps live sessions.
/// (`status_timeout_secs` is read fresh by the stall watchdog, so it is not one of them.)
fn changes_pool_shape(before: &crate::models::TransferSettings, after: &crate::models::TransferSettings) -> bool {
    before.session_pool_size != after.session_pool_size
        || before.keepalive_interval_secs != after.keepalive_interval_secs
        || before.connect_timeout_secs != after.connect_timeout_secs
}

fn reset_transfer_settings_to_defaults(state: &AppState) -> Result<crate::models::TransferSettings, String> {
    let defaults = crate::models::TransferSettings::app_defaults();
    let before = {
        let mut current = state.default_transfer_settings.lock().map_err(|_| "Transfer settings unavailable".to_string())?;
        std::mem::replace(&mut *current, defaults.clone())
    };
    // Saved like transfer_settings_set, or the next start loads the old row again.
    app_db::set_transfer_settings(&state.db_path, &defaults)
        .map_err(|err| format!("Transfer settings were reset until restart but not saved: {err}"))?;
    apply_transfer_settings_change(state, &before, &defaults);
    Ok(defaults)
}

#[tauri::command]
pub fn transfer_settings_reset_defaults(
    state: State<'_, Arc<AppState>>,
) -> ApiResponse<crate::models::TransferSettings> {
    match reset_transfer_settings_to_defaults(state.inner()) {
        Ok(settings) => ApiResponse::ok(settings),
        Err(err) => ApiResponse::err(err),
    }
}

#[cfg(test)]
mod transfer_settings_reset_tests {
    use super::*;

    #[test]
    fn reset_restores_app_defaults_and_keeps_sha256_verification_on() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("reset.sqlite"));
        {
            let mut s = state.default_transfer_settings.lock().unwrap();
            s.max_parallel_files = Some(3);
            s.download_bandwidth_limit_kbps = Some(500);
            s.integrity_verify_sha256 = Some(false);
        }
        state.transfer_autotune.lock().unwrap().current_parallel_limit = 3;

        let reset = reset_transfer_settings_to_defaults(&state).unwrap();

        let stored = state.default_transfer_settings.lock().unwrap().clone();
        assert_eq!(stored.max_parallel_files, Some(24));
        assert_eq!(stored.download_bandwidth_limit_kbps, None);
        assert_eq!(stored.integrity_verify_sha256, Some(true));
        assert_eq!(serde_json::to_value(&stored).unwrap(), serde_json::to_value(&reset).unwrap());
        assert_eq!(state.transfer_autotune.lock().unwrap().current_parallel_limit, 24);
        assert!(include_str!("main.rs").contains("commands::transfer_settings_reset_defaults,"));
    }

    #[test]
    fn reset_defaults_survive_a_restart() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("reset-persist.sqlite");
        let state = crate::mcp::create_headless_app_state(db.clone());
        let mut saved = crate::models::TransferSettings::app_defaults();
        saved.max_parallel_files = Some(3);
        saved.integrity_verify_sha256 = Some(false);
        app_db::set_transfer_settings(&db, &saved).unwrap();
        *state.default_transfer_settings.lock().unwrap() = saved;

        reset_transfer_settings_to_defaults(&state).unwrap();

        // What main.rs build_state loads on the next start.
        let reloaded = app_db::get_transfer_settings(&db).unwrap().expect("saved row");
        assert_eq!(
            serde_json::to_value(&reloaded).unwrap(),
            serde_json::to_value(crate::models::TransferSettings::app_defaults()).unwrap()
        );
    }
}

#[cfg(test)]
mod transfer_settings_persist_tests {
    use super::*;
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
    use tauri::webview::InvokeRequest;

    #[test]
    fn saved_transfer_settings_are_read_back_from_the_database() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("settings.sqlite");
        let state = crate::mcp::create_headless_app_state(db.clone());
        assert!(app_db::get_transfer_settings(&db).unwrap().is_none());

        let app = mock_builder()
            .manage(Arc::clone(&state))
            .invoke_handler(tauri::generate_handler![transfer_settings_set])
            .build(mock_context(noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default()).build().unwrap();
        let body = get_ipc_response(
            &webview,
            InvokeRequest {
                cmd: "transfer_settings_set".into(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                url: "http://tauri.localhost".parse().unwrap(),
                body: InvokeBody::Json(serde_json::json!({ "patch": { "retryCap": 9, "downloadBandwidthLimitKbps": 750 } })),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.to_string(),
            },
        )
        .expect("command is reachable over IPC");
        let reply: serde_json::Value = body.deserialize().unwrap();
        assert_eq!(reply["ok"], true, "{reply}");

        // What the next start loads (main.rs build_state reads the same row).
        let saved = app_db::get_transfer_settings(&db).unwrap().expect("saved row");
        assert_eq!(saved.retry_cap, Some(9));
        assert_eq!(saved.download_bandwidth_limit_kbps, Some(750));
        assert!(include_str!("main.rs").contains("app_db::saved_transfer_settings(&db_path)"));
    }
}

#[cfg(test)]
mod transfer_settings_pool_reset_tests {
    use super::*;
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
    use tauri::webview::InvokeRequest;

    #[test]
    fn only_pool_shape_changes_drop_open_session_pools() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("pools.sqlite"));
        let app = mock_builder()
            .manage(Arc::clone(&state))
            .invoke_handler(tauri::generate_handler![transfer_settings_set])
            .build(mock_context(noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default()).build().unwrap();
        let open_pool = || {
            let profile = crate::models::ProfileRecord { id: "p1".into(), ..Default::default() };
            let pool = ssh::create_session_pool(state.db_path.clone(), profile, None, None, None, &Default::default());
            state.session_pools.lock().unwrap().insert("p1".into(), Arc::clone(&pool));
            pool
        };
        let save = |patch: serde_json::Value| {
            let body = get_ipc_response(
                &webview,
                InvokeRequest {
                    cmd: "transfer_settings_set".into(),
                    callback: CallbackFn(0),
                    error: CallbackFn(1),
                    url: "http://tauri.localhost".parse().unwrap(),
                    body: InvokeBody::Json(serde_json::json!({ "patch": patch })),
                    headers: Default::default(),
                    invoke_key: INVOKE_KEY.to_string(),
                },
            )
            .expect("command is reachable over IPC");
            let reply: serde_json::Value = body.deserialize().unwrap();
            assert_eq!(reply["ok"], true, "{reply}");
        };
        let pool_open = |pool: &Arc<crate::state::SessionPool>| {
            state.session_pools.lock().unwrap().contains_key("p1")
                && !pool.shutdown.load(std::sync::atomic::Ordering::SeqCst)
        };

        let pool = open_pool();
        save(serde_json::json!({ "downloadBandwidthLimitKbps": 500, "uploadConflictPolicy": "overwrite", "retryCap": 3 }));
        assert!(pool_open(&pool), "a bandwidth / policy / retry change must keep live sessions");

        save(serde_json::json!({ "sessionPoolSize": 4 }));
        assert!(!pool_open(&pool), "a pool size change rebuilds the pools");

        let pool = open_pool();
        save(serde_json::json!({ "sessionPoolSize": 4 }));
        assert!(pool_open(&pool), "saving the same pool size again is not a change");
    }
}

/// On a worker: reading the disks and the first CPU figure would hold the window's thread.
#[tauri::command]
pub async fn system_stats() -> CommandResult<SystemStatsPayload> {
    tauri::async_runtime::spawn_blocking(|| Ok(ApiResponse::ok(stats::system_snapshot())))
        .await
        .unwrap_or_else(|err| Ok(worker_error("System stats worker failed", err)))
}

#[tauri::command]
pub async fn stats_summary(
    state: State<'_, Arc<AppState>>,
) -> CommandResult<StatsSummaryPayload> {
    let state = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let payload = stats::summary(&state)?;
        Ok(ApiResponse::ok(payload))
    })
    .await
    .unwrap_or_else(|err| Ok(worker_error("Stats summary worker failed", err)))
}

#[tauri::command]
pub fn updater_status(app: AppHandle) -> ApiResponse<crate::models::UpdaterStatus> {
    updater::status(&app)
}

#[tauri::command(async)]
pub fn updater_open_page() -> ApiResponse<serde_json::Value> {
    updater::open_download_page()
}

#[tauri::command]
pub async fn updater_check(app: AppHandle) -> ApiResponse<crate::models::UpdaterCheckResult> {
    updater::check(app).await
}

#[tauri::command]
pub async fn updater_install(app: AppHandle) -> ApiResponse<crate::models::UpdaterInstallResult> {
    updater::install(app).await
}

#[tauri::command(async)]
pub fn profiles_list(state: State<'_, Arc<AppState>>) -> ApiResponse<Vec<crate::models::ProfileRecord>> {
    ssh::list_profiles(&state.db_path)
}

#[tauri::command(async)]
pub fn profiles_save(
    state: State<'_, Arc<AppState>>,
    profile: ProfileInput,
    secret: Option<SecretInput>,
) -> ApiResponse<crate::models::ProfileRecord> {
    let secret = secret.unwrap_or(SecretInput {
        password: None,
        private_key: None,
        passphrase: None,
    });
    ssh::save_profile(
        &state.db_path,
        &profile,
        secret.password,
        secret.private_key,
        secret.passphrase,
    )
}

#[tauri::command(async)]
pub fn profiles_delete(
    state: State<'_, Arc<AppState>>,
    profile_id: String,
) -> ApiResponse<serde_json::Value> {
    if let Ok(mut watchers) = state.auto_sync_jobs.lock() {
        watchers.retain(|_, watcher| {
            let keep = watcher.profile_id != profile_id;
            watcher.stop.fetch_or(!keep, std::sync::atomic::Ordering::SeqCst);
            keep
        });
    }
    ssh::delete_profile(&state.db_path, &profile_id)
}

#[tauri::command]
pub fn folder_create(
    state: State<'_, Arc<AppState>>,
    name: String,
    parent_id: Option<String>,
) -> ApiResponse<crate::profile_tree::ProfileFolder> {
    match crate::profile_tree::folder_create(&state.db_path, &name, parent_id.as_deref()) {
        Ok(f) => ApiResponse::ok(f),
        Err(e) => ApiResponse::err(e),
    }
}

#[tauri::command]
pub fn folder_rename(
    state: State<'_, Arc<AppState>>,
    id: String,
    name: String,
) -> ApiResponse<serde_json::Value> {
    match crate::profile_tree::folder_rename(&state.db_path, &id, &name) {
        Ok(_) => ApiResponse::ok(serde_json::json!({ "id": id, "name": name })),
        Err(e) => ApiResponse::err(e),
    }
}

#[tauri::command]
pub fn folder_move(
    state: State<'_, Arc<AppState>>,
    id: String,
    new_parent_id: Option<String>,
) -> ApiResponse<serde_json::Value> {
    match crate::profile_tree::folder_move(&state.db_path, &id, new_parent_id.as_deref()) {
        Ok(_) => ApiResponse::ok(serde_json::json!({ "id": id, "newParentId": new_parent_id })),
        Err(e) => ApiResponse::err(e),
    }
}

#[tauri::command]
pub fn folder_delete(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> ApiResponse<serde_json::Value> {
    match crate::profile_tree::folder_delete(&state.db_path, &id) {
        Ok(_) => ApiResponse::ok(serde_json::json!({ "id": id, "deleted": true })),
        Err(e) => ApiResponse::err(e),
    }
}
#[allow(dead_code)]
#[tauri::command(async)]
pub fn folders_list(
    state: State<'_, Arc<AppState>>,
) -> ApiResponse<Vec<crate::profile_tree::ProfileFolder>> {
    match crate::profile_tree::folders_list(&state.db_path) {
        Ok(folders) => ApiResponse::ok(folders),
        Err(e) => ApiResponse::err(e),
    }
}

#[tauri::command]
pub fn profile_set_folder(
    state: State<'_, Arc<AppState>>,
    profile_id: String,
    folder_id: Option<String>,
) -> ApiResponse<serde_json::Value> {
    match crate::profile_tree::profile_set_folder(&state.db_path, &profile_id, folder_id.as_deref()) {
        Ok(_) => ApiResponse::ok(serde_json::json!({ "profileId": profile_id, "folderId": folder_id })),
        Err(e) => ApiResponse::err(e),
    }
}

#[tauri::command]
pub fn profile_set_tags(
    state: State<'_, Arc<AppState>>,
    profile_id: String,
    tags: Vec<String>,
) -> ApiResponse<serde_json::Value> {
    match crate::profile_tree::profile_set_tags(&state.db_path, &profile_id, &tags) {
        Ok(_) => ApiResponse::ok(serde_json::json!({ "profileId": profile_id, "tags": tags })),
        Err(e) => ApiResponse::err(e),
    }
}

#[tauri::command(async)]
pub fn tags_list(
    state: State<'_, Arc<AppState>>,
) -> ApiResponse<Vec<String>> {
    match crate::profile_tree::tags_list(&state.db_path) {
        Ok(t) => ApiResponse::ok(t),
        Err(e) => ApiResponse::err(e),
    }
}

#[tauri::command(async)]
pub fn profile_tree_get(
    state: State<'_, Arc<AppState>>,
) -> ApiResponse<crate::profile_tree::ProfileTree> {
    match crate::profile_tree::profile_tree_get(&state.db_path) {
        Ok(tree) => ApiResponse::ok(tree),
        Err(e) => ApiResponse::err(e),
    }
}

#[tauri::command(async)]
pub fn profile_secret_store(
    profile_id: String,
    secret: SecretInput,
) -> ApiResponse<serde_json::Value> {
    match ssh::save_profile_secret_json(
        &profile_id,
        secret.password.as_ref(),
        secret.private_key.as_ref(),
        secret.passphrase.as_ref(),
    ) {
        Ok(_) => ApiResponse::ok(serde_json::json!({ "stored": true })),
        Err(err) => ApiResponse::err(err),
    }
}


#[tauri::command(async)]
pub fn profile_secret_load(profile_id: String) -> ApiResponse<serde_json::Value> {
    match ssh::load_profile_secret(&profile_id) {
        Ok((password, private_key, passphrase)) => ApiResponse::ok(serde_json::json!({
            "password": ssh::expose_opt_arc_secret(password.as_ref()),
            "privateKey": ssh::expose_opt_arc_secret(private_key.as_ref()),
            "passphrase": ssh::expose_opt_arc_secret(passphrase.as_ref()),
        })),
        Err(err) => {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&err) {
                if let Some(code) = value.get("code").and_then(|value| value.as_str()) {
                    return ApiResponse::err_with_code(code, err);
                }
            }
            ApiResponse::ok(serde_json::json!({
                "password": null,
                "privateKey": null,
                "passphrase": null,
            }))
        }
    }
}
#[tauri::command]
pub async fn connection_test(
    state: State<'_, Arc<AppState>>,
    input: ConnectionTestInput,
) -> CommandResult<crate::models::ConnectionInfo> {
    let db_path = state.db_path.clone();
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::connection_test(&db_path, input))
        .await
        .unwrap_or_else(|err| worker_error("Connection test worker failed", err)))
}

#[tauri::command]
pub async fn connection_probe(
    state: State<'_, Arc<AppState>>,
    input: ConnectionTestInput,
) -> CommandResult<ConnectionProbePayload> {
    let db_path = state.db_path.clone();
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::connection_probe(&db_path, &input))
        .await
        .unwrap_or_else(|err| worker_error("Connection probe worker failed", err)))
}

#[tauri::command]
pub async fn connection_open(
    state: State<'_, Arc<AppState>>,
    input: ConnectionOpenInput,
) -> CommandResult<crate::models::ConnectionInfo> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || {
        let answer = ssh::connection_open(&state, input);
        if let Some(info) = &answer.data {
            // Known before the first transfer needs it.
            let profile_id = info.profile_id.clone();
            std::thread::spawn(move || ssh::get_profile_allows_exec(&state, &profile_id));
        }
        answer
    })
    .await
    .unwrap_or_else(|err| worker_error("Connection open worker failed", err)))
}

/// On a worker: it waits for the session's lock, which a listing on a dead network can hold for a long time.
#[tauri::command]
pub async fn connection_close(state: State<'_, Arc<AppState>>) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::connection_close(&state))
        .await
        .unwrap_or_else(|err| worker_error("Disconnect worker failed", err)))
}

#[tauri::command]
pub async fn connection_active(
    state: State<'_, Arc<AppState>>,
) -> CommandResult<crate::models::ActiveConnectionInfo> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::active_connection(&state))
        .await
        .unwrap_or_else(|err| worker_error("Connection state worker failed", err)))
}

/// The primary session's state; touches the network only after 30 s without an answer (see ssh::connection_alive).
#[tauri::command]
pub async fn connection_alive(
    state: State<'_, Arc<AppState>>,
) -> CommandResult<crate::models::ConnectionStatePayload> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::connection_alive(&state))
        .await
        .unwrap_or_else(|err| worker_error("Connection check worker failed", err)))
}

/// Reopens the primary session for the same profile; transfers keep their own connections.
#[tauri::command]
pub async fn connection_reconnect(
    state: State<'_, Arc<AppState>>,
) -> CommandResult<crate::models::ConnectionStatePayload> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::connection_reconnect(&state))
        .await
        .unwrap_or_else(|err| worker_error("Reconnect worker failed", err)))
}

#[tauri::command]
pub async fn connection_open_secondary(
    state: State<'_, Arc<AppState>>,
    input: ConnectionOpenInput,
) -> CommandResult<crate::models::ConnectionInfo> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::connection_open_secondary(&state, input))
        .await
        .unwrap_or_else(|err| worker_error("Relay connection open worker failed", err)))
}

/// On a worker: it waits for the session's lock, which a listing on a dead network can hold for a long time.
#[tauri::command]
pub async fn connection_close_secondary(state: State<'_, Arc<AppState>>) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::connection_close_secondary(&state))
        .await
        .unwrap_or_else(|err| worker_error("Relay disconnect worker failed", err)))
}

#[tauri::command]
pub async fn connection_active_secondary(
    state: State<'_, Arc<AppState>>,
) -> CommandResult<crate::models::ActiveConnectionInfo> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::active_secondary_connection(&state))
        .await
        .unwrap_or_else(|err| worker_error("Relay connection state worker failed", err)))
}

#[tauri::command(async)]
pub fn known_host_trust(
    state: State<'_, Arc<AppState>>,
    input: HostKeyTrustInput,
) -> ApiResponse<serde_json::Value> {
    ssh::trust_host_key(&state.db_path, &input)
}

/// The host-key mismatch screen's data (stored keys with dates, the refused key, Trust semantics, paste check).
#[tauri::command(async)]
pub fn known_host_details(
    state: State<'_, Arc<AppState>>,
    input: crate::models::HostKeyDetailsInput,
) -> ApiResponse<crate::models::HostKeyDetails> {
    ssh::known_host_details(&state.db_path, &input)
}

/// Known Hosts: every pinned host with its keys (type, fingerprint, first trusted, last seen).
#[tauri::command(async)]
pub fn known_hosts_list(state: State<'_, Arc<AppState>>) -> ApiResponse<Vec<crate::models::KnownHost>> {
    ssh::known_hosts_list(&state.db_path)
}

/// Known Hosts: removes one pin (host + key type + the exact fingerprint the user confirmed).
#[tauri::command(async)]
pub fn known_host_remove(
    state: State<'_, Arc<AppState>>,
    input: crate::models::KnownHostRemoveInput,
) -> ApiResponse<serde_json::Value> {
    ssh::known_host_remove(&state.db_path, &input)
}

#[tauri::command]
pub async fn remote_list(
    state: State<'_, Arc<AppState>>,
    input: RemotePathRequest,
) -> CommandResult<crate::models::RemoteListPayload> {
    let state = Arc::clone(state.inner());
    let remote_path = input.remote_path;
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::remote_list(&state, &remote_path))
        .await
        .unwrap_or_else(|err| worker_error("Remote list worker failed", err)))
}

#[tauri::command]
pub async fn remote_stat(
    state: State<'_, Arc<AppState>>,
    input: RemotePathRequest,
) -> CommandResult<crate::models::RemoteStat> {
    let state = Arc::clone(state.inner());
    let remote_path = input.remote_path;
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::remote_stat(&state, &remote_path))
        .await
        .unwrap_or_else(|err| worker_error("Remote stat worker failed", err)))
}

#[tauri::command]
pub async fn remote_dir_size(
    state: State<'_, Arc<AppState>>,
    input: RemotePathRequest,
) -> CommandResult<crate::models::RemoteDirSizePayload> {
    let state = Arc::clone(state.inner());
    let remote_path = input.remote_path;
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::remote_dir_size(&state, &remote_path))
        .await
        .unwrap_or_else(|err| worker_error("Remote dir size worker failed", err)))
}

#[tauri::command]
pub async fn remote_search(
    state: State<'_, Arc<AppState>>,
    input: RemoteSearchRequest,
) -> CommandResult<crate::models::RemoteSearchPayload> {
    let state = Arc::clone(state.inner());
    let remote_path = input.remote_path;
    let query = input.query;
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::remote_search(&state, &remote_path, &query))
        .await
        .unwrap_or_else(|err| worker_error("Remote search worker failed", err)))
}

#[tauri::command]
pub async fn remote_read_text(
    state: State<'_, Arc<AppState>>,
    input: RemotePathRequest,
) -> CommandResult<crate::models::RemoteReadPayload> {
    let state = Arc::clone(state.inner());
    let remote_path = input.remote_path;
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::remote_read_text(&state, &remote_path))
        .await
        .unwrap_or_else(|err| worker_error("Remote read worker failed", err)))
}

#[tauri::command]
pub async fn remote_write_text(
    state: State<'_, Arc<AppState>>,
    input: RemoteWriteRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    let remote_path = input.remote_path;
    let content = input.content;
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::remote_write_text(&state, &remote_path, &content))
        .await
        .unwrap_or_else(|err| worker_error("Remote write worker failed", err)))
}

#[tauri::command]
pub async fn sftp_read_file(
    state: State<'_, Arc<AppState>>,
    input: SftpReadFileRequest,
) -> CommandResult<String> {
    let db_path = state.db_path.clone();
    let profile_id = input.profile_id;
    let remote_path = input.remote_path;
    Ok(tauri::async_runtime::spawn_blocking(move || {
        ssh::sftp_read_file(&db_path, &profile_id, &remote_path)
    })
    .await
    .unwrap_or_else(|err| worker_error("SFTP read worker failed", err)))
}

#[tauri::command]
pub async fn sftp_write_file(
    state: State<'_, Arc<AppState>>,
    input: SftpWriteFileRequest,
) -> CommandResult<()> {
    let db_path = state.db_path.clone();
    let profile_id = input.profile_id;
    let remote_path = input.remote_path;
    let content = input.content;
    Ok(tauri::async_runtime::spawn_blocking(move || {
        ssh::sftp_write_file(&db_path, &profile_id, &remote_path, &content)
    })
    .await
    .unwrap_or_else(|err| worker_error("SFTP write worker failed", err)))
}

#[tauri::command]
pub async fn remote_mkdir(
    state: State<'_, Arc<AppState>>,
    input: RemoteMkdirRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    let remote_path = input.remote_path;
    let new_dir_name = input.new_dir_name;
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::remote_mkdir(&state, &remote_path, &new_dir_name))
        .await
        .unwrap_or_else(|err| worker_error("Remote mkdir worker failed", err)))
}

#[tauri::command]
pub async fn remote_rename(
    state: State<'_, Arc<AppState>>,
    input: RemoteRenameRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    let remote_path = input.remote_path;
    let old_name = input.old_name;
    let new_name = input.new_name;
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::remote_rename(&state, &remote_path, &old_name, &new_name))
        .await
        .unwrap_or_else(|err| worker_error("Remote rename worker failed", err)))
}

#[tauri::command]
pub async fn remote_set_permissions(
    state: State<'_, Arc<AppState>>,
    input: crate::models::RemoteSetPermissionsRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || {
        ssh::remote_set_permissions(
            &state,
            &input.remote_path,
            input.mode,
            input.uid,
            input.gid,
            input.mtime,
            input.atime,
            input.recursive,
            input.apply_to_subdirs,
            input.apply_to_files,
        )
    })
    .await
    .unwrap_or_else(|err| worker_error("Remote permissions worker failed", err)))
}

#[tauri::command]
pub async fn remote_delete(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: RemoteDeleteRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    let remote_path = input.remote_path;
    let target_name = input.target_name;
    Ok(tauri::async_runtime::spawn_blocking(move || delete_engine::remote_delete_compat(&app, state, &remote_path, &target_name))
        .await
        .unwrap_or_else(|err| worker_error("Remote delete worker failed", err)))
}

#[tauri::command]
pub async fn delete_enqueue(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: RemoteDeleteJobRequest,
) -> CommandResult<crate::models::DeleteJobStatus> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || delete_engine::enqueue_delete(&app, state, input))
        .await
        .unwrap_or_else(|err| worker_error("Delete queue worker failed", err)))
}

#[tauri::command]
pub async fn delete_job_status(
    state: State<'_, Arc<AppState>>,
    input: DeleteJobStatusRequest,
) -> CommandResult<crate::models::DeleteJobStatus> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || delete_engine::get_status(&state, &input.job_id))
        .await
        .unwrap_or_else(|err| worker_error("Delete status worker failed", err)))
}

#[tauri::command]
pub async fn remote_exec(
    state: State<'_, Arc<AppState>>,
    input: RemoteExecRequest,
) -> CommandResult<crate::models::RemoteExecPayload> {
    let state = Arc::clone(state.inner());
    let cwd = input.cwd;
    let command = input.command;
    Ok(tauri::async_runtime::spawn_blocking(move || ssh::remote_exec(&state, &cwd, &command))
        .await
        .unwrap_or_else(|err| worker_error("Remote exec worker failed", err)))
}

#[tauri::command]
pub async fn transfer_enqueue_upload(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: UploadRequest,
    profile_id: Option<String>,
) -> CommandResult<Vec<crate::models::TransferListItem>> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || match profile_id {
        Some(id) => transfer::queue::enqueue_uploads_for_profile(observer, state, &id, input),
        None => transfer::enqueue_uploads(observer, state, input),
    })
        .await
        .unwrap_or_else(|err| worker_error("Upload queue worker failed", err)))
}

#[tauri::command]
pub async fn transfer_enqueue_download(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: DownloadRequest,
) -> CommandResult<crate::models::TransferListItem> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || transfer::enqueue_download(observer, state, input))
        .await
        .unwrap_or_else(|err| worker_error("Download queue worker failed", err)))
}

#[tauri::command]
pub async fn transfer_enqueue_download_batch(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: DownloadBatchRequest,
    profile_id: Option<String>,
) -> CommandResult<Vec<crate::models::TransferListItem>> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || match profile_id {
        // The server the page asked for: another one may be active by now.
        Some(id) => transfer::enqueue_download_batch_for_profile(observer, state, &id, input),
        None => transfer::enqueue_download_batch(observer, state, input),
    })
        .await
        .unwrap_or_else(|err| worker_error("Download batch worker failed", err)))
}

#[tauri::command]
pub async fn transfer_enqueue_download_zip(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: DownloadArchiveRequest,
) -> CommandResult<crate::models::TransferListItem> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || transfer::enqueue_download_zip(observer, state, input))
        .await
        .unwrap_or_else(|err| worker_error("ZIP queue worker failed", err)))
}

#[tauri::command]
pub async fn transfer_enqueue_remote_url(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: RemoteUrlUploadRequest,
    profile_id: Option<String>,
) -> CommandResult<crate::models::TransferListItem> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || match profile_id {
        Some(id) => transfer::queue::enqueue_remote_url_for_profile(observer, state, &id, input, None),
        None => transfer::enqueue_remote_url(observer, state, input),
    })
        .await
        .unwrap_or_else(|err| worker_error("Remote URL queue worker failed", err)))
}

#[tauri::command]
pub async fn transfer_remote_url_probe(
    url: String,
) -> CommandResult<RemoteUrlProbeResponse> {
    Ok(tauri::async_runtime::spawn_blocking(move || transfer::probe_remote_url(&url))
        .await
        .unwrap_or_else(|err| worker_error("Remote URL probe worker failed", err)))
}

#[tauri::command]
pub async fn archive_open(
    state: State<'_, Arc<AppState>>,
    input: ArchiveOpenRequest,
) -> CommandResult<ArchiveOpenPayload> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || archive::open_archive(&state, input))
        .await
        .unwrap_or_else(|err| worker_error("Archive open worker failed", err)))
}

#[tauri::command]
pub async fn archive_extract(
    state: State<'_, Arc<AppState>>,
    input: ArchiveExtractRequest,
) -> CommandResult<ArchiveExtractPayload> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || archive::extract_archive(&state, input))
        .await
        .unwrap_or_else(|err| worker_error("Archive extract worker failed", err)))
}

#[tauri::command]
pub async fn archive_create(
    state: State<'_, Arc<AppState>>,
    input: ArchiveCreateRequest,
) -> CommandResult<ArchiveCreatePayload> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || archive::create_archive(&state, input))
        .await
        .unwrap_or_else(|err| worker_error("Archive create worker failed", err)))
}

#[tauri::command]
pub async fn archive_read_entry(
    state: State<'_, Arc<AppState>>,
    input: ArchiveReadEntryRequest,
) -> CommandResult<ArchiveReadEntryPayload> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || archive::read_archive_entry(&state, input))
        .await
        .unwrap_or_else(|err| worker_error("Archive preview worker failed", err)))
}

#[tauri::command]
pub fn archive_update(state: State<'_, Arc<AppState>>) -> ApiResponse<serde_json::Value> {
    archive::update_archive(&state)
}

#[tauri::command]
pub async fn viewer_open(
    state: State<'_, Arc<AppState>>,
    input: ViewerOpenRequest,
) -> CommandResult<ViewerOpenPayload> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || viewer::open(&state, input))
        .await
        .unwrap_or_else(|err| worker_error("Viewer open worker failed", err)))
}

#[tauri::command]
pub async fn viewer_read_range(
    state: State<'_, Arc<AppState>>,
    input: ViewerReadRangeRequest,
) -> CommandResult<ViewerReadRangePayload> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || viewer::read_range(&state, input))
        .await
        .unwrap_or_else(|err| worker_error("Viewer range worker failed", err)))
}

/// Raw bytes instead of a JSON number array: resolves to an ArrayBuffer (layout in `viewer::read_range_bin`),
/// rejects with the error text.
#[tauri::command]
pub async fn viewer_read_range_bin(
    state: State<'_, Arc<AppState>>,
    input: ViewerReadRangeRequest,
) -> Result<tauri::ipc::Response, String> {
    let state = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || viewer::read_range_bin(&state, input))
        .await
        .map_err(|err| format!("Viewer range worker failed: {err}"))?
        .map(tauri::ipc::Response::new)
}

#[tauri::command]
pub async fn viewer_materialize_temp(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: ViewerMaterializeTempRequest,
) -> CommandResult<ViewerMaterializeTempPayload> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || viewer::materialize_temp(&app, &state, input))
        .await
        .unwrap_or_else(|err| worker_error("Viewer temp worker failed", err)))
}

#[tauri::command]
pub async fn viewer_save(
    state: State<'_, Arc<AppState>>,
    input: ViewerSaveRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || viewer::save(&state, input))
        .await
        .unwrap_or_else(|err| worker_error("Viewer save worker failed", err)))
}

#[tauri::command]
pub fn viewer_cleanup_temp(input: ViewerCleanupTempRequest) -> ApiResponse<serde_json::Value> {
    viewer::cleanup_temp(input)
}

/// Opens the file in its default app; a server file is copied, and every save there is uploaded back
/// (`edit-external:state` events). Error code `NO_APP_FOR_TYPE` when no app is registered for its type.
#[tauri::command]
pub async fn viewer_edit_external(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: ViewerMaterializeTempRequest,
) -> CommandResult<crate::models::ViewerEditExternalPayload> {
    let state = Arc::clone(state.inner());
    let emit = crate::edit_external::emitter(app);
    Ok(tauri::async_runtime::spawn_blocking(move || {
        crate::edit_external::start(&state, input, emit, crate::edit_external::Open::Default)
    })
    .await
    .unwrap_or_else(|err| worker_error("Edit worker failed", err)))
}

/// As `viewer_edit_external`, but the OS app chooser picks the app.
#[tauri::command]
pub async fn viewer_open_with(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: ViewerMaterializeTempRequest,
) -> CommandResult<crate::models::ViewerEditExternalPayload> {
    let state = Arc::clone(state.inner());
    let emit = crate::edit_external::emitter(app);
    Ok(tauri::async_runtime::spawn_blocking(move || {
        crate::edit_external::start(&state, input, emit, crate::edit_external::Open::Choose)
    })
    .await
    .unwrap_or_else(|err| worker_error("Edit worker failed", err)))
}

/// Stops uploading saves of an external edit; the copy is kept (path answered) when its last version is not on the
/// server.
#[tauri::command]
pub async fn viewer_edit_external_stop(
    input: crate::models::ViewerEditExternalStopRequest,
) -> CommandResult<crate::models::ViewerEditExternalStopPayload> {
    Ok(tauri::async_runtime::spawn_blocking(move || match crate::edit_external::stop(&input.edit_id) {
        Ok(payload) => ApiResponse::ok(payload),
        Err(err) => ApiResponse::err(err),
    })
    .await
    .unwrap_or_else(|err| worker_error("Edit worker failed", err)))
}

#[tauri::command]
pub async fn transfer_enqueue_remote_copy(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: RemoteCopyRequest,
) -> CommandResult<Vec<crate::models::TransferListItem>> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || transfer::enqueue_remote_copy(observer, state, input))
        .await
        .unwrap_or_else(|err| worker_error("Remote copy queue worker failed", err)))
}

#[tauri::command]
pub async fn transfer_enqueue_remote_relay(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: RemoteRelayRequest,
) -> CommandResult<Vec<crate::models::TransferListItem>> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || transfer::enqueue_remote_relay(observer, state, input))
        .await
        .unwrap_or_else(|err| worker_error("Remote relay queue worker failed", err)))
}

#[tauri::command]
pub async fn transfer_list(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> CommandResult<Vec<crate::models::TransferListItem>> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || {
        transfer::maybe_start_next(observer, Arc::clone(&state));
        match app_db::list_active_transfers(&state.db_path) {
            Ok(value) => ApiResponse::ok(value),
            Err(err) => ApiResponse::err(err),
        }
    })
    .await
    .unwrap_or_else(|err| worker_error("Transfer list worker failed", err)))
}

#[tauri::command]
pub async fn transfer_queue_summary(state: State<'_, Arc<AppState>>) -> CommandResult<crate::models::TransferQueueSummary> {
    let db_path = state.db_path.clone();
    Ok(tauri::async_runtime::spawn_blocking(move || match app_db::transfer_queue_summary(&db_path) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    })
    .await
    .unwrap_or_else(|err| worker_error("Transfer summary worker failed", err)))
}

#[tauri::command]
pub async fn transfer_list_completed(
    state: State<'_, Arc<AppState>>,
) -> CommandResult<Vec<crate::models::TransferListItem>> {
    let db_path = state.db_path.clone();
    Ok(tauri::async_runtime::spawn_blocking(move || match app_db::list_completed_transfers(&db_path) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    })
    .await
    .unwrap_or_else(|err| worker_error("Completed transfer worker failed", err)))
}

#[tauri::command]
pub async fn transfer_pause(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: TransferCommandRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || transfer::pause(observer.as_ref(), &state, &input))
        .await
        .unwrap_or_else(|err| worker_error("Transfer pause worker failed", err)))
}

#[tauri::command]
pub async fn transfer_resume(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: TransferCommandRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || transfer::resume(observer, state, &input))
        .await
        .unwrap_or_else(|err| worker_error("Transfer resume worker failed", err)))
}

#[tauri::command]
pub async fn transfer_cancel(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: TransferCommandRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || transfer::cancel(observer.as_ref(), &state, &input))
        .await
        .unwrap_or_else(|err| worker_error("Transfer cancel worker failed", err)))
}

#[tauri::command]
pub async fn transfer_retry(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: TransferCommandRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || transfer::retry(observer, state, &input))
        .await
        .unwrap_or_else(|err| worker_error("Transfer retry worker failed", err)))
}

#[tauri::command]
pub async fn transfer_remove(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: TransferCommandRequest,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || transfer::remove_transfer(observer, &state, &input))
        .await
        .unwrap_or_else(|err| worker_error("Transfer remove worker failed", err)))
}

#[tauri::command]
pub async fn transfer_bulk_action(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    action: String,
    item_ids: Option<Vec<String>>,
    folders: Option<Vec<crate::models::TransferFolderRef>>,
) -> CommandResult<serde_json::Value> {
    let state = Arc::clone(state.inner());
    let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state.progress_batcher));
    Ok(tauri::async_runtime::spawn_blocking(move || {
        transfer::bulk_action_in_folders(observer, state, &action, item_ids, &folders.unwrap_or_default())
    })
        .await
        .unwrap_or_else(|err| worker_error("Transfer bulk action worker failed", err)))
}

#[tauri::command]
pub async fn transfer_clear_completed(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> CommandResult<serde_json::Value> {
    let db_path = state.db_path.clone();
    Ok(tauri::async_runtime::spawn_blocking(move || match app_db::clear_completed_transfers(&db_path) {
        Ok(count) => {
            let _ = app.emit("transfer:list-changed", serde_json::json!({
                "clearedCompleted": true,
                "count": count,
            }));
            ApiResponse::ok(serde_json::json!({ "cleared": true, "count": count }))
        }
        Err(err) => ApiResponse::err(err),
    })
    .await
    .unwrap_or_else(|err| worker_error("Completed clear worker failed", err)))
}

#[derive(Debug, serde::Deserialize)]
pub struct RecheckRequest {
    pub profile_id: String,
    pub local_path: String,
    pub remote_path: String,
    #[serde(default)]
    pub every_byte: bool,
}

/// The comparison that runs now: only the last one asked for goes on.
static RECHECK: std::sync::Mutex<Option<Arc<crate::recheck::Progress>>> = std::sync::Mutex::new(None);

#[tauri::command(async)]
pub fn transfer_recheck_stop() {
    if let Some(running) = RECHECK.lock().unwrap_or_else(|e| e.into_inner()).take() {
        running.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

#[tauri::command]
pub async fn transfer_recheck_integrity(
    app: tauri::AppHandle,
    state: State<'_, Arc<AppState>>,
    input: RecheckRequest,
) -> CommandResult<crate::recheck::RecheckSummary> {
    use std::sync::atomic::Ordering::Relaxed;
    let state = Arc::clone(state.inner());
    // Before the work waits for a thread, so that a stop that comes at once finds it.
    let progress = Arc::new(crate::recheck::Progress::default());
    if let Some(earlier) = RECHECK.lock().unwrap_or_else(|e| e.into_inner()).replace(Arc::clone(&progress)) {
        earlier.stop.store(true, Relaxed);
    }
    Ok(tauri::async_runtime::spawn_blocking(move || {
        let (done, ended) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let ended = ended;
                while ended.recv_timeout(std::time::Duration::from_millis(250)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                    if progress.stop.load(Relaxed) {
                        break; // the page may show the next comparison by now
                    }
                    let _ = app.emit("recheck:progress", serde_json::json!({
                        "files": progress.files.load(Relaxed), "totalFiles": progress.total_files.load(Relaxed),
                        "bytes": progress.bytes.load(Relaxed), "totalBytes": progress.total_bytes.load(Relaxed),
                    }));
                }
            });
            let found = crate::recheck::recheck_directory_integrity(
                &state,
                &input.profile_id,
                &input.local_path,
                &input.remote_path,
                input.every_byte,
                &progress,
            );
            drop(done);
            found
        })
        .map(ApiResponse::ok)
        .unwrap_or_else(ApiResponse::err)
    })
    .await
    .unwrap_or_else(|err| worker_error("Recheck worker failed", err)))
}

#[tauri::command]
pub async fn local_list(input: LocalPathRequest) -> CommandResult<crate::models::LocalListPayload> {
    let local_path = input.local_path;
    Ok(tauri::async_runtime::spawn_blocking(move || local_fs::list(local_path.as_deref()))
        .await
        .unwrap_or_else(|err| worker_error("Local list worker failed", err)))
}

#[tauri::command]
pub async fn local_stat(input: LocalPathRequest) -> CommandResult<crate::models::LocalStat> {
    let local_path = input.local_path;
    Ok(tauri::async_runtime::spawn_blocking(move || local_fs::stat(local_path.as_deref()))
        .await
        .unwrap_or_else(|err| worker_error("Local stat worker failed", err)))
}

#[tauri::command]
pub async fn local_dir_size(input: LocalPathRequest) -> CommandResult<crate::models::LocalDirSizePayload> {
    let local_path = input.local_path;
    Ok(tauri::async_runtime::spawn_blocking(move || local_fs::dir_size(local_path.as_deref()))
        .await
        .unwrap_or_else(|err| worker_error("Local dir size worker failed", err)))
}

#[tauri::command]
pub async fn local_search(input: LocalSearchRequest) -> CommandResult<crate::models::LocalSearchPayload> {
    let local_path = input.local_path;
    let query = input.query;
    Ok(tauri::async_runtime::spawn_blocking(move || local_fs::search(local_path.as_deref(), &query))
        .await
        .unwrap_or_else(|err| worker_error("Local search worker failed", err)))
}

#[tauri::command]
pub async fn local_create_path(input: LocalCreatePathRequest) -> CommandResult<serde_json::Value> {
    let local_path = input.local_path;
    let create_kind = input.create_kind;
    Ok(tauri::async_runtime::spawn_blocking(move || local_fs::create_path(&local_path, &create_kind))
        .await
        .unwrap_or_else(|err| worker_error("Local create path worker failed", err)))
}

#[tauri::command]
pub async fn local_rename(input: LocalRenameRequest) -> CommandResult<serde_json::Value> {
    let local_path = input.local_path;
    let new_name = input.new_name;
    Ok(tauri::async_runtime::spawn_blocking(move || local_fs::rename_path(&local_path, &new_name))
        .await
        .unwrap_or_else(|err| worker_error("Local rename worker failed", err)))
}

#[tauri::command]
pub async fn local_delete(input: LocalDeleteRequest) -> CommandResult<crate::models::LocalDeleteResult> {
    Ok(tauri::async_runtime::spawn_blocking(move || ApiResponse::ok(local_fs::delete_paths(&input.local_paths, input.permanent)))
        .await
        .unwrap_or_else(|err| worker_error("Local delete worker failed", err)))
}

#[tauri::command]
pub async fn wizard_prepare_scaffold(
    state: State<'_, Arc<AppState>>,
    input: WizardScaffoldRequest,
) -> CommandResult<crate::models::WizardScaffoldPayload> {
    let state = Arc::clone(state.inner());
    Ok(tauri::async_runtime::spawn_blocking(move || wizard::prepare_scaffold(&state, input))
        .await
        .unwrap_or_else(|err| worker_error("Wizard scaffold worker failed", err)))
}

/// On a worker: the window's thread must go on while the picker is open.
#[tauri::command]
pub async fn dialog_pick_upload_files(app: AppHandle) -> CommandResult<Vec<String>> {
    use tauri_plugin_dialog::DialogExt;

    Ok(tauri::async_runtime::spawn_blocking(move || {
        let files = app
            .dialog()
            .file()
            .blocking_pick_files()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|file| file.into_path().ok())
            .map(normalize_windows_path_for_ui)
            .collect::<Vec<_>>();
        ApiResponse::ok(files)
    })
    .await
    .unwrap_or_else(|err| worker_error("File picker worker failed", err)))
}

/// On a worker: the window's thread must go on while the picker is open.
#[tauri::command]
pub async fn dialog_pick_upload_folder(app: AppHandle) -> CommandResult<Option<String>> {
    use tauri_plugin_dialog::DialogExt;

    Ok(tauri::async_runtime::spawn_blocking(move || {
        let folder = app
            .dialog()
            .file()
            .blocking_pick_folder()
            .and_then(|file| file.into_path().ok())
            .map(normalize_windows_path_for_ui);
        ApiResponse::ok(folder)
    })
    .await
    .unwrap_or_else(|err| worker_error("File picker worker failed", err)))
}

/// On a worker: the window's thread must go on while the picker is open.
#[tauri::command]
pub async fn dialog_pick_download_folder(app: AppHandle) -> CommandResult<Option<String>> {
    use tauri_plugin_dialog::DialogExt;

    Ok(tauri::async_runtime::spawn_blocking(move || {
        let folder = app
            .dialog()
            .file()
            .blocking_pick_folder()
            .and_then(|file| file.into_path().ok())
            .map(normalize_windows_path_for_ui);
        ApiResponse::ok(folder)
    })
    .await
    .unwrap_or_else(|err| worker_error("File picker worker failed", err)))
}

#[tauri::command(async)]
pub fn reveal_in_folder(path: String) -> ApiResponse<serde_json::Value> {
    let resolved_path = match validate_local_open_path(&path) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };

    #[cfg(target_os = "windows")]
    {
        let resolved_path = normalize_windows_path_for_ui(resolved_path.clone());
        if let Err(err) = explorer("/select,", &resolved_path).spawn() {
            return ApiResponse::err(err.to_string());
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Err(err) = std::process::Command::new("open").arg("-R").arg(&resolved_path).spawn() {
            return ApiResponse::err(err.to_string());
        }
    }
    #[cfg(target_os = "linux")]
    {
        // The file manager selects the item when it offers FileManager1; else the parent folder opens as before.
        if crate::desktop_shell::linux_dbus::show_item(&resolved_path).is_ok() {
            return ApiResponse::ok(serde_json::json!({ "revealed": true }));
        }
        let parent = resolved_path
            .parent()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_else(|| resolved_path.to_string_lossy().to_string());
        if let Err(err) = std::process::Command::new("xdg-open").arg(parent).spawn() {
            return ApiResponse::err(err.to_string());
        }
    }
    ApiResponse::ok(serde_json::json!({ "revealed": true }))
}

#[tauri::command(async)]
pub fn open_path(path: String) -> ApiResponse<serde_json::Value> {
    let resolved_path = match validate_local_open_path(&path) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    // A viewer temp copy is a server file: never one the OS would run (the viewer's "Open with system app").
    if viewer::safe_temp_path(&resolved_path).is_ok() {
        if let Err(err) = crate::edit_external::refuse_runnable(&resolved_path) {
            return ApiResponse::err(err);
        }
    }

    #[cfg(target_os = "windows")]
    {
        // SECURITY: Avoid shell invocation (`cmd /C start`) for user-provided paths.
        let resolved_path = normalize_windows_path_for_ui(resolved_path.clone());
        if let Err(err) = explorer("", &resolved_path).spawn() {
            return ApiResponse::err(err.to_string());
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Err(err) = std::process::Command::new("open").arg(&resolved_path).spawn() {
            return ApiResponse::err(err.to_string());
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Err(err) = std::process::Command::new("xdg-open").arg(&resolved_path).spawn() {
            return ApiResponse::err(err.to_string());
        }
    }
    ApiResponse::ok(serde_json::json!({ "opened": true }))
}

pub fn initialize_recovery<R: Runtime + 'static>(app: &AppHandle<R>, state: Arc<AppState>) {
    // The app still opens; the rows are recovered at the next start.
    if let Err(err) = app_db::recover_interrupted_transfers(&state.db_path) {
        eprintln!("[RECOVERY] interrupted transfers not recovered: {err}");
    }
    let observer = TauriTransferObserver::new_arc(app, Arc::clone(&state.progress_batcher));
    transfer::maybe_start_next(observer, state);
}

#[tauri::command]
pub async fn history_list(
    state: State<'_, Arc<AppState>>,
    input: crate::models::HistoryListRequest,
) -> CommandResult<Vec<crate::models::HistoryRecord>> {
    let db_path = state.db_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let list = app_db::history_list(&db_path, &input.profile_id, input.limit, input.offset, input.event_type_filter.as_deref())?;
        Ok(ApiResponse::ok(list))
    })
    .await
    .unwrap_or_else(|err| Ok(worker_error("History list worker failed", err)))
}

#[tauri::command]
pub async fn history_prune(
    state: State<'_, Arc<AppState>>,
) -> CommandResult<usize> {
    let db_path = state.db_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let count = app_db::prune_history_operations(&db_path)?;
        Ok(ApiResponse::ok(count))
    })
    .await
    .unwrap_or_else(|err| Ok(worker_error("History prune worker failed", err)))
}

/// What happened since the last call, all at once: many files that finish together make one write.
#[tauri::command]
pub async fn activity_log_record(
    state: State<'_, Arc<AppState>>,
    entries: Vec<crate::models::ActivityLogEntry>,
) -> CommandResult<bool> {
    let db_path = state.db_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        app_db::activity_log_record(&db_path, &entries)?;
        Ok(ApiResponse::ok(true))
    })
    .await
    .unwrap_or_else(|err| Ok(worker_error("Activity log record worker failed", err)))
}

#[tauri::command]
pub async fn activity_log_list(
    state: State<'_, Arc<AppState>>,
    input: crate::models::ActivityLogListRequest,
) -> CommandResult<Vec<crate::models::ActivityLogEntry>> {
    let db_path = state.db_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let entries = app_db::activity_log_list(&db_path, &input)?;
        Ok(ApiResponse::ok(entries))
    })
    .await
    .unwrap_or_else(|err| Ok(worker_error("Activity log list worker failed", err)))
}

#[tauri::command]
pub async fn activity_log_clear(
    state: State<'_, Arc<AppState>>,
    profile_id: Option<String>,
    category: Option<String>,
) -> CommandResult<usize> {
    let db_path = state.db_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let count = app_db::activity_log_clear(&db_path, profile_id.as_deref(), category.as_deref())?;
        Ok(ApiResponse::ok(count))
    })
    .await
    .unwrap_or_else(|err| Ok(worker_error("Activity log clear worker failed", err)))
}

#[tauri::command]
pub async fn activity_log_export(
    state: State<'_, Arc<AppState>>,
    profile_id: Option<String>,
) -> CommandResult<String> {
    let db_path = state.db_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let json_str = app_db::activity_log_export(&db_path, profile_id.as_deref())?;
        Ok(ApiResponse::ok(json_str))
    })
    .await
    .unwrap_or_else(|err| Ok(worker_error("Activity log export worker failed", err)))
}

#[tauri::command]
pub async fn snapshot_save(
    state: State<'_, Arc<AppState>>,
    input: crate::models::SnapshotSaveRequest,
) -> CommandResult<serde_json::Value> {
    let db_path = state.db_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let items_json = app_db::snapshot_items_json(&db_path, &input.profile_id)?;

        let snapshot = crate::models::TransferSnapshot {
            id: uuid::Uuid::new_v4().to_string(),
            profile_id: input.profile_id.clone(),
            name: input.name.clone(),
            items_json,
            created_at: chrono::Utc::now().timestamp_millis(),
        };

        app_db::save_snapshot(&db_path, &snapshot)?;
        
        // Enforce 20-snapshot cap
        app_db::prune_snapshots(&db_path, &input.profile_id, 20)?;

        Ok(ApiResponse::ok(serde_json::json!({ "saved": true, "id": snapshot.id })))
    })

    .await
    .unwrap_or_else(|err| Ok(worker_error("Snapshot save worker failed", err)))
}

#[tauri::command]
pub async fn snapshot_list(
    state: State<'_, Arc<AppState>>,
    input: crate::models::SnapshotListRequest,
) -> CommandResult<Vec<crate::models::TransferSnapshot>> {
    let db_path = state.db_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let list = app_db::list_snapshots(&db_path, &input.profile_id)?;
        Ok(ApiResponse::ok(list))
    })
    .await
    .unwrap_or_else(|err| Ok(worker_error("Snapshot list worker failed", err)))
}

#[tauri::command]
pub async fn snapshot_delete(
    state: State<'_, Arc<AppState>>,
    input: crate::models::SnapshotActionRequest,
) -> CommandResult<serde_json::Value> {
    let db_path = state.db_path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        app_db::delete_snapshot(&db_path, &input.id)?;
        Ok(ApiResponse::ok(serde_json::json!({ "deleted": true })))
    })
    .await
    .unwrap_or_else(|err| Ok(worker_error("Snapshot delete worker failed", err)))
}

#[tauri::command]
pub async fn snapshot_restore(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: crate::models::SnapshotActionRequest,
) -> CommandResult<serde_json::Value> {
    let state_arc = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let db_path = &state_arc.db_path;
        let snapshot = app_db::get_snapshot(db_path, &input.id)?
            .ok_or_else(|| "Snapshot not found".to_string())?;

        let result = app_db::restore_snapshot(db_path, &snapshot)?;

        let _ = app.emit("transfer:list-changed", ());
        let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state_arc.progress_batcher));
        transfer::maybe_start_next(observer, state_arc);

        Ok(ApiResponse::ok(serde_json::json!({
            "restored": result.restored,
            "missingSources": result.missing_sources,
            "alreadyQueued": result.already_queued,
        })))
    })
    .await
    .unwrap_or_else(|err| Ok(worker_error("Snapshot restore worker failed", err)))
}

/// Read a local text file for the built-in editor.
/// Uses the secure path resolver so path-traversal attacks are rejected.
#[tauri::command]
pub async fn local_read_file(
    path: String,
    state: State<'_, Arc<AppState>>,
) -> CommandResult<serde_json::Value> {
    let _db_path = state.db_path.clone();
    Ok(tauri::async_runtime::spawn_blocking(move || {
        let resolved = match local_fs::secure_resolve_path(&path) {
            Ok(value) => value,
            Err(err) => return ApiResponse::err(err),
        };
        let content = match std::fs::read_to_string(&resolved) {
            Ok(value) => value,
            Err(err) => return ApiResponse::err(err.to_string()),
        };
        ApiResponse::ok(serde_json::json!({
            "path": resolved.to_string_lossy(),
            "content": content,
        }))
    })
    .await
    .unwrap_or_else(|err| worker_error("local_read_file worker failed", err)))
}

/// Write a local text file (save from built-in editor).
#[tauri::command]
pub async fn local_write_file(
    path: String,
    content: String,
    state: State<'_, Arc<AppState>>,
) -> CommandResult<serde_json::Value> {
    let _db_path = state.db_path.clone();
    Ok(tauri::async_runtime::spawn_blocking(move || {
        let resolved = match local_fs::secure_resolve_path(&path) {
            Ok(value) => value,
            Err(err) => return ApiResponse::err(err),
        };
        if let Err(err) = std::fs::write(&resolved, content.as_bytes()) {
            return ApiResponse::err(err.to_string());
        }
        ApiResponse::ok(serde_json::json!({ "saved": true }))
    })
    .await
    .unwrap_or_else(|err| worker_error("local_write_file worker failed", err)))
}

/// Open a local file or directory with the system default application
/// (e.g. PDF → system PDF reader, DOCX → Word, folder → Explorer).
#[tauri::command]
pub async fn local_open_system(path: String) -> CommandResult<serde_json::Value> {
    Ok(tauri::async_runtime::spawn_blocking(move || {
        let resolved = match local_fs::secure_resolve_path(&path) {
            Ok(value) => value,
            Err(err) => return ApiResponse::err(err),
        };
        #[cfg(target_os = "windows")]
        {
            if let Err(err) = explorer("", &normalize_windows_path_for_ui(resolved)).status() {
                return ApiResponse::err(err.to_string());
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Err(err) = Command::new("open").arg(&resolved).status() {
                return ApiResponse::err(err.to_string());
            }
        }
        #[cfg(target_os = "linux")]
        {
            if let Err(err) = Command::new("xdg-open").arg(&resolved).status() {
                return ApiResponse::err(err.to_string());
            }
        }
        ApiResponse::ok(serde_json::json!({ "opened": true }))
    })
    .await
    .unwrap_or_else(|err| worker_error("local_open_system worker failed", err)))
}

#[tauri::command]
pub async fn ssh_config_scan(
    state: State<'_, Arc<AppState>>,
    path: Option<String>,
) -> CommandResult<crate::ssh_config::SshConfigScanResult> {
    let db_path = state.db_path.clone();
    let home = dirs::home_dir();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let existing_profiles = match app_db::list_profiles(&db_path) {
            Ok(p) => p,
            Err(e) => return ApiResponse::err(e),
        };
        let reader = crate::ssh_config::RealFileReader;
        let path = path.map(|path| crate::ssh_config::typed_path(&path, home.as_deref()));
        match crate::ssh_config::scan_ssh_config(&reader, path.as_deref(), home, &existing_profiles) {
            Ok(scan) => ApiResponse::ok(scan),
            Err(e) => ApiResponse::err(e),
        }
    })
    .await
    .unwrap_or_else(|e| worker_error("ssh_config_scan worker failed", e));
    Ok(res)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SshConfigImportInput {
    pub selected: Vec<crate::ssh_config::SshConfigImportItem>,
    pub strategy: Option<crate::ssh_config::SshConfigImportStrategy>,
}

#[tauri::command]
pub async fn ssh_config_import(
    state: State<'_, Arc<AppState>>,
    input: SshConfigImportInput,
) -> CommandResult<crate::ssh_config::SshConfigImportReport> {
    let db_path = state.db_path.clone();
    let strategy = input.strategy.unwrap_or(crate::ssh_config::SshConfigImportStrategy::SkipExisting);
    let selected = input.selected;
    let res = tauri::async_runtime::spawn_blocking(move || {
        match crate::ssh_config::import_ssh_config_entries(&db_path, selected, strategy) {
            Ok(report) => ApiResponse::ok(report),
            Err(e) => ApiResponse::err(e),
        }
    })
    .await
    .unwrap_or_else(|e| worker_error("ssh_config_import worker failed", e));
    Ok(res)
}

#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct McpBridgeStatusResponse {
    pub active_clients: usize,
    pub endpoint: String,
    pub total_tools: usize,
    pub total_tool_calls: u64,
    pub enabled: bool,
}

#[tauri::command]
pub async fn mcp_get_bridge_status(
    mcp_ctx: State<'_, Arc<crate::mcp::McpServerContext>>,
) -> CommandResult<McpBridgeStatusResponse> {
    let active = mcp_ctx.active_client_count.load(std::sync::atomic::Ordering::SeqCst);
    let total_calls = mcp_ctx.total_tool_calls.load(std::sync::atomic::Ordering::SeqCst);
    let endpoint = crate::mcp::gui_bridge_endpoint();
    let total_tools = crate::mcp::tools::list_all_tools().len();

    Ok(ApiResponse::ok(McpBridgeStatusResponse {
        active_clients: active,
        endpoint,
        total_tools,
        total_tool_calls: total_calls,
        enabled: true,
    }))
}

#[tauri::command]
pub async fn mcp_install_client_config(
    target: String,
) -> CommandResult<serde_json::Value> {
    match crate::mcp::install_mcp_into_clients(&target) {
        Ok(v) => Ok(ApiResponse::ok(v)),
        Err(e) => Ok(ApiResponse::err(e)),
    }
}

#[tauri::command]
pub async fn mcp_get_profile_policy(
    state: State<'_, Arc<AppState>>,
    profile_id: String,
) -> CommandResult<crate::mcp::security::ProfileMcpPolicy> {
    let policy = crate::mcp::security::saved_profile_policy(&state.db_path, &profile_id);
    Ok(ApiResponse::ok(policy))
}

#[tauri::command]
pub async fn mcp_set_profile_policy(
    state: State<'_, Arc<AppState>>,
    profile_id: String,
    policy: crate::mcp::security::ProfileMcpPolicy,
) -> CommandResult<bool> {
    match crate::mcp::security::set_profile_policy(&state.db_path, &profile_id, &policy) {
        Ok(_) => Ok(ApiResponse::ok(true)),
        Err(e) => Ok(ApiResponse::err(e)),
    }
}

/// App-wide folder limit for the MCP local file tools (AI assistants only).
#[tauri::command]
pub async fn mcp_get_global_policy(
    state: State<'_, Arc<AppState>>,
) -> CommandResult<crate::mcp::security::McpGlobalPolicy> {
    match crate::mcp::security::get_global_policy(&state.db_path) {
        Ok(policy) => Ok(ApiResponse::ok(policy)),
        Err(e) => Ok(ApiResponse::err(e)),
    }
}

/// Blank `allowedLocalRoot` clears the limit; anything else must be an existing folder given as a full path.
#[tauri::command]
pub async fn mcp_set_global_policy(
    state: State<'_, Arc<AppState>>,
    policy: crate::mcp::security::McpGlobalPolicy,
) -> CommandResult<bool> {
    match crate::mcp::security::set_global_policy(&state.db_path, &policy) {
        Ok(()) => Ok(ApiResponse::ok(true)),
        Err(e) => Ok(ApiResponse::err(e)),
    }
}

#[cfg(test)]
mod mcp_global_policy_tests {
    use super::*;
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
    use tauri::webview::InvokeRequest;

    /// The MCP settings page sends `{ policy: { allowedLocalRoot, allowLocalDelete } }`; blank clears, bad folders get a readable error.
    #[test]
    fn global_policy_round_trips_over_ipc_and_refuses_bad_folders() {
        let handlers = include_str!("main.rs");
        assert!(handlers.contains("commands::mcp_get_global_policy,"));
        assert!(handlers.contains("commands::mcp_set_global_policy,"));

        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("global.sqlite"));
        let app = mock_builder()
            .manage(Arc::clone(&state))
            .invoke_handler(tauri::generate_handler![mcp_get_global_policy, mcp_set_global_policy])
            .build(mock_context(noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default()).build().unwrap();
        let call = |cmd: &str, body: serde_json::Value| -> serde_json::Value {
            get_ipc_response(
                &webview,
                InvokeRequest {
                    cmd: cmd.into(),
                    callback: CallbackFn(0),
                    error: CallbackFn(1),
                    url: "http://tauri.localhost".parse().unwrap(),
                    body: InvokeBody::Json(body),
                    headers: Default::default(),
                    invoke_key: INVOKE_KEY.to_string(),
                },
            )
            .expect("command is reachable over IPC")
            .deserialize()
            .unwrap()
        };
        let set = |root: serde_json::Value| call("mcp_set_global_policy", serde_json::json!({ "policy": { "allowedLocalRoot": root } }));
        let get = || call("mcp_get_global_policy", serde_json::json!({}));

        // Unset by default.
        assert_eq!(get()["data"], serde_json::json!({ "allowedLocalRoot": null, "allowLocalDelete": false, "readOnly": false }));

        let root = dir.path().join("ai");
        std::fs::create_dir(&root).unwrap();
        let root_str = root.to_str().unwrap().to_string();
        let reply = set(serde_json::json!(format!("  {root_str}  ")));
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(reply["data"], true);
        assert_eq!(get()["data"]["allowedLocalRoot"], serde_json::json!(root_str), "stored trimmed");

        // Refusals leave the stored value alone.
        let missing = dir.path().join("gone");
        let reply = set(serde_json::json!(missing.to_str().unwrap()));
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["error"], serde_json::json!(format!("Folder not found: {}", missing.display())));
        let reply = set(serde_json::json!("relative/folder"));
        assert_eq!(reply["ok"], false);
        assert!(reply["error"].as_str().unwrap().contains("full folder path"), "{reply}");
        let file = root.join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        let reply = set(serde_json::json!(file.to_str().unwrap()));
        assert!(reply["error"].as_str().unwrap().starts_with("Not a folder:"), "{reply}");
        #[cfg(windows)]
        {
            let reply = set(serde_json::json!(format!(r"\\?\{root_str}")));
            assert!(reply["error"].as_str().unwrap().contains("not allowed"), "{reply}");
        }
        assert_eq!(get()["data"]["allowedLocalRoot"], serde_json::json!(root_str));

        // Blank, whitespace and null all clear.
        for clear in [serde_json::json!("   "), serde_json::json!(""), serde_json::Value::Null] {
            assert_eq!(set(serde_json::json!(root_str))["ok"], true);
            assert_eq!(set(clear)["ok"], true);
            assert_eq!(get()["data"]["allowedLocalRoot"], serde_json::Value::Null);
        }

        // allowLocalDelete is stored as given; a missing one means false.
        let set_both = |root: serde_json::Value, allow: bool| {
            call("mcp_set_global_policy", serde_json::json!({ "policy": { "allowedLocalRoot": root, "allowLocalDelete": allow } }))
        };
        assert_eq!(set_both(serde_json::json!(root_str), true)["ok"], true);
        assert_eq!(get()["data"], serde_json::json!({ "allowedLocalRoot": root_str, "allowLocalDelete": true, "readOnly": false }));
        assert_eq!(set_both(serde_json::Value::Null, true)["ok"], true);
        assert_eq!(get()["data"], serde_json::json!({ "allowedLocalRoot": null, "allowLocalDelete": true, "readOnly": false }));
        // A refused folder leaves the stored switch alone too.
        assert_eq!(set_both(serde_json::json!("relative/folder"), false)["ok"], false);
        assert_eq!(get()["data"]["allowLocalDelete"], true);
        assert_eq!(set(serde_json::json!(root_str))["ok"], true);
        assert_eq!(get()["data"], serde_json::json!({ "allowedLocalRoot": root_str, "allowLocalDelete": false, "readOnly": false }));

        // A value saved before the switch existed reads as off.
        crate::app_db::set_setting_json(&state.db_path, "mcp_global_policy", r#"{"allowedLocalRoot":null}"#).unwrap();
        assert_eq!(get()["data"], serde_json::json!({ "allowedLocalRoot": null, "allowLocalDelete": false, "readOnly": false }));
    }
}

#[cfg(test)]
mod profile_set_folder_tests {
    use super::*;
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
    use tauri::webview::InvokeRequest;

    /// Move to... calls profile_set_folder with camelCase args; folderId null moves to the root.
    #[test]
    fn moves_a_profile_into_a_folder_and_back_to_the_root_over_ipc() {
        // The real handler list lives in main.rs; the command was once defined but never registered.
        assert!(include_str!("main.rs").contains("commands::profile_set_folder,"));

        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("folders.sqlite"));
        crate::app_db::save_profile(
            &state.db_path,
            &crate::models::ProfileInput {
                id: Some("p1".into()),
                name: "Server".into(),
                host: "10.0.0.1".into(),
                port: 22,
                username: "root".into(),
                auth_kind: "password".into(),
                default_remote_path: "/".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let folder = crate::profile_tree::folder_create(&state.db_path, "Prod", None).unwrap();

        let app = mock_builder()
            .manage(Arc::clone(&state))
            .invoke_handler(tauri::generate_handler![profile_set_folder])
            .build(mock_context(noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default()).build().unwrap();
        let move_to = |folder_id: serde_json::Value| {
            let body = get_ipc_response(
                &webview,
                InvokeRequest {
                    cmd: "profile_set_folder".into(),
                    callback: CallbackFn(0),
                    error: CallbackFn(1),
                    url: "http://tauri.localhost".parse().unwrap(),
                    body: InvokeBody::Json(serde_json::json!({ "profileId": "p1", "folderId": folder_id })),
                    headers: Default::default(),
                    invoke_key: INVOKE_KEY.to_string(),
                },
            )
            .expect("command is reachable over IPC");
            let reply: serde_json::Value = body.deserialize().unwrap();
            assert_eq!(reply["ok"], true, "{reply}");
            crate::app_db::get_profile(&state.db_path, "p1").unwrap().unwrap().folder_id
        };

        assert_eq!(move_to(serde_json::json!(folder.id)), Some(folder.id.clone()));
        assert_eq!(move_to(serde_json::Value::Null), None);
    }
}

#[cfg(test)]
mod open_path_tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[test]
    fn explorer_gets_a_path_with_a_comma_in_one_piece() {
        let line = |option: &str, path: &str| explorer(option, path).get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ");
        assert_eq!(line("/select,", r"C:\docs\a,b.txt"), r#"/select,"C:\docs\a,b.txt""#);
        assert_eq!(line("", r"C:\docs\a,b.txt"), r#""C:\docs\a,b.txt""#);
        assert_eq!(line("", r"C:\"), r"C:\");
    }

    #[test]
    fn a_viewer_temp_copy_that_can_run_programs_is_not_opened() {
        let root = crate::viewer::tests::test_temp_root();
        let copy = root.join(format!("{}-evil.bat", uuid::Uuid::new_v4().simple()));
        std::fs::write(&copy, b"@exit\r\n").unwrap();
        let refused = open_path(copy.to_string_lossy().to_string());
        std::fs::remove_file(&copy).unwrap();
        let name = copy.file_name().unwrap().to_string_lossy().to_string();
        assert_eq!(
            refused.error,
            Some(format!("FireSend won't open {name} in another app: this file type can run programs.")),
        );
    }
}

#[cfg(test)]
mod viewer_read_range_bin_tests {
    use super::*;
    use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponseBody};
    use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
    use tauri::webview::InvokeRequest;

    /// The frontend gets an ArrayBuffer: 8 bytes little-endian total size, then exactly the requested bytes.
    #[test]
    fn binary_range_read_returns_size_header_and_raw_bytes() {
        assert!(include_str!("main.rs").contains("commands::viewer_read_range_bin,"));
        let dir = crate::test_dir::tempdir().unwrap();
        let file = dir.path().join("doc.pdf");
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        std::fs::write(&file, &data).unwrap();

        let state = crate::mcp::create_headless_app_state(dir.path().join("bin.sqlite"));
        let app = mock_builder()
            .manage(Arc::clone(&state))
            .invoke_handler(tauri::generate_handler![viewer_read_range_bin])
            .build(mock_context(noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default()).build().unwrap();
        let call = |source: &str, offset: u64, length: u64| {
            get_ipc_response(
                &webview,
                InvokeRequest {
                    cmd: "viewer_read_range_bin".into(),
                    callback: CallbackFn(0),
                    error: CallbackFn(1),
                    url: "http://tauri.localhost".parse().unwrap(),
                    body: InvokeBody::Json(serde_json::json!({
                        "input": { "source": source, "path": file.to_string_lossy(), "offset": offset, "length": length }
                    })),
                    headers: Default::default(),
                    invoke_key: INVOKE_KEY.to_string(),
                },
            )
        };

        let Ok(InvokeResponseBody::Raw(body)) = call("local", 1000, 200_000) else { panic!("expected raw bytes") };
        assert_eq!(u64::from_le_bytes(body[..8].try_into().unwrap()), data.len() as u64);
        assert!(body[8..] == data[1000..201_000]);

        let Ok(InvokeResponseBody::Raw(tail)) = call("local", 299_990, 4096) else { panic!("expected raw bytes") };
        assert_eq!(tail.len(), 8 + 10);

        let err = call("bogus", 0, 10).expect_err("a bad source is rejected");
        assert_eq!(err, serde_json::json!("Viewer source must be remote or local."));
    }
}

#[cfg(test)]
mod main_thread_tests {
    /// A plain `#[tauri::command] pub fn` runs on the window's thread: while it waits (network, a lock, keyring, disk)
    /// the whole window is frozen. Only quick ones stay there; `terminal_*` need the order of the key presses, the
    /// settings writes the order of the clicks. Others: `async fn` with `spawn_blocking`, or `#[tauri::command(async)]`.
    #[test]
    fn only_quick_commands_run_on_the_window_thread() {
        let mut names = Vec::new();
        for source in [
            include_str!("commands.rs"),
            include_str!("auto_sync.rs"),
            include_str!("sync_plan.rs"),
            include_str!("terminal.rs"),
            include_str!("viewer.rs"),
            include_str!("edit_external.rs"),
            include_str!("file_windows.rs"),
        ] {
            let mut command = false;
            for line in source.lines().map(str::trim) {
                if line == concat!("#[tauri::", "command]") {
                    command = true;
                } else if let Some(rest) = line.strip_prefix("pub fn ").filter(|_| command) {
                    names.push(rest.split(['(', '<']).next().unwrap());
                    command = false;
                } else if !line.starts_with("#[") && !line.starts_with("//") {
                    command = false;
                }
            }
        }
        names.sort_unstable();
        assert_eq!(names, [
            "app_platform", "archive_update", "auto_sync_stop", "desktop_me", "desktop_settings_get",
            "desktop_settings_set", "dragged_file_paths", "editor_unsaved", "folder_create", "folder_delete", "folder_move", "folder_rename", "profile_set_folder",
            "profile_set_tags", "sync_preserve_download_mtimes", "terminal_close", "terminal_resize", "terminal_write",
            "transfer_settings_get", "transfer_settings_reset_defaults", "transfer_settings_set", "updater_status",
            "viewer_cleanup_temp",
        ]);
    }
}
