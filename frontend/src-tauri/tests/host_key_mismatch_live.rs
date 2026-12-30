//! Round 34 (D1): a refused key of a pinned host is HOST_KEY_MISMATCH with its typed payload on every path (ssh2,
//! russh, sync, MCP, relay, CLI), filled from the stored keys the failed check read; the plain text people see is
//! unchanged; two hosts failing at once never cross payloads; Trust takes only the key the host presents now.
//! Live against tests/fixtures/host_key_server.py on ports the OS picks. Profiles use the in-process secret cache,
//! so nothing is written to the OS keyring. (The reconnect paths are in connection_state_live.rs.)

use firesend_desktop::{
    app_db,
    mcp::{
        security::{self, McpAccessMode, ProfileMcpPolicy},
        tools, McpServerContext,
    },
    models::{ConnectionTestInput, HostKeyTrustInput, ProfileInput},
    russh_client, ssh,
    state::AppState,
};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{atomic::AtomicBool, Arc};
use std::time::{Duration, Instant};

const ED25519: &str = "ssh-ed25519";
const ECDSA: &str = "ecdsa-sha2-nistp256";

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

/// The fixture with the key types in `types` (keys kept in `keys`), on `port` (0 = any free port).
fn start(keys: &Path, types: &[&str], root: &Path, port: u16) -> Server {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/host_key_server.py");
    let mut child = Command::new("python")
        .arg(script)
        .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--root"])
        .arg(root)
        .args(["--username", "user", "--password", "pass"])
        .env("HOST_KEY_DIR", keys)
        .env("HOST_KEY_TYPES", types.join(","))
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

fn fingerprint(keys: &Path, key_type: &str) -> String {
    std::fs::read_to_string(keys.join(format!("{key_type}.sha256"))).unwrap().trim().to_string()
}

fn openssh(hex: &str) -> String {
    firesend_desktop::host_key_policy::openssh_sha256(hex).unwrap()
}

fn host_id(port: u16) -> String {
    app_db::canonical_host_key_id("127.0.0.1", port)
}

fn pin(db: &Path, port: u16, key_type: &str, hex: &str) {
    assert!(app_db::add_host_key(db, &host_id(port), key_type, hex, "dialog", false).unwrap());
}

fn rows(db: &Path) -> Vec<(String, String, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn.prepare("SELECT host, key_type, fingerprint FROM host_keys ORDER BY host, key_type").unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

/// A saved profile whose password lives only in this process (no keyring), with MCP full access.
fn profile(db: &Path, id: &str, port: u16) {
    let input = ProfileInput {
        id: Some(id.into()),
        name: id.into(),
        host: "127.0.0.1".into(),
        port: port as i64,
        username: "user".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        protocol: Some(Some("sftp".into())),
        ..Default::default()
    };
    app_db::save_profile(db, &input).unwrap();
    ssh::set_ephemeral_secret(id, Some(Arc::new(secrecy::SecretString::from("pass".to_string()))), None, None);
    let policy = ProfileMcpPolicy { access_mode: McpAccessMode::FullAccess, allowed_remote_root: None, allowed_local_root: None };
    security::set_profile_policy(db, id, &policy).unwrap();
}

/// ssh2 connect as the connection dialog makes it: the error string, as the UI gets it.
fn ssh2(db: &Path, port: u16) -> Result<(), String> {
    let input: ConnectionTestInput =
        serde_json::from_value(json!({"host": "127.0.0.1", "port": port, "username": "user", "password": "pass"})).unwrap();
    let response = ssh::connection_test(db, input);
    if response.ok {
        Ok(())
    } else {
        Err(response.error.unwrap_or_default())
    }
}

fn russh(db: &Path, port: u16) -> Result<(), String> {
    let password = secrecy::SecretString::from("pass".to_string());
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        russh_client::open_russh_session_raw_verified("127.0.0.1", port, "user", Some(&password), None, None, db, None)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    })
}

/// The error must be exactly the payload JSON (no prefix: the UI parses it) for this host.
#[track_caller]
fn payload(error: &str, port: u16) -> Value {
    let value: Value = serde_json::from_str(error).unwrap_or_else(|_| panic!("not a payload: {error}"));
    assert_eq!(value["code"], "HOST_KEY_MISMATCH", "{error}");
    assert_eq!(value["host"], host_id(port), "{error}");
    assert_eq!(value["port"], port, "{error}");
    value
}

/// Presented key and stored keys of a payload.
#[track_caller]
fn assert_keys(value: &Value, presented: (&str, &str), stored: &[(&str, &str)]) {
    assert_eq!(value["keyTypePresented"], presented.0, "{value}");
    assert_eq!(value["presentedFingerprint"], openssh(presented.1), "{value}");
    assert_eq!(value["receivedFingerprint"], presented.1, "the connect dialog's field: {value}");
    let got: Vec<(String, String)> = value["stored"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| (k["keyType"].as_str().unwrap_or_default().to_string(), k["fingerprint"].as_str().unwrap().to_string()))
        .collect();
    let want: Vec<(String, String)> = stored.iter().map(|(t, hex)| (t.to_string(), openssh(hex))).collect();
    assert_eq!(got, want, "{value}");
    assert_eq!(value["knownFingerprint"], stored[0].1, "{value}");
    assert!(value["stored"][0]["firstTrusted"].is_i64(), "{value}");
}

/// `firesend <args> --db <db>` in batch mode (stdin from the null device): (success, stdout + stderr).
fn cli(dir: &Path, db: &Path, args: &[&str]) -> (bool, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_firesend"))
        .args(args)
        .arg("--db")
        .arg(db)
        .env("FIRESEND_DATA_DIR", dir)
        .env("SSH_AUTH_SOCK", dir.join("no-agent"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run firesend");
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(started.elapsed() < Duration::from_secs(90), "firesend {args:?} did not finish in 90 s");
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut output = String::new();
    child.stdout.take().unwrap().read_to_string(&mut output).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut output).unwrap();
    (status.success(), output)
}


/// A pinned Ed25519 host whose server now shows another Ed25519 key (same-type change, no Trust) and a second,
/// healthy pinned host: every path returns the payload of the changed host, the plain text is exactly what each
/// engine showed before, and nothing (MCP and the batch-mode CLI included) writes a pin.
#[test]
fn mismatch_payload_on_every_path_and_the_plain_text_is_unchanged() {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (keys, mitm_keys, keys_b) = (dir.path().join("keys"), dir.path().join("mitm"), dir.path().join("keys_b"));
    let state: Arc<AppState> = firesend_desktop::mcp::create_headless_app_state(db.clone());

    let server = start(&keys, &[ED25519], &root, 0);
    let port = server.port;
    let ed = fingerprint(&keys, ED25519);
    pin(&db, port, ED25519, &ed);
    ssh2(&db, port).unwrap(); // sets "last seen"
    drop(server);
    let _server = start(&mitm_keys, &[ED25519], &root, port);
    let mitm = fingerprint(&mitm_keys, ED25519);
    let healthy = start(&keys_b, &[ED25519], &root, 0);
    pin(&db, healthy.port, ED25519, &fingerprint(&keys_b, ED25519));
    profile(&db, "changed", port);
    profile(&db, "healthy", healthy.port);
    let pins_before = rows(&db);
    let ssh2_text = format!("HOST_KEY_MISMATCH: Host key changed before authentication. Expected {ed}, got {mitm} (ssh-ed25519)");
    let russh_text =
        format!("HOST_KEY_MISMATCH: Host key changed before authentication for host {}. Expected {ed}, received {mitm}", host_id(port));
    let check = |what: &str, error: &str, text: &str| {
        let value = payload(error, port);
        assert_keys(&value, (ED25519, &mitm), &[(ED25519, &ed)]);
        assert!(value["stored"][0]["lastSeen"].is_i64(), "{what}: {value}");
        assert_eq!(value["trustAllowed"], false, "{what}: same-type change has no Trust");
        assert!(value["trustRefusedReason"].as_str().unwrap().contains("already trusts another ssh-ed25519 key"), "{what}: {value}");
        assert_eq!(value["error"], text, "{what}: the plain text is unchanged");
    };

    check("ssh2", &ssh2(&db, port).expect_err("ssh2"), &ssh2_text);
    check("russh", &russh(&db, port).expect_err("russh"), &russh_text);

    // Sync: the remote scan of the sync planner (russh pool first, then the ssh2 pool).
    let scanned = firesend_desktop::sync_plan::walk_remote_sync(&state, "changed", "/", &AtomicBool::new(false), None);
    check("sync", &scanned.err().expect("sync scan refused"), &ssh2_text);

    // Relay: the ssh2 relay takes one pooled session per server; the changed one refuses with its own payload.
    let relayed = ssh::with_two_transfer_sftps(&state, "healthy", "changed", |_, _| Ok(()));
    check("relay", &relayed.err().expect("relay refused"), &ssh2_text);
    let relayed = russh_client::with_two_russh_transfer_sftps_sync(&state, "healthy", "changed", |_, _| async { Ok(()) });
    check("russh relay", &relayed.err().expect("russh relay refused"), &russh_text);

    // MCP: the error an AI client gets is the payload; MCP never writes a pin.
    let ctx = Arc::new(McpServerContext::new(Arc::clone(&state), None));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mcp = |tool: &str, args: Value| rt.block_on(tools::dispatch_tool_call(&ctx, tool, &args));
    check("MCP test_connection", &mcp("firesend_test_connection", json!({"profile_id": "changed"})).expect_err("MCP"), &russh_text);
    check("MCP list", &mcp("firesend_list_remote_dir", json!({"profile_id": "changed", "path": "/"})).expect_err("MCP"), &russh_text);
    let listed = mcp("firesend_list_remote_dir", json!({"profile_id": "healthy", "path": "/"}));
    assert!(listed.is_ok(), "the other host still works: {listed:?}");

    // CLI (batch mode): the line people read is the plain text, never the JSON.
    let p = port.to_string();
    let (ok, out) = cli(dir.path(), &db, &["ls", "/", "--host", "127.0.0.1", "--port", &p, "--user", "user"]);
    assert!(!ok, "{out}");
    assert!(out.lines().any(|line| line == format!("Command failed: {ssh2_text}")), "{out}");
    assert!(!out.lines().any(|line| line.starts_with("Command failed:") && line.contains('{')), "{out}");

    assert_eq!(rows(&db), pins_before, "no path wrote a pin");
    let refused = ssh::trust_host_key(&db, &HostKeyTrustInput { host: host_id(port), fingerprint: mitm.clone() });
    assert_eq!(refused.code.as_deref(), Some("HOST_KEY_TRUST_REFUSED"), "{:?}", refused.error);
    assert_eq!(rows(&db), pins_before);
}

/// Two pinned hosts whose servers both show a new ECDSA key, refused at the same time on both engines from many
/// threads: every payload names its own host, port, presented key and stored key; Trust of the other host's key
/// is refused, Trust of a host's own presented key works.
#[test]
fn two_hosts_failing_at_once_never_cross_payloads() {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    app_db::init(&db).unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let mut hosts = Vec::new();
    for name in ["a", "b"] {
        let keys = dir.path().join(format!("keys_{name}"));
        let mitm_keys = dir.path().join(format!("mitm_{name}"));
        let server = start(&keys, &[ED25519], &root, 0);
        let port = server.port;
        let ed = fingerprint(&keys, ED25519);
        pin(&db, port, ED25519, &ed);
        drop(server);
        let server = start(&mitm_keys, &[ECDSA], &root, port);
        hosts.push((server, port, ed, fingerprint(&mitm_keys, ECDSA)));
    }
    let pins_before = rows(&db);

    let threads: Vec<_> = (0..8)
        .map(|n| {
            let (port, ed, mitm) = (hosts[n % 2].1, hosts[n % 2].2.clone(), hosts[n % 2].3.clone());
            let db = db.clone();
            std::thread::spawn(move || {
                for _ in 0..3 {
                    let error = if n % 4 < 2 { ssh2(&db, port) } else { russh(&db, port) }.expect_err("refused");
                    let value = payload(&error, port);
                    assert_keys(&value, (ECDSA, &mitm), &[(ED25519, &ed)]);
                    assert_eq!(value["trustAllowed"], true, "a key of a new type may be added: {value}");
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().expect("a payload crossed hosts");
    }
    assert_eq!(rows(&db), pins_before);

    let trust = |port: u16, fp: &str| ssh::trust_host_key(&db, &HostKeyTrustInput { host: host_id(port), fingerprint: fp.to_string() });
    let (a, b) = (&hosts[0], &hosts[1]);
    for (port, other) in [(a.1, &b.3), (b.1, &a.3)] {
        let refused = trust(port, other);
        assert_eq!(refused.code.as_deref(), Some("HOST_KEY_TRUST_REFUSED"), "{:?}", refused.error);
        assert!(refused.error.unwrap_or_default().contains("not the key you confirmed"));
    }
    assert_eq!(rows(&db), pins_before, "another host's key was never pinned");
    for (_, port, _, mitm) in &hosts {
        assert!(trust(*port, &openssh(mitm)).ok, "its own presented key");
        ssh2(&db, *port).unwrap();
    }
}

/// A dialog left open while the server's key changed again is stale: Trust of the key it shows is refused and
/// nothing is written; Trust of the key the server presents now is added next to the pin.
#[test]
fn a_stale_fingerprint_is_refused() {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    app_db::init(&db).unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let keys = dir.path().join("keys");
    let server = start(&keys, &[ED25519], &root, 0);
    let port = server.port;
    let ed = fingerprint(&keys, ED25519);
    pin(&db, port, ED25519, &ed);
    drop(server);

    let first_keys = dir.path().join("first");
    let server = start(&first_keys, &[ECDSA], &root, port);
    let first = fingerprint(&first_keys, ECDSA);
    let shown = payload(&ssh2(&db, port).expect_err("first change"), port);
    assert_keys(&shown, (ECDSA, &first), &[(ED25519, &ed)]);
    drop(server);

    let second_keys = dir.path().join("second");
    let _server = start(&second_keys, &[ECDSA], &root, port);
    let second = fingerprint(&second_keys, ECDSA);
    assert_keys(&payload(&russh(&db, port).expect_err("second change"), port), (ECDSA, &second), &[(ED25519, &ed)]);

    let pins_before = rows(&db);
    let stale = ssh::trust_host_key(
        &db,
        &HostKeyTrustInput { host: shown["host"].as_str().unwrap().into(), fingerprint: shown["receivedFingerprint"].as_str().unwrap().into() },
    );
    assert!(!stale.ok && stale.code.as_deref() == Some("HOST_KEY_TRUST_REFUSED"), "{:?}", stale.error);
    assert!(stale.error.as_deref().unwrap().contains(&openssh(&second)), "names the key presented now: {:?}", stale.error);
    assert_eq!(rows(&db), pins_before, "a stale Trust writes nothing");
    let trusted = ssh::trust_host_key(&db, &HostKeyTrustInput { host: host_id(port), fingerprint: second.clone() });
    assert!(trusted.ok, "{:?}", trusted.error);
    assert_eq!(rows(&db).len(), 2);
    ssh2(&db, port).unwrap();
}
