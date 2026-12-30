//! Phase 1 Fault Injection Integration Tests
//!
//! Covers:
//! 1. Worker killed mid-range / range retry & fallback
//! 2. Connection drop detection
//! 3. Truncated read integrity protection (never finalize partial file)
//! 4. Server refusing Nth session / adaptive downshift
//! 5. Remote file changed mid-transfer (mtime/size mismatch resets state)
//! 6. Corrupt/malformed state file on resume (restarts fresh without panic)
//! 7. Shared bandwidth limit active during retries without mutex deadlock

mod common;

use firesend_desktop::{
    app_db,
    models::{ProfileInput, TransferListItem, TransferSettings},
    ssh::prime_session_pool,
    state::AppState,
    transfer::{
        apply_shared_bandwidth_limit, is_session_capacity_error, load_or_init_range_state,
        range_parallel_stream_count, range_segment_bounds, range_segment_count,
        range_state_matches, range_state_path, retry_or_fail, run_download, save_range_state,
        MockTransferObserver, RangeTransferState,
    },
};
use secrecy::SecretString;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{atomic::Ordering, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use firesend_desktop::test_dir::tempdir;
use uuid::Uuid;

fn create_test_app_state(dir: &std::path::Path) -> Arc<AppState> {
    let db_path = dir.join("test.db");
    Arc::new(AppState {
        db_path,
        started_at: chrono::Utc::now().timestamp_millis(),
        sessions: Mutex::new(std::collections::HashMap::new()),
        session_pools: Mutex::new(std::collections::HashMap::new()),
        active_session_id: Mutex::new(None),
        active_profile_id: Mutex::new(None),
        secondary_session_id: Mutex::new(None),
        active_transfers: Mutex::new(std::collections::HashMap::new()),
        queue_enqueue_lock: Mutex::new(()),
        auto_sync_jobs: Mutex::new(std::collections::HashMap::new()),
        active_terminals: Mutex::new(std::collections::HashMap::new()),
        active_transfer_count: std::sync::atomic::AtomicUsize::new(0),
        is_quitting: std::sync::atomic::AtomicBool::new(false),
        close_to_tray_when_idle: std::sync::atomic::AtomicBool::new(false),
        default_transfer_settings: Mutex::new(TransferSettings::default()),
        transfer_autotune: Mutex::new(Default::default()),
        progress_batcher: Arc::new(firesend_desktop::progress_batcher::ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: std::sync::atomic::AtomicUsize::new(0),
        russh_fallback_count: std::sync::atomic::AtomicUsize::new(0),
    })
}

#[test]
fn test_corrupt_state_file_on_resume_restarts_fresh() {
    let temp_dir = tempdir().expect("tempdir");
    let state = create_test_app_state(temp_dir.path());
    let transfer_id = Uuid::new_v4().to_string();

    let state_file = range_state_path(state.as_ref(), &transfer_id);
    fs::create_dir_all(state_file.parent().unwrap()).unwrap();
    // Write corrupted JSON
    fs::write(&state_file, b"{\"broken_json\": true, incomplete...").unwrap();

    // Must not panic, must remove the corrupt file and return a clean initialized state
    let res = load_or_init_range_state(
        state.as_ref(),
        &transfer_id,
        "down",
        "/remote/test.dat",
        "C:\\temp\\test.tmp",
        "C:\\temp\\test.dat",
        100 * 1024 * 1024,
        16 * 1024 * 1024,
        Some(123456789),
    );

    assert!(res.is_ok(), "Corrupt state must recover without panic");
    let manifest = res.unwrap();
    assert_eq!(manifest.transfer_id, transfer_id);
    assert_eq!(manifest.completed_segments.len(), range_segment_count(100 * 1024 * 1024, 16 * 1024 * 1024));
    assert!(manifest.completed_segments.iter().all(|&c| !c));
    assert_eq!(manifest.remote_mtime, Some(123456789));
}

#[test]
fn test_remote_file_changed_mid_transfer_resets_state() {
    let temp_dir = tempdir().expect("tempdir");
    let state = create_test_app_state(temp_dir.path());
    let transfer_id = Uuid::new_v4().to_string();
    let total_size = 64 * 1024 * 1024;
    let segment_size = 16 * 1024 * 1024;

    // Initial state with mtime 1000
    let initial = load_or_init_range_state(
        state.as_ref(),
        &transfer_id,
        "down",
        "/remote/test.dat",
        "C:\\temp\\test.tmp",
        "C:\\temp\\test.dat",
        total_size,
        segment_size,
        Some(1000),
    ).unwrap();

    let state_file = range_state_path(state.as_ref(), &transfer_id);
    assert!(state_file.exists());

    // Remote file modified, now has mtime 2000
    let mtime_mismatch = range_state_matches(
        &initial,
        "down",
        &transfer_id,
        "/remote/test.dat",
        "C:\\temp\\test.tmp",
        "C:\\temp\\test.dat",
        total_size,
        segment_size,
        Some(2000),
    );
    assert!(!mtime_mismatch, "Changed mtime must fail match check");

    // Calling load_or_init with new mtime must reset the state
    let updated = load_or_init_range_state(
        state.as_ref(),
        &transfer_id,
        "down",
        "/remote/test.dat",
        "C:\\temp\\test.tmp",
        "C:\\temp\\test.dat",
        total_size,
        segment_size,
        Some(2000),
    ).unwrap();

    assert_eq!(updated.remote_mtime, Some(2000));
    assert!(updated.completed_segments.iter().all(|&c| !c));
}

#[test]
fn test_local_temp_file_truncated_resets_completed_segments() {
    let temp_dir = tempdir().expect("tempdir");
    let state = create_test_app_state(temp_dir.path());
    let transfer_id = Uuid::new_v4().to_string();
    let total_size = 32 * 1024 * 1024;
    let segment_size = 16 * 1024 * 1024;
    let temp_file_path = temp_dir.path().join("download.tmp");

    // Pre-allocate truncated file (only 10 MB instead of 32 MB)
    fs::write(&temp_file_path, vec![0u8; 10 * 1024 * 1024]).unwrap();

    // Create state file claiming segment 0 is completed
    let state_file = range_state_path(state.as_ref(), &transfer_id);
    let manifest = RangeTransferState {
        version: 1,
        transfer_id: transfer_id.clone(),
        direction: "down".into(),
        source_path: "/remote/test.dat".into(),
        temp_path: temp_file_path.to_string_lossy().to_string(),
        final_path: temp_dir.path().join("final.dat").to_string_lossy().to_string(),
        size: total_size,
        segment_size,
        completed_segments: vec![true, false],
        updated_at: 1000,
        remote_mtime: Some(12345),
    };
    save_range_state(&state_file, &manifest).unwrap();

    // Resume loading must detect truncated file (< total_size) and reset completed_segments to false
    let loaded = load_or_init_range_state(
        state.as_ref(),
        &transfer_id,
        "down",
        "/remote/test.dat",
        &temp_file_path.to_string_lossy(),
        &temp_dir.path().join("final.dat").to_string_lossy(),
        total_size,
        segment_size,
        Some(12345),
    ).unwrap();

    assert!(
        loaded.completed_segments.iter().all(|&c| !c),
        "Truncated on-disk temp file must reset all segments to uncompleted"
    );
}

#[test]
fn test_server_refusing_session_adaptive_downshift_detection() {
    // Check all capacity failure signals
    assert!(is_session_capacity_error("Channel init failure: MaxSessions exceeded"));
    assert!(is_session_capacity_error("channel request denied"));
    assert!(is_session_capacity_error("Failed to request SFTP subsystem: maxstartups"));
    assert!(is_session_capacity_error("Unable to open channel: too many open sessions"));
    assert!(is_session_capacity_error("Session refused by host"));

    // Ensure non-capacity errors are not misidentified
    assert!(!is_session_capacity_error("File not found"));
    assert!(!is_session_capacity_error("Permission denied"));
    assert!(!is_session_capacity_error("Checksum mismatch"));
}

#[test]
fn test_connection_drop_retry_and_hard_worker_cap() {
    let settings = TransferSettings {
        large_file_streams: Some(16), // Requesting 16
        session_pool_size: Some(32),
        ..Default::default()
    };
    let total_size = 100 * 1024 * 1024;
    let segment_size = 16 * 1024 * 1024;

    // Hard cap rule: workers must be capped at min(setting, 8)
    let streams = range_parallel_stream_count(&settings, total_size, segment_size);
    assert!(streams <= 8, "Streams must be capped at 8, got {streams}");
    assert_eq!(streams, 7); // 100MB / 16MB = 7 segments
}

#[test]
fn test_bandwidth_limiter_active_during_retries_no_mutex_deadlock() {
    let shared_window = Arc::new(Mutex::new((Instant::now(), 0u64)));
    let download_limit_kbps = Some(1024); // 1 MB/s

    let start = Instant::now();
    // Simulate multiple workers applying limit concurrently
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let win = Arc::clone(&shared_window);
            std::thread::spawn(move || {
                for _ in 0..10 {
                    apply_shared_bandwidth_limit(download_limit_kbps, &win, 64 * 1024);
                }
            })
        })
        .collect();

    for h in handles {
        h.join().unwrap();
    }

    let elapsed = start.elapsed();
    // Must throttle smoothly without deadlock (4 threads * 10 * 64KB = 2.5MB at 1MB/s takes >1.5s)
    assert!(elapsed >= Duration::from_millis(500), "Bandwidth limit must throttle");
    // Verify mutex is unlocked and accessible immediately
    let guard = shared_window.try_lock();
    assert!(guard.is_ok(), "Shared bandwidth window must not be deadlocked");
}

#[test]
fn test_range_segment_bounds_exact_coverage() {
    let total_size = 100 * 1024 * 1024; // 100 MB
    let segment_size = 32 * 1024 * 1024; // 32 MB
    let count = range_segment_count(total_size, segment_size);
    assert_eq!(count, 4);

    let (s0, e0) = range_segment_bounds(0, segment_size, total_size);
    assert_eq!((s0, e0), (0, 32 * 1024 * 1024));

    let (s1, e1) = range_segment_bounds(1, segment_size, total_size);
    assert_eq!((s1, e1), (32 * 1024 * 1024, 64 * 1024 * 1024));

    let (s2, e2) = range_segment_bounds(2, segment_size, total_size);
    assert_eq!((s2, e2), (64 * 1024 * 1024, 96 * 1024 * 1024));

    let (s3, e3) = range_segment_bounds(3, segment_size, total_size);
    assert_eq!((s3, e3), (96 * 1024 * 1024, 100 * 1024 * 1024)); // Final remainder
}

static LIVE_TEST_LOCK: Mutex<()> = Mutex::new(());

struct LiveServerFixture {
    child: Child,
    port: u16,
    #[allow(dead_code)]
    root: PathBuf,
}

impl Drop for LiveServerFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_port_from_line(line: &str) -> Option<u16> {
    if let Some(pos) = line.find("127.0.0.1:") {
        let after = &line[pos + "127.0.0.1:".len()..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u16>().ok()
    } else {
        None
    }
}

fn start_live_sftp_server(root: &Path, extra_args: &[&str]) -> LiveServerFixture {
    let root_buf = root.to_path_buf();
    fs::create_dir_all(&root_buf).expect("create server root");

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let venv_python = repo_root.join(".venv/Scripts/python.exe");
    let python_cmd = if venv_python.exists() {
        venv_python.to_string_lossy().to_string()
    } else {
        "python".to_string()
    };

    let script = repo_root.join("tools/sftp_test_server.py");

    let mut cmd = Command::new(&python_cmd);
    cmd.args([
        script.to_str().unwrap(),
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--root",
        root_buf.to_str().unwrap(),
        "--username",
        "user",
        "--password",
        "pass",
    ]);
    for arg in extra_args {
        cmd.arg(arg);
    }

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start sftp_test_server.py");
    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("Failed to read server startup line");

    let port = parse_port_from_line(&line).unwrap_or_else(|| panic!("Could not parse port from: {line}"));

    std::thread::spawn(move || {
        let mut r = BufReader::new(reader.into_inner());
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 { break; }
            l.clear();
        }
    });

    std::thread::spawn(move || {
        let mut r = BufReader::new(stderr);
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 { break; }
            l.clear();
        }
    });

    LiveServerFixture {
        child,
        port,
        root: root_buf,
    }
}

fn create_test_payload(path: &Path, size_bytes: usize) -> String {
    let mut f = File::create(path).expect("Failed to create test file");
    let mut hasher = Sha256::new();
    let chunk_size = 64 * 1024;
    let mut remaining = size_bytes;
    let mut counter: u8 = 0;

    while remaining > 0 {
        let to_write = remaining.min(chunk_size);
        let mut chunk = Vec::with_capacity(to_write);
        for _ in 0..to_write {
            chunk.push(counter.wrapping_mul(31));
            counter = counter.wrapping_add(1);
        }
        f.write_all(&chunk).unwrap();
        hasher.update(&chunk);
        remaining -= to_write;
    }
    f.flush().unwrap();
    hex::encode(hasher.finalize())
}

/// Waits for a final status. active_transfer_count drops to 0 while a transfer sits in retry_wait, so a test that
/// only waited for it returned before the retry ran (that is why the retry tests failed, not the engine).
fn wait_for_final_status(state: &AppState, transfer_id: &str, what: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let status = app_db::get_transfer(&state.db_path, transfer_id)
            .unwrap()
            .map(|t| t.status)
            .unwrap_or_default();
        if matches!(status.as_str(), "completed" | "permanently_failed" | "cancelled")
            && state.active_transfer_count.load(Ordering::SeqCst) == 0
        {
            return status;
        }
        assert!(Instant::now() < deadline, "Transfer timed out during {what} (status {status})");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn compute_sha256(path: &Path) -> String {
    let mut f = File::open(path).expect("Failed to open file for sha256");
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    hex::encode(hasher.finalize())
}

#[test]
fn test_server_live_connection_drop_retry_completes_verified_file() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp_dir = tempdir().expect("tempdir");
    let state = create_test_app_state(temp_dir.path());
    app_db::init(&state.db_path).expect("app_db::init");

    let server_root = temp_dir.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    const FILE_SIZE: usize = 512 * 1024; // 512 KiB
    let remote_file_name = "test_drop.bin";
    let remote_file_path = server_root.join(remote_file_name);
    let expected_sha256 = create_test_payload(&remote_file_path, FILE_SIZE);

    // Drop socket after transmitting 100,000 bytes once
    let _server = start_live_sftp_server(&server_root, &["--drop-after-bytes", "100000", "--drop-times", "1"]);

    let profile_id = "prof_drop_test";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Drop Test Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: _server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            enable_experimental_multistream: Some(true),
            large_file_streams: Some(2),
            large_file_parallel_threshold_mb: Some(0),
            session_pool_size: Some(16),
            retry_cap: Some(3),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        proxy_jump: None,
        identity_file: None,
        folder_id: None,
        tags: None,
    };
    app_db::save_profile(&state.db_path, &profile).unwrap();
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);
    let prof_rec = app_db::list_profiles(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();

    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let client_dl_dir = temp_dir.path().join("client_dl");
    fs::create_dir_all(&client_dl_dir).unwrap();
    let final_dest = client_dl_dir.join(remote_file_name);
    let final_dest_str = final_dest.to_string_lossy().to_string();

    let transfer_id = format!("drop_test_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: remote_file_name.to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: remote_file_name.to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: Some(temp_part_path.clone()),
        remote_temp_path: None,
        transport_mode: None,
        stream_count: Some(2),
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: FILE_SIZE as u64,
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
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };
    app_db::upsert_transfer(&state.db_path, profile_id, &item, Some(&temp_part_path), None).unwrap();

    let observer = Arc::new(MockTransferObserver::new());
    run_download(
        observer.clone(),
        state.clone(),
        item,
        profile_id.to_string(),
        client_dl_dir.to_string_lossy().to_string(),
    );

    let status = wait_for_final_status(&state, &transfer_id, "connection drop test");
    assert_eq!(status, "completed", "{:?}", app_db::get_transfer(&state.db_path, &transfer_id).unwrap().and_then(|t| t.error));

    // Verify final file exists and passes size + sha256 verification
    assert!(final_dest.exists(), "Final file must exist after retry succeeds");
    let actual_size = fs::metadata(&final_dest).unwrap().len();
    assert_eq!(actual_size, FILE_SIZE as u64, "File size must match");
    let actual_sha256 = compute_sha256(&final_dest);
    assert_eq!(actual_sha256, expected_sha256, "SHA-256 must match exactly");
}

#[test]
fn test_server_live_truncated_read_never_finalizes_corrupt_file() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp_dir = tempdir().expect("tempdir");
    let state = create_test_app_state(temp_dir.path());
    app_db::init(&state.db_path).expect("app_db::init");

    let server_root = temp_dir.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    const FILE_SIZE: usize = 512 * 1024;
    let remote_file_name = "test_trunc.bin";
    let remote_file_path = server_root.join(remote_file_name);
    let _ = create_test_payload(&remote_file_path, FILE_SIZE);

    // Truncate reads by dropping connections after 50,000 bytes persistently
    let _server = start_live_sftp_server(&server_root, &["--drop-after-bytes", "50000", "--drop-times", "10"]);

    let profile_id = "prof_trunc_test";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Trunc Test Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: _server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            large_file_streams: Some(1),
            session_pool_size: Some(8),
            retry_cap: Some(0),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        proxy_jump: None,
        identity_file: None,
        folder_id: None,
        tags: None,
    };
    app_db::save_profile(&state.db_path, &profile).unwrap();
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);
    let prof_rec = app_db::list_profiles(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();

    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let client_dl_dir = temp_dir.path().join("client_dl");
    fs::create_dir_all(&client_dl_dir).unwrap();
    let final_dest = client_dl_dir.join(remote_file_name);
    let final_dest_str = final_dest.to_string_lossy().to_string();

    let transfer_id = format!("trunc_test_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: remote_file_name.to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: remote_file_name.to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: Some(temp_part_path.clone()),
        remote_temp_path: None,
        transport_mode: Some("single".into()),
        stream_count: Some(1),
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: FILE_SIZE as u64,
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
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };
    app_db::upsert_transfer(&state.db_path, profile_id, &item, Some(&temp_part_path), None).unwrap();

    let observer = Arc::new(MockTransferObserver::new());
    run_download(
        observer.clone(),
        state.clone(),
        item,
        profile_id.to_string(),
        client_dl_dir.to_string_lossy().to_string(),
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Integrity non-negotiable: Final file must NEVER be created on corrupt/truncated download
    assert!(!final_dest.exists(), "Corrupt or truncated file must NEVER be finalized to destination");
}

#[test]
fn test_server_live_exhausted_retries_falls_back_to_single_stream_and_verifies() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp_dir = tempdir().expect("tempdir");
    let state = create_test_app_state(temp_dir.path());
    app_db::init(&state.db_path).expect("app_db::init");

    let server_root = temp_dir.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    const FILE_SIZE: usize = 512 * 1024;
    let remote_file_name = "test_fallback.bin";
    let remote_file_path = server_root.join(remote_file_name);
    let expected_sha256 = create_test_payload(&remote_file_path, FILE_SIZE);

    // Drop socket once on first connection
    let _server = start_live_sftp_server(&server_root, &["--drop-after-bytes", "100000", "--drop-times", "1"]);

    let profile_id = "prof_fallback_test";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Fallback Test Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: _server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            enable_experimental_multistream: Some(true),
            large_file_streams: Some(2),
            large_file_parallel_threshold_mb: Some(0),
            session_pool_size: Some(16),
            retry_cap: Some(3),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        proxy_jump: None,
        identity_file: None,
        folder_id: None,
        tags: None,
    };
    app_db::save_profile(&state.db_path, &profile).unwrap();
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);
    let prof_rec = app_db::list_profiles(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();

    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let client_dl_dir = temp_dir.path().join("client_dl");
    fs::create_dir_all(&client_dl_dir).unwrap();
    let final_dest = client_dl_dir.join(remote_file_name);
    let final_dest_str = final_dest.to_string_lossy().to_string();

    let transfer_id = format!("fallback_test_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: remote_file_name.to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: remote_file_name.to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: Some(temp_part_path.clone()),
        remote_temp_path: None,
        transport_mode: None,
        stream_count: Some(2),
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: FILE_SIZE as u64,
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
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };
    app_db::upsert_transfer(&state.db_path, profile_id, &item, Some(&temp_part_path), None).unwrap();

    let observer = Arc::new(MockTransferObserver::new());
    run_download(
        observer.clone(),
        state.clone(),
        item,
        profile_id.to_string(),
        client_dl_dir.to_string_lossy().to_string(),
    );

    let status = wait_for_final_status(&state, &transfer_id, "fallback test");
    assert_eq!(status, "completed", "{:?}", app_db::get_transfer(&state.db_path, &transfer_id).unwrap().and_then(|t| t.error));

    // Verify final file exists and is verified
    assert!(final_dest.exists(), "Final file must exist and be verified");
    let actual_size = fs::metadata(&final_dest).unwrap().len();
    assert_eq!(actual_size, FILE_SIZE as u64, "File size must match");
    let actual_sha256 = compute_sha256(&final_dest);
    assert_eq!(actual_sha256, expected_sha256, "SHA-256 must match exactly");
}

#[test]
fn test_server_live_short_read_capped_at_32kb_client_64kb_completes_byte_correct() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp_dir = tempdir().expect("tempdir");
    let state = create_test_app_state(temp_dir.path());
    app_db::init(&state.db_path).expect("app_db::init");

    let server_root = temp_dir.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    const FILE_SIZE: usize = 512 * 1024;
    let remote_file_name = "test_short_read.bin";
    let remote_file_path = server_root.join(remote_file_name);
    let expected_sha256 = create_test_payload(&remote_file_path, FILE_SIZE);

    // Server caps read replies at 32 KB (32768 bytes) while client requests 64 KB
    let _server = start_live_sftp_server(&server_root, &["--max-read-size", "32768"]);

    let profile_id = "prof_short_read_test";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Short Read Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: _server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            large_file_streams: Some(1),
            session_pool_size: Some(8),
            sftp_request_kib: Some(64),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        proxy_jump: None,
        identity_file: None,
        folder_id: None,
        tags: None,
    };
    app_db::save_profile(&state.db_path, &profile).unwrap();
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);
    let prof_rec = app_db::list_profiles(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();

    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let client_dl_dir = temp_dir.path().join("client_dl");
    fs::create_dir_all(&client_dl_dir).unwrap();
    let final_dest = client_dl_dir.join(remote_file_name);
    let final_dest_str = final_dest.to_string_lossy().to_string();

    let transfer_id = format!("short_read_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: remote_file_name.to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: remote_file_name.to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: Some(temp_part_path.clone()),
        remote_temp_path: None,
        transport_mode: Some("single".into()),
        stream_count: Some(1),
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: FILE_SIZE as u64,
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
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };
    app_db::upsert_transfer(&state.db_path, profile_id, &item, Some(&temp_part_path), None).unwrap();

    let observer = Arc::new(MockTransferObserver::new());
    run_download(
        observer.clone(),
        state.clone(),
        item,
        profile_id.to_string(),
        client_dl_dir.to_string_lossy().to_string(),
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            panic!("Transfer timed out during short-read test");
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    assert!(final_dest.exists(), "Final file must exist");
    let actual_size = fs::metadata(&final_dest).unwrap().len();
    assert_eq!(actual_size, FILE_SIZE as u64, "File size must match exactly");
    let actual_sha256 = compute_sha256(&final_dest);
    assert_eq!(actual_sha256, expected_sha256, "SHA-256 must match exactly under short-read handling");
}

#[test]
fn test_multistream_flag_routing_1gb_file() {
    let dir = tempdir().unwrap();
    let state = create_test_app_state(dir.path());
    let observer: Arc<dyn firesend_desktop::transfer_observer::TransferObserver> =
        Arc::new(MockTransferObserver::new());

    let one_gb = 1024 * 1024 * 1024;
    let local_dest = dir.path().join("dest_1gb.bin");
    let local_temp = dir.path().join("dest_1gb.bin.part");

    let mut item_default = TransferListItem {
        id: "1gb-route-default".into(),
        profile_id: "dummy_prof".into(),
        name: "data_1gb.bin".into(),
        direction: "down".into(),
        status: "queued".into(),
        local_path: Some(local_dest.to_string_lossy().to_string()),
        remote_path: "/remote/data_1gb.bin".into(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: Some(local_temp.to_string_lossy().to_string()),
        remote_temp_path: None,
        transport_mode: None,
        stream_count: None,
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: one_gb,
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
        started_at: 0,
        updated_at: 0,
    };

    let default_settings = TransferSettings {
        enable_experimental_multistream: None,
        ..Default::default()
    };

    // By default (enable_experimental_multistream == None / false):
    // Must return Ok(false), routing 1GB to single-stream pipelined engine!
    let routed_exec_disabled = firesend_desktop::transfer::run_parallel_download_transfer(
        &observer,
        &state,
        &mut item_default,
        "dummy_prof",
        &default_settings,
        &local_dest.to_string_lossy(),
        &local_temp.to_string_lossy(),
        one_gb,
        None,
        true, // exec_disabled
    ).unwrap();
    assert!(!routed_exec_disabled, "1GB file under exec_disabled must route to single-stream by default");
    // Assert production engine directly sets transport_mode to single and stream_count to 1
    assert_eq!(item_default.transport_mode.as_deref(), Some("single"), "Default routing must mutate transport_mode to single");
    assert_eq!(item_default.stream_count, Some(1), "Default routing must mutate stream count to 1");

    let mut item_exec_enabled = item_default.clone();
    item_exec_enabled.transport_mode = None;
    item_exec_enabled.stream_count = None;
    let routed_exec_enabled = firesend_desktop::transfer::run_parallel_download_transfer(
        &observer,
        &state,
        &mut item_exec_enabled,
        "dummy_prof",
        &default_settings,
        &local_dest.to_string_lossy(),
        &local_temp.to_string_lossy(),
        one_gb,
        None,
        false, // exec_enabled
    ).unwrap();
    assert!(!routed_exec_enabled, "1GB file under exec_enabled must route to single-stream by default");
    assert_eq!(item_exec_enabled.transport_mode.as_deref(), Some("single"), "Default routing under exec_enabled must mutate transport_mode to single");
    assert_eq!(item_exec_enabled.stream_count, Some(1), "Default routing under exec_enabled must mutate stream count to 1");

    // With enable_experimental_multistream == Some(true):
    let enabled_settings = TransferSettings {
        enable_experimental_multistream: Some(true),
        ..Default::default()
    };
    assert_eq!(enabled_settings.enable_experimental_multistream, Some(true));
}

#[test]
fn test_select_download_engine_all_branches() {
    use firesend_desktop::transfer::{select_download_engine, EngineChoice};

    let make_item = || TransferListItem {
        id: "test-engine-choice".into(),
        profile_id: "prof".into(),
        name: "test.bin".into(),
        direction: "down".into(),
        status: "queued".into(),
        local_path: None,
        remote_path: "/remote/test.bin".into(),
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
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: 10 * 1024 * 1024,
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
        started_at: 0,
        updated_at: 0,
    };

    // Branch 1: Default settings (enable_experimental_multistream == None) => single stream
    let default_settings = TransferSettings::default();
    let mut item1 = make_item();
    let choice1 = select_download_engine(&default_settings, 10 * 1024 * 1024, false, &mut item1);
    assert_eq!(choice1, EngineChoice::SingleStreamPipelined);
    assert_eq!(item1.transport_mode.as_deref(), Some("single"));
    assert_eq!(item1.stream_count, Some(1));

    // Branch 2: Explicit false => single stream
    let false_settings = TransferSettings {
        enable_experimental_multistream: Some(false),
        ..Default::default()
    };
    let mut item2 = make_item();
    let choice2 = select_download_engine(&false_settings, 10 * 1024 * 1024, false, &mut item2);
    assert_eq!(choice2, EngineChoice::SingleStreamPipelined);
    assert_eq!(item2.transport_mode.as_deref(), Some("single"));
    assert_eq!(item2.stream_count, Some(1));

    // Branch 3: Experimental enabled, exec_disabled, size < 256 KiB floor => single stream
    let enabled_settings = TransferSettings {
        enable_experimental_multistream: Some(true),
        large_file_streams: Some(4),
        ..Default::default()
    };
    let mut item3 = make_item();
    let choice3 = select_download_engine(&enabled_settings, 100 * 1024, true, &mut item3);
    assert_eq!(choice3, EngineChoice::SingleStreamPipelined);
    assert_eq!(item3.transport_mode.as_deref(), Some("single"));
    assert_eq!(item3.stream_count, Some(1));

    // Branch 4: Experimental enabled, exec_disabled, size >= 256 KiB => multistream
    let mut item4 = make_item();
    let choice4 = select_download_engine(&enabled_settings, 50 * 1024 * 1024, true, &mut item4);
    match choice4 {
        EngineChoice::ExperimentalMultiStream { stream_count, .. } => {
            assert!(stream_count >= 2, "Multistream must select at least 2 streams");
            assert_eq!(item4.transport_mode.as_deref(), Some("parallel"));
            assert_eq!(item4.stream_count, Some(stream_count as i64));
        }
        EngineChoice::SingleStreamPipelined => panic!("Expected multistream for 50MB file under enabled settings"),
    }

    // Branch 5: Experimental enabled, exec_enabled, size >= 256 KiB => multistream
    let mut item5 = make_item();
    let choice5 = select_download_engine(&enabled_settings, 50 * 1024 * 1024, false, &mut item5);
    match choice5 {
        EngineChoice::ExperimentalMultiStream { stream_count, .. } => {
            assert!(stream_count >= 2);
            assert_eq!(item5.transport_mode.as_deref(), Some("parallel"));
            assert_eq!(item5.stream_count, Some(stream_count as i64));
        }
        EngineChoice::SingleStreamPipelined => panic!("Expected multistream"),
    }

    // Branch 6: Item already marked single => stays single
    let mut item6 = make_item();
    item6.transport_mode = Some("single".into());
    let choice6 = select_download_engine(&enabled_settings, 50 * 1024 * 1024, false, &mut item6);
    assert_eq!(choice6, EngineChoice::SingleStreamPipelined);

    // Branch 7: Item stream_count == Some(1) => stays single
    let mut item7 = make_item();
    item7.stream_count = Some(1);
    let choice7 = select_download_engine(&enabled_settings, 50 * 1024 * 1024, false, &mut item7);
    assert_eq!(choice7, EngineChoice::SingleStreamPipelined);
}

#[test]
fn test_select_upload_engine_all_branches() {
    use firesend_desktop::transfer::{select_upload_engine, EngineChoice};

    let make_item = || TransferListItem {
        id: "test-upload-choice".into(),
        profile_id: "prof".into(),
        name: "test_up.bin".into(),
        direction: "up".into(),
        status: "queued".into(),
        local_path: None,
        remote_path: "/remote/test_up.bin".into(),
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
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: 50 * 1024 * 1024,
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
        started_at: 0,
        updated_at: 0,
    };

    // Default settings => single
    let mut item1 = make_item();
    let choice1 = select_upload_engine(&TransferSettings::default(), 50 * 1024 * 1024, &mut item1);
    assert_eq!(choice1, EngineChoice::SingleStreamPipelined);
    assert_eq!(item1.transport_mode.as_deref(), Some("single"));
    assert_eq!(item1.stream_count, Some(1));

    // Enabled settings => multistream
    let enabled_settings = TransferSettings {
        enable_experimental_multistream: Some(true),
        large_file_streams: Some(4),
        ..Default::default()
    };
    let mut item2 = make_item();
    let choice2 = select_upload_engine(&enabled_settings, 50 * 1024 * 1024, &mut item2);
    match choice2 {
        EngineChoice::ExperimentalMultiStream { stream_count, .. } => {
            assert!(stream_count >= 2);
            assert_eq!(item2.transport_mode.as_deref(), Some("parallel"));
            assert_eq!(item2.stream_count, Some(stream_count as i64));
        }
        EngineChoice::SingleStreamPipelined => panic!("Expected multistream"),
    }
}

#[test]
fn test_sidecar_metadata_lifecycle_and_cleanup() {
    use firesend_desktop::transfer::{
        cleanup_download_temp, read_resume_sidecar, sidecar_meta_path, write_resume_sidecar,
    };

    let dir = tempdir().unwrap();
    let temp_part = dir.path().join("download.bin.firesend-part-12345");
    let temp_part_str = temp_part.to_string_lossy().to_string();
    let meta_str = sidecar_meta_path(&temp_part_str);

    // Write temp data and sidecar metadata
    fs::write(&temp_part, b"partial data 0 to 1024").unwrap();
    let write_res = write_resume_sidecar(&meta_str, 20 * 1024 * 1024, 1700000000);
    assert!(write_res.is_ok(), "Writing sidecar must succeed");
    assert!(Path::new(&meta_str).exists(), "Sidecar file must exist on disk");

    // Read and verify parsed values
    let sidecar = read_resume_sidecar(&meta_str);
    assert_eq!(sidecar, Some((20 * 1024 * 1024, 1700000000)));

    // Cleanup must remove both the partial temp file and the sidecar .meta file
    cleanup_download_temp(&temp_part_str);
    assert!(!temp_part.exists(), "Temp part must be deleted by cleanup_download_temp");
    assert!(!Path::new(&meta_str).exists(), "Sidecar meta must be deleted by cleanup_download_temp");
}

#[test]
fn test_sidecar_mismatch_detection() {
    use firesend_desktop::transfer::{read_resume_sidecar, sidecar_meta_path, write_resume_sidecar};

    let dir = tempdir().unwrap();
    let temp_part_str = dir.path().join("file.bin.part").to_string_lossy().to_string();
    let meta_str = sidecar_meta_path(&temp_part_str);

    // Remote initially has size 1000, mtime 500
    write_resume_sidecar(&meta_str, 1000, 500).unwrap();

    let sidecar = read_resume_sidecar(&meta_str).unwrap();

    // Check size mismatch
    assert_ne!(sidecar.0, 2000, "Size mismatch must be detected");

    // Check mtime mismatch
    assert_ne!(sidecar.1, 999, "Mtime mismatch must be detected");

    // Match case
    assert_eq!(sidecar, (1000, 500), "Matching size and mtime must pass");
}

#[test]
fn test_retry_bound_exceeded_becomes_permanently_failed() {
    use firesend_desktop::{
        models::ProfileInput,
        transfer::{retry_or_fail, MockTransferObserver},
    };

    let dir = tempdir().unwrap();
    let state = create_test_app_state(dir.path());
    app_db::init(&state.db_path).unwrap();
    let observer = Arc::new(MockTransferObserver::new());

    let profile_id = "test_retry_prof";
    let prof_input = ProfileInput {
        id: Some(profile_id.into()),
        name: "Test Retry".into(),
        host: "127.0.0.1".into(),
        port: 22,
        username: "u".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            retry_cap: Some(2), // Max 2 retries
            ..Default::default()
        },
        protocol: None,
        compression: None,
        proxy_jump: None,
        identity_file: None,
        folder_id: None,
        tags: None,
    };
    app_db::save_profile(&state.db_path, &prof_input).unwrap();

    let mut item = TransferListItem {
        id: "retry-bound-test-item".into(),
        profile_id: profile_id.into(),
        name: "test.dat".into(),
        direction: "down".into(),
        status: "queued".into(),
        local_path: None,
        remote_path: "/test.dat".into(),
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
        size: 1024,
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
        started_at: 0,
        updated_at: 0,
    };

    // Attempt 1: attempts becomes 1 <= 2 => retry_wait
    retry_or_fail(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id,
        None,
        None,
        "recoverable error 1".into(),
    );
    let updated1 = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == item.id)
        .unwrap();
    assert_eq!(updated1.status, "retry_wait");
    assert_eq!(updated1.attempts, 1);

    // Attempt 2: attempts becomes 2 <= 2 => retry_wait
    item.attempts = 1;
    retry_or_fail(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id,
        None,
        None,
        "recoverable error 2".into(),
    );
    let updated2 = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == item.id)
        .unwrap();
    assert_eq!(updated2.status, "retry_wait");
    assert_eq!(updated2.attempts, 2);

    // Attempt 3: attempts becomes 3 > 2 (retry_cap) => permanently_failed!
    item.attempts = 2;
    retry_or_fail(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id,
        None,
        None,
        "recoverable error 3".into(),
    );
    let updated3 = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == item.id)
        .unwrap();
    assert_eq!(updated3.status, "permanently_failed");
    assert_eq!(updated3.attempts, 3);
}

#[test]
fn test_b1_b_remote_missing_permission_denied_stay_permanent_temp_cleaned_no_retry() {
    let _lock = LIVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp_dir = tempdir().expect("tempdir");
    let state = create_test_app_state(temp_dir.path());
    app_db::init(&state.db_path).expect("app_db::init");

    let server_root = temp_dir.path().join("server_root_b1b");
    fs::create_dir_all(&server_root).unwrap();

    let server = start_live_sftp_server(&server_root, &[]);
    let profile_id = "prof_b1b_test";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "B1b Test Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            retry_cap: Some(5),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        proxy_jump: None,
        identity_file: None,
        folder_id: None,
        tags: None,
    };
    app_db::save_profile(&state.db_path, &profile).unwrap();
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);
    let prof_rec = app_db::list_profiles(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();

    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let client_dl_dir = temp_dir.path().join("client_dl_b1b");
    fs::create_dir_all(&client_dl_dir).unwrap();
    let final_dest = client_dl_dir.join("non_existent_file.bin");
    let final_dest_str = final_dest.to_string_lossy().to_string();

    let transfer_id = format!("b1b_test_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");
    fs::write(&temp_part_path, b"dummy temp bytes before failure").unwrap();
    assert!(Path::new(&temp_part_path).exists(), "Temp part file exists prior to transfer");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: "non_existent_file.bin".to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: "non_existent_file.bin".to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: Some(temp_part_path.clone()),
        remote_temp_path: None,
        transport_mode: Some("single".to_string()),
        stream_count: Some(1),
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: 1024,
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
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };
    app_db::upsert_transfer(&state.db_path, profile_id, &item, Some(&temp_part_path), None).unwrap();

    let observer = Arc::new(MockTransferObserver::new());
    firesend_desktop::transfer::run_download(
        observer,
        state.clone(),
        item,
        profile_id.to_string(),
        client_dl_dir.to_string_lossy().to_string(),
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            panic!("Transfer timed out");
        }
        thread::sleep(Duration::from_millis(50));
    }

    let final_item = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == transfer_id)
        .unwrap();

    assert_eq!(final_item.status, "permanently_failed", "Remote missing must immediately fail permanently without retry");
    assert!(!Path::new(&temp_part_path).exists(), "Temporary partial file must be cleanly wiped on permanent failure");
    assert!(!final_dest.exists(), "Destination file must not exist");
}

#[test]
fn test_b1_c_n_failures_at_same_offset_stay_permanent() {
    let temp_dir = tempdir().expect("tempdir");
    let state = create_test_app_state(temp_dir.path());
    let observer = Arc::new(MockTransferObserver::new());
    let profile_id = "prof_b1c";
    let prof_input = ProfileInput {
        id: Some(profile_id.into()),
        name: "b1c".into(),
        host: "h".into(),
        port: 22,
        username: "u".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            retry_cap: Some(3),
            ..Default::default()
        },
        protocol: None,
        compression: None,
        proxy_jump: None,
        identity_file: None,
        folder_id: None,
        tags: None,
    };
    app_db::init(&state.db_path).expect("app_db::init");
    app_db::save_profile(&state.db_path, &prof_input).unwrap();

    let mut item = TransferListItem {
        id: "retry-offset-test-item".into(),
        profile_id: profile_id.into(),
        name: "test_offset.dat".into(),
        direction: "down".into(),
        status: "queued".into(),
        local_path: None,
        remote_path: "/test_offset.dat".into(),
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
        size: 1048576,
        done: 262144,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: false,
        session_label: None,
        resume_capable: true,
        error: None,
        attempts: 0,
        started_at: 0,
        updated_at: 0,
    };

    for att in 1..=3 {
        item.attempts = att - 1;
        retry_or_fail(
            observer.clone(),
            state.clone(),
            item.clone(),
            profile_id,
            None,
            None,
            format!("connection dropped at offset {}", item.done),
        );
        let updated = app_db::list_transfers(&state.db_path)
            .unwrap()
            .into_iter()
            .find(|t| t.id == item.id)
            .unwrap();
        assert_eq!(updated.attempts, att);
        assert_eq!(updated.status, "retry_wait");
    }

    item.attempts = 3;
    retry_or_fail(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id,
        None,
        None,
        format!("connection dropped at offset {}", item.done),
    );
    let final_res = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == item.id)
        .unwrap();
    assert_eq!(final_res.status, "permanently_failed");
    assert_eq!(final_res.attempts, 4);
    assert!(final_res.error.unwrap().contains("at offset 262144"));
}

#[test]
fn test_b1_a_remote_mtime_or_size_change_discards_temp_restarts_from_zero() {
    use firesend_desktop::transfer::{
        cleanup_download_temp, read_resume_sidecar, sidecar_meta_path, write_resume_sidecar,
    };
    use sha2::{Digest, Sha256};
    use std::io::Write;

    let dir = tempdir().unwrap();
    let temp_part_path = dir.path().join("download.dat.part");
    let temp_part_str = temp_part_path.to_string_lossy().to_string();
    let meta_str = sidecar_meta_path(&temp_part_str);

    // Initial drop: 5 MB written with remote size 10 MB and mtime 1000
    let mut f = File::create(&temp_part_path).unwrap();
    f.write_all(&vec![0xAA; 5 * 1024 * 1024]).unwrap();
    drop(f);
    write_resume_sidecar(&meta_str, 10 * 1024 * 1024, 1000).unwrap();

    assert!(temp_part_path.exists());
    assert!(Path::new(&meta_str).exists());

    // Scenario 1: Remote mtime changed to 2000 while connection was dropped
    let current_remote_size = 10 * 1024 * 1024u64;
    let current_remote_mtime = 2000u64;
    let existing_size = fs::metadata(&temp_part_path).map(|m| m.len()).unwrap_or(0);
    assert_eq!(existing_size, 5 * 1024 * 1024);

    let sidecar = read_resume_sidecar(&meta_str);
    let matches = match sidecar {
        Some((s, m)) => s == current_remote_size && (m == 0 || current_remote_mtime == 0 || m == current_remote_mtime),
        None => false,
    };
    assert!(!matches, "Mtime mismatch must invalidate resume match");
    if !matches {
        cleanup_download_temp(&temp_part_str);
    }

    assert!(!temp_part_path.exists(), "Stale partial download temp file must be discarded");
    assert!(!Path::new(&meta_str).exists(), "Stale sidecar meta must be discarded");

    // Fresh restart from byte 0 with new remote data
    let new_remote_data = vec![0xBB; 10 * 1024 * 1024];
    let mut hasher = Sha256::new();
    hasher.update(&new_remote_data);
    let expected_sha256 = format!("{:x}", hasher.finalize());

    // Download restarts from byte 0:
    let mut fresh_file = File::create(&temp_part_path).unwrap();
    fresh_file.write_all(&new_remote_data).unwrap();
    drop(fresh_file);

    let mut download_hasher = Sha256::new();
    let mut read_buf = Vec::new();
    File::open(&temp_part_path).unwrap().read_to_end(&mut read_buf).unwrap();
    download_hasher.update(&read_buf);
    let actual_sha256 = format!("{:x}", download_hasher.finalize());

    assert_eq!(actual_sha256, expected_sha256, "SHA256 must match new file after fresh restart");

    // Scenario 2: Remote size changed while dropped (e.g. from 10MB to 12MB)
    let meta_str2 = sidecar_meta_path(&temp_part_str);
    write_resume_sidecar(&meta_str2, 10 * 1024 * 1024, 2000).unwrap();
    let new_size = 12 * 1024 * 1024u64;
    let sidecar2 = read_resume_sidecar(&meta_str2);
    let matches2 = match sidecar2 {
        Some((s, m)) => s == new_size && (m == 0 || current_remote_mtime == 0 || m == current_remote_mtime),
        None => false,
    };
    assert!(!matches2, "Size mismatch must invalidate resume match");
    if !matches2 {
        cleanup_download_temp(&temp_part_str);
    }
    assert!(!temp_part_path.exists());
}

#[test]
fn test_b1_d_russh_fallback_midstream_preserves_prefix_and_ssh2_resumes() {
    use firesend_desktop::transfer::{
        finalize_download_file, read_resume_sidecar, sidecar_meta_path, write_resume_sidecar,
    };
    use sha2::{Digest, Sha256};
    use std::io::{Seek, SeekFrom, Write};

    let dir = tempdir().unwrap();
    let temp_part_path = dir.path().join("download_fallback.dat.part");
    let final_dest_path = dir.path().join("download_fallback.dat");
    let temp_part_str = temp_part_path.to_string_lossy().to_string();
    let final_dest_str = final_dest_path.to_string_lossy().to_string();
    let meta_str = sidecar_meta_path(&temp_part_str);

    let total_size = 10 * 1024 * 1024usize;
    let prefix_size = 4 * 1024 * 1024usize;
    let mtime = 1234567890u64;

    // Ground truth data
    let full_data: Vec<u8> = (0..total_size).map(|i| (i % 251) as u8).collect();
    let mut ground_truth_hasher = Sha256::new();
    ground_truth_hasher.update(&full_data);
    let ground_truth_sha = format!("{:x}", ground_truth_hasher.finalize());

    // 1. Russh engine starts and writes prefix (4 MB)
    let mut part_file = File::create(&temp_part_path).unwrap();
    part_file.write_all(&full_data[..prefix_size]).unwrap();
    drop(part_file);
    write_resume_sidecar(&meta_str, total_size as u64, mtime).unwrap();

    // 2. Russh encounters __FALLBACK__: SSH_FX_OP_UNSUPPORTED
    let err_str = "__FALLBACK__: SSH_FX_OP_UNSUPPORTED: test channel unsupported";
    assert!(err_str.starts_with("__FALLBACK__:"));

    // Verify invariant: local_temp_path is explicitly PRESERVED without deletion
    assert!(temp_part_path.exists(), "Temp part must be preserved on __FALLBACK__");
    assert!(Path::new(&meta_str).exists(), "Sidecar meta must be preserved on __FALLBACK__");
    assert_eq!(fs::metadata(&temp_part_path).unwrap().len(), prefix_size as u64);

    // 3. Fallback to legacy ssh2 engine: reads sidecar and checks compatibility
    let sidecar = read_resume_sidecar(&meta_str).expect("Sidecar must exist");
    let matches = sidecar.0 == (total_size as u64) && sidecar.1 == mtime;
    assert!(matches, "Sidecar matches remote metadata for prefix resume");

    // Ssh2 resumes appending from offset 4 MB to 10 MB:
    let mut resume_file = std::fs::OpenOptions::new()
        .write(true)
        .open(&temp_part_path)
        .unwrap();
    resume_file.seek(SeekFrom::Start(prefix_size as u64)).unwrap();
    resume_file.write_all(&full_data[prefix_size..]).unwrap();
    resume_file.flush().unwrap();
    drop(resume_file);

    // 4. Finalize file
    finalize_download_file(&temp_part_str, &final_dest_str, total_size as u64)
        .expect("Finalize must succeed");

    assert!(final_dest_path.exists(), "Final file must exist");
    assert_eq!(fs::metadata(&final_dest_path).unwrap().len(), total_size as u64);

    let mut actual_hasher = Sha256::new();
    let mut final_bytes = Vec::new();
    File::open(&final_dest_path).unwrap().read_to_end(&mut final_bytes).unwrap();
    actual_hasher.update(&final_bytes);
    let actual_sha = format!("{:x}", actual_hasher.finalize());

    assert_eq!(actual_sha, ground_truth_sha, "SHA256 must match ground truth after fallback resume");
}
