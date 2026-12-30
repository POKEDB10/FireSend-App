mod common;

use firesend_desktop::{
    app_db,
    archive::{create_archive, extract_archive},
    auto_sync::auto_sync_dry_run_internal,
    delete_engine::run_delete_job_sync,
    models::{
        ArchiveCreateRequest, ArchiveExtractRequest, ConnectionOpenInput, ProfileInput,
        SecretInput, SyncDryRunInput, TransferListItem, TransferSettings,
    },
    ssh::{
        connection_open, prime_session_pool, remote_delete, remote_exec, remote_list,
        remote_mkdir, remote_rename, remote_stat,
    },
    state::AppState,
    transfer::{cleanup_download_temp, cleanup_upload_temp, run_download, run_upload, try_direct_server_to_server_relay},
    transfer_observer::MockTransferObserver,
};
use secrecy::SecretString;
use sha2::{Digest, Sha256};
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
use uuid::Uuid;

static TEST_MUTEX: Mutex<()> = Mutex::new(());

struct SftpServerFixture {
    child: Child,
    port: u16,
    _root: PathBuf,
}

impl Drop for SftpServerFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_port_from_line(line: &str) -> Option<u16> {
    let marker = "listening on ";
    let idx = line.find(marker)?;
    let rest = &line[idx + marker.len()..];
    let host_port = rest.split_whitespace().next()?;
    let port_str = host_port.split(':').nth(1)?;
    port_str.parse::<u16>().ok()
}

fn start_sftp_server(root: &Path, fail_unsupported_after_bytes: usize) -> SftpServerFixture {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let script = PathBuf::from(manifest)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tools/sftp_test_server.py");

    let mut cmd = Command::new("python");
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
        "--relay-dest-root",
        root.to_str().unwrap(),
    ]);

    if fail_unsupported_after_bytes > 0 {
        cmd.args([
            "--fail-read-unsupported-after-bytes",
            &fail_unsupported_after_bytes.to_string(),
        ]);
    }

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start tools/sftp_test_server.py");
    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");
    let mut reader = BufReader::new(stdout);

    let mut line = String::new();
    reader.read_line(&mut line).expect("Failed to read server startup line");

    let port = parse_port_from_line(&line).unwrap_or_else(|| panic!("Could not parse port from: {line}"));

    thread::spawn(move || {
        let mut r = BufReader::new(reader.into_inner());
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 {
                break;
            }
            eprint!("[SFTP SERVER STDOUT] {l}");
            l.clear();
        }
    });

    thread::spawn(move || {
        let mut r = BufReader::new(stderr);
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 {
                break;
            }
            eprint!("[SFTP SERVER STDERR] {l}");
            l.clear();
        }
    });

    SftpServerFixture {
        child,
        port,
        _root: root.to_path_buf(),
    }
}

fn start_sftp_server_with_write_fault(root: &Path, fail_write_unsupported_after_bytes: usize) -> SftpServerFixture {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let script = PathBuf::from(manifest)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tools/sftp_test_server.py");

    let mut cmd = Command::new("python");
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

    if fail_write_unsupported_after_bytes > 0 {
        cmd.args([
            "--fail-write-unsupported-after-bytes",
            &fail_write_unsupported_after_bytes.to_string(),
        ]);
    }

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start tools/sftp_test_server.py");
    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");
    let mut reader = BufReader::new(stdout);

    let mut line = String::new();
    reader.read_line(&mut line).expect("Failed to read server startup line");

    let port = parse_port_from_line(&line).unwrap_or_else(|| panic!("Could not parse port from: {line}"));

    thread::spawn(move || {
        let mut r = BufReader::new(reader.into_inner());
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 {
                break;
            }
            eprint!("[SFTP SERVER STDOUT] {l}");
            l.clear();
        }
    });

    thread::spawn(move || {
        let mut r = BufReader::new(stderr);
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 {
                break;
            }
            eprint!("[SFTP SERVER STDERR] {l}");
            l.clear();
        }
    });

    SftpServerFixture {
        child,
        port,
        _root: root.to_path_buf(),
    }
}

/// Logs in to a relay's destination, so that its password is known to the app.
fn open_with_password(state: &AppState, profile: ProfileInput) {
    let secret = SecretInput { password: Some("pass".to_string().into()), private_key: None, passphrase: None };
    let opened = connection_open(state, ConnectionOpenInput { profile, secret, fingerprint: None });
    assert!(opened.ok, "{:?}", opened.error);
}

fn start_sftp_server_with_relay_fault(root: &Path) -> SftpServerFixture {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let script = PathBuf::from(manifest)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tools/sftp_test_server.py");

    let mut cmd = Command::new("python");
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
        "--fail-relay-exec-once",
        "--relay-dest-root",
        root.to_str().unwrap(),
    ]);

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start tools/sftp_test_server.py");
    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");
    let mut reader = BufReader::new(stdout);

    let mut line = String::new();
    reader.read_line(&mut line).expect("Failed to read server startup line");

    let port = parse_port_from_line(&line).unwrap_or_else(|| panic!("Could not parse port from: {line}"));

    thread::spawn(move || {
        let mut r = BufReader::new(reader.into_inner());
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 {
                break;
            }
            eprint!("[SFTP SERVER STDOUT] {l}");
            l.clear();
        }
    });

    thread::spawn(move || {
        let mut r = BufReader::new(stderr);
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 {
                break;
            }
            eprint!("[SFTP SERVER STDERR] {l}");
            l.clear();
        }
    });

    SftpServerFixture {
        child,
        port,
        _root: root.to_path_buf(),
    }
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
        transfer_autotune: Mutex::new(firesend_desktop::state::TransferAutotuneState::default()),
        progress_batcher: Arc::new(firesend_desktop::progress_batcher::ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    (tmp, state, observer)
}

fn create_test_file(path: &Path, size: usize) -> String {
    let mut f = File::create(path).unwrap();
    let mut hasher = Sha256::new();
    let chunk_size = 64 * 1024;
    let mut rem = size;
    let mut counter = 0u8;
    while rem > 0 {
        let to_write = rem.min(chunk_size);
        let buf = vec![counter; to_write];
        f.write_all(&buf).unwrap();
        hasher.update(&buf);
        counter = counter.wrapping_add(1);
        rem -= to_write;
    }
    format!("{:x}", hasher.finalize())
}

fn compute_file_sha256(path: &Path) -> String {
    let mut f = File::open(path).unwrap();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    format!("{:x}", hasher.finalize())
}

// ── Test 1: Primary russh switchover success ───────────────────────────────────
#[test]
fn test_russh_switchover_primary_success() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, observer) = create_test_state("switchover_primary_success");

    let server_root = tmp.path().join("server_files");
    fs::create_dir_all(&server_root).unwrap();

    const FILE_SIZE: usize = 1024 * 1024; // 1MB
    let source_file = server_root.join("data_primary_1mb.bin");
    let expected_sha256 = create_test_file(&source_file, FILE_SIZE);

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_switchover_primary";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Primary Russh Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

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
    let final_dest_file = client_download_dir.join("data_primary_1mb.bin");
    let final_dest_str = final_dest_file.to_string_lossy().to_string();

    let transfer_id = format!("t_primary_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: "data_primary_1mb.bin".to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: "data_primary_1mb.bin".to_string(),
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

    run_download(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id.to_string(),
        client_download_dir.to_string_lossy().to_string(),
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            panic!("Transfer worker timed out in test_russh_switchover_primary_success");
        }
        thread::sleep(Duration::from_millis(100));
    }

    let final_db_item = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == transfer_id)
        .expect("Transfer item must exist in DB");
    assert_eq!(
        final_db_item.status, "completed",
        "Transfer status must be completed; error: {:?}",
        final_db_item.error
    );

    assert_eq!(
        state.russh_success_count.load(Ordering::SeqCst),
        1,
        "russh_success_count must be incremented to 1"
    );
    assert_eq!(
        state.russh_fallback_count.load(Ordering::SeqCst),
        0,
        "russh_fallback_count must remain 0"
    );

    assert!(final_dest_file.exists(), "Final file must exist");
    assert_eq!(
        fs::metadata(&final_dest_file).unwrap().len(),
        FILE_SIZE as u64,
        "Final file size must match"
    );
    let actual_sha256 = compute_file_sha256(&final_dest_file);
    assert_eq!(
        actual_sha256, expected_sha256,
        "SHA-256 integrity match verification"
    );
}

// ── Test 2: Global killswitch reverts to ssh2 ──────────────────────────────────
#[test]
fn test_russh_switchover_killswitch_to_ssh2() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "ssh2");

    let (tmp, state, observer) = create_test_state("switchover_killswitch_ssh2");

    let server_root = tmp.path().join("server_files");
    fs::create_dir_all(&server_root).unwrap();

    const FILE_SIZE: usize = 1024 * 1024; // 1MB
    let source_file = server_root.join("data_killswitch_1mb.bin");
    let expected_sha256 = create_test_file(&source_file, FILE_SIZE);

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_switchover_killswitch";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Killswitch SSH2 Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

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
    let final_dest_file = client_download_dir.join("data_killswitch_1mb.bin");
    let final_dest_str = final_dest_file.to_string_lossy().to_string();

    let transfer_id = format!("t_killswitch_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: "data_killswitch_1mb.bin".to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: "data_killswitch_1mb.bin".to_string(),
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

    run_download(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id.to_string(),
        client_download_dir.to_string_lossy().to_string(),
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            panic!("Transfer worker timed out in test_russh_switchover_killswitch_to_ssh2");
        }
        thread::sleep(Duration::from_millis(100));
    }

    let final_db_item = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == transfer_id)
        .expect("Transfer item must exist in DB");
    assert_eq!(
        final_db_item.status, "completed",
        "Transfer status must be completed; error: {:?}",
        final_db_item.error
    );

    // Under FIRESEND_SSH_ENGINE=ssh2 kill-switch, russh is never touched
    assert_eq!(
        state.russh_success_count.load(Ordering::SeqCst),
        0,
        "russh_success_count must remain 0 under kill-switch"
    );
    assert_eq!(
        state.russh_fallback_count.load(Ordering::SeqCst),
        0,
        "russh_fallback_count must remain 0 under kill-switch"
    );

    assert!(final_dest_file.exists(), "Final file must exist");
    assert_eq!(
        fs::metadata(&final_dest_file).unwrap().len(),
        FILE_SIZE as u64,
        "Final file size must match"
    );
    let actual_sha256 = compute_file_sha256(&final_dest_file);
    assert_eq!(
        actual_sha256, expected_sha256,
        "SHA-256 integrity match verification"
    );
}

// ── Test 3: Live fault injection triggers circuit breaker fallback to ssh2 ─────
#[test]
fn test_russh_switchover_circuit_breaker_live_fault_injection() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, observer) = create_test_state("switchover_fault_injection");

    let server_root = tmp.path().join("server_files");
    fs::create_dir_all(&server_root).unwrap();

    const FILE_SIZE: usize = 2 * 1024 * 1024; // 2MB
    let source_file = server_root.join("data_fault_2mb.bin");
    let expected_sha256 = create_test_file(&source_file, FILE_SIZE);

    // Inject SSH_FX_OP_UNSUPPORTED after transmitting 256 KiB
    let server = start_sftp_server(&server_root, 256 * 1024);

    let profile_id = "prof_switchover_fault";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Fault Injection Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            retry_cap: Some(1),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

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
    let final_dest_file = client_download_dir.join("data_fault_2mb.bin");
    let final_dest_str = final_dest_file.to_string_lossy().to_string();

    let transfer_id = format!("t_fault_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: "data_fault_2mb.bin".to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: "data_fault_2mb.bin".to_string(),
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

    run_download(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id.to_string(),
        client_download_dir.to_string_lossy().to_string(),
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            panic!("Transfer worker timed out in test_russh_switchover_circuit_breaker_live_fault_injection");
        }
        thread::sleep(Duration::from_millis(100));
    }

    let final_db_item = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == transfer_id)
        .expect("Transfer item must exist in DB");
    assert_eq!(
        final_db_item.status, "completed",
        "Transfer status must be completed; error: {:?}",
        final_db_item.error
    );

    // 1. russh attempted and failed with OP_UNSUPPORTED, triggering circuit breaker
    assert_eq!(
        state.russh_fallback_count.load(Ordering::SeqCst),
        1,
        "russh_fallback_count must be 1 after circuit breaker activation"
    );

    // 2. Partial temp file was cleanly wiped by cleanup_download_temp before ssh2 takeover
    assert!(
        !Path::new(&temp_part_path).exists(),
        "Temporary part file must not exist after finalization"
    );

    // 3. Final file exists and is complete 2MB
    assert!(final_dest_file.exists(), "Final destination file must exist");
    assert_eq!(
        fs::metadata(&final_dest_file).unwrap().len(),
        FILE_SIZE as u64,
        "Final file size must be 2MB"
    );

    // 4. SHA-256 byte-exact match verifies ssh2 transferred cleanly from byte 0
    let actual_sha256 = compute_file_sha256(&final_dest_file);
    assert_eq!(
        actual_sha256, expected_sha256,
        "SHA-256 byte-for-byte integrity match after fallback"
    );
}

// ── Test 4: Direct verification of cleanup_download_temp ───────────────────────
#[test]
fn test_cleanup_download_temp_removes_file_cleanly() {
    let tmp = firesend_desktop::test_dir::tempdir().unwrap();
    let temp_file = tmp.path().join("test_partial.part");
    fs::write(&temp_file, b"partial data bytes").unwrap();
    assert!(temp_file.exists());
    cleanup_download_temp(&temp_file.to_string_lossy());
    assert!(!temp_file.exists(), "cleanup_download_temp must remove partial file");
}

// ── Test 5: Remote FS & Exec primary switchover to russh ────────────────────────
#[test]
fn test_russh_switchover_remote_fs_and_exec_primary_success() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, _observer) = create_test_state("switchover_remote_fs_primary");

    let server_root = tmp.path().join("server_fs");
    fs::create_dir_all(&server_root).unwrap();
    fs::write(server_root.join("test_file.txt"), b"Hello from remote FS").unwrap();

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_remote_fs_primary";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Remote FS Primary Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed; error: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    // 1. remote_list
    let list_res = remote_list(&state, "/");
    assert!(list_res.ok, "remote_list failed: {:?}", list_res.error);
    let list_data = list_res.data.expect("remote_list data missing");
    assert!(list_data.list.iter().any(|e| e.name == "test_file.txt"));
    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 1);
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0);

    // 2. remote_stat
    let stat_res = remote_stat(&state, "/test_file.txt");
    assert!(stat_res.ok, "remote_stat failed: {:?}", stat_res.error);
    let stat_data = stat_res.data.expect("remote_stat data missing");
    assert_eq!(stat_data.size, 20);
    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 2);
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0);

    // 3. remote_mkdir
    let mkdir_res = remote_mkdir(&state, "/", "sub_dir");
    assert!(mkdir_res.ok, "remote_mkdir failed: {:?}", mkdir_res.error);
    assert!(server_root.join("sub_dir").is_dir());
    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 3);
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0);

    // 4. remote_rename
    let rename_res = remote_rename(&state, "/", "sub_dir", "renamed_dir");
    assert!(rename_res.ok, "remote_rename failed: {:?}", rename_res.error);
    assert!(server_root.join("renamed_dir").is_dir());
    assert!(!server_root.join("sub_dir").exists());
    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 4);
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0);

    // 5. remote_delete
    let del_res = remote_delete(&state, "/", "renamed_dir");
    assert!(del_res.ok, "remote_delete failed: {:?}", del_res.error);
    assert!(!server_root.join("renamed_dir").exists());
    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 5);
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0);

    // 6. remote_exec
    let exec_res = remote_exec(&state, "/", "echo hello_from_russh");
    assert!(exec_res.ok, "remote_exec failed: {:?}", exec_res.error);
    let exec_data = exec_res.data.expect("remote_exec data missing");
    assert_eq!(exec_data.exit_code, 0);
    assert_eq!(exec_data.output.trim(), "hello_from_russh");
    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 6);
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0);
}

// ── Test 6: Remote FS & Exec kill-switch forces legacy ssh2 engine ───────────────
#[test]
fn test_russh_switchover_remote_fs_killswitch_to_ssh2() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "ssh2");

    let (tmp, state, _observer) = create_test_state("switchover_remote_fs_killswitch");

    let server_root = tmp.path().join("server_fs_ks");
    fs::create_dir_all(&server_root).unwrap();
    fs::write(server_root.join("ks_file.txt"), b"Legacy content").unwrap();

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_remote_fs_ks";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Remote FS KS Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed; error: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    // List via legacy ssh2
    let list_res = remote_list(&state, "/");
    assert!(list_res.ok, "remote_list failed: {:?}", list_res.error);
    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 0, "russh must not be called when kill-switch is active");
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0);

    // Stat via legacy ssh2
    let stat_res = remote_stat(&state, "/ks_file.txt");
    assert!(stat_res.ok, "remote_stat failed: {:?}", stat_res.error);
    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 0);
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0);

    // Exec via legacy ssh2
    let exec_res = remote_exec(&state, "/", "echo hello_from_ssh2");
    assert!(exec_res.ok, "remote_exec failed: {:?}", exec_res.error);
    let exec_data = exec_res.data.expect("remote_exec data missing");
    assert_eq!(exec_data.exit_code, 0);
    assert_eq!(exec_data.output.trim(), "hello_from_ssh2");
    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 0);
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0);
}

// ── Test 7: Remote FS & Exec circuit-breaker live fault fallback ────────────────
#[test]
fn test_russh_switchover_remote_fs_circuit_breaker_fallback() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, _observer) = create_test_state("switchover_remote_fs_cb");

    let server_root = tmp.path().join("server_fs_cb");
    fs::create_dir_all(&server_root).unwrap();
    fs::write(server_root.join("cb_file.txt"), b"Circuit breaker content").unwrap();

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_remote_fs_cb";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Remote FS CB Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed; error: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    // Simulate fault in russh pool by triggering shutdown flag on the pooled handle
    {
        let pools = state.session_pools.lock().unwrap();
        let pool = pools.get(profile_id).expect("Session pool must exist");
        pool.shutdown.store(true, Ordering::SeqCst);
    }

    // 1. remote_list fails on russh pool -> falls back to legacy ssh2
    let list_res = remote_list(&state, "/");
    assert!(list_res.ok, "remote_list must succeed via fallback; error: {:?}", list_res.error);
    let list_data = list_res.data.expect("remote_list data missing");
    assert!(list_data.list.iter().any(|e| e.name == "cb_file.txt"));
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 1, "russh_fallback_count must increment on remote_list failure");

    // 2. remote_stat fails on russh pool -> falls back to legacy ssh2
    let stat_res = remote_stat(&state, "/cb_file.txt");
    assert!(stat_res.ok, "remote_stat must succeed via fallback; error: {:?}", stat_res.error);
    let stat_data = stat_res.data.expect("remote_stat data missing");
    assert_eq!(stat_data.size, 23);
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 2, "russh_fallback_count must increment on remote_stat failure");

    // 3. remote_exec fails on russh pool -> falls back to legacy ssh2
    let exec_res = remote_exec(&state, "/", "echo hello_fallback");
    assert!(exec_res.ok, "remote_exec must succeed via fallback; error: {:?}", exec_res.error);
    let exec_data = exec_res.data.expect("remote_exec data missing");
    assert_eq!(exec_data.exit_code, 0);
    assert_eq!(exec_data.output.trim(), "hello_fallback");
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 3, "russh_fallback_count must increment on remote_exec failure");
}

// ── Test 8: Primary russh upload switchover success ───────────────────────────
#[test]
fn test_russh_switchover_upload_primary_success() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, observer) = create_test_state("switchover_upload_primary");

    let server_root = tmp.path().join("server_upload_primary");
    fs::create_dir_all(&server_root).unwrap();

    const FILE_SIZE: usize = 1024 * 1024; // 1MB
    let client_dir = tmp.path().join("client_upload_dir");
    fs::create_dir_all(&client_dir).unwrap();
    let local_file = client_dir.join("upload_primary_1mb.bin");
    let expected_sha256 = create_test_file(&local_file, FILE_SIZE);

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_switchover_upload_primary";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Primary Russh Upload Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let profiles = app_db::list_profiles(&state.db_path).unwrap();
    let prof_rec = profiles.into_iter().find(|p| p.id == profile_id).unwrap();
    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let transfer_id = format!("t_up_primary_{}", Uuid::new_v4().simple());
    let remote_temp_path = format!("uploaded_primary_1mb.bin.firesend-uploading-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: "uploaded_primary_1mb.bin".to_string(),
        direction: "up".to_string(),
        status: "queued".to_string(),
        local_path: Some(local_file.to_string_lossy().to_string()),
        remote_path: "uploaded_primary_1mb.bin".to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: Some(remote_temp_path.clone()),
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
    app_db::upsert_transfer(&state.db_path, profile_id, &item, None, Some(&remote_temp_path)).unwrap();

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    run_upload(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id.to_string(),
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            panic!("Transfer worker timed out in test_russh_switchover_upload_primary_success");
        }
        thread::sleep(Duration::from_millis(100));
    }

    let final_db_item = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == transfer_id)
        .expect("Transfer item must exist in DB");
    assert_eq!(
        final_db_item.status, "completed",
        "Upload status must be completed; error: {:?}",
        final_db_item.error
    );

    let server_file = server_root.join("uploaded_primary_1mb.bin");
    assert!(server_file.exists(), "Uploaded file must exist on remote server");
    let actual_sha256 = compute_file_sha256(&server_file);
    assert_eq!(
        actual_sha256, expected_sha256,
        "SHA-256 of uploaded file must match source"
    );

    assert!(
        state.russh_success_count.load(Ordering::SeqCst) >= 1,
        "russh_success_count must increment on successful primary upload"
    );
    assert_eq!(
        state.russh_fallback_count.load(Ordering::SeqCst),
        0,
        "russh_fallback_count must remain 0 on successful primary upload"
    );
}

// ── Test 9: Upload Kill-switch fallback to legacy ssh2 ─────────────────────────
#[test]
fn test_russh_switchover_upload_killswitch_to_ssh2() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "ssh2");

    let (tmp, state, observer) = create_test_state("switchover_upload_ks");

    let server_root = tmp.path().join("server_upload_ks");
    fs::create_dir_all(&server_root).unwrap();

    const FILE_SIZE: usize = 1024 * 1024; // 1MB
    let client_dir = tmp.path().join("client_upload_ks_dir");
    fs::create_dir_all(&client_dir).unwrap();
    let local_file = client_dir.join("upload_ks_1mb.bin");
    let expected_sha256 = create_test_file(&local_file, FILE_SIZE);

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_switchover_upload_ks";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Killswitch Upload Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let profiles = app_db::list_profiles(&state.db_path).unwrap();
    let prof_rec = profiles.into_iter().find(|p| p.id == profile_id).unwrap();
    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let transfer_id = format!("t_up_ks_{}", Uuid::new_v4().simple());
    let remote_temp_path = format!("uploaded_ks_1mb.bin.firesend-uploading-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: "uploaded_ks_1mb.bin".to_string(),
        direction: "up".to_string(),
        status: "queued".to_string(),
        local_path: Some(local_file.to_string_lossy().to_string()),
        remote_path: "uploaded_ks_1mb.bin".to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: Some(remote_temp_path.clone()),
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
    app_db::upsert_transfer(&state.db_path, profile_id, &item, None, Some(&remote_temp_path)).unwrap();

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    run_upload(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id.to_string(),
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            panic!("Transfer worker timed out in test_russh_switchover_upload_killswitch_to_ssh2");
        }
        thread::sleep(Duration::from_millis(100));
    }

    let final_db_item = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == transfer_id)
        .expect("Transfer item must exist in DB");
    assert_eq!(
        final_db_item.status, "completed",
        "Upload status must be completed via ssh2 fallback; error: {:?}",
        final_db_item.error
    );

    let server_file = server_root.join("uploaded_ks_1mb.bin");
    assert!(server_file.exists(), "Uploaded file must exist on remote server");
    let actual_sha256 = compute_file_sha256(&server_file);
    assert_eq!(
        actual_sha256, expected_sha256,
        "SHA-256 of uploaded file must match source"
    );

    assert_eq!(
        state.russh_success_count.load(Ordering::SeqCst),
        0,
        "russh_success_count must remain 0 when kill-switch is active"
    );
    assert_eq!(
        state.russh_fallback_count.load(Ordering::SeqCst),
        0,
        "russh_fallback_count must remain 0 when kill-switch bypasses russh cleanly"
    );
}

// ── Test 10: Upload Circuit-breaker live fault injection fallback to legacy ssh2 ─
#[test]
fn test_russh_switchover_upload_circuit_breaker_live_fault_injection() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, observer) = create_test_state("switchover_upload_fault");

    let server_root = tmp.path().join("server_upload_fault");
    fs::create_dir_all(&server_root).unwrap();

    const FILE_SIZE: usize = 2 * 1024 * 1024; // 2MB
    let client_dir = tmp.path().join("client_upload_fault_dir");
    fs::create_dir_all(&client_dir).unwrap();
    let local_file = client_dir.join("data_upload_fault_2mb.bin");
    let expected_sha256 = create_test_file(&local_file, FILE_SIZE);

    // Inject SSH_FX_OP_UNSUPPORTED on SFTP write after 256 KiB
    let server = start_sftp_server_with_write_fault(&server_root, 256 * 1024);

    let profile_id = "prof_switchover_upload_fault";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Fault Injection Upload Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            retry_cap: Some(1),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let profiles = app_db::list_profiles(&state.db_path).unwrap();
    let prof_rec = profiles.into_iter().find(|p| p.id == profile_id).unwrap();
    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let transfer_id = format!("t_up_fault_{}", Uuid::new_v4().simple());
    let remote_temp_path = format!("data_upload_fault_2mb.bin.firesend-uploading-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: "data_upload_fault_2mb.bin".to_string(),
        direction: "up".to_string(),
        status: "queued".to_string(),
        local_path: Some(local_file.to_string_lossy().to_string()),
        remote_path: "data_upload_fault_2mb.bin".to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: Some(remote_temp_path.clone()),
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
    app_db::upsert_transfer(&state.db_path, profile_id, &item, None, Some(&remote_temp_path)).unwrap();

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    run_upload(
        observer.clone(),
        state.clone(),
        item.clone(),
        profile_id.to_string(),
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        if Instant::now() > deadline {
            panic!("Transfer worker timed out in test_russh_switchover_upload_circuit_breaker_live_fault_injection");
        }
        thread::sleep(Duration::from_millis(100));
    }

    let final_db_item = app_db::list_transfers(&state.db_path)
        .unwrap()
        .into_iter()
        .find(|t| t.id == transfer_id)
        .expect("Transfer item must exist in DB");
    assert_eq!(
        final_db_item.status, "completed",
        "Transfer status must be completed; error: {:?}",
        final_db_item.error
    );

    // 1. russh attempted and failed with OP_UNSUPPORTED, triggering circuit breaker
    assert_eq!(
        state.russh_fallback_count.load(Ordering::SeqCst),
        1,
        "russh_fallback_count must be 1 after circuit breaker activation"
    );

    // 2. Partial remote temp file was cleanly wiped by cleanup_upload_temp before ssh2 takeover
    let remote_temp_on_disk = server_root.join(&remote_temp_path);
    assert!(
        !remote_temp_on_disk.exists(),
        "Temporary remote upload file must not exist after finalization"
    );

    // 3. Final remote file exists and is complete 2MB
    let server_file = server_root.join("data_upload_fault_2mb.bin");
    assert!(server_file.exists(), "Final destination file must exist on remote server");
    assert_eq!(
        fs::metadata(&server_file).unwrap().len(),
        FILE_SIZE as u64,
        "Final file size must be 2MB"
    );

    // 4. SHA-256 byte-exact match verifies ssh2 transferred cleanly from byte 0
    let actual_sha256 = compute_file_sha256(&server_file);
    assert_eq!(
        actual_sha256, expected_sha256,
        "SHA-256 byte-for-byte integrity match after upload fallback"
    );
}

// ── Test 11: Direct verification of cleanup_upload_temp ───────────────────────
#[test]
fn test_cleanup_upload_temp_removes_remote_file_cleanly() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, _observer) = create_test_state("cleanup_upload_temp");
    let server_root = tmp.path().join("server_cleanup_up");
    fs::create_dir_all(&server_root).unwrap();

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_cleanup_up";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Cleanup Up Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed: {:?}", open_res.error);

    let remote_temp_file = server_root.join("partial_upload.part");
    fs::write(&remote_temp_file, b"partial upload bytes to be cleaned up").unwrap();
    assert!(remote_temp_file.exists());

    cleanup_upload_temp("partial_upload.part", profile_id, state.as_ref());
    assert!(!remote_temp_file.exists(), "cleanup_upload_temp must remove remote temporary part file");
}

// ── Test 12: Direct Server-to-Server Relay via russh ───────────────────────────
#[test]
fn test_russh_switchover_direct_relay_exec_success() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, observer) = create_test_state("switchover_relay_exec");

    let server_root = tmp.path().join("server_relay_exec");
    fs::create_dir_all(server_root.join("src")).unwrap();
    fs::write(server_root.join("src/relay_test.bin"), vec![7u8; 1024]).unwrap();

    let server = start_sftp_server(&server_root, 0);

    let src_profile_id = "prof_relay_src";
    let src_profile = ProfileInput {
        id: Some(src_profile_id.to_string()),
        name: "Source Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &src_profile).expect("Failed to save src profile");
    common::trust_test_server(&state.db_path, &src_profile.host, src_profile.port as u16);

    let dest_profile_id = "prof_relay_dest";
    let dest_profile = ProfileInput {
        id: Some(dest_profile_id.to_string()),
        name: "Dest Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &dest_profile).expect("Failed to save dest profile");
    common::trust_test_server(&state.db_path, &dest_profile.host, dest_profile.port as u16);

    open_with_password(&state, dest_profile);
    let open_input = ConnectionOpenInput {
        profile: src_profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open for src_profile must succeed: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    let transfer_id = format!("t_relay_{}", Uuid::new_v4().simple());
    let mut item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: dest_profile_id.to_string(),
        name: "relay_test.bin".to_string(),
        direction: "relay".to_string(),
        status: "queued".to_string(),
        local_path: None,
        remote_path: "/dest/relay_test.bin".to_string(),
        remote_source_path: Some("/src/relay_test.bin".to_string()),
        source_profile_id: Some(src_profile_id.to_string()),
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: None,
        transport_mode: Some("direct".to_string()),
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
        resume_capable: false,
        error: None,
        attempts: 0,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };

    let observer_dyn: Arc<dyn firesend_desktop::transfer_observer::TransferObserver> = observer.clone();
    let result = try_direct_server_to_server_relay(
        &observer_dyn,
        &state,
        &mut item,
        src_profile_id,
        dest_profile_id,
        "/src/relay_test.bin",
        1024,
    );

    assert_eq!(result, Ok(true), "try_direct_server_to_server_relay must succeed via russh");
    assert_eq!(item.status, "completed");
    assert_eq!(item.done, 1024);
    assert_eq!(fs::read(server_root.join("dest/relay_test.bin")).unwrap(), vec![7u8; 1024]);
    assert!(
        state.russh_success_count.load(Ordering::SeqCst) >= 1,
        "russh_success_count must increment on direct relay success"
    );
    assert_eq!(
        state.russh_fallback_count.load(Ordering::SeqCst),
        0,
        "russh_fallback_count must remain 0 on direct relay success"
    );
}

// ── Test 13: Direct Server-to-Server Relay via Legacy ssh2 Kill-Switch ─────────
#[test]
fn test_russh_switchover_relay_killswitch_to_ssh2() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "ssh2");

    let (tmp, state, observer) = create_test_state("switchover_relay_killswitch");

    let server_root = tmp.path().join("server_relay_killswitch");
    fs::create_dir_all(server_root.join("src")).unwrap();
    fs::write(server_root.join("src/relay_ks_test.bin"), vec![7u8; 1024]).unwrap();

    let server = start_sftp_server(&server_root, 0);

    let src_profile_id = "prof_relay_ks_src";
    let src_profile = ProfileInput {
        id: Some(src_profile_id.to_string()),
        name: "Source Profile KS".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &src_profile).expect("Failed to save src profile");
    common::trust_test_server(&state.db_path, &src_profile.host, src_profile.port as u16);

    let dest_profile_id = "prof_relay_ks_dest";
    let dest_profile = ProfileInput {
        id: Some(dest_profile_id.to_string()),
        name: "Dest Profile KS".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &dest_profile).expect("Failed to save dest profile");
    common::trust_test_server(&state.db_path, &dest_profile.host, dest_profile.port as u16);

    open_with_password(&state, dest_profile);
    let open_input = ConnectionOpenInput {
        profile: src_profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open for src_profile must succeed: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    let transfer_id = format!("t_relay_ks_{}", Uuid::new_v4().simple());
    let mut item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: dest_profile_id.to_string(),
        name: "relay_ks_test.bin".to_string(),
        direction: "relay".to_string(),
        status: "queued".to_string(),
        local_path: None,
        remote_path: "/dest/relay_ks_test.bin".to_string(),
        remote_source_path: Some("/src/relay_ks_test.bin".to_string()),
        source_profile_id: Some(src_profile_id.to_string()),
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: None,
        transport_mode: Some("direct".to_string()),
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
        resume_capable: false,
        error: None,
        attempts: 0,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };

    let observer_dyn: Arc<dyn firesend_desktop::transfer_observer::TransferObserver> = observer.clone();
    let result = try_direct_server_to_server_relay(
        &observer_dyn,
        &state,
        &mut item,
        src_profile_id,
        dest_profile_id,
        "/src/relay_ks_test.bin",
        1024,
    );

    assert_eq!(result, Ok(true), "try_direct_server_to_server_relay must succeed via ssh2 killswitch");
    assert_eq!(item.status, "completed");
    assert_eq!(item.done, 1024);
    assert_eq!(fs::read(server_root.join("dest/relay_ks_test.bin")).unwrap(), vec![7u8; 1024]);
    assert_eq!(
        state.russh_success_count.load(Ordering::SeqCst),
        0,
        "russh_success_count must be 0 when killswitch is active"
    );
    assert_eq!(
        state.russh_fallback_count.load(Ordering::SeqCst),
        0,
        "russh_fallback_count must be 0 when killswitch is active"
    );
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");
}

// ── Test 14: Direct Server-to-Server Relay Circuit Breaker Live Fault Injection
#[test]
fn test_russh_switchover_relay_circuit_breaker_live_fault_injection() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, observer) = create_test_state("switchover_relay_fault");

    let server_root = tmp.path().join("server_relay_fault");
    fs::create_dir_all(server_root.join("src")).unwrap();
    fs::write(server_root.join("src/relay_fault_test.bin"), vec![7u8; 1024]).unwrap();

    // Start server with --fail-relay-exec-once to abort the first relay exec request (on russh)
    let server = start_sftp_server_with_relay_fault(&server_root);

    let src_profile_id = "prof_relay_fault_src";
    let src_profile = ProfileInput {
        id: Some(src_profile_id.to_string()),
        name: "Source Profile Fault".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &src_profile).expect("Failed to save src profile");
    common::trust_test_server(&state.db_path, &src_profile.host, src_profile.port as u16);

    let dest_profile_id = "prof_relay_fault_dest";
    let dest_profile = ProfileInput {
        id: Some(dest_profile_id.to_string()),
        name: "Dest Profile Fault".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &dest_profile).expect("Failed to save dest profile");
    common::trust_test_server(&state.db_path, &dest_profile.host, dest_profile.port as u16);

    open_with_password(&state, dest_profile);
    let open_input = ConnectionOpenInput {
        profile: src_profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open for src_profile must succeed: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    let transfer_id = format!("t_relay_flt_{}", Uuid::new_v4().simple());
    let mut item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: dest_profile_id.to_string(),
        name: "relay_fault_test.bin".to_string(),
        direction: "relay".to_string(),
        status: "queued".to_string(),
        local_path: None,
        remote_path: "/dest/relay_fault_test.bin".to_string(),
        remote_source_path: Some("/src/relay_fault_test.bin".to_string()),
        source_profile_id: Some(src_profile_id.to_string()),
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: None,
        transport_mode: Some("direct".to_string()),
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
        resume_capable: false,
        error: None,
        attempts: 0,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };

    let observer_dyn: Arc<dyn firesend_desktop::transfer_observer::TransferObserver> = observer.clone();
    let result = try_direct_server_to_server_relay(
        &observer_dyn,
        &state,
        &mut item,
        src_profile_id,
        dest_profile_id,
        "/src/relay_fault_test.bin",
        1024,
    );

    assert_eq!(result, Ok(true), "try_direct_server_to_server_relay must fall back to ssh2 and succeed");
    assert_eq!(item.status, "completed");
    assert_eq!(item.done, 1024);
    assert_eq!(fs::read(server_root.join("dest/relay_fault_test.bin")).unwrap(), vec![7u8; 1024]);
    assert_eq!(
        state.russh_fallback_count.load(Ordering::SeqCst),
        1,
        "russh_fallback_count must increment on circuit breaker fallback"
    );
    assert_eq!(
        state.russh_success_count.load(Ordering::SeqCst),
        0,
        "russh_success_count must remain 0 when russh failed"
    );
}

// ── Test 15: Archive Create & Extract primary switchover to russh (ZIP & Tar.gz) ─
#[test]
fn test_russh_switchover_archive_create_and_extract_primary_success() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, _observer) = create_test_state("switchover_archive_primary");
    let server_root = tmp.path().join("server_archive_primary");
    fs::create_dir_all(server_root.join("docs")).unwrap();
    let text1 = "Firesend archive test payload 1 - Zip and Tar.gz";
    let text2 = "Firesend archive test payload 2 - Deep verification";
    fs::write(server_root.join("docs/file1.txt"), text1).unwrap();
    fs::write(server_root.join("docs/file2.txt"), text2).unwrap();

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_archive_primary";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Archive Primary Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    // 1. Create remote ZIP archive
    let create_zip_res = create_archive(&state, ArchiveCreateRequest {
        source: "remote".to_string(),
        source_paths: vec!["/docs".to_string()],
        destination_source: "remote".to_string(),
        archive_path: "/backup/docs.zip".to_string(),
        overwrite: None,
        profile_id: None,
    });
    assert!(create_zip_res.ok, "create_archive ZIP failed: {:?}", create_zip_res.error);
    assert!(server_root.join("backup/docs.zip").exists(), "docs.zip must exist on remote");

    // 2. Extract remote ZIP archive
    let extract_zip_res = extract_archive(&state, ArchiveExtractRequest { profile_id: None,
        source: "remote".to_string(),
        path: "/backup/docs.zip".to_string(),
        entries: vec![],
        destination_source: "remote".to_string(),
        destination: "/extracted_zip".to_string(),
        overwrite: None,
    });
    assert!(extract_zip_res.ok, "extract_archive ZIP failed: {:?}", extract_zip_res.error);
    let extracted_f1 = fs::read_to_string(server_root.join("extracted_zip/docs/file1.txt")).expect("file1.txt missing");
    assert_eq!(extracted_f1, text1, "Extracted file1 content must match");

    // 3. Create remote TAR.GZ archive
    let create_tar_res = create_archive(&state, ArchiveCreateRequest {
        source: "remote".to_string(),
        source_paths: vec!["/docs".to_string()],
        destination_source: "remote".to_string(),
        archive_path: "/backup/docs.tar.gz".to_string(),
        overwrite: None,
        profile_id: None,
    });
    assert!(create_tar_res.ok, "create_archive TAR.GZ failed: {:?}", create_tar_res.error);
    assert!(server_root.join("backup/docs.tar.gz").exists(), "docs.tar.gz must exist on remote");

    // 4. Extract remote TAR.GZ archive
    let extract_tar_res = extract_archive(&state, ArchiveExtractRequest { profile_id: None,
        source: "remote".to_string(),
        path: "/backup/docs.tar.gz".to_string(),
        entries: vec![],
        destination_source: "remote".to_string(),
        destination: "/extracted_tar".to_string(),
        overwrite: None,
    });
    assert!(extract_tar_res.ok, "extract_archive TAR.GZ failed: {:?}", extract_tar_res.error);
    let extracted_f2 = fs::read_to_string(server_root.join("extracted_tar/docs/file2.txt")).expect("file2.txt missing");
    assert_eq!(extracted_f2, text2, "Extracted file2 content must match");

    assert!(state.russh_success_count.load(Ordering::SeqCst) >= 4, "Must increment russh_success_count for each operation");
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0, "No fallbacks on primary success");
}

// ── Test 16: Archive killswitch to legacy ssh2 engine ───────────────────────────
#[test]
fn test_russh_switchover_archive_killswitch_to_ssh2() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "ssh2");

    let (tmp, state, _observer) = create_test_state("switchover_archive_killswitch");
    let server_root = tmp.path().join("server_archive_ks");
    fs::create_dir_all(server_root.join("docs")).unwrap();
    let text = "Legacy ssh2 engine archive verification";
    fs::write(server_root.join("docs/info.txt"), text).unwrap();

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_archive_ks";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Archive Killswitch Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    let create_res = create_archive(&state, ArchiveCreateRequest {
        source: "remote".to_string(),
        source_paths: vec!["/docs".to_string()],
        destination_source: "remote".to_string(),
        archive_path: "/bundle.zip".to_string(),
        overwrite: None,
        profile_id: None,
    });
    assert!(create_res.ok, "create_archive via ssh2 killswitch failed: {:?}", create_res.error);

    let extract_res = extract_archive(&state, ArchiveExtractRequest { profile_id: None,
        source: "remote".to_string(),
        path: "/bundle.zip".to_string(),
        entries: vec![],
        destination_source: "remote".to_string(),
        destination: "/unbundled".to_string(),
        overwrite: None,
    });
    assert!(extract_res.ok, "extract_archive via ssh2 killswitch failed: {:?}", extract_res.error);
    let extracted_info = fs::read_to_string(server_root.join("unbundled/docs/info.txt")).expect("info.txt missing");
    assert_eq!(extracted_info, text);

    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 0, "russh_success_count must be 0 under killswitch");
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0, "russh_fallback_count must be 0 under killswitch");
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");
}

// ── Test 17: Archive circuit breaker live fault injection to ssh2 ───────────────
#[test]
fn test_russh_switchover_archive_circuit_breaker_live_fault_injection() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, _observer) = create_test_state("switchover_archive_fault");
    let server_root = tmp.path().join("server_archive_fault");
    fs::create_dir_all(server_root.join("data")).unwrap();

    const FILE_SIZE: usize = 256 * 1024; // 256KB
    let _ = create_test_file(&server_root.join("data/large.bin"), FILE_SIZE);

    // Fail read with SSH_FX_OP_UNSUPPORTED after 32KB so russh fails during remote reading
    let server = start_sftp_server(&server_root, 32 * 1024);

    let profile_id = "prof_archive_fault";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Archive Fault Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    // Create archive: russh will hit the read fault after 32KB and trigger Tier 3 circuit breaker
    let create_res = create_archive(&state, ArchiveCreateRequest {
        source: "remote".to_string(),
        source_paths: vec!["/data".to_string()],
        destination_source: "remote".to_string(),
        archive_path: "/archive_fault.zip".to_string(),
        overwrite: None,
        profile_id: None,
    });
    assert!(create_res.ok, "create_archive must complete successfully via fallback: {:?}", create_res.error);
    assert!(state.russh_fallback_count.load(Ordering::SeqCst) >= 1, "russh_fallback_count must increment on circuit breaker");
}

// ── Test 18: Auto Sync dry-run primary and circuit-breaker fallback ─────────────
#[test]
fn test_russh_switchover_auto_sync_dry_run_primary_and_fallback() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, _observer) = create_test_state("switchover_autosync");
    let server_root = tmp.path().join("server_sync");
    let remote_dir = server_root.join("sync_remote");
    fs::create_dir_all(&remote_dir).unwrap();

    let local_dir = tmp.path().join("sync_local");
    fs::create_dir_all(&local_dir).unwrap();

    // 1. common file (same size)
    fs::write(local_dir.join("same.txt"), b"12345").unwrap();
    fs::write(remote_dir.join("same.txt"), b"12345").unwrap();

    // 2. upload candidate (only on local)
    fs::write(local_dir.join("upload_me.txt"), b"only local").unwrap();

    // 3. download candidate (only on remote)
    fs::write(remote_dir.join("download_me.txt"), b"only remote").unwrap();

    // 4. conflict candidate (different size)
    fs::write(local_dir.join("conflict.txt"), b"short").unwrap();
    fs::write(remote_dir.join("conflict.txt"), b"much longer content here").unwrap();

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_sync_test";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Auto Sync Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    let input = SyncDryRunInput {
        profile_id: profile_id.to_string(),
        local_path: local_dir.to_string_lossy().to_string(),
        remote_path: "/sync_remote".to_string(),
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    let res = rt.block_on(auto_sync_dry_run_internal(Arc::clone(&state), input.clone())).expect("auto_sync_dry_run failed");
    assert!(res.ok, "auto_sync_dry_run returned error: {:?}", res.error);
    let actions = res.data.expect("sync actions missing");

    assert!(actions.iter().any(|a| a.action == "upload" && a.relative_path.contains("upload_me.txt")), "Must plan upload");
    assert!(actions.iter().any(|a| a.action == "download" && a.relative_path.contains("download_me.txt")), "Must plan download");
    assert!(actions.iter().any(|a| a.action == "conflict" && a.relative_path.contains("conflict.txt")), "Must plan conflict");

    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 1, "russh_success_count must increment on sync walk");
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0, "russh_fallback_count must remain 0 on primary success");

    // Test circuit-breaker fallback: trigger shutdown on russh session pool so russh walk fails
    {
        let pools = state.session_pools.lock().unwrap();
        let pool = pools.get(profile_id).expect("Session pool must exist");
        pool.russh_shutdown.store(true, Ordering::SeqCst);
    }

    state.russh_fallback_count.store(0, Ordering::SeqCst);
    let res_cb = rt.block_on(auto_sync_dry_run_internal(Arc::clone(&state), input)).expect("auto_sync_dry_run cb failed");
    assert!(res_cb.ok, "auto_sync_dry_run must succeed via ssh2 fallback: {:?}", res_cb.error);
    let cb_actions = res_cb.data.expect("sync actions missing on fallback");
    assert!(cb_actions.iter().any(|a| a.action == "upload" && a.relative_path.contains("upload_me.txt")));
    assert!(state.russh_fallback_count.load(Ordering::SeqCst) >= 1, "auto_sync must increment fallback count when russh fails");
}

// ── Test 19: Delete Engine primary and circuit-breaker fallback ─────────────────
#[test]
fn test_russh_switchover_delete_engine_primary_and_circuit_breaker_fallback() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");

    let (tmp, state, _observer) = create_test_state("switchover_delete");
    let server_root = tmp.path().join("server_delete");
    let to_delete_dir = server_root.join("target_dir");
    fs::create_dir_all(to_delete_dir.join("sub1")).unwrap();
    fs::create_dir_all(to_delete_dir.join("sub2")).unwrap();
    fs::write(to_delete_dir.join("sub1/f1.txt"), b"file 1").unwrap();
    fs::write(to_delete_dir.join("sub2/f2.txt"), b"file 2").unwrap();
    fs::write(to_delete_dir.join("top.txt"), b"top file").unwrap();

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_delete_primary";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Delete Primary Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false, // Force SFTP streaming recursive deletion rather than fast rm -rf exec
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    let del_status = run_delete_job_sync(Arc::clone(&state), profile_id, vec!["/target_dir".to_string()]).expect("Delete job failed");
    assert_eq!(del_status.status, "completed", "Delete status must be completed");
    assert!(!to_delete_dir.exists(), "Target dir must be deleted on server");
    assert!(state.russh_success_count.load(Ordering::SeqCst) >= 1, "russh_success_count must increment on successful delete");
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0, "russh_fallback_count must remain 0 on primary success");

    // Test circuit breaker fallback: re-create folder and trigger shutdown on russh pool
    let fallback_dir = server_root.join("fallback_dir");
    fs::create_dir_all(fallback_dir.join("sub")).unwrap();
    fs::write(fallback_dir.join("sub/item.txt"), b"fallback test").unwrap();

    {
        let pools = state.session_pools.lock().unwrap();
        let pool = pools.get(profile_id).expect("Session pool must exist");
        pool.russh_shutdown.store(true, Ordering::SeqCst);
    }

    state.russh_fallback_count.store(0, Ordering::SeqCst);
    let cb_del_status = run_delete_job_sync(Arc::clone(&state), profile_id, vec!["/fallback_dir".to_string()]).expect("Delete job cb failed");
    assert_eq!(cb_del_status.status, "completed", "Fallback delete status must be completed");
    assert!(!fallback_dir.exists(), "Fallback dir must be deleted on server via ssh2");
    assert!(state.russh_fallback_count.load(Ordering::SeqCst) >= 1, "russh_fallback_count must increment when russh delete fails");
}

// ── Test 20: Auto Sync killswitch to legacy ssh2 engine ─────────────────────────
#[test]
fn test_russh_switchover_auto_sync_killswitch_to_ssh2() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "ssh2");

    let (tmp, state, _observer) = create_test_state("switchover_autosync_ks");
    let server_root = tmp.path().join("server_sync_ks");
    let remote_dir = server_root.join("sync_remote_ks");
    fs::create_dir_all(&remote_dir).unwrap();

    let local_dir = tmp.path().join("sync_local_ks");
    fs::create_dir_all(&local_dir).unwrap();

    fs::write(local_dir.join("ks_file.txt"), b"only local for ks").unwrap();

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_sync_ks";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Auto Sync KS Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    let input = SyncDryRunInput {
        profile_id: profile_id.to_string(),
        local_path: local_dir.to_string_lossy().to_string(),
        remote_path: "/sync_remote_ks".to_string(),
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    let res = rt.block_on(auto_sync_dry_run_internal(Arc::clone(&state), input)).expect("auto_sync_dry_run ks failed");
    assert!(res.ok, "auto_sync_dry_run via ssh2 killswitch must succeed: {:?}", res.error);
    let actions = res.data.expect("sync actions missing");
    assert!(actions.iter().any(|a| a.action == "upload" && a.relative_path.contains("ks_file.txt")));

    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 0, "russh_success_count must be 0 under killswitch");
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0, "russh_fallback_count must be 0 under killswitch");
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");
}

// ── Test 21: Delete Engine killswitch to legacy ssh2 engine ─────────────────────
#[test]
fn test_russh_switchover_delete_engine_killswitch_to_ssh2() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("FIRESEND_SSH_ENGINE", "ssh2");

    let (tmp, state, _observer) = create_test_state("switchover_delete_ks");
    let server_root = tmp.path().join("server_delete_ks");
    let to_delete_dir = server_root.join("target_dir_ks");
    fs::create_dir_all(to_delete_dir.join("sub")).unwrap();
    fs::write(to_delete_dir.join("sub/f.txt"), b"file ks").unwrap();

    let server = start_sftp_server(&server_root, 0);

    let profile_id = "prof_delete_ks";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Delete KS Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false, // Force SFTP streaming recursive deletion
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save profile");
    common::trust_test_server(&state.db_path, &profile.host, profile.port as u16);

    let open_input = ConnectionOpenInput {
        profile,
        secret: SecretInput {
            password: Some("pass".to_string().into()),
            private_key: None,
            passphrase: None,
        },
        fingerprint: None,
    };
    let open_res = connection_open(&state, open_input);
    assert!(open_res.ok, "Connection open must succeed: {:?}", open_res.error);

    state.russh_success_count.store(0, Ordering::SeqCst);
    state.russh_fallback_count.store(0, Ordering::SeqCst);

    let del_status = run_delete_job_sync(Arc::clone(&state), profile_id, vec!["/target_dir_ks".to_string()]).expect("Delete job ks failed");
    assert_eq!(del_status.status, "completed", "Delete status must be completed");
    assert!(!to_delete_dir.exists(), "Target dir must be deleted on server via ssh2");
    assert_eq!(state.russh_success_count.load(Ordering::SeqCst), 0, "russh_success_count must be 0 under killswitch");
    assert_eq!(state.russh_fallback_count.load(Ordering::SeqCst), 0, "russh_fallback_count must be 0 under killswitch");
    std::env::set_var("FIRESEND_SSH_ENGINE", "russh");
}
