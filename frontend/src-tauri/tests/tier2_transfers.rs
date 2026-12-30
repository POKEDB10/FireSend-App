//! Tier 2 Real Integration Test Suite.
//!
//! Real socket tests with fault injection running against local asyncssh SFTP test servers.
//!
//! Non-negotiable scenarios:
//! 1. 20MB download, drop socket at 10MB, confirm partial temp file preserved, resume, byte-exact SHA-256 match.
//! 2. 10 concurrent bidirectional relay transfers (5 A->B, 5 B->A), assert zero deadlocks and data integrity.
//! 3. Host-key rotation mid-session, assert reconnection aborts with HOST_KEY_MISMATCH before authentication.
//!
//! Run with:
//!   cargo test --test tier2_transfers -- --nocapture --ignored

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use firesend_desktop::{
    app_db,
    models::{ProfileInput, TransferListItem, TransferSettings},
    progress_batcher::ProgressBatcher,
    ssh::{
        open_fresh_session_for_profile, prime_session_pool, save_profile_secret_json,
        session_fingerprint,
    },
    state::{AppState, TransferAutotuneState},
    transfer::{run_download, run_remote_relay},
    transfer_observer::MockTransferObserver,
};
use secrecy::SecretString;
use sha2::{Digest, Sha256};
use uuid::Uuid;

static TEST_MUTEX: Mutex<()> = Mutex::new(());

struct SftpServerFixture {
    child: Child,
    port: u16,
    port_b: Option<u16>,
    _root: PathBuf,
    _root_b: Option<PathBuf>,
}

impl Drop for SftpServerFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn python_executable() -> PathBuf {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let repo_root = PathBuf::from(manifest).parent().unwrap().parent().unwrap().to_path_buf();
    let venv_python = repo_root.join(".venv/Scripts/python.exe");
    if venv_python.exists() {
        venv_python
    } else {
        PathBuf::from("python")
    }
}

fn start_sftp_server(
    root: &Path,
    drop_after_bytes: usize,
    drop_times: usize,
    rotate_key_after: usize,
) -> SftpServerFixture {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let script = PathBuf::from(manifest)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tools/sftp_test_server.py");

    let mut cmd = Command::new(python_executable());
    cmd.args([
        script.to_str().unwrap(),
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--root",
        root.to_str().unwrap(),
        "--username",
        "user",
        "--password",
        "pass",
    ]);

    if drop_after_bytes > 0 {
        cmd.args(["--drop-after-bytes", &drop_after_bytes.to_string()]);
        cmd.args(["--drop-times", &drop_times.to_string()]);
    }
    if rotate_key_after > 0 {
        cmd.args(["--rotate-key-after", &rotate_key_after.to_string()]);
    }

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start tools/sftp_test_server.py");
    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");
    let mut reader = BufReader::new(stdout);

    let mut line = String::new();
    reader.read_line(&mut line).expect("Failed to read server startup line");

    let port = parse_port_from_line(&line).unwrap_or_else(|| panic!("Could not parse port from: {line}"));

    spawn_pipe_drain(reader.into_inner(), "STDOUT");
    spawn_pipe_drain(stderr, "STDERR");

    SftpServerFixture {
        child,
        port,
        port_b: None,
        _root: root.to_path_buf(),
        _root_b: None,
    }
}

fn start_sftp_server_with_unsupported_read(
    root: &Path,
    fail_read_unsupported_after_bytes: usize,
) -> SftpServerFixture {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let script = PathBuf::from(manifest)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tools/sftp_test_server.py");

    let mut cmd = Command::new(python_executable());
    cmd.args([
        script.to_str().unwrap(),
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--root",
        root.to_str().unwrap(),
        "--username",
        "user",
        "--password",
        "pass",
        "--fail-read-unsupported-after-bytes",
        &fail_read_unsupported_after_bytes.to_string(),
    ]);

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start tools/sftp_test_server.py");
    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");
    let mut reader = BufReader::new(stdout);

    let mut line = String::new();
    reader.read_line(&mut line).expect("Failed to read server startup line");

    let port = parse_port_from_line(&line).unwrap_or_else(|| panic!("Could not parse port from: {line}"));

    spawn_pipe_drain(reader.into_inner(), "STDOUT");
    spawn_pipe_drain(stderr, "STDERR");

    SftpServerFixture {
        child,
        port,
        port_b: None,
        _root: root.to_path_buf(),
        _root_b: None,
    }
}

fn spawn_pipe_drain<R: Read + Send + 'static>(pipe: R, label: &'static str) {
    thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line) {
            if n == 0 {
                break;
            }
            eprint!("[SERVER {label}] {line}");
            line.clear();
        }
    });
}

fn start_dual_sftp_server(root_a: &Path, root_b: &Path) -> SftpServerFixture {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let script = PathBuf::from(manifest)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tools/sftp_test_server.py");

    let mut cmd = Command::new(python_executable());
    cmd.args([
        script.to_str().unwrap(),
        "--dual",
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--root",
        root_a.to_str().unwrap(),
        "--username",
        "user",
        "--password",
        "pass",
        "--host-b",
        "127.0.0.2",
        "--port-b",
        "0",
        "--root-b",
        root_b.to_str().unwrap(),
    ]);

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start dual tools/sftp_test_server.py");
    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");
    let mut reader = BufReader::new(stdout);

    let mut line1 = String::new();
    reader.read_line(&mut line1).expect("Failed to read server A startup line");
    let port_a = parse_port_from_line(&line1).unwrap_or_else(|| panic!("Could not parse port A from: {line1}"));

    let mut line2 = String::new();
    reader.read_line(&mut line2).expect("Failed to read server B startup line");
    let port_b = parse_port_from_line(&line2).unwrap_or_else(|| panic!("Could not parse port B from: {line2}"));

    spawn_pipe_drain(reader.into_inner(), "DUAL_STDOUT");
    spawn_pipe_drain(stderr, "DUAL_STDERR");

    SftpServerFixture {
        child,
        port: port_a,
        port_b: Some(port_b),
        _root: root_a.to_path_buf(),
        _root_b: Some(root_b.to_path_buf()),
    }
}

fn parse_port_from_line(line: &str) -> Option<u16> {
    for prefix in &["127.0.0.1:", "127.0.0.2:"] {
        if let Some(pos) = line.find(prefix) {
            let after = &line[pos + prefix.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            return digits.parse::<u16>().ok();
        }
    }
    None
}

fn create_test_state(test_name: &str) -> (firesend_desktop::test_dir::TestDir, Arc<AppState>, Arc<MockTransferObserver>) {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let db_path = tmp.path().join(format!("{test_name}.sqlite"));
    app_db::init(&db_path).expect("Failed to init SQLite db");

    let observer = Arc::new(MockTransferObserver::new());

    let state = Arc::new(AppState {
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
        active_transfer_count: AtomicUsize::new(0),
        is_quitting: AtomicBool::new(false),
        close_to_tray_when_idle: AtomicBool::new(false),
        default_transfer_settings: Mutex::new(TransferSettings::default()),
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    (tmp, state, observer)
}

fn create_test_file(path: &Path, size_bytes: usize) -> String {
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

fn compute_file_sha256(path: &Path) -> String {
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

// ── Scenario 1: 20MB Download, Drop at 10MB, Resume, SHA-256 Match ─────────────
#[test]
#[ignore = "Tier 2 live integration test (real sockets and fault injection)"]
fn test_tier2_20mb_download_drop_at_10mb_resume_sha256_match() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (tmp, state, observer) = create_test_state("tier2_download_resume");

    let server_root = tmp.path().join("server_files");
    fs::create_dir_all(&server_root).unwrap();

    // 20MB file
    const FILE_SIZE: usize = 20 * 1024 * 1024;
    let source_file = server_root.join("data_20mb.bin");
    let expected_sha256 = create_test_file(&source_file, FILE_SIZE);

    // Drop socket after transmitting 10MB (10,485,760 bytes), 1 drop only
    let _server = start_sftp_server(&server_root, 10 * 1024 * 1024, 1, 0);

    let profile_id = "prof_download_tier2";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Tier 2 Download Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: _server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false, // forces SFTP pipelining
        transfer_settings: TransferSettings {
            retry_cap: Some(1),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");

    let profiles = app_db::list_profiles(&state.db_path).unwrap();
    let prof_rec = profiles.into_iter().find(|p| p.id == profile_id).unwrap();
    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let client_download_dir = tmp.path().join("client_downloads");
    fs::create_dir_all(&client_download_dir).unwrap();
    let final_dest_file = client_download_dir.join("data_20mb.bin");
    let final_dest_str = final_dest_file.to_string_lossy().to_string();

    let transfer_id = format!("t2_down_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: "data_20mb.bin".to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: "data_20mb.bin".to_string(),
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
        attempts: 1,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };
    app_db::upsert_transfer(&state.db_path, profile_id, &item, Some(&temp_part_path), None).unwrap();

    // ── Pass 1: Initial download (expected to be dropped at ~10MB) ────────────
    run_download(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id.to_string(),
        client_download_dir.to_string_lossy().to_string(),
    );

    // Wait for the worker thread to exit after the fault drop
    let deadline = Instant::now() + Duration::from_secs(20);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            panic!("Worker did not terminate after connection drop");
        }
        thread::sleep(Duration::from_millis(100));
    }

    // Verify Pass 1 outcome:
    // 1. Temp file must be preserved on disk
    let part_meta = fs::metadata(&temp_part_path).expect("Partial download temp file must be preserved");
    let part_len = part_meta.len();
    assert!(
        part_len >= 8_000_000 && part_len <= 15_000_000,
        "Partial temp file should have ~10MB transferred, got {part_len} bytes"
    );

    // 2. Final destination file must NOT exist yet
    assert!(!final_dest_file.exists(), "Final file must not exist prior to completion");

    // ── Pass 2: Resume download from preserved temp file ──────────────────────
    let mut item_resumed = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == transfer_id)
        .expect("Transfer item not in DB");
    assert_ne!(item_resumed.status, "completed", "Must not be completed yet");
    item_resumed.attempts = 0;

    // Resume the transfer
    run_download(
        observer.clone(),
        state.clone(),
        item_resumed,
        profile_id.to_string(),
        client_download_dir.to_string_lossy().to_string(),
    );

    // Wait for resumed transfer to finish
    let resume_deadline = Instant::now() + Duration::from_secs(30);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > resume_deadline {
            panic!("Resumed transfer did not complete within deadline");
        }
        thread::sleep(Duration::from_millis(100));
    }

    // Verify Pass 2 outcome:
    let final_db_item = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == transfer_id)
        .unwrap();
    assert_eq!(final_db_item.status, "completed", "Status must be completed after resume");

    // Final file exists, size exact, temp file gone
    assert!(final_dest_file.exists(), "Final destination file must exist");
    assert!(!Path::new(&temp_part_path).exists(), "Temporary part file must be finalized");
    assert_eq!(
        fs::metadata(&final_dest_file).unwrap().len(),
        FILE_SIZE as u64,
        "Final file size must match 20MB exactly"
    );

    // Byte-exact SHA-256 match
    let final_sha256 = compute_file_sha256(&final_dest_file);
    assert_eq!(
        final_sha256, expected_sha256,
        "Final downloaded file SHA-256 must match source byte-for-byte"
    );
}

// ── Scenario 2: 10 Concurrent Bidirectional Relay Transfers (Zero Deadlocks) ───
#[test]
#[ignore = "Tier 2 live integration test (real sockets and fault injection)"]
fn test_tier2_ten_concurrent_bidirectional_relays_no_deadlock() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (tmp, state, observer) = create_test_state("tier2_bidirectional_relay");

    let root_a = tmp.path().join("server_a");
    let root_b = tmp.path().join("server_b");
    fs::create_dir_all(&root_a).unwrap();
    fs::create_dir_all(&root_b).unwrap();

    // Start dual SFTP servers
    let _server = start_dual_sftp_server(&root_a, &root_b);
    let port_a = _server.port;
    let port_b = _server.port_b.expect("Port B missing in dual server");

    // Create 5 files on A (for A -> B) and 5 files on B (for B -> A)
    const FILE_SIZE: usize = 256 * 1024; // 256 KiB each
    let mut expected_hashes_a_to_b = HashMap::new();
    let mut expected_hashes_b_to_a = HashMap::new();

    for i in 0..5 {
        let name_a = format!("file_a_{i}.bin");
        let path_a = root_a.join(&name_a);
        let h_a = create_test_file(&path_a, FILE_SIZE);
        expected_hashes_a_to_b.insert(name_a, h_a);

        let name_b = format!("file_b_{i}.bin");
        let path_b = root_b.join(&name_b);
        let h_b = create_test_file(&path_b, FILE_SIZE);
        expected_hashes_b_to_a.insert(name_b, h_b);
    }

    // Configure Profile A and Profile B in DB
    let prof_a_input = ProfileInput {
        id: Some("prof_a".to_string()),
        name: "Profile A".to_string(),
        host: "127.0.0.1".to_string(),
        port: port_a as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false, // Forces in-memory SFTP streaming bridge
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
};
    let prof_b_input = ProfileInput {
        id: Some("prof_b".to_string()),
        name: "Profile B".to_string(),
        host: "127.0.0.2".to_string(),
        port: port_b as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false, // Forces in-memory SFTP streaming bridge
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
};
    app_db::save_profile(&state.db_path, &prof_a_input).unwrap();
    app_db::save_profile(&state.db_path, &prof_b_input).unwrap();

    let profiles = app_db::list_profiles(&state.db_path).unwrap();
    let rec_a = profiles.iter().find(|p| p.id == "prof_a").cloned().unwrap();
    let rec_b = profiles.iter().find(|p| p.id == "prof_b").cloned().unwrap();
    prime_session_pool(&state, &rec_a, Some(Arc::new(SecretString::new("pass".to_string().into()))), None, None);
    prime_session_pool(&state, &rec_b, Some(Arc::new(SecretString::new("pass".to_string().into()))), None, None);

    let mut transfer_ids = Vec::new();

    // 5 transfers A -> B
    for i in 0..5 {
        let t_id = format!("relay_ab_{i}");
        let item = TransferListItem {
            id: t_id.clone(),
            profile_id: "prof_b".to_string(),
            name: format!("received_from_a_{i}.bin"),
            direction: "remote_relay".to_string(),
            status: "queued".to_string(),
            local_path: None,
            remote_path: format!("received_from_a_{i}.bin"),
            remote_source_path: Some(format!("file_a_{i}.bin")),
            source_profile_id: Some("prof_a".to_string()),
            batch_id: None,
            batch_name: None,
            batch_kind: None,
            relative_path: None,
            local_temp_path: None,
            remote_temp_path: Some(format!("received_from_a_{i}.bin.part")),
            transport_mode: Some("single".to_string()),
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
        app_db::upsert_transfer(&state.db_path, "prof_b", &item, None, item.remote_temp_path.as_deref()).unwrap();
        transfer_ids.push(t_id);

        run_remote_relay(observer.clone(), state.clone(), item, "prof_a".to_string(), "prof_b".to_string());
    }

    // 5 transfers B -> A
    for i in 0..5 {
        let t_id = format!("relay_ba_{i}");
        let item = TransferListItem {
            id: t_id.clone(),
            profile_id: "prof_a".to_string(),
            name: format!("received_from_b_{i}.bin"),
            direction: "remote_relay".to_string(),
            status: "queued".to_string(),
            local_path: None,
            remote_path: format!("received_from_b_{i}.bin"),
            remote_source_path: Some(format!("file_b_{i}.bin")),
            source_profile_id: Some("prof_b".to_string()),
            batch_id: None,
            batch_name: None,
            batch_kind: None,
            relative_path: None,
            local_temp_path: None,
            remote_temp_path: Some(format!("received_from_b_{i}.bin.part")),
            transport_mode: Some("single".to_string()),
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
        app_db::upsert_transfer(&state.db_path, "prof_a", &item, None, item.remote_temp_path.as_deref()).unwrap();
        transfer_ids.push(t_id);

        run_remote_relay(observer.clone(), state.clone(), item, "prof_b".to_string(), "prof_a".to_string());
    }

    // Wait for all 10 concurrent transfers with a 45s timeout (assert zero deadlocks)
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let items = app_db::list_transfers(&state.db_path).unwrap();
        let all_done = transfer_ids.iter().all(|id| {
            items.iter().any(|t| t.id == *id && (t.status == "completed" || t.status == "permanently_failed" || t.status == "failed"))
        });
        if all_done {
            break;
        }
        if Instant::now() > deadline {
            panic!("Deadlock detected: 10 concurrent relay transfers failed to complete within 45s");
        }
        thread::sleep(Duration::from_millis(200));
    }

    // Verify all 10 reached "completed"
    let completed_items = app_db::list_transfers(&state.db_path).unwrap();
    for id in &transfer_ids {
        let item = completed_items.iter().find(|t| t.id == *id).unwrap();
        assert_eq!(
            item.status, "completed",
            "Transfer {} did not succeed: error = {:?}", id, item.error
        );
    }

    // Verify source/dest data integrity across all 10 transfers
    for i in 0..5 {
        let path_dest_b = root_b.join(format!("received_from_a_{i}.bin"));
        let actual_hash_b = compute_file_sha256(&path_dest_b);
        let expected_hash_a = expected_hashes_a_to_b.get(&format!("file_a_{i}.bin")).unwrap();
        assert_eq!(&actual_hash_b, expected_hash_a, "File A->B #{i} SHA-256 mismatch");

        let path_dest_a = root_a.join(format!("received_from_b_{i}.bin"));
        let actual_hash_a = compute_file_sha256(&path_dest_a);
        let expected_hash_b = expected_hashes_b_to_a.get(&format!("file_b_{i}.bin")).unwrap();
        assert_eq!(&actual_hash_a, expected_hash_b, "File B->A #{i} SHA-256 mismatch");
    }
}

// ── Scenario 3: Host-Key Rotation Aborts Before Authentication ───────────────────
#[test]
#[ignore = "Tier 2 live integration test (real sockets and fault injection)"]
fn test_tier2_host_key_rotation_aborts_before_authentication() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (tmp, state, _observer) = create_test_state("tier2_host_key_rotation");

    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    // Server configured to rotate its host key after 1 client handshake
    let server = start_sftp_server(&server_root, 0, 0, 1);
    let port = server.port;

    // Create a stored profile for the test server
    let profile_id = "rotation_test_profile";
    let profile_input = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Rotation Profile".into(),
        host: "127.0.0.1".into(),
        port: port as i64,
        username: "user".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        allow_remote_exec: false,
        transfer_settings: Default::default(),
        protocol: Some(Some("sftp".into())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile_input)
        .expect("Failed to save test profile");
    save_profile_secret_json(
        profile_id,
        Some(&SecretString::from("pass".to_string())),
        None,
        None,
    )
    .expect("Failed to save profile secret");

    // ── Handshake 1: Initial trusted connection via open_fresh_session_for_profile ──
    let (_prof, initial_session) = open_fresh_session_for_profile(&state.db_path, profile_id)
        .expect("Initial session via open_fresh_session_for_profile must succeed");

    let trusted_fp = session_fingerprint(&initial_session)
        .expect("Failed to compute initial host fingerprint");
    app_db::save_host_key(&state.db_path, "127.0.0.1", &trusted_fp)
        .expect("Failed to save trusted host key");

    // Close first connection
    drop(initial_session);

    // ── Handshake 2: Connection attempt via open_fresh_session_for_profile ────────
    // This exercises the real application chokepoint used by transfer.rs,
    // terminal.rs, recheck.rs, and sftp_pipeline.rs.
    // The server has rotated its host key after connection #1.
    // open_fresh_session_for_profile must detect the mismatch during handshake and abort
    // with HOST_KEY_MISMATCH BEFORE calling authenticate_session(), ensuring credentials
    // are never transmitted across the wire to the rogue/changed host.
    let reconnect_result = open_fresh_session_for_profile(&state.db_path, profile_id);

    match reconnect_result {
        Err(err) => {
            assert!(
                err.contains("HOST_KEY_MISMATCH"),
                "Expected HOST_KEY_MISMATCH error from open_fresh_session_for_profile, got: {err}"
            );
            println!("open_fresh_session_for_profile correctly aborted before authentication: {err}");
        }
        Ok(_) => {
            panic!("open_fresh_session_for_profile must NOT succeed when host key has been rotated!");
        }
    }
}

// ── Scenario 4: Pipelined SFTP OP_UNSUPPORTED Hard Fallback Cleans Temp & Matches SHA-256 ─
#[test]
#[ignore = "Tier 2 live integration test (real sockets and fault injection)"]
fn test_tier2_pipelined_fallback_unsupported_cleans_temp_and_preserves_integrity() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (tmp, state, observer) = create_test_state("tier2_unsupported_fallback");

    let server_root = tmp.path().join("server_files");
    fs::create_dir_all(&server_root).unwrap();

    // 2MB file
    const FILE_SIZE: usize = 2 * 1024 * 1024;
    let source_file = server_root.join("data_fallback_2mb.bin");
    let expected_sha256 = create_test_file(&source_file, FILE_SIZE);

    // Inject SSH_FX_OP_UNSUPPORTED on read after transmitting 256 KiB (4 chunks)
    let _server = start_sftp_server_with_unsupported_read(&server_root, 256 * 1024);

    let profile_id = "prof_fallback_tier2";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Tier 2 Fallback Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: _server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false, // forces SFTP pipelining
        transfer_settings: TransferSettings {
            retry_cap: Some(1),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");

    let profiles = app_db::list_profiles(&state.db_path).unwrap();
    let prof_rec = profiles.into_iter().find(|p| p.id == profile_id).unwrap();
    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let client_download_dir = tmp.path().join("client_downloads");
    fs::create_dir_all(&client_download_dir).unwrap();
    let final_dest_file = client_download_dir.join("data_fallback_2mb.bin");
    let final_dest_str = final_dest_file.to_string_lossy().to_string();

    let transfer_id = format!("t2_fallback_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: "data_fallback_2mb.bin".to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: "data_fallback_2mb.bin".to_string(),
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

    // Execute run_download through genuine production entry point
    run_download(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id.to_string(),
        client_download_dir.to_string_lossy().to_string(),
    );

    // Wait for the transfer to complete
    let deadline = Instant::now() + Duration::from_secs(30);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            panic!("Transfer worker did not complete within deadline");
        }
        thread::sleep(Duration::from_millis(100));
    }

    // Verify DB outcome
    let final_db_item = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == transfer_id)
        .expect("Transfer item must exist in DB");
    assert_eq!(
        final_db_item.status, "completed",
        "Transfer status must be completed; error was: {:?}",
        final_db_item.error
    );

    // Verify on-disk outcome:
    // 1. Partial temp file must have been wiped by cleanup_download_temp and finalized
    assert!(!Path::new(&temp_part_path).exists(), "Temporary part file must not exist");

    // 2. Final destination file exists and is exact expected size
    assert!(final_dest_file.exists(), "Final destination file must exist");
    assert_eq!(
        fs::metadata(&final_dest_file).unwrap().len(),
        FILE_SIZE as u64,
        "Final file size must match exactly 2MB"
    );

    // 3. Byte-exact SHA-256 verification confirms single-stream transferred cleanly from byte 0
    let final_sha256 = compute_file_sha256(&final_dest_file);
    assert_eq!(
        final_sha256, expected_sha256,
        "Downloaded file SHA-256 must match source byte-for-byte after fallback recovery"
    );
}
