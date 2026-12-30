//! Round 23: the primary session's state (`connection:state`), `connection_alive` and `connection_reconnect`, live
//! against tests/fixtures/host_key_server.py (tools/sftp_test_server.py with a chosen host key) on a port the OS
//! picks. The server is killed and restarted on that port; then restarted with another key.

use firesend_desktop::{
    app_db, connection_state,
    models::{ConnectionOpenInput, ConnectionState, ConnectionStatePayload, HostKeyTrustInput},
    progress_batcher::ProgressBatcher,
    ssh,
    state::{AppState, TransferAutotuneState},
};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

const ED25519: &str = "ssh-ed25519";

/// The connection_state listener and tracker are process-wide; `cargo test` runs this file's tests on parallel
/// threads (nextest runs one process per test), so they take turns.
static SERIAL: Mutex<()> = Mutex::new(());

struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts the fixture with the Ed25519 key kept in `keys`, on `port` (0 = any free port).
fn start(keys: &Path, root: &Path, port: u16) -> Server {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/host_key_server.py");
    let mut child = Command::new("python")
        .arg(script)
        .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--root"])
        .arg(root)
        .args(["--username", "user", "--password", "pass"])
        .env("HOST_KEY_DIR", keys)
        .env("HOST_KEY_TYPES", ED25519)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start tests/fixtures/host_key_server.py");
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let port = loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "fixture exited before listening");
        if let Some(rest) = line.split("listening on ").nth(1) {
            let digits: String = rest.split_once(':').unwrap().1.chars().take_while(char::is_ascii_digit).collect();
            break digits.parse::<u16>().unwrap();
        }
    };
    std::thread::spawn(move || for _ in reader.lines() {});
    Server { child, port }
}

fn app_state(db_path: PathBuf) -> Arc<AppState> {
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
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    })
}

/// Makes the primary session look idle past the 30 s threshold, so the next connection_alive goes to the network.
fn age_session(state: &AppState) {
    let id = state.active_session_id.lock().unwrap().clone().unwrap();
    let arc = state.sessions.lock().unwrap().get(&id).cloned().unwrap();
    arc.lock().unwrap().last_used = Instant::now() - Duration::from_secs(31);
}

fn last_used_age(state: &AppState) -> Duration {
    let id = state.active_session_id.lock().unwrap().clone().unwrap();
    let arc = state.sessions.lock().unwrap().get(&id).cloned().unwrap();
    let age = arc.lock().unwrap().last_used.elapsed();
    age
}

fn alive(state: &AppState) -> ConnectionStatePayload {
    let response = ssh::connection_alive(state);
    assert!(response.ok, "{:?}", response.error);
    response.data.unwrap()
}

/// (state, reason) of the events since the last call.
fn drain(events: &Mutex<Vec<ConnectionStatePayload>>) -> Vec<(ConnectionState, Option<String>)> {
    events.lock().unwrap().drain(..).map(|p| (p.state, p.reason)).collect()
}

fn pins(db: &Path, port: u16) -> Vec<String> {
    let host = app_db::canonical_host_key_id("127.0.0.1", port);
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn.prepare("SELECT fingerprint FROM host_keys WHERE host = ?1 ORDER BY fingerprint").unwrap();
    stmt.query_map([host], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// Killed server: connection_alive says "disconnected"; restarted: connection_reconnect brings "connected" back on the
/// same session id; a failing operation reports reconnecting -> disconnected; a server that comes back with another
/// key is refused on reconnect ("Server key changed") and its pin is untouched; a user Disconnect has no reason.
#[test]
fn drop_detected_reconnect_restores_and_a_changed_key_is_refused() {
    use ConnectionState::*;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    let _forget = firesend_desktop::test_dir::ForgetProfiles(db.clone());
    app_db::init(&db).unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let keys = dir.path().join("keys");
    let other_keys = dir.path().join("other_keys");
    let state = app_state(db.clone());
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    connection_state::set_listener(Some(Arc::new(move |p: &ConnectionStatePayload| sink.lock().unwrap().push(p.clone()))));

    let server = start(&keys, &root, 0);
    let port = server.port;
    // Trust the fixture's key the way the UI does (HOST_KEY_UNKNOWN -> trust).
    let refused = ssh::open_session_raw_verified("127.0.0.1", port as i64, "user", None, None, None, None).err().unwrap();
    let details: serde_json::Value = serde_json::from_str(&refused).unwrap();
    let trust = HostKeyTrustInput {
        host: details["host"].as_str().unwrap().to_string(),
        fingerprint: details["receivedFingerprint"].as_str().unwrap().to_string(),
    };
    assert!(ssh::trust_host_key(&db, &trust).ok);
    let pinned = pins(&db, port);
    assert_eq!(pinned.len(), 1);

    let profile_id = format!("prof_r23_{}", uuid::Uuid::new_v4().simple());
    let open: ConnectionOpenInput = serde_json::from_value(serde_json::json!({
        "profile": {"id": profile_id, "name": "r23", "host": "127.0.0.1", "port": port, "username": "user",
                    "authKind": "password", "defaultRemotePath": "/", "protocol": "sftp"},
        "secret": {"password": "pass"},
        "fingerprint": null,
    }))
    .unwrap();
    let opened = ssh::connection_open(&state, open);
    assert!(opened.ok, "{:?}", opened.error);
    let session_id = opened.data.unwrap().session_id;
    assert_eq!(drain(&events), vec![(Connected, None)], "open reports connected");

    // Fresh session: answered from state, no network, no event.
    let fresh = alive(&state);
    assert_eq!((fresh.state, fresh.session_id.as_str(), fresh.profile_id.as_str()), (Connected, session_id.as_str(), profile_id.as_str()));
    // Busy session (lock held, as by a running browse call): alive without waiting.
    {
        let arc = state.sessions.lock().unwrap().get(&session_id).cloned().unwrap();
        let _busy = arc.lock().unwrap();
        let started = Instant::now();
        assert_eq!(alive(&state).state, Connected);
        assert!(started.elapsed() < Duration::from_secs(1), "a busy session must not be waited for");
    }
    // Idle past 30 s with the server up: one round trip, still connected, last_used refreshed.
    age_session(&state);
    assert_eq!(alive(&state).state, Connected);
    assert!(last_used_age(&state) < Duration::from_secs(5), "the probe went to the server");
    assert_eq!(drain(&events), vec![], "no change, no event");

    // Server killed: the next check (idle) sees it.
    drop(server);
    age_session(&state);
    let started = Instant::now();
    let dead = alive(&state);
    assert!(started.elapsed() < Duration::from_secs(10), "probe is bounded: {:?}", started.elapsed());
    assert_eq!((dead.state, dead.reason.as_deref()), (Disconnected, Some(connection_state::REASON_LOST)));
    assert_eq!(drain(&events), vec![(Disconnected, Some(connection_state::REASON_LOST.to_string()))]);
    assert_eq!(alive(&state).state, Disconnected, "stays disconnected without a reconnect");
    assert_eq!(drain(&events), vec![], "reported once");

    // Reconnect while the server is still down: Server unreachable.
    let failed = ssh::connection_reconnect(&state);
    assert!(!failed.ok);
    assert_eq!(
        drain(&events),
        vec![(Reconnecting, None), (Disconnected, Some("Server unreachable".to_string()))],
        "{:?}",
        failed.error
    );

    // Server back on the same port with the same key: reconnect -> connected, same session id.
    let server = start(&keys, &root, port);
    let back = ssh::connection_reconnect(&state);
    assert!(back.ok, "{:?}", back.error);
    let back = back.data.unwrap();
    assert_eq!((back.state, back.session_id.as_str()), (Connected, session_id.as_str()));
    assert_eq!(drain(&events), vec![(Reconnecting, None), (Connected, None)]);
    age_session(&state);
    assert_eq!(alive(&state).state, Connected, "the new session answers");
    assert_eq!(ssh::active_connection(&state).data.unwrap().session_id, session_id);

    // An operation on the primary session that hits the dead transport: reconnecting, then disconnected.
    // (remote_stat tries the russh pool first; with the server down it falls back to the ssh2 primary session.)
    drop(server);
    let listed = ssh::remote_stat(&state, "/");
    assert!(!listed.ok, "server is down");
    let seen = drain(&events);
    assert_eq!(
        seen.first().map(|e| e.0),
        Some(Reconnecting),
        "transport error on an operation is reported: {seen:?} (error {:?})",
        listed.error
    );
    assert_eq!(seen.last(), Some(&(Disconnected, Some("Server unreachable".to_string()))), "{seen:?}");

    // The server comes back with another key: the reconnect is refused before login and nothing is trusted.
    let server = start(&other_keys, &root, port);
    let refused = ssh::connection_reconnect(&state);
    assert!(!refused.ok);
    assert!(refused.error.as_deref().unwrap_or_default().contains("HOST_KEY_MISMATCH"), "{:?}", refused.error);
    assert_eq!(drain(&events), vec![(Reconnecting, None), (Disconnected, Some("Server key changed".to_string()))]);
    assert_eq!(pins(&db, port), pinned, "the pin is unchanged");
    drop(server);

    // User Disconnect: disconnected without a reason.
    assert!(ssh::connection_close(&state).ok);
    assert_eq!(drain(&events), vec![(Disconnected, None)]);
    assert!(!ssh::connection_alive(&state).ok, "no session after Disconnect");

    connection_state::set_listener(None);
    ssh::delete_profile(&db, &profile_id); // removes the test's keyring entry
}

/// (state as the event sends it, reason) of the events since the last call.
fn drain_json(events: &Mutex<Vec<ConnectionStatePayload>>) -> Vec<(String, Option<String>)> {
    events
        .lock()
        .unwrap()
        .drain(..)
        .map(|p| (serde_json::to_value(p.state).unwrap().as_str().unwrap().to_string(), p.reason))
        .collect()
}

fn s(state: &str, reason: Option<&str>) -> (String, Option<String>) {
    (state.to_string(), reason.map(str::to_string))
}

/// Round 34 (D9): every silent reconnect of the primary session checks the pins as they are now, never a key the
/// session remembers. The server is killed and restarted on its port while the session is open (a forced drop);
/// the next browse call reconnects: unchanged pin -> silent reconnect; pin removed meanwhile -> refused, nothing
/// trusted, "needsTrust" (sticky, no retry by itself), HOST_KEY_UNKNOWN, also from the russh pool and
/// connection_reconnect; another key -> HOST_KEY_MISMATCH payload, "Server key changed".
#[test]
fn silent_reconnect_checks_the_current_pins() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    let _forget = firesend_desktop::test_dir::ForgetProfiles(db.clone());
    app_db::init(&db).unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "hello").unwrap();
    let (keys, other_keys) = (dir.path().join("keys"), dir.path().join("other_keys"));
    let state = app_state(db.clone());
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    connection_state::set_listener(Some(Arc::new(move |p: &ConnectionStatePayload| sink.lock().unwrap().push(p.clone()))));
    let lost = Some(connection_state::REASON_LOST);

    let server = start(&keys, &root, 0);
    let port = server.port;
    let host = app_db::canonical_host_key_id("127.0.0.1", port);
    let refused = ssh::open_session_raw_verified("127.0.0.1", port as i64, "user", None, None, None, None).err().unwrap();
    let details: serde_json::Value = serde_json::from_str(&refused).unwrap();
    let key = details["receivedFingerprint"].as_str().unwrap().to_string();
    let trust = |fingerprint: &str| ssh::trust_host_key(&db, &HostKeyTrustInput { host: host.clone(), fingerprint: fingerprint.into() });
    assert!(trust(&key).ok);
    let pinned = pins(&db, port);

    let profile_id = format!("prof_r34_{}", uuid::Uuid::new_v4().simple());
    let open: ConnectionOpenInput = serde_json::from_value(serde_json::json!({
        "profile": {"id": profile_id, "name": "r34", "host": "127.0.0.1", "port": port, "username": "user",
                    "authKind": "password", "defaultRemotePath": "/", "protocol": "sftp"},
        "secret": {"password": "pass"},
        "fingerprint": null,
    }))
    .unwrap();
    let opened = ssh::connection_open(&state, open);
    assert!(opened.ok, "{:?}", opened.error);
    let session_id = opened.data.unwrap().session_id;
    assert_eq!(drain_json(&events), vec![s("connected", None)]);
    let read = |state: &AppState| ssh::remote_read_text(state, "/a.txt");

    // Unchanged pin: the forced drop is repaired without a word from the user.
    drop(server);
    let server = start(&keys, &root, port);
    let back = read(&state);
    assert!(back.ok, "{:?}", back.error);
    assert_eq!(back.data.unwrap().content, "hello");
    assert_eq!(drain_json(&events), vec![s("reconnecting", lost), s("connected", None)]);
    assert_eq!(pins(&db, port), pinned);

    // The pool holds an idle channel on the connection about to die: it must never be handed out again.
    let pool = ssh::ensure_session_pool(&state, &profile_id).unwrap();
    let idle = tauri::async_runtime::block_on(firesend_desktop::russh_client::russh_pool_open_sftp(&pool)).expect("pooled channel");
    firesend_desktop::russh_client::russh_pool_return_sftp(&pool, idle);
    assert!(!pool.state.lock().unwrap().russh_sftp_channels.is_empty(), "the idle channel is pooled");

    // The pin is removed while connected (Known Hosts), then the connection drops: the reconnect is refused even
    // though the server shows the very key the session was opened with, and nothing is trusted again.
    let removed = ssh::known_host_remove(
        &db,
        &serde_json::from_value(serde_json::json!({"host": host, "keyType": ED25519, "fingerprint": key})).unwrap(),
    );
    assert!(removed.ok, "{:?}", removed.error);
    assert!(pins(&db, port).is_empty());
    drop(server);
    let server = start(&keys, &root, port);
    let refused = read(&state);
    assert!(!refused.ok, "a reconnect took a key with no pin");
    let error = refused.error.unwrap_or_default();
    let unknown: serde_json::Value = serde_json::from_str(&error).unwrap_or_else(|_| panic!("not HOST_KEY_UNKNOWN JSON: {error}"));
    assert_eq!((unknown["code"].as_str(), unknown["host"].as_str()), (Some("HOST_KEY_UNKNOWN"), Some(host.as_str())), "{error}");
    assert_eq!(unknown["receivedFingerprint"].as_str(), Some(key.as_str()));
    let needs_trust = Some("Server key not trusted");
    assert_eq!(drain_json(&events), vec![s("reconnecting", lost), s("needsTrust", needs_trust)]);
    let sticky = alive(&state);
    assert_eq!((serde_json::to_value(sticky.state).unwrap(), sticky.reason.as_deref()), (serde_json::json!("needsTrust"), needs_trust));
    assert!(pins(&db, port).is_empty(), "nothing re-trusted");
    // The transfer pool (russh) checks the same pins.
    let pool = ssh::ensure_session_pool(&state, &profile_id).unwrap();
    let pooled = tokio::runtime::Runtime::new().unwrap().block_on(firesend_desktop::russh_client::russh_pool_open_sftp(&pool));
    let pool_error = pooled.err().expect("the pool took a key with no pin").to_string();
    assert!(pool_error.contains("HOST_KEY_UNKNOWN"), "{pool_error}");
    // The user's Reconnect is refused the same way; then Trust and Reconnect bring the session back.
    let again = ssh::connection_reconnect(&state);
    assert!(again.error.as_deref().unwrap_or_default().contains("HOST_KEY_UNKNOWN"), "{:?}", again.error);
    assert_eq!(drain_json(&events), vec![s("reconnecting", None), s("needsTrust", needs_trust)]);
    assert!(pins(&db, port).is_empty());
    assert!(trust(&key).ok);
    let back = ssh::connection_reconnect(&state);
    assert!(back.ok, "{:?}", back.error);
    assert_eq!(back.data.unwrap().session_id, session_id);
    assert_eq!(drain_json(&events), vec![s("reconnecting", None), s("connected", None)]);

    // Another key after a drop: the D1 payload, "Server key changed", the pin untouched.
    drop(server);
    let _server = start(&other_keys, &root, port);
    let other = std::fs::read_to_string(other_keys.join(format!("{ED25519}.sha256"))).unwrap().trim().to_string();
    let changed = read(&state);
    let error = changed.error.unwrap_or_default();
    let payload: serde_json::Value = serde_json::from_str(&error).unwrap_or_else(|_| panic!("not a mismatch payload: {error}"));
    assert_eq!(payload["code"], "HOST_KEY_MISMATCH", "{error}");
    assert_eq!((payload["host"].as_str(), payload["port"].as_u64()), (Some(host.as_str()), Some(port as u64)));
    assert_eq!(payload["receivedFingerprint"].as_str(), Some(other.as_str()));
    assert_eq!(payload["knownFingerprint"].as_str(), Some(key.as_str()));
    assert_eq!(payload["trustAllowed"], false);
    assert_eq!(drain_json(&events), vec![s("reconnecting", lost), s("disconnected", Some("Server key changed"))]);
    assert_eq!(pins(&db, port), pinned);

    connection_state::set_listener(None);
    ssh::delete_profile(&db, &profile_id); // removes the test's keyring entry
}

/// (session id, state, reason) of the events since the last call.
fn drain_by_session(events: &Mutex<Vec<ConnectionStatePayload>>) -> Vec<(String, ConnectionState, Option<String>)> {
    events.lock().unwrap().drain(..).map(|p| (p.session_id, p.state, p.reason)).collect()
}

/// Round 39 item 9: folder size, a remote command and a relay report `connection:state` when their connection drops,
/// with the browse path's events: "reconnecting" (connection lost), then "disconnected" (server unreachable). The
/// relay pane's session reports "connected" when opened and "disconnected" when closed, as the browse pane does.
#[test]
fn folder_size_remote_command_and_relay_report_a_dropped_connection() {
    use ConnectionState::*;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    let _forget = firesend_desktop::test_dir::ForgetProfiles(db.clone());
    app_db::init(&db).unwrap();
    let state = app_state(db.clone());
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    connection_state::set_listener(Some(Arc::new(move |p: &ConnectionStatePayload| sink.lock().unwrap().push(p.clone()))));
    let lost = (Reconnecting, Some(connection_state::REASON_LOST.to_string()));
    let unreachable = (Disconnected, Some("Server unreachable".to_string()));

    let (root_a, root_b) = (dir.path().join("a"), dir.path().join("b"));
    std::fs::create_dir_all(root_a.join("sub")).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();
    std::fs::write(root_a.join("sub/f.txt"), "hello").unwrap();
    let (keys_a, keys_b) = (dir.path().join("keys_a"), dir.path().join("keys_b"));
    let server_a = start(&keys_a, &root_a, 0);
    let server_b = start(&keys_b, &root_b, 0);
    for port in [server_a.port, server_b.port] {
        let refused = ssh::open_session_raw_verified("127.0.0.1", port as i64, "user", None, None, None, None).err().unwrap();
        let details: serde_json::Value = serde_json::from_str(&refused).unwrap();
        let trust = HostKeyTrustInput {
            host: details["host"].as_str().unwrap().to_string(),
            fingerprint: details["receivedFingerprint"].as_str().unwrap().to_string(),
        };
        assert!(ssh::trust_host_key(&db, &trust).ok);
    }
    let open = |id: &str, port: u16| -> ConnectionOpenInput {
        serde_json::from_value(serde_json::json!({
            "profile": {"id": id, "name": id, "host": "127.0.0.1", "port": port, "username": "user",
                        "authKind": "password", "defaultRemotePath": "/", "protocol": "sftp", "allowRemoteExec": true},
            "secret": {"password": "pass"},
            "fingerprint": null,
        }))
        .unwrap()
    };
    let (id_a, id_b) = (format!("prof_r39_a_{}", uuid::Uuid::new_v4().simple()), format!("prof_r39_b_{}", uuid::Uuid::new_v4().simple()));
    let primary = ssh::connection_open(&state, open(&id_a, server_a.port));
    assert!(primary.ok, "{:?}", primary.error);
    let primary = primary.data.unwrap().session_id;
    assert_eq!(drain_by_session(&events), vec![(primary.clone(), Connected, None)]);

    // Folder size with the server gone.
    let port_a = server_a.port;
    drop(server_a);
    let size = ssh::remote_dir_size(&state, "/");
    assert!(!size.ok, "server is down: {:?}", size.data);
    let seen = drain_by_session(&events);
    assert_eq!(seen.first(), Some(&(primary.clone(), lost.0, lost.1.clone())), "folder size: {seen:?} ({:?})", size.error);
    assert_eq!(seen.last(), Some(&(primary.clone(), unreachable.0, unreachable.1.clone())), "folder size: {seen:?}");

    // A remote command, after the server came back and the pane reconnected.
    let server_a = start(&keys_a, &root_a, port_a);
    assert!(ssh::connection_reconnect(&state).ok);
    drain_by_session(&events);
    drop(server_a);
    let ran = ssh::remote_exec(&state, "/", "echo hi");
    assert!(!ran.ok, "server is down: {:?}", ran.data);
    let seen = drain_by_session(&events);
    assert_eq!(seen.first(), Some(&(primary.clone(), lost.0, lost.1.clone())), "remote command: {seen:?} ({:?})", ran.error);
    assert_eq!(seen.last(), Some(&(primary.clone(), unreachable.0, unreachable.1.clone())), "remote command: {seen:?}");

    // A relay to the relay pane's server, gone: that pane reports it (the browse pane's server is up again).
    let server_a = start(&keys_a, &root_a, port_a);
    assert!(ssh::connection_reconnect(&state).ok);
    drain_by_session(&events);
    let relay = ssh::connection_open_secondary(&state, open(&id_b, server_b.port));
    assert!(relay.ok, "{:?}", relay.error);
    let relay = relay.data.unwrap().session_id;
    assert_eq!(drain_by_session(&events), vec![(relay.clone(), Connected, None)], "the relay pane reports connected");
    drop(server_b);
    let relayed = firesend_desktop::transfer::enqueue_remote_relay(
        Arc::new(firesend_desktop::transfer::MockTransferObserver::new()),
        Arc::clone(&state),
        firesend_desktop::models::RemoteRelayRequest {
            // A folder: queueing it creates the folder on the relay server. A single file is queued without asking that
            // server anything, so a pooled session not yet seen as dead let it through.
            remote_paths: vec!["/sub".into()],
            remote_dest_dir: "/".into(),
            dest_profile_id: id_b.clone(),
        },
    );
    assert!(!relayed.ok, "relay server is down");
    let seen = drain_by_session(&events);
    assert!(seen.iter().all(|(session, _, _)| *session == relay), "only the relay pane changed: {seen:?}");
    assert_eq!(seen.first(), Some(&(relay.clone(), lost.0, lost.1.clone())), "relay: {seen:?} ({:?})", relayed.error);
    assert_eq!(seen.last(), Some(&(relay.clone(), unreachable.0, unreachable.1.clone())), "relay: {seen:?}");

    assert!(ssh::connection_close_secondary(&state).ok);
    assert_eq!(drain_by_session(&events), vec![(relay.clone(), Disconnected, None)], "relay pane closed");
    assert!(ssh::connection_close(&state).ok);
    drop(server_a);
    connection_state::set_listener(None);
    ssh::delete_profile(&db, &id_a);
    ssh::delete_profile(&db, &id_b);
}
