//! Integration tests for Item 7 Phase 5: SessionPool russh handle management,
//! round-robin multi-handle distribution, eviction on disconnect, and sync/async bridge.

mod common;

use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        Arc, Mutex,
    },
    time::Duration,
};

use secrecy::SecretString;
use firesend_desktop::{
    app_db,
    models::{ProfileRecord, TransferSettings},
    russh_client::{
        russh_pool_get_handle, russh_pool_open_sftp, russh_remote_exec, russh_remote_stat,
        with_russh_pool_sync, with_russh_transfer_sftp_sync,
    },
    ssh::{create_session_pool, prime_session_pool},
    state::AppState,
};

struct ServerFixture {
    child: Child,
    pub port: u16,
    #[allow(dead_code)]
    pub logs: Arc<Mutex<Vec<String>>>,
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

fn start_sftp_test_server(root: &Path) -> ServerFixture {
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

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start tools/sftp_test_server.py");

    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");
    let mut reader = BufReader::new(stdout);

    let mut line = String::new();
    reader
        .read_line(&mut line)
        .expect("Failed to read server startup line");
    let port = parse_port_from_line(&line)
        .unwrap_or_else(|| panic!("Could not parse port from server line: {line}"));

    let server_logs = Arc::new(Mutex::new(vec![line.clone()]));
    let logs_out = Arc::clone(&server_logs);
    std::thread::spawn(move || {
        let mut out_line = String::new();
        while let Ok(n) = reader.read_line(&mut out_line) {
            if n == 0 {
                break;
            }
            if let Ok(mut l) = logs_out.lock() {
                l.push(out_line.clone());
            }
            out_line.clear();
        }
    });

    let logs_err = Arc::clone(&server_logs);
    std::thread::spawn(move || {
        let mut err_line = String::new();
        let mut err_reader = BufReader::new(stderr);
        while let Ok(n) = err_reader.read_line(&mut err_line) {
            if n == 0 {
                break;
            }
            if let Ok(mut l) = logs_err.lock() {
                l.push(err_line.clone());
            }
            err_line.clear();
        }
    });

    ServerFixture {
        child,
        port,
        logs: server_logs,
    }
}

fn create_test_profile(port: u16, target_pool_size: usize) -> ProfileRecord {
    ProfileRecord {
        id: "test-russh-pool-prof".to_string(),
        name: "Test Russh Pool Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        protocol: Some("sftp".to_string()),
        compression: None,
        transfer_settings: TransferSettings {
            session_pool_size: Some(target_pool_size as i64),
            ..TransferSettings::default()
        },
        created_at: 0,
        updated_at: 0,
        ..Default::default()
    }
}

fn create_test_app_state(db_path: PathBuf) -> Arc<AppState> {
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
        active_transfer_count: AtomicUsize::new(0),
        is_quitting: AtomicBool::new(false),
        close_to_tray_when_idle: AtomicBool::new(false),
        default_transfer_settings: Mutex::new(firesend_desktop::models::TransferSettings::default()),
        transfer_autotune: Mutex::new(firesend_desktop::state::TransferAutotuneState::default()),
        progress_batcher: Arc::new(firesend_desktop::progress_batcher::ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((std::time::Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((std::time::Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    })
}

/// B3: a pool connect to a host with no stored key is refused before auth and stores no key.
#[tokio::test]
async fn test_russh_pool_refuses_unknown_host_and_stores_no_key() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();
    let db_path = tmp.path().join("test_russh_pool_unknown_host.sqlite");
    app_db::init(&db_path).unwrap();
    let server = start_sftp_test_server(&server_root);

    let pool = create_session_pool(
        db_path.clone(),
        create_test_profile(server.port, 1),
        Some(Arc::new(SecretString::from("pass".to_string()))),
        None,
        None,
        &TransferSettings::default(),
    );
    match russh_pool_get_handle(&pool).await {
        Err(err @ firesend_desktop::russh_client::RusshClientError::HostKeyUnknown { .. }) => {
            assert!(err.to_string().contains("receivedFingerprint"), "the UI needs the fingerprint: {err}");
        }
        Err(other) => panic!("expected HostKeyUnknown, got {other}"),
        Ok(_) => panic!("a host with no stored key must be refused"),
    }
    let host_id = app_db::canonical_host_key_id("127.0.0.1", server.port);
    assert_eq!(app_db::get_host_key(&db_path, &host_id).unwrap(), None, "no host key may be stored");
}

#[tokio::test]
async fn test_russh_pool_multi_handle_distribution() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    let db_path = tmp.path().join("test_russh_pool_dist.sqlite");
    app_db::init(&db_path).unwrap();

    let server = start_sftp_test_server(&server_root);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);
    let target_size = 3usize;
    let profile = create_test_profile(server.port, target_size);

    let defaults = TransferSettings {
        session_pool_size: Some(target_size as i64),
        ..TransferSettings::default()
    };

    let pool = create_session_pool(
        db_path.clone(),
        profile.clone(),
        Some(Arc::new(SecretString::from("pass".to_string()))),
        None,
        None,
        &defaults,
    );
    assert_eq!(pool.target_size, target_size);

    // Rewritten for the current design: the pool multiplexes SFTP channels on one SSH connection and opens another
    // only when a channel open times out, so checkouts share one handle instead of filling target_size connections.
    let h0 = russh_pool_get_handle(&pool).await.expect("Checkout 0 failed");
    let h1 = russh_pool_get_handle(&pool).await.expect("Checkout 1 failed");
    let h2 = russh_pool_get_handle(&pool).await.expect("Checkout 2 failed");
    assert_eq!(Arc::as_ptr(&h0), Arc::as_ptr(&h1), "checkouts share the multiplexed connection");
    assert_eq!(Arc::as_ptr(&h1), Arc::as_ptr(&h2), "checkouts share the multiplexed connection");
    {
        let guard = pool.state.lock().unwrap();
        assert_eq!(guard.russh_handles.len(), 1, "one healthy connection is enough");
    }

    // Several SFTP channels are open on it at the same time.
    let mut first = russh_pool_open_sftp(&pool).await.expect("first pooled SFTP channel");
    let mut second = russh_pool_open_sftp(&pool).await.expect("second pooled SFTP channel");
    assert_eq!(russh_remote_stat(&mut first, "/").await.expect("stat on channel 1").entry_type, "d");
    assert_eq!(russh_remote_stat(&mut second, "/").await.expect("stat on channel 2").entry_type, "d");
    drop((first, second));

    // Also verify russh_pool_open_sftp functions on pooled connections
    let mut sftp_stream = russh_pool_open_sftp(&pool)
        .await
        .expect("Opening pooled SFTP session failed");
    let stat = russh_remote_stat(&mut sftp_stream, "/")
        .await
        .expect("Remote stat on pooled SFTP stream failed");
    assert_eq!(stat.entry_type, "d");

    // Six more checkouts, each running a command, all on the same connection.
    let mut checkouts = Vec::new();
    for _ in 0..6 {
        let h = russh_pool_get_handle(&pool).await.expect("Checkout failed");
        checkouts.push(Arc::as_ptr(&h));

        // Verify live execution next to each checkout
        let exec_res = russh_remote_exec(&pool, "/", "echo rr_ok").await.expect("Exec failed");
        assert_eq!(exec_res.exit_code, 0);
        assert_eq!(exec_res.output.trim(), "rr_ok");
    }

    assert!(checkouts.iter().all(|ptr| *ptr == Arc::as_ptr(&h0)), "every checkout reuses the one connection");
    assert_eq!(pool.state.lock().unwrap().russh_handles.len(), 1, "the commands ran on it too");
}

#[tokio::test]
async fn test_russh_pool_eviction_on_disconnect() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    let db_path = tmp.path().join("test_russh_pool_evict.sqlite");
    app_db::init(&db_path).unwrap();

    let server = start_sftp_test_server(&server_root);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);
    let target_size = 2usize;
    let profile = create_test_profile(server.port, target_size);

    let defaults = TransferSettings {
        session_pool_size: Some(target_size as i64),
        ..TransferSettings::default()
    };

    let pool = create_session_pool(
        db_path.clone(),
        profile.clone(),
        Some(Arc::new(SecretString::from("pass".to_string()))),
        None,
        None,
        &defaults,
    );
    assert_eq!(pool.target_size, target_size);

    // Rewritten for the current design: the pool holds one multiplexed connection (a second only after a channel
    // open times out), so eviction is checked on that one connection.
    let h0 = russh_pool_get_handle(&pool).await.expect("Checkout 0 failed");
    let ptr0 = Arc::as_ptr(&h0);
    {
        let guard = pool.state.lock().unwrap();
        assert_eq!(guard.russh_handles.len(), 1);
    }

    // Forcefully disconnect handle 0 to simulate dropped connection
    h0.disconnect(russh::Disconnect::ByApplication, "test eviction", "en")
        .await
        .expect("Disconnect on h0 failed");

    // Allow the russh client actor event loop a brief moment to transition to closed state
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(h0.is_closed(), "Handle 0 must report closed");

    // Next checkout must detect that h0 is dead, prune it and reconnect
    let h1 = russh_pool_get_handle(&pool).await.expect("Replenish checkout failed");
    assert_ne!(Arc::as_ptr(&h1), ptr0, "Dead handle 0 pointer must never be returned");
    assert!(!h1.is_closed(), "Replenished handle must be open and healthy");
    {
        let guard = pool.state.lock().unwrap();
        assert_eq!(guard.russh_handles.len(), 1, "the dead connection is replaced, not kept");
        for entry in &guard.russh_handles {
            assert_ne!(Arc::as_ptr(&entry.handle), ptr0, "Dead handle must not exist in pool");
            assert!(!entry.handle.is_closed(), "All pooled handles must be active");
        }
    }

    // The new connection is fully operational
    let res = russh_remote_exec(&pool, "/", "echo alive").await.expect("Exec on the new handle failed");
    assert_eq!(res.exit_code, 0);
    assert_eq!(res.output.trim(), "alive");
}

#[test]
fn test_russh_sync_async_bridge_from_os_thread() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    let db_path = tmp.path().join("test_russh_sync_bridge.sqlite");
    app_db::init(&db_path).unwrap();

    let server = start_sftp_test_server(&server_root);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);
    let target_size = 2usize;
    let profile = create_test_profile(server.port, target_size);

    let state = create_test_app_state(db_path);

    // Prime the pool in AppState
    let password = Some(Arc::new(SecretString::from("pass".to_string())));
    prime_session_pool(&state, &profile, password, None, None);

    let profile_id = profile.id.clone();
    let state_clone = Arc::clone(&state);

    // Spawn a genuine OS thread (simulating legacy worker threads outside Tokio runtime)
    let worker_thread = std::thread::spawn(move || {
        // 1. Bridge synchronous thread to russh command exec via with_russh_pool_sync
        let exec_out = with_russh_pool_sync(&state_clone, &profile_id, |pool| async move {
            let res = russh_remote_exec(&pool, "/", "echo os_thread_ok")
                .await
                .map_err(|e| e.to_string())?;
            Ok(res.output)
        })
        .expect("with_russh_pool_sync must succeed from OS thread without Tokio panics");

        assert_eq!(exec_out.trim(), "os_thread_ok");

        // 2. Bridge synchronous thread to pooled SFTP session via with_russh_transfer_sftp_sync
        let stat_out = with_russh_transfer_sftp_sync(&state_clone, &profile_id, |mut stream| async move {
            russh_remote_stat(&mut stream, "/")
                .await
                .map_err(|e| e.to_string())
        })
        .expect("with_russh_transfer_sftp_sync must succeed from OS thread without Tokio panics");

        assert_eq!(stat_out.path, "/");
        assert_eq!(stat_out.entry_type, "d");
    });

    // Join and assert thread did not panic
    worker_thread.join().expect("Worker thread panicked!");
}

/// Round 86: whoever waited for the first connection opened a second channel on it, two round trips each time.
#[test]
fn the_first_use_takes_the_channel_that_was_opened_ahead() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(server_root.join("folder")).unwrap();
    fs::write(server_root.join("folder").join("a.txt"), b"a").unwrap();
    let db_path = tmp.path().join("first_use.sqlite");
    app_db::init(&db_path).unwrap();
    let server = start_sftp_test_server(&server_root);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);
    for _ in 0..20 {
        let profile = create_test_profile(server.port, 2);
        let state = create_test_app_state(tmp.path().join("first_use.sqlite"));
        prime_session_pool(&state, &profile, Some(Arc::new(SecretString::from("pass".to_string()))), None, None);
        std::thread::sleep(Duration::from_millis(5)); // as in the app: the sign-in is under way
        let listed = with_russh_transfer_sftp_sync(&state, &profile.id, |stream| async move {
            firesend_desktop::russh_client::russh_remote_list_quick(stream, "/folder").await
        })
        .expect("listing");
        assert_eq!(listed.list.iter().map(|entry| entry.name.as_str()).collect::<Vec<_>>(), ["a.txt"]);
        let pool = Arc::clone(&state.session_pools.lock().unwrap()[&profile.id]);
        let channels: usize = pool.state.lock().unwrap().russh_handles.iter().map(|entry| entry.channel_count()).sum();
        assert_eq!(channels, 1, "one channel was enough");
        // The folder is closed after the answer; the channel comes back in step.
        let idle = || pool.state.lock().unwrap().russh_sftp_channels.len();
        let since = std::time::Instant::now();
        while idle() == 0 && since.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(idle(), 1);
    }
}

/// Round 29 (found on the lab box): `clear_session_pools` (reset after a transfer-settings change, the autotuner,
/// a test's teardown) dropped the pooled russh SFTP channels on the calling thread; a russh channel's Drop calls
/// `tokio::spawn`, so on a thread without a Tokio runtime it panicked ("there is no reactor running").
#[test]
fn clear_session_pools_with_pooled_russh_channels_does_not_panic_outside_a_runtime() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();
    let db_path = tmp.path().join("test_clear_pools.sqlite");
    app_db::init(&db_path).unwrap();
    let server = start_sftp_test_server(&server_root);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);
    let profile = create_test_profile(server.port, 2);
    let state = create_test_app_state(db_path);
    prime_session_pool(&state, &profile, Some(Arc::new(SecretString::from("pass".to_string()))), None, None);

    // One SFTP operation returns its channel to the pool.
    with_russh_transfer_sftp_sync(&state, &profile.id, |mut stream| async move {
        russh_remote_stat(&mut stream, "/").await.map_err(|e| e.to_string())
    })
    .expect("russh stat");
    let pooled = state.session_pools.lock().unwrap()[&profile.id].state.lock().unwrap().russh_sftp_channels.len();
    assert!(pooled > 0, "the stat must leave a pooled SFTP channel");

    let cleared = std::thread::spawn({
        let state = Arc::clone(&state);
        move || firesend_desktop::ssh::clear_session_pools(&state)
    })
    .join();
    assert!(cleared.is_ok(), "clear_session_pools panicked on a thread without a Tokio runtime");
    assert!(state.session_pools.lock().unwrap().is_empty());
}
