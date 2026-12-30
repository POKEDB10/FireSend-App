#![allow(dead_code)]

#[path = "../src/app_db.rs"]
mod app_db;
#[path = "../src/archive.rs"]
mod archive;
#[path = "../src/cli.rs"]
mod cli;
#[path = "../src/commands.rs"]
mod commands;
#[path = "../src/connection_state.rs"]
mod connection_state;
#[path = "../src/delete_engine.rs"]
mod delete_engine;
#[path = "../src/desktop_shell.rs"]
mod desktop_shell;
#[path = "../src/edit_external.rs"]
mod edit_external;
#[path = "../src/file_windows.rs"]
mod file_windows;
#[path = "../src/host_key_policy.rs"]
mod host_key_policy;
#[path = "../src/local_fs.rs"]
mod local_fs;
#[path = "../src/models.rs"]
mod models;
#[path = "../src/progress_batcher.rs"]
mod progress_batcher;
#[path = "../src/recheck.rs"]
mod recheck;
#[path = "../src/remote/mod.rs"]
mod remote;
#[path = "../src/sync_plan.rs"]
mod sync_plan;
#[path = "../src/sftp_lines.rs"]
mod sftp_lines;
#[path = "../src/sftp_pipeline.rs"]
mod sftp_pipeline;
#[path = "../src/russh_client.rs"]
mod russh_client;
#[path = "../src/server_commands.rs"]
mod server_commands;
#[path = "../src/profile_tree.rs"]
mod profile_tree;
#[path = "../src/ssh_config.rs"]
mod ssh_config;
#[path = "../src/ssh.rs"]
mod ssh;
#[path = "../src/stats.rs"]
mod stats;
#[path = "../src/state.rs"]
mod state;
#[path = "../src/transfer/mod.rs"]
mod transfer;
#[path = "../src/transfer_observer.rs"]
mod transfer_observer;
#[path = "../src/updater.rs"]
mod updater;
#[path = "../src/viewer.rs"]
mod viewer;
#[path = "../src/wizard.rs"]
mod wizard;
#[path = "../src/mcp/mod.rs"]
mod mcp;

use std::{
    collections::{HashMap, HashSet},
    env,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use models::{
    ConnectionOpenInput, DownloadBatchRequest, ProfileInput, SecretInput,
    TransferCommandRequest, TransferListItem, TransferSettings, UploadRequest,
};
use serde_json::{json, Value};
use state::AppState;
use tauri::{test::mock_app, AppHandle, Runtime};

const TEST_PROFILE_ID: &str = "desktop-recovery-test-profile";

fn env_required(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("missing env var: {name}"))
}

fn env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(default)
}

fn env_i64(name: &str, default: i64) -> i64 {
    env::var(name)
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(default)
}

fn build_state(db_path: PathBuf) -> Arc<AppState> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent).ok();
    }
    app_db::init(&db_path).expect("failed to initialize test database");
    Arc::new(AppState {
        db_path,
        started_at: chrono::Utc::now().timestamp_millis(),
        sessions: Mutex::new(HashMap::new()),
        session_pools: Mutex::new(HashMap::new()),
        active_session_id: Mutex::new(None),
        active_profile_id: Mutex::new(None),
        secondary_session_id: Mutex::new(None),
        active_transfers: Mutex::new(HashMap::new()),
        queue_enqueue_lock: Mutex::new(()),
        auto_sync_jobs: Mutex::new(HashMap::new()),
        active_terminals: Mutex::new(HashMap::new()),
        progress_batcher: std::sync::Arc::new(crate::progress_batcher::ProgressBatcher::new()),
        active_transfer_count: AtomicUsize::new(0),
        is_quitting: AtomicBool::new(false),
        close_to_tray_when_idle: AtomicBool::new(false),
        default_transfer_settings: std::sync::Mutex::new(TransferSettings {
            max_parallel_files: Some(env_i64("FIRESEND_TEST_MAX_PARALLEL_FILES", 20)),
            session_pool_size: Some(env_i64("FIRESEND_TEST_SESSION_POOL_SIZE", 16)),
            keepalive_interval_secs: Some(env_i64("FIRESEND_TEST_KEEPALIVE_SECS", 15)),
            connect_timeout_secs: Some(env_i64("FIRESEND_TEST_CONNECT_TIMEOUT_SECS", 15)),
            status_timeout_secs: Some(env_i64("FIRESEND_TEST_STATUS_TIMEOUT_SECS", 60)),
            sftp_request_kib: Some(env_i64("FIRESEND_TEST_SFTP_REQUEST_KIB", 256)),
            pipeline_depth: Some(env_i64("FIRESEND_TEST_PIPELINE_DEPTH", 16)),
            large_file_parallel_threshold_mb: Some(env_i64("FIRESEND_TEST_LARGE_FILE_PARALLEL_THRESHOLD_MB", 64)),
            large_file_streams: Some(env_i64("FIRESEND_TEST_LARGE_FILE_STREAMS", 4)),
            retry_cap: Some(env_i64("FIRESEND_TEST_RETRY_CAP", 5)),
            retry_backoff_ms: Some(env_i64("FIRESEND_TEST_RETRY_BACKOFF_MS", 500)),
            resume_on_restart: Some(true),
            upload_bandwidth_limit_kbps: None,
            download_bandwidth_limit_kbps: None,
            default_download_dir: None,
            preserve_temp_files_on_failure: Some(false),
            show_hidden_files: Some(true),
            upload_conflict_policy: None,
            download_conflict_policy: None,
            integrity_verify_sha256: Some(false),
            ..Default::default()
        }),
        transfer_autotune: std::sync::Mutex::new(state::TransferAutotuneState::default()),
        global_download_limiter: Arc::new(std::sync::Mutex::new((std::time::Instant::now(), 0))),
        global_upload_limiter: Arc::new(std::sync::Mutex::new((std::time::Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    })
}

fn ensure_large_file(path: &Path, size_mb: u64) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut file = File::create(path).map_err(|e| e.to_string())?;
    let block = vec![0x5Au8; 1024 * 1024];
    for _ in 0..size_mb {
        file.write_all(&block).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn write_probe_file(path: &Path, size_bytes: usize, label: &str) -> Result<u64, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut file = File::create(path).map_err(|e| e.to_string())?;
    let pattern = format!("firesend-probe:{label}:");
    let bytes = pattern.as_bytes();
    let mut written = 0usize;
    while written < size_bytes {
        let remaining = size_bytes - written;
        let chunk = bytes.len().min(remaining);
        file.write_all(&bytes[..chunk]).map_err(|e| e.to_string())?;
        written += chunk;
    }
    Ok(size_bytes as u64)
}

fn normalize_remote_path(path: &str) -> String {
    path.replace('\\', "/")
}

fn remote_join(dir: &str, name: &str) -> String {
    let base = normalize_remote_path(dir).trim_end_matches('/').to_string();
    if base.is_empty() || base == "/" {
        format!("/{name}")
    } else {
        format!("{base}/{name}")
    }
}

fn remote_basename(path: &str) -> String {
    normalize_remote_path(path)
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|value| !value.is_empty())
        .unwrap_or("probe")
        .to_string()
}

fn sanitize_tag(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

fn unique_tag(mode: &str) -> String {
    format!(
        "{}-{}",
        sanitize_tag(mode),
        chrono::Utc::now().format("%Y%m%d%H%M%S%3f")
    )
}

fn probe_root() -> PathBuf {
    if let Ok(root) = env::var("FIRESEND_TEST_WORK_DIR") {
        PathBuf::from(root)
    } else {
        PathBuf::from(env_required("FIRESEND_TEST_DB"))
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("probe-work")
    }
}

fn fresh_benchmark_db_path(mode: &str) -> PathBuf {
    let base = PathBuf::from(env_required("FIRESEND_TEST_DB"));
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    let stem = base
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("firesend-probe");
    let ext = base.extension().and_then(|value| value.to_str()).unwrap_or("db");
    parent.join(format!("{stem}-{}.{ext}", unique_tag(mode)))
}

fn batch_timeout() -> Duration {
    Duration::from_secs(env_u64("FIRESEND_TEST_TIMEOUT_SECS", 600))
}

fn remote_base_dir() -> String {
    env::var("FIRESEND_TEST_REMOTE_DIR").unwrap_or_else(|_| "/Tmp".into())
}

#[derive(Debug, Clone)]
struct FixtureSummary {
    root: PathBuf,
    folder_count: u64,
    file_count: u64,
    total_bytes: u64,
}

#[allow(clippy::too_many_arguments)] // recursive fixture builder; the args are its per-level state
fn populate_fixture_tree(
    directory: &Path,
    level: u32,
    remaining_depth: u32,
    fanout: u32,
    files_per_dir: u32,
    file_bytes: usize,
    summary: &mut FixtureSummary,
    relative_label: &str,
) -> Result<(), String> {
    fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    summary.folder_count += 1;

    for file_index in 0..files_per_dir {
        let file_name = format!("node_{level}_{file_index}.dat");
        let file_path = directory.join(&file_name);
        summary.total_bytes += write_probe_file(
            &file_path,
            file_bytes,
            &format!("{relative_label}/{file_name}"),
        )?;
        summary.file_count += 1;
    }

    if remaining_depth == 0 {
        return Ok(());
    }

    for branch in 0..fanout {
        let child_name = format!("branch_{level}_{branch}");
        populate_fixture_tree(
            &directory.join(&child_name),
            level + 1,
            remaining_depth - 1,
            fanout,
            files_per_dir,
            file_bytes,
            summary,
            &format!("{relative_label}/{child_name}"),
        )?;
    }

    Ok(())
}

fn create_tree_fixture(mode: &str) -> Result<FixtureSummary, String> {
    let depth = env_u64("FIRESEND_TEST_TREE_DEPTH", 3) as u32;
    let fanout = env_u64("FIRESEND_TEST_TREE_FANOUT", 4) as u32;
    let files_per_dir = env_u64("FIRESEND_TEST_FILES_PER_DIR", 12) as u32;
    let small_file_bytes = env_u64("FIRESEND_TEST_SMALL_FILE_BYTES", 128) as usize;

    let root = probe_root().join(format!("tree-{}", unique_tag(mode)));
    if root.exists() {
        let _ = fs::remove_dir_all(&root);
    }
    let mut summary = FixtureSummary {
        root: root.clone(),
        folder_count: 0,
        file_count: 0,
        total_bytes: 0,
    };
    let root_label = root
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("tree")
        .to_string();
    populate_fixture_tree(
        &root,
        0,
        depth,
        fanout,
        files_per_dir,
        small_file_bytes,
        &mut summary,
        &root_label,
    )?;
    Ok(summary)
}

fn scan_local_tree(root: &Path) -> Result<(u64, u64), String> {
    let metadata = fs::metadata(root).map_err(|e| e.to_string())?;
    if metadata.is_file() {
        return Ok((1, metadata.len()));
    }

    let mut file_count = 0_u64;
    let mut total_bytes = 0_u64;
    for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let child_path = entry.path();
        let child_metadata = entry.metadata().map_err(|e| e.to_string())?;
        if child_metadata.is_dir() {
            let (child_files, child_bytes) = scan_local_tree(&child_path)?;
            file_count += child_files;
            total_bytes += child_bytes;
        } else if child_metadata.is_file() {
            file_count += 1;
            total_bytes += child_metadata.len();
        }
    }
    Ok((file_count, total_bytes))
}

fn open_test_connection(state: &Arc<AppState>) -> Result<(), String> {
    let host = env_required("FIRESEND_TEST_HOST");
    let port = env::var("FIRESEND_TEST_PORT")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(2222);
    let username = env_required("FIRESEND_TEST_USER");
    let password = env_required("FIRESEND_TEST_PASS");
    let remote_dir = remote_base_dir();

    let input = ConnectionOpenInput {
        profile: ProfileInput {
            id: Some(TEST_PROFILE_ID.into()),
            name: "Desktop Recovery Test".into(),
            host,
            port,
            username,
            auth_kind: "password".into(),
            default_remote_path: remote_dir,
            allow_remote_exec: false,
            compression: None,
            protocol: Some(Some("sftp".into())),
            proxy_jump: None,
            identity_file: None,
            folder_id: None,
            tags: None,
            transfer_settings: TransferSettings::default(),
        },
        secret: SecretInput {
            password: Some(secrecy::SecretString::from(password)),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };

    let response = ssh::connection_open(state.as_ref(), input);
    if response.ok {
        Ok(())
    } else {
        Err(response.error.unwrap_or_else(|| "connection_open failed".into()))
    }
}

fn list_transfers(state: &Arc<AppState>) -> Vec<TransferListItem> {
    app_db::list_transfers(&state.db_path).unwrap_or_default()
}

fn get_transfer(state: &Arc<AppState>, transfer_id: &str) -> TransferListItem {
    list_transfers(state)
        .into_iter()
        .find(|item| item.id == transfer_id)
        .unwrap_or_else(|| panic!("transfer not found: {transfer_id}"))
}

fn wait_for_transfer<F>(
    state: &Arc<AppState>,
    transfer_id: &str,
    timeout: Duration,
    predicate: F,
) -> Result<TransferListItem, String>
where
    F: Fn(&TransferListItem) -> bool,
{
    let start = Instant::now();
    loop {
        let item = get_transfer(state, transfer_id);
        if predicate(&item) {
            return Ok(item);
        }
        if start.elapsed() > timeout {
            return Err(format!(
                "timed out waiting for transfer {transfer_id}; last status={} done={}",
                item.status, item.done
            ));
        }
        thread::sleep(Duration::from_millis(150));
    }
}

fn print_json(value: serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(&value).unwrap());
}

fn current_batch_items(
    state: &Arc<AppState>,
    transfer_ids: &HashSet<String>,
) -> HashMap<String, TransferListItem> {
    list_transfers(state)
        .into_iter()
        .filter(|item| transfer_ids.contains(&item.id))
        .map(|item| (item.id.clone(), item))
        .collect()
}

fn wait_for_batch_started(
    state: &Arc<AppState>,
    transfer_ids: &HashSet<String>,
    timeout: Duration,
) -> Result<u128, String> {
    let start = Instant::now();
    loop {
        let items = current_batch_items(state, transfer_ids);
        if transfer_ids
            .iter()
            .all(|transfer_id| items.contains_key(transfer_id))
            && items.values().any(|item| item.status != "queued")
        {
            return Ok(start.elapsed().as_millis());
        }
        if start.elapsed() > timeout {
            return Err("timed out waiting for a queued transfer to start".into());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_batch_terminal(
    state: &Arc<AppState>,
    transfer_ids: &HashSet<String>,
    timeout: Duration,
) -> Result<Vec<TransferListItem>, String> {
    let start = Instant::now();
    loop {
        let mut items = current_batch_items(state, transfer_ids);
        if transfer_ids
            .iter()
            .all(|transfer_id| items.contains_key(transfer_id))
            && items.values().all(|item| {
                matches!(
                    item.status.as_str(),
                    "completed" | "permanently_failed" | "cancelled"
                )
            })
        {
            return Ok(transfer_ids
                .iter()
                .filter_map(|transfer_id| items.remove(transfer_id))
                .collect());
        }
        if start.elapsed() > timeout {
            let last = items
                .values()
                .next()
                .map(|item| format!("{}:{}:{}", item.id, item.status, item.done))
                .unwrap_or_else(|| "none".into());
            return Err(format!(
                "timed out waiting for batch completion; last observed transfer={last}"
            ));
        }
        thread::sleep(Duration::from_millis(200));
    }
}

struct BenchOutcome {
    queue_expansion_ms: u128,
    time_to_first_start_ms: u128,
    total_elapsed_ms: u128,
    created: Vec<TransferListItem>,
    terminal: Vec<TransferListItem>,
}

fn monitor_batch(
    state: &Arc<AppState>,
    created: Vec<TransferListItem>,
    queue_expansion_ms: u128,
    started_at: Instant,
    timeout: Duration,
) -> Result<BenchOutcome, String> {
    if created.is_empty() {
        return Err("no transfers were created for the benchmark".into());
    }
    let transfer_ids = created
        .iter()
        .map(|item| item.id.clone())
        .collect::<HashSet<_>>();
    let time_to_first_start_ms = wait_for_batch_started(state, &transfer_ids, timeout)?;
    let terminal = wait_for_batch_terminal(state, &transfer_ids, timeout)?;
    Ok(BenchOutcome {
        queue_expansion_ms,
        time_to_first_start_ms,
        total_elapsed_ms: started_at.elapsed().as_millis(),
        created,
        terminal,
    })
}

fn execute_upload_queue<R: Runtime + 'static>(
    app: &AppHandle<R>,
    state: Arc<AppState>,
    request: UploadRequest,
    timeout: Duration,
) -> Result<BenchOutcome, String> {
    let started_at = Instant::now();
    let observer = transfer_observer::TauriTransferObserver::new_arc(app, Arc::clone(&state.progress_batcher));
    let response = transfer::enqueue_uploads(observer, Arc::clone(&state), request);
    let queue_expansion_ms = started_at.elapsed().as_millis();
    if !response.ok {
        return Err(response
            .error
            .unwrap_or_else(|| "enqueue_uploads failed".into()));
    }
    monitor_batch(
        &state,
        response.data.unwrap_or_default(),
        queue_expansion_ms,
        started_at,
        timeout,
    )
}

fn execute_download_batch_queue<R: Runtime + 'static>(
    app: &AppHandle<R>,
    state: Arc<AppState>,
    request: DownloadBatchRequest,
    timeout: Duration,
) -> Result<BenchOutcome, String> {
    let started_at = Instant::now();
    let observer = transfer_observer::TauriTransferObserver::new_arc(app, Arc::clone(&state.progress_batcher));
    let response = transfer::enqueue_download_batch(observer, Arc::clone(&state), request);
    let queue_expansion_ms = started_at.elapsed().as_millis();
    if !response.ok {
        return Err(response
            .error
            .unwrap_or_else(|| "enqueue_download_batch failed".into()));
    }
    monitor_batch(
        &state,
        response.data.unwrap_or_default(),
        queue_expansion_ms,
        started_at,
        timeout,
    )
}

fn transfer_identity_key(item: &TransferListItem) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}",
        item.direction,
        item.profile_id,
        item.local_path.clone().unwrap_or_default(),
        normalize_remote_path(&item.remote_path),
        item.remote_source_path.clone().unwrap_or_default(),
        item.source_profile_id.clone().unwrap_or_default()
    )
}

fn summarize_batch_metrics(outcome: &BenchOutcome, require_relative_paths: bool) -> Value {
    let total_files = outcome.terminal.len() as u64;
    let completed_count = outcome
        .terminal
        .iter()
        .filter(|item| item.status == "completed")
        .count() as u64;
    let cancelled_count = outcome
        .terminal
        .iter()
        .filter(|item| item.status == "cancelled")
        .count() as u64;
    let permanent_failure_count = outcome
        .terminal
        .iter()
        .filter(|item| item.status == "permanently_failed")
        .count() as u64;
    let retry_count = outcome
        .terminal
        .iter()
        .map(|item| item.attempts.max(0) as u64)
        .sum::<u64>();
    let total_bytes = outcome.terminal.iter().map(|item| item.size).sum::<u64>();
    let unique_identity_count = outcome
        .terminal
        .iter()
        .map(transfer_identity_key)
        .collect::<HashSet<_>>()
        .len() as u64;
    let duplicate_row_count = total_files.saturating_sub(unique_identity_count);
    let size_mismatch_failure_count = outcome
        .terminal
        .iter()
        .filter(|item| {
            item.error
                .as_deref()
                .map(|error| error.contains("size does not match"))
                .unwrap_or(false)
        })
        .count() as u64;
    let missing_temp_finalize_failure_count = outcome
        .terminal
        .iter()
        .filter(|item| {
            item.error
                .as_deref()
                .map(|error| error.contains("temp file is missing before finalize"))
                .unwrap_or(false)
        })
        .count() as u64;
    let relative_path_missing_count = outcome
        .terminal
        .iter()
        .filter(|item| item.batch_id.is_some())
        .filter(|item| {
            item.relative_path
                .as_deref()
                .map(|value| value.trim().is_empty())
                .unwrap_or(true)
        })
        .count() as u64;

    let elapsed_secs = (outcome.total_elapsed_ms as f64 / 1000.0).max(0.001);
    let files_per_second = total_files as f64 / elapsed_secs;
    let bytes_per_second = total_bytes as f64 / elapsed_secs;

    let mut status_counts = HashMap::<String, u64>::new();
    for item in &outcome.terminal {
        *status_counts.entry(item.status.clone()).or_insert(0) += 1;
    }

    json!({
        "queueExpansionMs": outcome.queue_expansion_ms,
        "timeToFirstStartMs": outcome.time_to_first_start_ms,
        "totalElapsedMs": outcome.total_elapsed_ms,
        "createdCount": outcome.created.len(),
        "terminalCount": total_files,
        "completedCount": completed_count,
        "cancelledCount": cancelled_count,
        "permanentFailureCount": permanent_failure_count,
        "retryCount": retry_count,
        "duplicateRowCount": duplicate_row_count,
        "sizeMismatchFailureCount": size_mismatch_failure_count,
        "missingTempFinalizeFailureCount": missing_temp_finalize_failure_count,
        "relativePathMissingCount": relative_path_missing_count,
        "totalBytes": total_bytes,
        "filesPerSecond": files_per_second,
        "bytesPerSecond": bytes_per_second,
        "mibPerSecond": bytes_per_second / 1024.0 / 1024.0,
        "statusCounts": status_counts,
        "acceptance": {
            "zeroPermanentFailures": permanent_failure_count == 0,
            "zeroSizeMismatchFailures": size_mismatch_failure_count == 0,
            "zeroMissingTempFinalizeFailures": missing_temp_finalize_failure_count == 0,
            "zeroDuplicateRows": duplicate_row_count == 0,
            "relativePathsPreserved": !require_relative_paths || relative_path_missing_count == 0,
            "passed": permanent_failure_count == 0
                && size_mismatch_failure_count == 0
                && missing_temp_finalize_failure_count == 0
                && duplicate_row_count == 0
                && (!require_relative_paths || relative_path_missing_count == 0),
        }
    })
}

fn verify_local_fixture(downloaded_root: &Path, expected: &FixtureSummary) -> Value {
    match scan_local_tree(downloaded_root) {
        Ok((file_count, total_bytes)) => json!({
            "path": downloaded_root,
            "fileCount": file_count,
            "totalBytes": total_bytes,
            "expectedFileCount": expected.file_count,
            "expectedTotalBytes": expected.total_bytes,
            "ok": file_count == expected.file_count && total_bytes == expected.total_bytes,
        }),
        Err(error) => json!({
            "path": downloaded_root,
            "ok": false,
            "error": error,
        }),
    }
}

fn prepare_upload() -> Result<(), String> {
    let db_path = PathBuf::from(env_required("FIRESEND_TEST_DB"));
    let local_file = env::var("FIRESEND_TEST_LOCAL_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| db_path.with_file_name("recovery-probe-upload.bin"));
    let remote_dir = remote_base_dir();
    let file_size_mb = env_u64("FIRESEND_TEST_FILE_SIZE_MB", 256);
    let min_bytes = env_u64("FIRESEND_TEST_MIN_BYTES", 8 * 1024 * 1024);

    ensure_large_file(&local_file, file_size_mb)?;
    let state = build_state(db_path.clone());
    open_test_connection(&state)?;

    let app = mock_app();
    let handle = app.handle();
    let observer = transfer_observer::TauriTransferObserver::new_arc(handle, Arc::clone(&state.progress_batcher));
    let enqueue = transfer::enqueue_uploads(
        observer,
        Arc::clone(&state),
        UploadRequest {
            local_paths: vec![local_file.to_string_lossy().to_string()],
            remote_dir,
            conflict_policy: None,
            relative_paths: None,
        },
    );
    if !enqueue.ok {
        return Err(enqueue.error.unwrap_or_else(|| "enqueue_uploads failed".into()));
    }
    let created = enqueue.data.unwrap_or_default();
    let transfer_id = created
        .first()
        .map(|item| item.id.clone())
        .ok_or_else(|| "no transfer created".to_string())?;

    let item = wait_for_transfer(&state, &transfer_id, Duration::from_secs(30), |transfer| {
        transfer.done >= min_bytes
            && matches!(
                transfer.status.as_str(),
                "connecting" | "running" | "retry_wait" | "paused"
            )
    })?;

    let remote_temp_exists = if let Some(remote_temp_path) = item.remote_temp_path.as_deref() {
        let (_profile, session) = ssh::open_fresh_session_for_profile(&state.db_path, &item.profile_id)?;
        let sftp = session.sftp().map_err(|e| e.to_string())?;
        sftp.stat(Path::new(remote_temp_path)).is_ok()
    } else {
        false
    };

    print_json(json!({
        "mode": "prepare-upload",
        "dbPath": db_path,
        "localFile": local_file,
        "transferId": item.id,
        "status": item.status,
        "done": item.done,
        "size": item.size,
        "remotePath": item.remote_path,
        "remoteTempPath": item.remote_temp_path,
        "remoteTempExists": remote_temp_exists,
    }));

    std::process::exit(17);
}

fn delete_remote_temp() -> Result<(), String> {
    let db_path = PathBuf::from(env_required("FIRESEND_TEST_DB"));
    let state = build_state(db_path);
    let item = list_transfers(&state)
        .into_iter()
        .next()
        .ok_or_else(|| "no transfer row found".to_string())?;
    let remote_temp = item
        .remote_temp_path
        .clone()
        .ok_or_else(|| "transfer has no remote_temp_path".to_string())?;
    let (_profile, session) = ssh::open_fresh_session_for_profile(&state.db_path, &item.profile_id)?;
    let sftp = session.sftp().map_err(|e| e.to_string())?;
    let _ = sftp.unlink(Path::new(&remote_temp));
    print_json(json!({
        "mode": "delete-remote-temp",
        "transferId": item.id,
        "remoteTempPath": remote_temp,
        "deleted": true,
    }));
    Ok(())
}

fn recover_upload() -> Result<(), String> {
    let db_path = PathBuf::from(env_required("FIRESEND_TEST_DB"));
    let state = build_state(db_path.clone());
    let app = mock_app();
    commands::initialize_recovery(app.handle(), Arc::clone(&state));

    let paused = list_transfers(&state)
        .into_iter()
        .next()
        .ok_or_else(|| "no transfer row found after recovery init".to_string())?;
    let initial_done = paused.done;
    let initial_status = paused.status.clone();
    let initial_error = paused.error.clone();
    let transfer_id = paused.id.clone();

    let handle = app.handle();
    let observer = transfer_observer::TauriTransferObserver::new_arc(handle, Arc::clone(&state.progress_batcher));
    let response = transfer::resume(
        observer,
        Arc::clone(&state),
        &TransferCommandRequest {
            transfer_id: transfer_id.clone(),
        },
    );
    if !response.ok {
        return Err(response.error.unwrap_or_else(|| "resume failed".into()));
    }

    let start = Instant::now();
    let mut restarted_from_zero = false;
    let final_item = loop {
        let item = get_transfer(&state, &transfer_id);
        if item.done < initial_done {
            restarted_from_zero = true;
        }
        if matches!(item.status.as_str(), "completed" | "permanently_failed" | "cancelled") {
            break item;
        }
        if start.elapsed() > Duration::from_secs(120) {
            return Err(format!(
                "timed out waiting for resumed upload; last status={} done={}",
                item.status, item.done
            ));
        }
        thread::sleep(Duration::from_millis(200));
    };

    let remote_final_exists = {
        let (_profile, session) = ssh::open_fresh_session_for_profile(&state.db_path, &final_item.profile_id)?;
        let sftp = session.sftp().map_err(|e| e.to_string())?;
        sftp.stat(Path::new(&final_item.remote_path)).is_ok()
    };

    print_json(json!({
        "mode": "recover-upload",
        "dbPath": db_path,
        "transferId": transfer_id,
        "initialStatusAfterRecovery": initial_status,
        "initialErrorAfterRecovery": initial_error,
        "initialDone": initial_done,
        "finalStatus": final_item.status,
        "finalError": final_item.error,
        "finalDone": final_item.done,
        "finalSize": final_item.size,
        "remoteTempPath": final_item.remote_temp_path,
        "remoteFinalPath": final_item.remote_path,
        "remoteFinalExists": remote_final_exists,
        "restartedFromZero": restarted_from_zero,
    }));
    Ok(())
}

fn benchmark_upload_tree() -> Result<(), String> {
    let fixture = create_tree_fixture("upload-tree")?;
    let db_path = fresh_benchmark_db_path("upload-tree");
    let remote_dir = remote_base_dir();
    let remote_root = remote_join(
        &remote_dir,
        fixture
            .root
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("tree"),
    );

    let state = build_state(db_path.clone());
    open_test_connection(&state)?;
    let app = mock_app();

    let outcome = execute_upload_queue(
        app.handle(),
        Arc::clone(&state),
        UploadRequest {
            local_paths: vec![fixture.root.to_string_lossy().to_string()],
            remote_dir: remote_dir.clone(),
            conflict_policy: None,
            relative_paths: None,
        },
        batch_timeout(),
    )?;

    print_json(json!({
        "mode": "benchmark-upload-tree",
        "dbPath": db_path,
        "remoteDir": remote_dir,
        "remoteRoot": remote_root,
        "fixture": {
            "root": fixture.root,
            "folderCount": fixture.folder_count,
            "fileCount": fixture.file_count,
            "totalBytes": fixture.total_bytes,
        },
        "metrics": summarize_batch_metrics(&outcome, true),
    }));
    Ok(())
}

fn benchmark_download_tree() -> Result<(), String> {
    let fixture = create_tree_fixture("download-source")?;
    let remote_dir = remote_base_dir();
    let remote_root = remote_join(
        &remote_dir,
        fixture
            .root
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("tree"),
    );

    let prep_db_path = fresh_benchmark_db_path("download-tree-prep");
    let prep_state = build_state(prep_db_path.clone());
    open_test_connection(&prep_state)?;
    let prep_app = mock_app();
    let prep_outcome = execute_upload_queue(
        prep_app.handle(),
        Arc::clone(&prep_state),
        UploadRequest {
            local_paths: vec![fixture.root.to_string_lossy().to_string()],
            remote_dir: remote_dir.clone(),
            conflict_policy: None,
            relative_paths: None,
        },
        batch_timeout(),
    )?;
    let prep_metrics = summarize_batch_metrics(&prep_outcome, true);
    if !prep_metrics["acceptance"]["passed"].as_bool().unwrap_or(false) {
        return Err(format!(
            "remote fixture upload failed acceptance checks: {}",
            serde_json::to_string(&prep_metrics).unwrap_or_else(|_| "{}".into())
        ));
    }

    let local_download_root = probe_root().join(format!("download-target-{}", unique_tag("download-tree")));
    fs::create_dir_all(&local_download_root).map_err(|e| e.to_string())?;

    let download_db_path = fresh_benchmark_db_path("download-tree");
    let download_state = build_state(download_db_path.clone());
    open_test_connection(&download_state)?;
    let download_app = mock_app();
    let outcome = execute_download_batch_queue(
        download_app.handle(),
        Arc::clone(&download_state),
        DownloadBatchRequest {
            remote_paths: vec![remote_root.clone()],
            local_dir: local_download_root.to_string_lossy().to_string(),
            conflict_policy: None,
            files_only: None,
            relative_paths: None,
        },
        batch_timeout(),
    )?;

    let downloaded_root = local_download_root.join(remote_basename(&remote_root));
    print_json(json!({
        "mode": "benchmark-download-tree",
        "dbPath": download_db_path,
        "remoteDir": remote_dir,
        "remoteRoot": remote_root,
        "localDownloadRoot": local_download_root,
        "fixture": {
            "root": fixture.root,
            "folderCount": fixture.folder_count,
            "fileCount": fixture.file_count,
            "totalBytes": fixture.total_bytes,
        },
        "prepUploadMetrics": prep_metrics,
        "metrics": summarize_batch_metrics(&outcome, true),
        "downloadedTree": verify_local_fixture(&downloaded_root, &fixture),
    }));
    Ok(())
}

fn benchmark_mixed_upload() -> Result<(), String> {
    let fixture = create_tree_fixture("mixed-tree")?;
    let large_file_mb = env_u64("FIRESEND_TEST_MIXED_LARGE_FILE_MB", 200);
    let large_file_path = probe_root().join(format!("large-{}.bin", unique_tag("mixed-upload")));
    ensure_large_file(&large_file_path, large_file_mb)?;
    let large_file_bytes = large_file_mb * 1024 * 1024;

    let db_path = fresh_benchmark_db_path("mixed-upload");
    let remote_dir = remote_base_dir();
    let remote_tree_root = remote_join(
        &remote_dir,
        fixture
            .root
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("tree"),
    );
    let remote_large_path = remote_join(
        &remote_dir,
        large_file_path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("large.bin"),
    );

    let state = build_state(db_path.clone());
    open_test_connection(&state)?;
    let app = mock_app();
    let outcome = execute_upload_queue(
        app.handle(),
        Arc::clone(&state),
        UploadRequest {
            local_paths: vec![
                fixture.root.to_string_lossy().to_string(),
                large_file_path.to_string_lossy().to_string(),
            ],
            remote_dir: remote_dir.clone(),
            conflict_policy: None,
            relative_paths: None,
        },
        batch_timeout(),
    )?;

    print_json(json!({
        "mode": "benchmark-mixed-upload",
        "dbPath": db_path,
        "remoteDir": remote_dir,
        "remoteTreeRoot": remote_tree_root,
        "remoteLargePath": remote_large_path,
        "fixture": {
            "treeRoot": fixture.root,
            "folderCount": fixture.folder_count,
            "smallFileCount": fixture.file_count,
            "smallFilesTotalBytes": fixture.total_bytes,
            "largeFilePath": large_file_path,
            "largeFileBytes": large_file_bytes,
        },
        "metrics": summarize_batch_metrics(&outcome, true),
    }));
    Ok(())
}

fn main() {
    let mode = env::args().nth(1).unwrap_or_default();
    let result = match mode.as_str() {
        "prepare-upload" => prepare_upload(),
        "delete-remote-temp" => delete_remote_temp(),
        "recover-upload" => recover_upload(),
        "benchmark-upload-tree" => benchmark_upload_tree(),
        "benchmark-download-tree" => benchmark_download_tree(),
        "benchmark-mixed-upload" => benchmark_mixed_upload(),
        other => Err(format!("unknown mode: {other}")),
    };

    if let Err(err) = result {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
