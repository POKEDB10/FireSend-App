//! Integration Test: Pre-Auth Host Key Verification & Rotation Rejection in `russh`.
//!
//! Verifies that:
//! 1. A host is trusted the way the UI does it (HOST_KEY_UNKNOWN, then trust_host_key); there is no TOFU since B3.
//! 2. When the server host key rotates (either via server restart with a new key or mid-session
//!    key rotation on the same port), `russh` aborts the connection in KEX with `RusshClientError::HostKeyMismatch`.
//! 3. CRITICAL SECURITY INVARIANT: The server-side audit counters (`auth_begun_count` and
//!    `password_auth_count`) for the rotated connection remain provably ZERO, confirming that
//!    passwords and credentials never touch the wire or reach the server.
//!
//! Run with:
//!   cargo test --test russh_host_key_rotation -- --nocapture

use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use firesend_desktop::{
    app_db,
    russh_client::{open_russh_session_raw_verified, RusshClientError},
};
use secrecy::SecretString;

mod common;

struct ServerFixture {
    child: Child,
    port: u16,
    auth_begun_count: Arc<AtomicUsize>,
    password_auth_count: Arc<AtomicUsize>,
    server_logs: Arc<Mutex<Vec<String>>>,
}

impl Drop for ServerFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_port_from_line(line: &str) -> Option<u16> {
    if let Some(pos) = line.find("listening on ") {
        let rest = &line[pos + "listening on ".len()..];
        let colon = rest.find(':')?;
        let after_colon = &rest[colon + 1..];
        let digits: String = after_colon.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u16>().ok()
    } else {
        None
    }
}

fn start_sftp_test_server(root: &Path, rotate_key_after: usize) -> ServerFixture {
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

    let auth_begun_count = Arc::new(AtomicUsize::new(0));
    let password_auth_count = Arc::new(AtomicUsize::new(0));
    let server_logs = Arc::new(Mutex::new(vec![line.clone()]));

    let begun_clone = Arc::clone(&auth_begun_count);
    let pass_clone = Arc::clone(&password_auth_count);
    let logs_clone = Arc::clone(&server_logs);

    std::thread::spawn(move || {
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line) {
            if n == 0 {
                break;
            }
            if line.contains("AUTH_EVENT: begin_auth") {
                begun_clone.fetch_add(1, Ordering::SeqCst);
            }
            if line.contains("AUTH_EVENT: validate_password") {
                pass_clone.fetch_add(1, Ordering::SeqCst);
            }
            logs_clone.lock().unwrap().push(line.clone());
            eprint!("[SERVER STDOUT] {line}");
            line.clear();
        }
    });

    let logs_err = Arc::clone(&server_logs);
    std::thread::spawn(move || {
        let mut r = BufReader::new(stderr);
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 {
                break;
            }
            logs_err.lock().unwrap().push(l.clone());
            eprint!("[SERVER STDERR] {l}");
            l.clear();
        }
    });

    ServerFixture {
        child,
        port,
        auth_begun_count,
        password_auth_count,
        server_logs,
    }
}

#[tokio::test]
async fn test_russh_host_key_rotation_server_restart_aborts_before_auth() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let db_path = tmp.path().join("restart_test.sqlite");
    app_db::init(&db_path).expect("Failed to initialize SQLite db");

    let root_a = tmp.path().join("server_a_root");
    fs::create_dir_all(&root_a).unwrap();

    // ── Phase 1: Connect to Server A (Key A) via TOFU ───────────────────────────
    let server_a = start_sftp_test_server(&root_a, 0);
    println!("Server A started on 127.0.0.1:{}", server_a.port);
    // Rewritten for B3: the client no longer stores unknown keys itself, so trust Server A first.
    common::trust_test_server(&db_path, "127.0.0.1", server_a.port);
    let host_a = app_db::canonical_host_key_id("127.0.0.1", server_a.port);

    let password = SecretString::from("pass".to_string());
    let handle_a = open_russh_session_raw_verified(
        "127.0.0.1",
        server_a.port,
        "user",
        Some(&password),
        None,
        None,
        &db_path,
        None,
    )
    .await
    .expect("Connection to Server A must succeed once its key is trusted");

    // Allow async events on server A to record
    for _ in 0..200 {
        if server_a.password_auth_count.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Verify Server A handled authentication
    assert!(
        server_a.auth_begun_count.load(Ordering::SeqCst) >= 1,
        "Server A must have recorded begin_auth"
    );
    assert!(
        server_a.password_auth_count.load(Ordering::SeqCst) >= 1,
        "Server A must have recorded validate_password"
    );

    // The trusted key is stored under the host:port id
    let stored_fp = app_db::get_host_key(&db_path, &host_a)
        .expect("DB query failed")
        .expect("Server A host key must be stored in DB");
    println!("Trusted host key for {host_a}: {stored_fp}");

    // Disconnect and shutdown Server A
    drop(handle_a);
    drop(server_a);
    tokio::time::sleep(Duration::from_millis(200)).await;

    // ── Phase 2: Start Server B (Key B - rotated host key) ──────────────────────
    let root_b = tmp.path().join("server_b_root");
    fs::create_dir_all(&root_b).unwrap();
    let server_b = start_sftp_test_server(&root_b, 0);
    println!("Server B (rotated host key) started on 127.0.0.1:{}", server_b.port);
    // Server B gets a new ephemeral port: give that host:port Server A's trusted key, so B's new key is a rotation
    // of a trusted host (host keys are keyed by host and port).
    let host_b = app_db::canonical_host_key_id("127.0.0.1", server_b.port);
    app_db::save_host_key(&db_path, &host_b, &stored_fp).unwrap();

    // Assert zero initial auth events on Server B
    assert_eq!(server_b.auth_begun_count.load(Ordering::SeqCst), 0);
    assert_eq!(server_b.password_auth_count.load(Ordering::SeqCst), 0);

    // ── Phase 3: Attempt connection to Server B with sensitive credentials ──────
    let secret_credential = SecretString::from("SUPER_SECRET_COMPROMISED_PASSWORD".to_string());
    let reconnect_result = open_russh_session_raw_verified(
        "127.0.0.1",
        server_b.port,
        "user",
        Some(&secret_credential),
        None,
        None,
        &db_path,
        None,
    )
    .await;

    // ── Phase 4: Assert client aborted with HostKeyMismatch ─────────────────────
    match reconnect_result {
        Err(RusshClientError::HostKeyMismatch {
            host,
            expected,
            received,
            ..
        }) => {
            println!("Client rejected rotated host key: expected={expected}, received={received}");
            assert_eq!(host, host_b);
            assert_eq!(expected, stored_fp);
            assert_ne!(expected, received, "Rotated key must differ from trusted key");
        }
        Err(other) => {
            panic!("Expected RusshClientError::HostKeyMismatch, got other error: {other}");
        }
        Ok(_) => {
            panic!("Expected RusshClientError::HostKeyMismatch, but connection unexpectedly succeeded!");
        }
    }

    // Allow any server-side socket reads/events to settle
    tokio::time::sleep(Duration::from_millis(200)).await;

    // ── Phase 5: CRITICAL SECURITY PROOF — Server B auth event counts == 0 ──────
    let final_begun = server_b.auth_begun_count.load(Ordering::SeqCst);
    let final_pass = server_b.password_auth_count.load(Ordering::SeqCst);

    println!("Server B final audit: auth_begun_count={final_begun}, password_auth_count={final_pass}");

    assert_eq!(
        final_begun, 0,
        "VIOLATION: Server B recorded begin_auth! Handshake did not abort before auth!"
    );
    assert_eq!(
        final_pass, 0,
        "VIOLATION: Server B recorded validate_password! Password leaked across wire!"
    );

    // Audit raw server log lines to prove no auth events occurred
    let logs = server_b.server_logs.lock().unwrap().clone();
    for line in &logs {
        assert!(
            !line.contains("AUTH_EVENT"),
            "VIOLATION: Server B logged AUTH_EVENT: {line}"
        );
        assert!(
            !line.contains("SUPER_SECRET_COMPROMISED_PASSWORD"),
            "VIOLATION: Secret password was received by server: {line}"
        );
    }
}

#[tokio::test]
async fn test_russh_mid_session_host_key_rotation_aborts_before_auth() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let db_path = tmp.path().join("midsession_test.sqlite");
    app_db::init(&db_path).expect("Failed to initialize SQLite db");

    let root = tmp.path().join("server_midsession_root");
    fs::create_dir_all(&root).unwrap();

    // Rotate after 2 connections: #1 is the trust probe (refused before auth, as the UI's first contact), #2 the
    // trusted connection, #3 sees the rotated key. (Rewritten for B3, which removed TOFU.)
    let server = start_sftp_test_server(&root, 2);
    println!("Server started with --rotate-key-after 2 on port {}", server.port);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);
    let host_id = app_db::canonical_host_key_id("127.0.0.1", server.port);

    // ── Connection 1: Initial trusted connection (Key A) ────────────────────────
    let password = SecretString::from("pass".to_string());
    let handle_1 = open_russh_session_raw_verified(
        "127.0.0.1",
        server.port,
        "user",
        Some(&password),
        None,
        None,
        &db_path,
        None,
    )
    .await
    .expect("Connection 1 must succeed once the key is trusted");

    tokio::time::sleep(Duration::from_millis(150)).await;

    assert_eq!(server.auth_begun_count.load(Ordering::SeqCst), 1);
    assert_eq!(server.password_auth_count.load(Ordering::SeqCst), 1);

    let stored_fp = app_db::get_host_key(&db_path, &host_id)
        .expect("DB query failed")
        .expect("Host key must be recorded in DB");

    drop(handle_1);
    tokio::time::sleep(Duration::from_millis(150)).await;

    // ── Connection 2: Same server, same port, but host key is now rotated (Key B)
    let secret = SecretString::from("TOP_SECRET_PASSPHRASE_DO_NOT_SEND".to_string());
    let reconnect_result = open_russh_session_raw_verified(
        "127.0.0.1",
        server.port,
        "user",
        Some(&secret),
        None,
        None,
        &db_path,
        None,
    )
    .await;

    match reconnect_result {
        Err(RusshClientError::HostKeyMismatch {
            host,
            expected,
            received,
            ..
        }) => {
            println!("Connection 2 correctly rejected rotated key: expected={expected}, received={received}");
            assert_eq!(host, host_id);
            assert_eq!(expected, stored_fp);
            assert_ne!(expected, received);
        }
        Err(other) => {
            panic!("Expected RusshClientError::HostKeyMismatch, got other error: {other}");
        }
        Ok(_) => {
            panic!("Expected RusshClientError::HostKeyMismatch, but connection unexpectedly succeeded!");
        }
    }

    tokio::time::sleep(Duration::from_millis(150)).await;

    // Verify auth counters DID NOT increment for connection #2!
    // Connection 1 had 1 auth event; connection 2 must add ZERO.
    let total_begun = server.auth_begun_count.load(Ordering::SeqCst);
    let total_pass = server.password_auth_count.load(Ordering::SeqCst);

    println!("Total auth events across both handshakes: begun={total_begun}, pass={total_pass}");
    assert_eq!(
        total_begun, 1,
        "auth_begun_count must remain at 1! Connection 2 must NOT have begun auth!"
    );
    assert_eq!(
        total_pass, 1,
        "password_auth_count must remain at 1! Connection 2 password was sent!"
    );

    let logs = server.server_logs.lock().unwrap().clone();
    for line in &logs {
        assert!(
            !line.contains("TOP_SECRET_PASSPHRASE_DO_NOT_SEND"),
            "Sensitive credential leaked to server: {line}"
        );
        // Ensure no auth event references the rotated connection (#3 on the server; #1 was the trust probe)
        if line.contains("AUTH_EVENT") {
            assert!(
                !line.contains("conn #3"),
                "Auth event occurred on the rotated connection: {line}"
            );
        }
    }
}
