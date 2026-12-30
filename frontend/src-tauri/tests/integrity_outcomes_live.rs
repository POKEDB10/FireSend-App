//! Live SHA-256 verification outcomes against tools/sftp_test_server.py (asyncssh).
//! Default engine (russh) with remote exec allowed and integrity_verify_sha256 on.
//! mismatch = fail; hash tool missing = complete + "unverified" warning;
//! hash error = retry, then complete + warning; remote exec disabled = complete + warning.

mod common;

use firesend_desktop::{
    app_db,
    models::{
        ConnectionOpenInput, ConnectionTestInput, DownloadBatchRequest, ProfileInput, TransferListItem,
        TransferSettings, UploadRequest,
    },
    ssh::{self, prime_session_pool, set_ephemeral_secret},
    state::AppState,
    transfer::{
        enqueue_download_batch, enqueue_sync_downloads, enqueue_uploads, maybe_start_next, range_segment_count, range_state_path, run_download, run_upload,
        save_range_state, MockTransferObserver, RangeTransferState, TransferEvent,
    },
};
use secrecy::SecretString;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};
use firesend_desktop::test_dir::tempdir;
use uuid::Uuid;

static LIVE_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Pins FIRESEND_SSH_ENGINE for an engine-specific test and restores the previous value on drop
/// (nextest runs one test per process; the restore keeps `cargo test` runs honest too).
struct EngineGuard(Option<String>);

impl EngineGuard {
    fn pin(engine: &str) -> Self {
        let previous = std::env::var("FIRESEND_SSH_ENGINE").ok();
        std::env::set_var("FIRESEND_SSH_ENGINE", engine);
        EngineGuard(previous)
    }
}

impl Drop for EngineGuard {
    fn drop(&mut self) {
        match &self.0 {
            Some(value) => std::env::set_var("FIRESEND_SSH_ENGINE", value),
            None => std::env::remove_var("FIRESEND_SSH_ENGINE"),
        }
    }
}

struct Server {
    child: Child,
    port: u16,
    logins: Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_server(root: &Path, extra_args: &[&str]) -> Server {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/sftp_test_server.py");
    let mut child = Command::new("python")
        .arg(&script)
        .args(["--host", "127.0.0.1", "--port", "0", "--root"])
        .arg(root)
        .args(["--username", "user", "--password", "pass"])
        .args(extra_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start sftp_test_server.py");
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).expect("server startup line");
    let port = line
        .split("127.0.0.1:")
        .nth(1)
        .and_then(|rest| rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok())
        .unwrap_or_else(|| panic!("no port in: {line}"));
    let logins = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&logins);
    std::thread::spawn(move || {
        let mut line = String::new();
        while reader.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
            if line.contains("AUTH_EVENT: begin_auth") {
                counted.fetch_add(1, Ordering::SeqCst);
            }
            line.clear();
        }
    });
    Server { child, port, logins }
}

fn app_state(dir: &Path) -> Arc<AppState> {
    let state = Arc::new(AppState {
        db_path: dir.join("test.db"),
        started_at: chrono::Utc::now().timestamp_millis(),
        sessions: Mutex::new(Default::default()),
        session_pools: Mutex::new(Default::default()),
        active_session_id: Mutex::new(None),
        active_profile_id: Mutex::new(None),
        secondary_session_id: Mutex::new(None),
        active_transfers: Mutex::new(Default::default()),
        queue_enqueue_lock: Mutex::new(()),
        auto_sync_jobs: Mutex::new(Default::default()),
        active_terminals: Mutex::new(Default::default()),
        active_transfer_count: Default::default(),
        is_quitting: Default::default(),
        close_to_tray_when_idle: Default::default(),
        default_transfer_settings: Mutex::new(TransferSettings::default()),
        transfer_autotune: Mutex::new(Default::default()),
        progress_batcher: Arc::new(firesend_desktop::progress_batcher::ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: Default::default(),
        russh_fallback_count: Default::default(),
    });
    app_db::init(&state.db_path).unwrap();
    state
}

fn setup_profile(state: &Arc<AppState>, profile_id: &str, port: u16, allow_exec: bool, multistream: bool) {
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: profile_id.to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: allow_exec,
        transfer_settings: TransferSettings {
            integrity_verify_sha256: Some(true),
            retry_cap: Some(0),
            enable_experimental_multistream: Some(multistream),
            large_file_streams: multistream.then_some(2),
            large_file_parallel_threshold_mb: multistream.then_some(0),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).unwrap();
    let record = app_db::list_profiles(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();
    let password = Arc::new(SecretString::from("pass".to_string()));
    // On ssh2 the remote hash runs over a session of its own that reads the in-process secret cache.
    set_ephemeral_secret(profile_id, Some(Arc::clone(&password)), None, None);
    common::trust_test_server(&state.db_path, "127.0.0.1", port);
    prime_session_pool(state, &record, Some(password), None, None);
}

fn item(profile_id: &str, direction: &str, name: &str, local_path: &str, size: u64) -> TransferListItem {
    let now = chrono::Utc::now().timestamp_millis();
    TransferListItem {
        id: format!("integrity_{}", Uuid::new_v4().simple()),
        profile_id: profile_id.to_string(),
        name: name.to_string(),
        direction: direction.to_string(),
        status: "queued".to_string(),
        local_path: Some(local_path.to_string()),
        remote_path: name.to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: None,
        transport_mode: None,
        stream_count: None,
        folder_files: None,
        block_size: None,
        scheduler_lane: None,
        size,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: false,
        session_label: None,
        resume_capable: true,
        error: None,
        attempts: 0,
        started_at: now,
        updated_at: now,
    }
}

fn wait_idle(state: &Arc<AppState>) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        assert!(Instant::now() < deadline, "transfer did not finish");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn stored(state: &Arc<AppState>, id: &str) -> TransferListItem {
    app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .expect("transfer row")
}

fn payload(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i % 251) as u8).collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Downloads a 256 KiB file with the given fixture flags; returns (row, local file bytes if any, source bytes, engine).
fn download_with(flags: &[&str], allow_exec: bool) -> (TransferListItem, Option<Vec<u8>>, Vec<u8>, Ran) {
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    let data = payload(256 * 1024);
    fs::write(root.join("file.bin"), &data).unwrap();
    let server = start_server(&root, flags);
    let profile_id = format!("prof_integrity_dl_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, allow_exec, false);

    let local_dir = tmp.path().join("dl");
    fs::create_dir_all(&local_dir).unwrap();
    let final_path = local_dir.join("file.bin");
    let item = item(&profile_id, "down", "file.bin", &final_path.to_string_lossy(), data.len() as u64);
    let id = item.id.clone();
    app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None).unwrap();
    let observer = Arc::new(MockTransferObserver::new());
    run_download(
        observer.clone(),
        state.clone(),
        item,
        profile_id.clone(),
        local_dir.to_string_lossy().to_string(),
    );
    wait_idle(&state);
    (stored(&state, &id), fs::read(&final_path).ok(), data, engine_that_ran(&observer, &state))
}

/// Uploads a 256 KiB file over an existing remote file; returns (row, remote bytes, local bytes, engine).
fn upload_with(flags: &[&str], allow_exec: bool) -> (TransferListItem, Vec<u8>, Vec<u8>, Ran) {
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("file.bin"), b"previous remote version").unwrap();
    let data = payload(256 * 1024);
    let local_file = tmp.path().join("file.bin");
    fs::write(&local_file, &data).unwrap();
    let server = start_server(&root, flags);
    let profile_id = format!("prof_integrity_up_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, allow_exec, false);

    let mut item = item(&profile_id, "up", "file.bin", &local_file.to_string_lossy(), data.len() as u64);
    let remote_temp = format!("file.bin.firesend-uploading-{}", item.id);
    item.remote_temp_path = Some(remote_temp.clone());
    let id = item.id.clone();
    app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, Some(&remote_temp)).unwrap();
    let observer = Arc::new(MockTransferObserver::new());
    run_upload(observer.clone(), state.clone(), item, profile_id.clone());
    wait_idle(&state);
    (stored(&state, &id), fs::read(root.join("file.bin")).unwrap(), data, engine_that_ran(&observer, &state))
}

fn warning(row: &TransferListItem) -> String {
    row.error.clone().unwrap_or_default()
}

/// Which engine handled a transfer: the last transport_mode any engine reported, and how many
/// russh -> ssh2 circuit-breaker fallbacks happened on the way.
#[derive(Debug)]
struct Ran {
    mode: Option<String>,
    russh_fallbacks: usize,
}

/// The DB does not persist transport_mode, and a russh upload failure emits the outer item
/// without it, so the last event that carries one is the record of the engine that ran.
fn engine_that_ran(observer: &MockTransferObserver, state: &Arc<AppState>) -> Ran {
    let mode = observer.events().into_iter().rev().find_map(|event| match event {
        TransferEvent::StateChanged(item) | TransferEvent::Progress(item) | TransferEvent::Completed(item) | TransferEvent::Error(item) => item.transport_mode,
        TransferEvent::ListChanged(_) => None,
    });
    Ran { mode, russh_fallbacks: state.russh_fallback_count.load(Ordering::SeqCst) }
}

/// Fails unless the engine FIRESEND_SSH_ENGINE selects (unset = russh, the default) ran with no fallback.
fn assert_engine(engine: &Ran, on_russh: &str, on_ssh2: &str) {
    let selected = std::env::var("FIRESEND_SSH_ENGINE").unwrap_or_else(|_| "russh".into());
    let expected = match selected.as_str() {
        "russh" => on_russh,
        "ssh2" => on_ssh2,
        other => panic!("FIRESEND_SSH_ENGINE={other} is not covered by these tests"),
    };
    assert_eq!(engine.mode.as_deref(), Some(expected), "FIRESEND_SSH_ENGINE={selected} must run {expected}: {engine:?}");
    assert_eq!(engine.russh_fallbacks, 0, "no russh -> ssh2 fallback expected: {engine:?}");
}

#[test]
fn download_missing_hash_tool_keeps_file_and_warns_unverified() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, local, data, engine) = download_with(&["--hash-mode", "missing"], true);
    assert_engine(&engine, "russh_sftp_pipelined", "exec_stream");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(local.as_deref().map(sha256), Some(sha256(&data)), "size-verified file must be kept");
    assert!(warning(&row).contains("unverified") && warning(&row).contains("No SHA-256 utility"), "warning: {:?}", row.error);
}

#[test]
fn download_hash_mismatch_fails_without_final_file() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, local, _, engine) = download_with(&["--hash-mode", "wrong"], true);
    assert_engine(&engine, "russh_sftp_pipelined", "exec_stream");
    assert_eq!(row.status, "permanently_failed");
    assert!(warning(&row).contains("mismatch"), "error: {:?}", row.error);
    assert!(local.is_none(), "a mismatching download must not be finalized");
}

#[test]
fn download_transient_hash_error_is_retried_then_verified() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, local, data, engine) = download_with(&["--hash-fail-times", "1"], true);
    assert_engine(&engine, "russh_sftp_pipelined", "exec_stream");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(local.as_deref().map(sha256), Some(sha256(&data)));
    assert_eq!(row.error, None, "a retried hash that matched is verified, no warning");
}

#[test]
fn download_persistent_hash_error_keeps_file_and_warns_unverified() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, local, data, engine) = download_with(&["--hash-fail-times", "100"], true);
    assert_engine(&engine, "russh_sftp_pipelined", "exec_stream");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(local.as_deref().map(sha256), Some(sha256(&data)), "size-verified file must be kept");
    assert!(warning(&row).contains("unverified") && warning(&row).contains("Input/output error"), "warning: {:?}", row.error);
}

#[test]
fn upload_hash_mismatch_leaves_existing_remote_file_untouched() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, remote, _, engine) = upload_with(&["--hash-mode", "wrong"], true);
    assert_engine(&engine, "russh_sftp_single", "sftp_single");
    assert_eq!(row.status, "permanently_failed", "error: {:?}", row.error);
    assert_eq!(remote, b"previous remote version", "hash must run before the final rename");
}

/// The server refuses to rename the temp onto file.bin (plain and posix-rename). russh fails at
/// its rename, falls back to ssh2, which fails the same way; neither may delete the old file first.
#[test]
fn upload_failing_rename_leaves_existing_remote_file_untouched() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, remote, _, engine) = upload_with(&["--fail-rename-into-place"], false);
    assert_eq!(engine.russh_fallbacks, 1, "russh must reach its rename and fail there: {engine:?}");
    assert_ne!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(remote, b"previous remote version", "a failed rename must leave the old file in place");
}

#[test]
fn ssh2_upload_failing_rename_leaves_existing_remote_file_untouched() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    let (row, remote, _, engine) = upload_with(&["--fail-rename-into-place"], false);
    assert_engine(&engine, "russh_sftp_single", "sftp_single");
    assert_ne!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(remote, b"previous remote version", "a failed rename must leave the old file in place");
}

#[test]
fn ssh2_upload_replaces_existing_remote_file() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    let (row, remote, data, engine) = upload_with(&[], false);
    assert_engine(&engine, "russh_sftp_single", "sftp_single");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(sha256(&remote), sha256(&data));
}

/// (size, mtime ms) as the upload engine records it for its source.
fn source_stamp(path: &Path) -> (u64, i64) {
    let meta = fs::metadata(path).unwrap();
    let mtime = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    (meta.len(), mtime)
}

/// An earlier attempt left `temp_prefix` in the remote temp and recorded the source stamp of
/// version A; then the local file becomes `local_now`. Returns (row, remote file bytes).
fn resume_upload_with(temp_prefix: &[u8], local_now: Option<&[u8]>) -> (TransferListItem, Vec<u8>) {
    let (row, remote, _) = resume_upload_on(&[], false, temp_prefix, local_now);
    (row, remote)
}

/// `resume_upload_with` on a fixture with `flags` and remote exec on or off; also returns the offset the upload
/// started writing at (the `done` of its first running state).
fn resume_upload_on(flags: &[&str], allow_exec: bool, temp_prefix: &[u8], local_now: Option<&[u8]>) -> (TransferListItem, Vec<u8>, Option<u64>) {
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    let server = start_server(&root, flags);
    let profile_id = format!("prof_resume_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, allow_exec, false);

    let local_file = tmp.path().join("file.bin");
    fs::write(&local_file, payload(256 * 1024)).unwrap();
    let mut item = item(&profile_id, "up", "file.bin", &local_file.to_string_lossy(), 256 * 1024);
    let remote_temp = format!("file.bin.firesend-uploading-{}", item.id);
    item.remote_temp_path = Some(remote_temp.clone());
    item.done = temp_prefix.len() as u64;
    let id = item.id.clone();
    app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, Some(&remote_temp)).unwrap();
    fs::write(root.join(&remote_temp), temp_prefix).unwrap();
    app_db::set_upload_source_stamp(&state.db_path, &id, source_stamp(&local_file)).unwrap();
    if let Some(bytes) = local_now {
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&local_file, bytes).unwrap();
    }

    let observer = Arc::new(MockTransferObserver::new());
    run_upload(observer.clone(), state.clone(), item, profile_id.clone());
    wait_idle(&state);
    let started_at = observer.events().into_iter().find_map(|event| match event {
        TransferEvent::StateChanged(item) if item.status == "running" => Some(item.done),
        _ => None,
    });
    (stored(&state, &id), fs::read(root.join("file.bin")).unwrap(), started_at)
}

/// B5: the source changed since the temp was started (same size, new content and mtime):
/// the upload restarts and the server gets exactly the new file, never A's prefix + B's tail.
fn assert_changed_source_restarts() {
    let version_a = payload(256 * 1024);
    let version_b: Vec<u8> = version_a.iter().map(|b| b.wrapping_add(1)).collect();
    let (row, remote) = resume_upload_with(&version_a[..128 * 1024], Some(&version_b));
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(sha256(&remote), sha256(&version_b), "a changed source must not be spliced onto the old temp");
}

/// Round 90, on russh: an unchanged source resumes from its good part, and a damaged part is found before the file is
/// put in place (without commands on the server size and time say nothing about it).
fn assert_only_a_good_part_is_kept(flags: &[&str], exec: bool) {
    let data = payload(256 * 1024);
    for (part, what) in [(&data[..128 * 1024], "good"), (&[0xAB_u8; 128 * 1024][..], "damaged")] {
        let (row, remote, started_at) = resume_upload_on(flags, exec, part, None);
        assert_eq!(row.status, "completed", "{what}: {:?}", row.error);
        assert_eq!(started_at, Some(128 * 1024), "{what}");
        assert_eq!(sha256(&remote), sha256(&data), "{what}");
        assert!(row.error.as_deref().is_some_and(|text| text.contains("unverified")), "{what}: {:?}", row.error);
    }
}

/// B5: an unchanged source still resumes: the temp prefix is kept and only the tail is sent.
/// (The prefix is a marker, so a restart from 0 would show as a mismatch.)
fn assert_unchanged_source_resumes() {
    let version_a = payload(256 * 1024);
    let marker = vec![0xAB_u8; 128 * 1024];
    let (row, remote) = resume_upload_with(&marker, None);
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    let expected: Vec<u8> = marker.iter().chain(&version_a[128 * 1024..]).copied().collect();
    assert_eq!(sha256(&remote), sha256(&expected), "an unchanged source must resume from the temp");
}

/// B5 rest: with remote exec, the temp's prefix is hashed (`head -c | sha256sum`) before appending.
/// A temp that holds exactly the local file's first half: the upload continues at the half.
fn assert_matching_prefix_resumes() {
    let data = payload(256 * 1024);
    let (row, remote, started_at) = resume_upload_on(&[], true, &data[..128 * 1024], None);
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(row.error, None, "the final SHA-256 matched");
    assert_eq!(started_at, Some(128 * 1024), "a matching prefix must be kept");
    assert_eq!(sha256(&remote), sha256(&data));
}

/// Same size and mtime as recorded, but the temp's bytes were changed: the upload starts over at 0 and the final
/// file is byte-identical to the local one.
fn assert_tampered_prefix_restarts() {
    let data = payload(256 * 1024);
    let (row, remote, started_at) = resume_upload_on(&[], true, &[0xAB_u8; 128 * 1024], None);
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(started_at, Some(0), "a tampered prefix must not be appended to");
    assert_eq!(sha256(&remote), sha256(&data));
}

#[test]
fn upload_resume_over_a_matching_remote_prefix_continues() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_matching_prefix_resumes();
}

#[test]
fn ssh2_upload_resume_over_a_matching_remote_prefix_continues() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    assert_matching_prefix_resumes();
}

#[test]
fn upload_resume_over_a_tampered_remote_prefix_restarts() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_tampered_prefix_restarts();
}

#[test]
fn ssh2_upload_resume_over_a_tampered_remote_prefix_restarts() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    assert_tampered_prefix_restarts();
}

/// No hash tool on the server: today's size+mtime resume (the prefix is a marker, so a restart would show).
/// `upload_resume_appends_when_source_unchanged` covers remote exec off.
#[test]
fn upload_resume_without_a_remote_hash_tool_keeps_the_size_and_mtime_resume() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_only_a_good_part_is_kept(&["--hash-mode", "missing"], true);
}

#[test]
fn ssh2_upload_resume_without_a_remote_hash_tool_says_so() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    assert_resume_without_a_hash_tool();
}

fn assert_resume_without_a_hash_tool() {
    let data = payload(256 * 1024);
    let marker = vec![0xAB_u8; 128 * 1024];
    let (row, remote, started_at) = resume_upload_on(&["--hash-mode", "missing"], true, &marker, None);
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(started_at, Some(128 * 1024));
    // A resumed upload was never checked as a whole, and nothing said so.
    assert!(row.error.as_deref().is_some_and(|text| text.contains("unverified")), "{:?}", row.error);
    let expected: Vec<u8> = marker.iter().chain(&data[128 * 1024..]).copied().collect();
    assert_eq!(sha256(&remote), sha256(&expected));
}

#[test]
fn upload_resume_restarts_when_source_changed() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_changed_source_restarts();
}

#[test]
fn ssh2_upload_resume_restarts_when_source_changed() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    assert_changed_source_restarts();
}

#[test]
fn upload_resume_appends_when_source_unchanged() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_only_a_good_part_is_kept(&[], false);
}

#[test]
fn ssh2_upload_resume_appends_when_source_unchanged() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    assert_unchanged_source_resumes();
}

#[test]
fn upload_missing_hash_tool_completes_with_unverified_warning() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, remote, data, engine) = upload_with(&["--hash-mode", "missing"], true);
    assert_engine(&engine, "russh_sftp_single", "sftp_single");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(sha256(&remote), sha256(&data));
    assert!(warning(&row).contains("unverified") && warning(&row).contains("No SHA-256 utility"), "warning: {:?}", row.error);
}

#[test]
fn upload_persistent_hash_error_completes_with_unverified_warning() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, remote, data, engine) = upload_with(&["--hash-fail-times", "100"], true);
    assert_engine(&engine, "russh_sftp_single", "sftp_single");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(sha256(&remote), sha256(&data));
    assert!(warning(&row).contains("unverified") && warning(&row).contains("Input/output error"), "warning: {:?}", row.error);
}

#[test]
fn download_with_exec_disabled_keeps_file_and_warns_unverified() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, local, data, engine) = download_with(&[], false);
    assert_engine(&engine, "russh_sftp_pipelined", "sftp_pipelined");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(local.as_deref().map(sha256), Some(sha256(&data)));
    assert!(warning(&row).contains("unverified") && warning(&row).contains("this connection runs no commands"), "warning: {:?}", row.error);
}

#[test]
fn upload_with_exec_disabled_completes_with_unverified_warning() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, remote, data, engine) = upload_with(&[], false);
    assert_engine(&engine, "russh_sftp_single", "sftp_single");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(sha256(&remote), sha256(&data));
    assert!(warning(&row).contains("unverified") && warning(&row).contains("this connection runs no commands"), "warning: {:?}", row.error);
}

#[test]
fn ssh2_exec_stream_download_without_pause_request_completes() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    let (row, local, data, engine) = download_with(&[], true);
    assert_engine(&engine, "russh_sftp_pipelined", "exec_stream");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(local.as_deref().map(sha256), Some(sha256(&data)));
    assert_eq!(row.error, None);
}

// ── Engines only reachable through settings or fallbacks ────────────────────────
// Range-parallel needs enable_experimental_multistream. On russh it never runs (russh sets
// stream_count = 1 before any fallback), and on ssh2 with exec allowed exec-stream wins, so
// range-parallel downloads only happen on ssh2 with exec disabled.

const SEGMENT: u64 = 16 * 1024 * 1024; // range_segment_size_for_settings

struct Live {
    _tmp: firesend_desktop::test_dir::TestDir,
    state: Arc<AppState>,
    root: PathBuf,
    profile_id: String,
    _server: Server,
}

fn live(flags: &[&str], allow_exec: bool, multistream: bool) -> Live {
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    let server = start_server(&root, flags);
    let profile_id = format!("prof_integrity_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, allow_exec, multistream);
    Live { _tmp: tmp, state, root, profile_id, _server: server }
}

fn seed_range_state(state: &Arc<AppState>, item: &TransferListItem, direction: &str, source: &str, temp: &str, dest: &str, remote_mtime: Option<u64>) {
    let manifest = RangeTransferState {
        version: 1,
        transfer_id: item.id.clone(),
        direction: direction.into(),
        source_path: source.into(),
        temp_path: temp.into(),
        final_path: dest.into(),
        size: item.size,
        segment_size: SEGMENT,
        completed_segments: vec![true; range_segment_count(item.size, SEGMENT)],
        updated_at: 0,
        remote_mtime,
    };
    let path = range_state_path(state, &item.id);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    save_range_state(&path, &manifest).unwrap();
}

/// Downloads /file.bin (already on the server) into the test dir, optionally over a pre-made temp
/// whose range state says every segment is done.
fn run_live_download(env: &Live, size: u64, temp_bytes: Option<&[u8]>) -> (TransferListItem, Option<Vec<u8>>, Ran) {
    let final_path = env.root.parent().unwrap().join("dl").join("file.bin");
    fs::create_dir_all(final_path.parent().unwrap()).unwrap();
    let final_str = final_path.to_string_lossy().to_string();
    let mut item = item(&env.profile_id, "down", "file.bin", &final_str, size);
    item.remote_path = "/file.bin".into();
    let temp = format!("{final_str}.firesend-part-{}", item.id);
    item.local_temp_path = Some(temp.clone());
    if let Some(bytes) = temp_bytes {
        fs::write(&temp, bytes).unwrap();
        let changed = fs::metadata(env.root.join("file.bin")).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        seed_range_state(&env.state, &item, "down", "/file.bin", &temp, &final_str, Some(changed));
    }
    app_db::upsert_transfer(&env.state.db_path, &env.profile_id, &item, Some(&temp), None).unwrap();
    let observer = Arc::new(MockTransferObserver::new());
    let local_dir = final_path.parent().unwrap().to_string_lossy().to_string();
    run_download(observer.clone(), env.state.clone(), item.clone(), env.profile_id.clone(), local_dir);
    wait_idle(&env.state);
    (stored(&env.state, &item.id), fs::read(&final_path).ok(), engine_that_ran(&observer, &env.state))
}

/// Uploads `data` over /file.bin (which holds an older version), optionally onto a pre-made remote
/// temp whose range state says every segment is done.
fn run_live_upload(env: &Live, data: &[u8], remote_temp_bytes: Option<&[u8]>) -> (TransferListItem, Vec<u8>, Ran) {
    fs::write(env.root.join("file.bin"), b"previous remote version").unwrap();
    let local_file = env.root.parent().unwrap().join("upload.bin");
    fs::write(&local_file, data).unwrap();
    let local_str = local_file.to_string_lossy().to_string();
    let mut item = item(&env.profile_id, "up", "file.bin", &local_str, data.len() as u64);
    item.remote_path = "/file.bin".into();
    let remote_temp = format!("/file.bin.firesend-uploading-{}", item.id);
    item.remote_temp_path = Some(remote_temp.clone());
    if let Some(bytes) = remote_temp_bytes {
        fs::write(env.root.join(remote_temp.trim_start_matches('/')), bytes).unwrap();
        let changed = fs::metadata(&local_str).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        seed_range_state(&env.state, &item, "up", &local_str, &remote_temp, "/file.bin", Some(changed));
    }
    app_db::upsert_transfer(&env.state.db_path, &env.profile_id, &item, None, Some(&remote_temp)).unwrap();
    let observer = Arc::new(MockTransferObserver::new());
    run_upload(observer.clone(), env.state.clone(), item.clone(), env.profile_id.clone());
    wait_idle(&env.state);
    (stored(&env.state, &item.id), fs::read(env.root.join("file.bin")).unwrap(), engine_that_ran(&observer, &env.state))
}

#[test]
fn range_parallel_download_with_exec_disabled_completes_unverified() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    let env = live(&[], false, true);
    let data = payload(256 * 1024);
    fs::write(env.root.join("file.bin"), &data).unwrap();
    let (row, local, engine) = run_live_download(&env, data.len() as u64, None);
    assert_engine(&engine, "(not reachable on russh)", "sftp_range_parallel");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(local.as_deref().map(sha256), Some(sha256(&data)));
    assert!(warning(&row).contains("this connection runs no commands"), "warning: {:?}", row.error);
}

#[test]
fn range_parallel_download_resume_with_all_segments_done_finalizes_unverified() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    let env = live(&[], false, true);
    let data = payload(256 * 1024);
    fs::write(env.root.join("file.bin"), &data).unwrap();
    // Same size, different bytes: only the all-segments-done branch finalizes these without reading.
    let temp = vec![0xAA_u8; data.len()];
    let (row, local, engine) = run_live_download(&env, data.len() as u64, Some(&temp));
    assert_engine(&engine, "(not reachable on russh)", "sftp_range_parallel");
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(local.as_deref().map(sha256), Some(sha256(&temp)), "the pre-made temp must be what was finalized");
    assert!(warning(&row).contains("this connection runs no commands"), "warning: {:?}", row.error);
}

#[test]
fn range_parallel_upload_mismatch_leaves_existing_remote_file_untouched() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    let env = live(&["--hash-mode", "wrong"], true, true);
    let data = payload((SEGMENT + 64 * 1024) as usize); // two segments, so two streams
    let (row, remote, engine) = run_live_upload(&env, &data, None);
    assert_engine(&engine, "(not reachable on russh)", "sftp_range_parallel");
    assert_eq!(row.status, "permanently_failed", "error: {:?}", row.error);
    assert!(warning(&row).contains("mismatch"), "error: {:?}", row.error);
    assert_eq!(remote, b"previous remote version");
}

#[test]
fn range_parallel_upload_resume_with_all_segments_done_hashes_temp_before_rename() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    let env = live(&[], true, true);
    let data = payload((SEGMENT + 64 * 1024) as usize);
    // A full-size remote temp with wrong bytes: the real remote hash must catch it before the rename.
    let bad_temp = vec![0x55_u8; data.len()];
    let (row, remote, engine) = run_live_upload(&env, &data, Some(&bad_temp));
    assert_engine(&engine, "(not reachable on russh)", "sftp_range_parallel");
    assert_eq!(row.status, "permanently_failed", "error: {:?}", row.error);
    assert!(warning(&row).contains("mismatch"), "error: {:?}", row.error);
    assert_eq!(remote, b"previous remote version");
}

#[test]
fn single_stream_download_fallback_detects_mismatch() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("russh");
    // russh and then the legacy ssh2 pipeline each get SSH_FX_OP_UNSUPPORTED -> final single-stream.
    let flags = ["--fail-read-unsupported-after-bytes", "1", "--fail-read-unsupported-times", "2", "--hash-mode", "wrong"];
    let env = live(&flags, true, false);
    let data = payload(256 * 1024);
    fs::write(env.root.join("file.bin"), &data).unwrap();
    let (row, local, engine) = run_live_download(&env, data.len() as u64, None);
    assert_eq!(engine.mode.as_deref(), Some("sftp_single"), "{engine:?}");
    assert_eq!(engine.russh_fallbacks, 1, "{engine:?}");
    assert_eq!(row.status, "permanently_failed", "error: {:?}", row.error);
    assert!(warning(&row).contains("mismatch"), "error: {:?}", row.error);
    assert!(local.is_none());
}

#[test]
fn download_bandwidth_limit_slows_the_default_engine() {
    // cargo test shares FIRESEND_SSH_ENGINE across threads; the lock keeps an ssh2-pinned test from flipping it.
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    state.default_transfer_settings.lock().unwrap().download_bandwidth_limit_kbps = Some(512);
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    let data = payload(1024 * 1024);
    fs::write(root.join("file.bin"), &data).unwrap();
    let server = start_server(&root, &[]);
    let profile_id = format!("prof_limit_dl_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, true, false);

    let local_dir = tmp.path().join("dl");
    fs::create_dir_all(&local_dir).unwrap();
    let final_path = local_dir.join("file.bin");
    let item = item(&profile_id, "down", "file.bin", &final_path.to_string_lossy(), data.len() as u64);
    let id = item.id.clone();
    app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None).unwrap();
    let observer = Arc::new(MockTransferObserver::new());
    let started = Instant::now();
    run_download(observer.clone(), state.clone(), item, profile_id, local_dir.to_string_lossy().to_string());
    wait_idle(&state);
    let elapsed = started.elapsed();

    assert_eq!(stored(&state, &id).status, "completed");
    assert_eq!(fs::read(&final_path).unwrap(), data);
    assert_engine(&engine_that_ran(&observer, &state), "russh_sftp_pipelined", "exec_stream");
    // 1 MiB at 512 KiB/s is 2 s; the token bucket lets the first 128 KiB through at once.
    assert!(elapsed >= Duration::from_millis(1700), "limit not applied: 1 MiB took {elapsed:?}");
}

#[test]
fn upload_bandwidth_limit_slows_the_default_engine() {
    // cargo test shares FIRESEND_SSH_ENGINE across threads; the lock keeps an ssh2-pinned test from flipping it.
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    state.default_transfer_settings.lock().unwrap().upload_bandwidth_limit_kbps = Some(512);
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    let data = payload(1024 * 1024);
    let local_file = tmp.path().join("file.bin");
    fs::write(&local_file, &data).unwrap();
    let server = start_server(&root, &[]);
    let profile_id = format!("prof_limit_up_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, true, false);

    let mut item = item(&profile_id, "up", "file.bin", &local_file.to_string_lossy(), data.len() as u64);
    let remote_temp = format!("file.bin.firesend-uploading-{}", item.id);
    item.remote_temp_path = Some(remote_temp.clone());
    let id = item.id.clone();
    app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, Some(&remote_temp)).unwrap();
    let observer = Arc::new(MockTransferObserver::new());
    let started = Instant::now();
    run_upload(observer.clone(), state.clone(), item, profile_id);
    wait_idle(&state);
    let elapsed = started.elapsed();

    assert_eq!(stored(&state, &id).status, "completed");
    assert_eq!(fs::read(root.join("file.bin")).unwrap(), data);
    assert_engine(&engine_that_ran(&observer, &state), "russh_sftp_single", "sftp_single");
    // 1 MiB at 512 KiB/s is 2 s; the token bucket lets the first 128 KiB through at once.
    assert!(elapsed >= Duration::from_millis(1700), "limit not applied: 1 MiB took {elapsed:?}");
}

/// Waits until nothing is queued or running (a folder marker included) and no engine thread is left.
fn settle_queue(state: &Arc<AppState>) -> Vec<TransferListItem> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let rows = app_db::list_transfers(&state.db_path).unwrap();
        let busy = rows
            .iter()
            .any(|row| !matches!(row.status.as_str(), "completed" | "permanently_failed" | "cancelled" | "paused"));
        if !busy && state.active_transfer_count.load(Ordering::SeqCst) == 0 {
            return rows;
        }
        assert!(Instant::now() < deadline, "queue did not settle: {rows:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// (name, bytes) of every file in `dir`, sorted by name.
fn files_in(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| (path.file_name().unwrap().to_string_lossy().into_owned(), fs::read(&path).unwrap()))
        .collect();
    files.sort();
    files
}

const USERS_FILE: &[u8] = b"the user's own file";

/// Downloads `/file.bin` (256 KiB) with the queue's own enqueue into a folder that already holds a `file.bin`, with
/// the app-wide "When target file already exists on local disk" set to `policy` and none given by the request
/// (as the file browser queues). Returns the local folder's files and the remote bytes.
fn download_onto_existing(policy: Option<&str>) -> (Vec<(String, Vec<u8>)>, Vec<u8>) {
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    state.default_transfer_settings.lock().unwrap().download_conflict_policy = policy.map(str::to_string);
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    let data = payload(256 * 1024);
    fs::write(root.join("file.bin"), &data).unwrap();
    let server = start_server(&root, &[]);
    let profile_id = format!("prof_conflict_dl_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, true, false);
    let local_dir = tmp.path().join("dl");
    fs::create_dir_all(&local_dir).unwrap();
    fs::write(local_dir.join("file.bin"), USERS_FILE).unwrap();

    let response = enqueue_download_batch(
        Arc::new(MockTransferObserver::new()),
        state.clone(),
        DownloadBatchRequest {
            remote_paths: vec!["/file.bin".into()],
            local_dir: local_dir.to_string_lossy().into_owned(),
            conflict_policy: None,
            files_only: None,
            relative_paths: None,
        },
    );
    assert!(response.ok, "enqueue: {:?}", response.error);
    let rows = settle_queue(&state);
    assert!(rows.iter().all(|row| row.status == "completed"), "{rows:?}");
    (files_in(&local_dir), data)
}

#[test]
fn download_conflict_policy_skip_leaves_the_local_file_untouched() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (files, _) = download_onto_existing(Some("skip"));
    assert_eq!(files, vec![("file.bin".to_string(), USERS_FILE.to_vec())]);
}

#[test]
fn download_conflict_policy_rename_adds_a_second_file() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (files, data) = download_onto_existing(Some("rename"));
    assert_eq!(files.len(), 2, "{:?}", files.iter().map(|f| &f.0).collect::<Vec<_>>());
    assert!(files.contains(&("file.bin".to_string(), USERS_FILE.to_vec())), "the user's file is kept");
    assert!(files.iter().any(|(name, bytes)| name != "file.bin" && *bytes == data), "the download is beside it");
}

#[test]
fn download_without_conflict_policy_replaces_the_local_file() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (files, data) = download_onto_existing(None);
    assert_eq!(files, vec![("file.bin".to_string(), data)]);
}

/// Uploads the local folder `batch` (holding `file.bin`, 256 KiB) with the queue's own enqueue onto a server where
/// `/batch/file.bin` already exists, with the app-wide "When target file already exists on remote server" set to
/// `policy` and none given by the request. Returns the remote folder's files and the local bytes.
/// (A folder since round 24; the single-file cases are `single_file_upload_conflict_policy_*`, round 31.)
fn upload_onto_existing(policy: Option<&str>) -> (Vec<(String, Vec<u8>)>, Vec<u8>) {
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    state.default_transfer_settings.lock().unwrap().upload_conflict_policy = policy.map(str::to_string);
    let root = tmp.path().join("server_root");
    fs::create_dir_all(root.join("batch")).unwrap();
    fs::write(root.join("batch").join("file.bin"), USERS_FILE).unwrap();
    let data = payload(256 * 1024);
    let local_folder = tmp.path().join("local").join("batch");
    fs::create_dir_all(&local_folder).unwrap();
    fs::write(local_folder.join("file.bin"), &data).unwrap();
    let server = start_server(&root, &[]);
    let profile_id = format!("prof_conflict_up_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, true, false);

    let response = enqueue_uploads(
        Arc::new(MockTransferObserver::new()),
        state.clone(),
        UploadRequest {
            local_paths: vec![local_folder.to_string_lossy().into_owned()],
            remote_dir: "/".into(),
            conflict_policy: None,
            relative_paths: None,
        },
    );
    assert!(response.ok, "enqueue: {:?}", response.error);
    let rows = settle_queue(&state);
    assert!(rows.iter().all(|row| row.status == "completed"), "{rows:?}");
    (files_in(&root.join("batch")), data)
}

#[test]
fn upload_conflict_policy_skip_leaves_the_remote_file_untouched() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (files, _) = upload_onto_existing(Some("skip"));
    assert_eq!(files, vec![("file.bin".to_string(), USERS_FILE.to_vec())]);
}

#[test]
fn upload_conflict_policy_rename_adds_a_second_file() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (files, data) = upload_onto_existing(Some("rename"));
    assert_eq!(files.len(), 2, "{:?}", files.iter().map(|f| &f.0).collect::<Vec<_>>());
    assert!(files.contains(&("file.bin".to_string(), USERS_FILE.to_vec())), "the remote file is kept");
    assert!(files.iter().any(|(name, bytes)| name != "file.bin" && *bytes == data), "the upload is beside it");
}

#[test]
fn upload_without_conflict_policy_replaces_the_remote_file() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (files, data) = upload_onto_existing(None);
    assert_eq!(files, vec![("file.bin".to_string(), data)]);
}

/// (name, SHA-256) of each file, for the round 31 conflict-policy checks.
fn hashed(files: &[(String, Vec<u8>)]) -> Vec<(String, String)> {
    files.iter().map(|(name, bytes)| (name.clone(), sha256(bytes))).collect()
}

/// Round 31, item 1: one selected file (the file browser's upload and drag-drop both queue it this way) uploaded with
/// the queue's own enqueue onto a server where `/file.bin` already exists, with the app-wide "When target file already
/// exists on remote server" set to `policy` and none given by the request. Returns the server root's files and the
/// local bytes.
fn upload_file_onto_existing(policy: Option<&str>) -> (Vec<(String, Vec<u8>)>, Vec<u8>) {
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    state.default_transfer_settings.lock().unwrap().upload_conflict_policy = policy.map(str::to_string);
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("file.bin"), USERS_FILE).unwrap();
    let data = payload(256 * 1024);
    let local_file = tmp.path().join("local").join("file.bin");
    fs::create_dir_all(local_file.parent().unwrap()).unwrap();
    fs::write(&local_file, &data).unwrap();
    let server = start_server(&root, &[]);
    let profile_id = format!("prof_conflict_file_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, true, false);

    let response = enqueue_uploads(
        Arc::new(MockTransferObserver::new()),
        state.clone(),
        UploadRequest {
            local_paths: vec![local_file.to_string_lossy().into_owned()],
            remote_dir: "/".into(),
            conflict_policy: None,
            relative_paths: None,
        },
    );
    assert!(response.ok, "enqueue: {:?}", response.error);
    let rows = settle_queue(&state);
    assert!(rows.iter().all(|row| row.status == "completed"), "{rows:?}");
    (files_in(&root), data)
}

#[test]
fn single_file_upload_conflict_policy_skip_leaves_the_remote_file_untouched() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (files, _) = upload_file_onto_existing(Some("skip"));
    assert_eq!(hashed(&files), vec![("file.bin".to_string(), sha256(USERS_FILE))]);
}

#[test]
fn single_file_upload_conflict_policy_rename_adds_a_second_file() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (files, data) = upload_file_onto_existing(Some("rename"));
    assert_eq!(
        hashed(&files),
        vec![("file (1).bin".to_string(), sha256(&data)), ("file.bin".to_string(), sha256(USERS_FILE))],
        "the remote file is kept and the upload is beside it"
    );
}

#[test]
fn single_file_upload_conflict_policy_overwrite_replaces_the_remote_file() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (files, data) = upload_file_onto_existing(Some("overwrite"));
    assert_eq!(hashed(&files), vec![("file.bin".to_string(), sha256(&data))]);
}

/// Round 31, item 1, a target that appears after the queue's check: the upload is stored as the queue stores one
/// queued under `policy` while `/file.bin` is absent, then `/file.bin` appears before the engine runs, so only the
/// engine's finalize can keep it. Returns (row, server root's files, local bytes, engine).
fn upload_onto_late_target(policy: &str, multistream: bool, size: usize) -> (TransferListItem, Vec<(String, Vec<u8>)>, Vec<u8>, Ran) {
    let env = live(&[], true, multistream);
    let data = payload(size);
    let local_file = env.root.parent().unwrap().join("upload.bin");
    fs::write(&local_file, &data).unwrap();
    let mut item = item(&env.profile_id, "up", "file.bin", &local_file.to_string_lossy(), data.len() as u64);
    item.remote_path = "/file.bin".into();
    item.remote_temp_path = Some(format!("/file.bin.firesend-uploading-{}", item.id));
    app_db::upsert_queued_transfers(&env.state.db_path, &env.profile_id, std::slice::from_ref(&item), None, Some(policy), false)
        .unwrap();
    fs::write(env.root.join("file.bin"), USERS_FILE).unwrap();
    let observer = Arc::new(MockTransferObserver::new());
    run_upload(observer.clone(), env.state.clone(), item.clone(), env.profile_id.clone());
    wait_idle(&env.state);
    let row = stored(&env.state, &item.id);
    let listed = |rows: Vec<TransferListItem>| rows.iter().any(|t| t.id == item.id);
    assert!(listed(app_db::list_completed_transfers(&env.state.db_path).unwrap()), "in the history: {}", row.status);
    assert!(!listed(app_db::list_active_transfers(&env.state.db_path).unwrap()), "not active: {}", row.status);
    (row, files_in(&env.root), data, engine_that_ran(&observer, &env.state))
}

/// Skip, then Rename, with a target that appeared late, on the engine `on_ssh2` / `on_russh` names.
fn assert_late_target_is_kept(multistream: bool, size: usize, on_russh: &str, on_ssh2: &str) {
    let (row, files, _, engine) = upload_onto_late_target("skip", multistream, size);
    assert_engine(&engine, on_russh, on_ssh2);
    // Round 39 item 8: its own end status (listed with the finished transfers, never as active: checked in
    // upload_onto_late_target).
    assert_eq!(row.status, "skipped", "error: {:?}", row.error);
    assert!(warning(&row).starts_with("Skipped: /file.bin already exists"), "error: {:?}", row.error);
    assert_eq!(hashed(&files), vec![("file.bin".to_string(), sha256(USERS_FILE))], "no temp left, the file kept");

    let (row, files, data, engine) = upload_onto_late_target("rename", multistream, size);
    assert_engine(&engine, on_russh, on_ssh2);
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(row.remote_path, "/file (1).bin");
    assert_eq!(
        hashed(&files),
        vec![("file (1).bin".to_string(), sha256(&data)), ("file.bin".to_string(), sha256(USERS_FILE))]
    );
}

#[test]
fn russh_upload_keeps_a_target_that_appeared_after_the_skip_or_rename_check() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("russh");
    assert_late_target_is_kept(false, 256 * 1024, "russh_sftp_single", "sftp_single");
}

#[test]
fn ssh2_upload_keeps_a_target_that_appeared_after_the_skip_or_rename_check() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    assert_late_target_is_kept(false, 256 * 1024, "russh_sftp_single", "sftp_single");
}

#[test]
fn range_parallel_upload_keeps_a_target_that_appeared_after_the_skip_or_rename_check() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    assert_late_target_is_kept(true, (SEGMENT + 64 * 1024) as usize, "(not reachable on russh)", "sftp_range_parallel");
}

/// Round 31, item 3a: a russh upload fails part-way with a recoverable error and falls back to ssh2 in the same
/// attempt (a dropped connection that russh notices at once takes this path; on this fixture a drop shows as a stall,
/// which the watchdog path already resumes). Here the server refuses the last write (16 x 248 KiB confirmed): the
/// confirmed bytes hash like the local file's, so the temp is kept and ssh2 resumes there instead of writing from 0.
/// (A refused write in the middle leaves a hole: `tests/russh_switchover_fallback.rs` checks that it restarts at 0.)
#[test]
fn upload_after_a_failed_russh_write_resumes_on_the_ssh2_fallback() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("russh");
    let confirmed = 16 * 248 * 1024;
    let env = live(&["--fail-write-unsupported-after-bytes", &confirmed.to_string()], true, false);
    let data = payload(4 * 1024 * 1024);
    let local_file = env.root.parent().unwrap().join("upload.bin");
    fs::write(&local_file, &data).unwrap();
    let mut item = item(&env.profile_id, "up", "file.bin", &local_file.to_string_lossy(), data.len() as u64);
    item.remote_path = "/file.bin".into();
    let remote_temp = format!("/file.bin.firesend-uploading-{}", item.id);
    item.remote_temp_path = Some(remote_temp.clone());
    app_db::upsert_transfer(&env.state.db_path, &env.profile_id, &item, None, Some(&remote_temp)).unwrap();
    let observer = Arc::new(MockTransferObserver::new());
    run_upload(observer.clone(), env.state.clone(), item.clone(), env.profile_id.clone());
    wait_idle(&env.state);

    let row = stored(&env.state, &item.id);
    assert_eq!(row.status, "completed", "error: {:?}", row.error);
    assert_eq!(fs::read(env.root.join("file.bin")).map(|b| sha256(&b)).ok(), Some(sha256(&data)));
    let trail: Vec<_> = observer
        .events()
        .into_iter()
        .filter_map(|event| match event {
            TransferEvent::StateChanged(i) | TransferEvent::Completed(i) | TransferEvent::Error(i) => {
                Some((i.status, i.transport_mode, i.done, i.attempts, i.error))
            }
            _ => None,
        })
        .collect();
    assert_eq!(env.state.russh_fallback_count.load(Ordering::SeqCst), 1, "the failure must hit the russh engine: {trail:?}");
    // The ssh2 engine reports the offset it starts writing at with its first state event.
    let ssh2_start = observer.events().into_iter().find_map(|event| match event {
        TransferEvent::StateChanged(item) if item.transport_mode.as_deref() == Some("sftp_single") => Some(item.done),
        _ => None,
    });
    assert_eq!(ssh2_start, Some(confirmed as u64), "the ssh2 fallback must resume at the confirmed bytes");
}

/// Round 31, item 3b: the server stalls a russh download after ~3 MB; the bytes received meanwhile reach the part
/// file within seconds (before: they sat in the 4 MiB write buffer, so a process killed in the stall left 0 bytes).
/// A new run over that part file (what a killed process leaves) starts at its length, and both runs give the file.
#[test]
fn stalled_download_puts_received_bytes_on_disk_and_a_new_run_resumes_from_them() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("russh");
    let env = live(&["--stall-after-bytes", "3000000", "--stall-secs", "8"], true, false);
    let data = payload(6 * 1024 * 1024);
    fs::write(env.root.join("file.bin"), &data).unwrap();
    let dl = env.root.parent().unwrap().join("dl");
    fs::create_dir_all(&dl).unwrap();
    let final_path = dl.join("file.bin");
    let final_str = final_path.to_string_lossy().to_string();
    let temp = format!("{final_str}.firesend-part-run");
    let meta = firesend_desktop::transfer::sidecar_meta_path(&temp);
    let download = |observer: &Arc<MockTransferObserver>| {
        let mut row = item(&env.profile_id, "down", "file.bin", &final_str, data.len() as u64);
        row.remote_path = "/file.bin".into();
        row.local_temp_path = Some(temp.clone());
        app_db::upsert_transfer(&env.state.db_path, &env.profile_id, &row, Some(&temp), None).unwrap();
        run_download(observer.clone(), env.state.clone(), row.clone(), env.profile_id.clone(), dl.to_string_lossy().to_string());
        row.id
    };
    // The part file's length through an open handle (Windows updates the folder entry only when the writer closes).
    let on_disk = || fs::File::open(&temp).and_then(|f| f.metadata()).map_or(0, |m| m.len());

    let first = download(&Arc::new(MockTransferObserver::new()));
    let deadline = Instant::now() + Duration::from_secs(6);
    while on_disk() < 2_000_000 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let kept = on_disk();
    assert!(kept >= 2_000_000, "during the stall the part file held {kept} bytes");
    // What a process killed now leaves behind.
    let killed_part = fs::read(&temp).unwrap();
    let killed_meta = fs::read(&meta).unwrap();
    wait_idle(&env.state);
    assert_eq!(stored(&env.state, &first).status, "completed");
    assert_eq!(fs::read(&final_path).map(|b| sha256(&b)).ok(), Some(sha256(&data)));

    fs::remove_file(&final_path).unwrap();
    fs::write(&temp, &killed_part).unwrap();
    fs::write(&meta, &killed_meta).unwrap();
    let observer = Arc::new(MockTransferObserver::new());
    let second = download(&observer);
    wait_idle(&env.state);
    assert_eq!(stored(&env.state, &second).status, "completed");
    assert_eq!(fs::read(&final_path).map(|b| sha256(&b)).ok(), Some(sha256(&data)));
    let start = observer.events().into_iter().find_map(|event| match event {
        TransferEvent::StateChanged(item) if item.transport_mode.as_deref() == Some("russh_sftp_pipelined") => Some(item.done),
        _ => None,
    });
    assert_eq!(start, Some(killed_part.len() as u64), "the new run must start at the part file's length");
}

/// Known defect 3: a server that offers keyboard-interactive instead of password auth used to fail on russh and fall
/// back to ssh2; the download must now complete on russh itself.
#[test]
fn keyboard_interactive_only_server_downloads_on_russh_without_fallback() {
    // Same race as the bandwidth tests: assert_engine reads the process-wide FIRESEND_SSH_ENGINE.
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (row, local, data, engine) = download_with(&["--kbdint-only"], true);
    assert_eq!(row.status, "completed", "{row:?}");
    assert_eq!(local.as_deref(), Some(data.as_slice()));
    assert_engine(&engine, "russh_sftp_pipelined", "exec_stream");
}

/// With no password or key, russh goes on to the SSH agent instead of stopping after 'none'.
#[test]
fn russh_without_credentials_tries_the_ssh_agent() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    let server = start_server(&root, &[]);
    let db = tmp.path().join("agent.db");
    app_db::init(&db).unwrap();
    // Unknown host keys are refused before auth (B3), so trust the fixture first or the error is HOST_KEY_UNKNOWN.
    common::trust_test_server(&db, "127.0.0.1", server.port);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let err = rt
        .block_on(firesend_desktop::russh_client::open_russh_session_raw_verified(
            "127.0.0.1", server.port, "user", None, None, None, &db, None,
        ))
        .err()
        .expect("the test server accepts no agent key");
    // Either no agent runs here, or it holds no key this server accepts; both prove the agent was tried.
    assert!(err.to_string().contains("agent"), "{err}");
}

/// The UI contract for an untrusted host: the error string is exactly the HOST_KEY_UNKNOWN JSON (desktopClient parses
/// it into {code, details} and offers "Trust key and retry"); no prefix, no wrapping.
fn assert_host_key_unknown(err: Option<&str>, port: u16) {
    let err = err.expect("a host with no trusted key must be refused");
    let details: serde_json::Value = serde_json::from_str(err).unwrap_or_else(|_| panic!("not a bare JSON error: {err}"));
    assert_eq!(details["code"], "HOST_KEY_UNKNOWN", "{err}");
    assert_eq!(details["host"], app_db::canonical_host_key_id("127.0.0.1", port), "{err}");
    assert!(details["receivedFingerprint"].as_str().is_some_and(|fp| !fp.is_empty()), "{err}");
}

/// A profile for the fixture with a pooled password, but whose host key was never trusted.
fn untrusted_profile(state: &Arc<AppState>, port: u16, proxy_jump: Option<String>) -> ProfileInput {
    let profile_id = format!("prof_untrusted_{}", Uuid::new_v4().simple());
    let profile = ProfileInput {
        id: Some(profile_id.clone()),
        name: profile_id.clone(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        transfer_settings: TransferSettings { retry_cap: Some(0), ..TransferSettings::default() },
        protocol: Some(Some("sftp".to_string())),
        proxy_jump: Some(proxy_jump),
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).unwrap();
    let record = app_db::list_profiles(&state.db_path).unwrap().into_iter().find(|p| p.id == profile_id).unwrap();
    let password = Arc::new(SecretString::from("pass".to_string()));
    set_ephemeral_secret(&profile_id, Some(Arc::clone(&password)), None, None);
    prime_session_pool(state, &record, Some(password), None, None);
    profile
}

/// Every path a user can hit first with an untrusted host returns the bare HOST_KEY_UNKNOWN JSON, and trusting
/// `details.host` with `receivedFingerprint` (what the UI sends back) lets the next connect through.
#[test]
fn host_key_unknown_reaches_the_ui_unwrapped_and_trusting_it_lets_the_next_connect_in() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    let _forget = firesend_desktop::test_dir::ForgetProfiles(state.db_path.clone());
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    let data = payload(64 * 1024);
    fs::write(root.join("file.bin"), &data).unwrap();
    let server = start_server(&root, &[]);
    let port = server.port;
    let test_input = |profile_id: Option<&str>| -> ConnectionTestInput {
        serde_json::from_value(serde_json::json!({
            "profileId": profile_id, "host": "127.0.0.1", "port": port, "username": "user", "password": "pass",
        }))
        .unwrap()
    };

    // 1. Connection test, direct (ssh2).
    let direct = ssh::connection_test(&state.db_path, test_input(None));
    assert_host_key_unknown(direct.error.as_deref(), port);

    // 2. Connection test through a ProxyJump (russh); the first hop is the fixture itself.
    let jump = untrusted_profile(&state, port, Some(format!("user@127.0.0.1:{port}")));
    let jumped = ssh::connection_test(&state.db_path, test_input(jump.id.as_deref()));
    assert_host_key_unknown(jumped.error.as_deref(), port);

    // 3. Connection open (ssh2 primary session).
    let profile = untrusted_profile(&state, port, None);
    let profile_id = profile.id.clone().unwrap();
    let open_input: ConnectionOpenInput = serde_json::from_value(serde_json::json!({
        "profile": serde_json::to_value(&profile).unwrap(), "secret": { "password": "pass" }, "fingerprint": null,
    }))
    .unwrap();
    let opened = ssh::connection_open(&state, open_input);
    assert_host_key_unknown(opened.error.as_deref(), port);

    // 4. The russh pool (browse and transfers open their SFTP channels through it).
    let pooled = firesend_desktop::russh_client::with_russh_transfer_sftp_sync(&state, &profile_id, |_stream| async { Ok(()) });
    assert_host_key_unknown(pooled.err().as_deref(), port);

    // 5. A transfer row.
    let local_dir = tmp.path().join("dl");
    fs::create_dir_all(&local_dir).unwrap();
    let final_path = local_dir.join("file.bin");
    let row = item(&profile_id, "down", "file.bin", &final_path.to_string_lossy(), data.len() as u64);
    let id = row.id.clone();
    app_db::upsert_transfer(&state.db_path, &profile_id, &row, None, None).unwrap();
    run_download(Arc::new(MockTransferObserver::new()), state.clone(), row, profile_id.clone(), local_dir.to_string_lossy().to_string());
    wait_idle(&state);
    assert_host_key_unknown(stored(&state, &id).error.as_deref(), port);
    assert_eq!(app_db::get_host_key(&state.db_path, &app_db::canonical_host_key_id("127.0.0.1", port)).unwrap(), None);

    // Round trip: trust exactly what the error carried, then every path connects.
    let details: serde_json::Value = serde_json::from_str(direct.error.as_deref().unwrap()).unwrap();
    let trusted = ssh::trust_host_key(
        &state.db_path,
        &firesend_desktop::models::HostKeyTrustInput {
            host: details["host"].as_str().unwrap().to_string(),
            fingerprint: details["receivedFingerprint"].as_str().unwrap().to_string(),
        },
    );
    assert!(trusted.ok, "{:?}", trusted.error);
    let direct = ssh::connection_test(&state.db_path, test_input(None));
    assert!(direct.ok, "direct test after trust: {:?}", direct.error);
    let jumped = ssh::connection_test(&state.db_path, test_input(jump.id.as_deref()));
    assert!(jumped.ok, "ProxyJump test after trust: {:?}", jumped.error);
    let pooled = firesend_desktop::russh_client::with_russh_transfer_sftp_sync(&state, &profile_id, |_stream| async { Ok(()) });
    assert!(pooled.is_ok(), "pool after trust: {:?}", pooled.err());
    let _ = ssh::delete_profile(&state.db_path, &profile_id);
}

/// R16: the sync diff preview reads the remote file until the 256 KiB cap or EOF, even when the server returns at most
/// 32 KiB per read, and flags a file longer than the cap as truncated.
#[test]
fn sync_diff_preview_reads_past_short_server_reads_and_flags_truncation() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    let root = tmp.path().join("server_root");
    fs::create_dir_all(&root).unwrap();
    let local = tmp.path().join("local");
    fs::create_dir_all(&local).unwrap();
    let text = |len: usize| -> Vec<u8> {
        (0..).flat_map(|i: u32| format!("line {i:06}\n").into_bytes()).take(len).collect()
    };
    let small = text(100 * 1024);
    let large = text(300 * 1024);
    for (name, data) in [("small.txt", &small), ("large.txt", &large)] {
        fs::write(root.join(name), data).unwrap();
        fs::write(local.join(name), data).unwrap();
    }
    fs::write(root.join("locked.txt"), &small).unwrap();
    fs::write(local.join("locked.txt"), &small).unwrap();
    fs::write(local.join("new.txt"), "one\ntwo\n").unwrap();
    let server = start_server(&root, &["--max-read-size", "32768", "--fail-open-matching", "locked"]);
    let profile_id = "prof_diff_preview";
    setup_profile(&state, profile_id, server.port, false, false);
    let preview = |name: &str| {
        let request: firesend_desktop::viewer::SyncPreviewFileDiffRequest = serde_json::from_value(serde_json::json!({
            "profileId": profile_id, "localPath": local.join(name).to_string_lossy(), "remotePath": name,
        }))
        .unwrap();
        tauri::async_runtime::block_on(firesend_desktop::viewer::file_diff_preview(&state, request))
    };

    // Not readable is no empty file: every line showed as deleted.
    assert!(preview("locked.txt").is_err());
    let new_file = preview("new.txt").unwrap();
    assert_eq!((new_file.total_insertions, new_file.total_deletions), (0, 2));

    let small_diff = preview("small.txt").unwrap();
    assert!(!small_diff.is_binary);
    assert_eq!((small_diff.total_insertions, small_diff.total_deletions), (0, 0), "identical 100 KiB files differ");
    assert!(small_diff.lines.iter().all(|l| l.op == "equal"));
    assert!(!small_diff.truncated);

    let large_diff = preview("large.txt").unwrap();
    assert_eq!((large_diff.total_insertions, large_diff.total_deletions), (0, 0));
    assert!(large_diff.truncated, "a file over the 256 KiB cap must be flagged");
}

/// Round 47: neither direction kept file times on the default engine (downloads on none), so the scan after a sync
/// reported every file it had just copied as changed again.
fn assert_synced_files_are_identical_on_the_next_scan() {
    use firesend_desktop::sync_plan::{plan_sync_entries, walk_local_sync, walk_remote_sync, SyncPlanAction, SyncPlanMode};
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    // An unknown size (sync gives none) is not an empty file: this setting must not drop the download.
    state.default_transfer_settings.lock().unwrap().skip_zero_byte_files = Some(true);
    let (root, local) = (tmp.path().join("server_root"), tmp.path().join("local"));
    fs::create_dir_all(root.join("sync")).unwrap();
    fs::create_dir_all(&local).unwrap();
    let old = |path: &Path, secs: u64| {
        fs::write(path, payload(5_000)).unwrap();
        let time = std::time::UNIX_EPOCH + Duration::from_secs(secs);
        fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    };
    old(&local.join("up.bin"), 1_600_000_000);
    old(&root.join("sync/down.bin"), 1_500_000_000);
    old(&root.join("manual.bin"), 1_500_000_000);
    let server = start_server(&root, &[]);
    let profile_id = format!("prof_sync_times_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, true, false);
    let observer = Arc::new(MockTransferObserver::new());
    let up = UploadRequest {
        local_paths: vec![local.join("up.bin").to_string_lossy().into_owned()],
        remote_dir: "/sync".into(),
        conflict_policy: Some("overwrite".into()),
        relative_paths: Some(vec!["up.bin".into()]),
    };
    assert!(enqueue_uploads(observer.clone(), state.clone(), up).ok);
    let request = |remote: &str, dir: &Path, rel: Option<&str>| DownloadBatchRequest {
        remote_paths: vec![remote.into()],
        local_dir: dir.to_string_lossy().into_owned(),
        conflict_policy: Some("overwrite".into()),
        files_only: Some(true),
        relative_paths: rel.map(|r| vec![r.into()]),
    };
    let down = enqueue_sync_downloads(observer.clone(), state.clone(), &profile_id, request("/sync/down.bin", &local, Some("down.bin")), None, vec![None]);
    assert_eq!(down.data.map(|items| items.len()), Some(1), "queued");
    let other = tmp.path().join("other");
    assert!(enqueue_download_batch(observer, state.clone(), request("/manual.bin", &other, None)).ok);
    let rows = settle_queue(&state);
    assert!(rows.len() == 3 && rows.iter().all(|row| row.status == "completed"), "{rows:?}");

    let go = std::sync::atomic::AtomicBool::new(false);
    let here = walk_local_sync(&local, &go, None).unwrap();
    let there = walk_remote_sync(&state, &profile_id, "/sync", &go, None).unwrap();
    let plan = plan_sync_entries(&here, &there, SyncPlanMode::TwoWay, false);
    let changed: Vec<_> = plan.iter().filter(|e| e.action != SyncPlanAction::Identical).collect();
    assert!(plan.len() == 2 && changed.is_empty(), "{changed:?}");
    let manual = fs::metadata(other.join("manual.bin")).unwrap().modified().unwrap();
    assert!(manual.elapsed().unwrap() < Duration::from_secs(300), "a manual download gets the time it was saved");
}

#[test]
fn synced_files_are_identical_on_the_next_scan() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_synced_files_are_identical_on_the_next_scan();
}

#[test]
fn ssh2_synced_files_are_identical_on_the_next_scan() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("ssh2");
    assert_synced_files_are_identical_on_the_next_scan();
}

/// Round 48: the SHA-256 check logged in to the server again for every file (10,000 files, 10,000 logins).
#[test]
fn checksums_run_on_the_open_connection() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = EngineGuard::pin("russh");
    const FILES: usize = 30;
    let tmp = tempdir().unwrap();
    let state = app_state(tmp.path());
    let root = tmp.path().join("server_root");
    fs::create_dir_all(root.join("many")).unwrap();
    for n in 0..FILES {
        fs::write(root.join(format!("many/f{n}.bin")), payload(1000 + n)).unwrap();
    }
    let server = start_server(&root, &[]);
    let profile_id = format!("prof_integrity_one_login_{}", Uuid::new_v4().simple());
    setup_profile(&state, &profile_id, server.port, true, false);
    let dl = tmp.path().join("dl");
    fs::create_dir_all(&dl).unwrap();
    for n in 0..FILES {
        let name = format!("f{n}.bin");
        let mut row = item(&profile_id, "down", &name, &dl.join(&name).to_string_lossy(), (1000 + n) as u64);
        row.remote_path = format!("/many/{name}");
        app_db::upsert_transfer(&state.db_path, &profile_id, &row, None, None).unwrap();
    }
    maybe_start_next(Arc::new(MockTransferObserver::new()), state.clone());
    let rows = settle_queue(&state);
    assert_eq!(rows.len(), FILES);
    assert!(rows.iter().all(|row| row.status == "completed" && row.error.is_none()), "each one verified: {rows:?}");
    // The pool's own connections (up to six, and the main one), not one login per file.
    let logins = server.logins.load(Ordering::SeqCst);
    assert!((1..=7).contains(&logins), "{logins} logins for {FILES} files");

    // The recheck of the whole folder uses it too, and names a file the server no longer has.
    fs::remove_file(root.join("many/f3.bin")).unwrap();
    fs::write(root.join("many/f4.bin"), payload(1005)).unwrap();
    let summary = firesend_desktop::recheck::recheck_directory_integrity(&state, &profile_id, &dl.to_string_lossy(), "/many", false, &Default::default()).unwrap();
    assert_eq!((summary.matched_files, summary.missing_files, summary.mismatched_files), (FILES - 2, 1, 1), "{summary:?}");
    let after = server.logins.load(Ordering::SeqCst);
    assert!(after - logins <= 2, "{} logins for the recheck", after - logins);
}
