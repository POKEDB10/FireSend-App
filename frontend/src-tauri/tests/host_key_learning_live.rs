//! Round 36: authenticated host-key learning (`hostkeys-00@openssh.com` + `hostkeys-prove-00@openssh.com`, russh).
//! On a connection whose key matched a pin of that exact host id, the keys the server announces after login of a key
//! type with no pin are each proven, and only a proven key is stored (add-only, history `learned`). Live against
//! tests/fixtures/host_key_server.py with HOST_KEY_ANNOUNCE=1 (asyncssh 2.24 announces and proves like OpenSSH; the
//! fixture's HOST_KEY_PROVE mode makes it misbehave) on ports the OS picks. Every prove request the fixture gets is a
//! line on its stdout, which the tests read to know a proof was asked for and answered.

use firesend_desktop::{app_db, host_key_policy, models::ConnectionTestInput, russh_client, ssh};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const ED25519: &str = "ssh-ed25519";
const ECDSA: &str = "ecdsa-sha2-nistp256";
const RSA: &str = "ssh-rsa";
/// After the fixture answered (or ignored) a proof: time for the client to check it and write (or not).
const SETTLE: Duration = Duration::from_millis(1500);

struct Server {
    child: Child,
    port: u16,
    lines: mpsc::Receiver<String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    /// The next `hostkeys-prove` line within `wait`, or None.
    fn prove_request(&self, wait: Duration) -> Option<String> {
        let until = Instant::now() + wait;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok(line) if line.starts_with("hostkeys-prove") => return Some(line.trim().to_string()),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
        None
    }
}

/// The fixture presenting `types` (keys kept in `keys`); `prove` = Some(mode) announces its keys after login.
fn start(keys: &Path, types: &[&str], prove: Option<&str>, root: &Path, port: u16) -> Server {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/host_key_server.py");
    let mut command = Command::new("python");
    command
        .arg(script)
        .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--root"])
        .arg(root)
        .args(["--username", "user", "--password", "pass"])
        .env("HOST_KEY_DIR", keys)
        .env("HOST_KEY_TYPES", types.join(","))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if let Some(mode) = prove {
        command.env("HOST_KEY_ANNOUNCE", "1").env("HOST_KEY_PROVE", mode);
    }
    let mut child = command.spawn().expect("start tests/fixtures/host_key_server.py");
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
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in reader.lines().map_while(Result::ok) {
            let _ = sender.send(line);
        }
    });
    Server { child, port, lines }
}

struct Env {
    _dir: firesend_desktop::test_dir::TestDir,
    db: PathBuf,
    root: PathBuf,
    keys: PathBuf,
    rt: tokio::runtime::Runtime,
}

fn env() -> Env {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    app_db::init(&db).unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    Env { db, root, keys: dir.path().join("keys"), _dir: dir, rt }
}

fn host_id(port: u16) -> String {
    app_db::canonical_host_key_id("127.0.0.1", port)
}

fn fingerprint(keys: &Path, key_type: &str) -> String {
    std::fs::read_to_string(keys.join(format!("{key_type}.sha256"))).unwrap().trim().to_string()
}

fn pin(db: &Path, port: u16, key_type: &str, hex: &str) {
    assert!(app_db::add_host_key(db, &host_id(port), key_type, hex, "dialog", false).unwrap());
}

/// (key type, fingerprint, first trusted) of every stored key, by key type.
fn rows(db: &Path) -> Vec<(String, String, Option<i64>)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn.prepare("SELECT key_type, fingerprint, first_trusted_at FROM host_keys ORDER BY key_type").unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

/// (key type, event, source) of every history row, oldest first.
fn history(db: &Path) -> Vec<(String, String, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn.prepare("SELECT key_type, event, source FROM host_key_history ORDER BY id").unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

/// Waits until `db` holds `count` keys (learning runs beside the connection).
fn wait_rows(db: &Path, count: usize) -> Vec<(String, String, Option<i64>)> {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        let now = rows(db);
        if now.len() >= count || Instant::now() > until {
            return now;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The russh engine's connect (the session pool and ProxyJump use the same one), kept open on `env.rt`.
macro_rules! russh_connect {
    ($env:expr, $port:expr, $supplied:expr) => {{
        let password = secrecy::SecretString::from("pass".to_string());
        $env.rt.block_on(russh_client::open_russh_session_raw_verified(
            "127.0.0.1", $port, "user", Some(&password), None, None, &$env.db, $supplied,
        ))
    }};
}

/// The connection still works: an SFTP realpath on it within 5 s.
macro_rules! assert_usable {
    ($env:expr, $handle:expr) => {{
        let started = Instant::now();
        let real = $env.rt.block_on(async {
            let mut stream = russh_client::open_russh_sftp_session(&$handle).await.map_err(|e| e.to_string())?;
            russh_client::russh_remote_realpath(&mut stream, ".").await
        });
        assert!(real.is_ok(), "the connection must stay usable: {real:?}");
        assert!(started.elapsed() < Duration::from_secs(5), "an SFTP call waited {:?}", started.elapsed());
    }};
}

fn ssh2(db: &Path, port: u16) -> Result<(), String> {
    let input: ConnectionTestInput =
        serde_json::from_value(serde_json::json!({"host": "127.0.0.1", "port": port, "username": "user", "password": "pass"}))
            .unwrap();
    let response = ssh::connection_test(db, input);
    if response.ok {
        Ok(())
    } else {
        Err(format!("{} {}", response.code.unwrap_or_default(), response.error.unwrap_or_default()))
    }
}

/// (1) + (6): pinned Ed25519 on a server with Ed25519, ECDSA and RSA: ECDSA and RSA are proven and learned with
/// history `learned`, the old pin is unchanged and still offered first; a later connect asks nothing; with the
/// Ed25519 key gone, connects that negotiate ECDSA, then RSA, are accepted on both engines.
#[test]
fn a_pinned_connection_learns_the_proven_keys_of_new_types_and_later_connects_use_them() {
    let env = env();
    let server = start(&env.keys, &[ED25519, ECDSA, RSA], Some("openssh"), &env.root, 0);
    let port = server.port;
    pin(&env.db, port, ED25519, &fingerprint(&env.keys, ED25519));
    let pinned = rows(&env.db);

    let handle = russh_connect!(env, port, None).expect("pinned key");
    let mut asked: Vec<String> = Vec::new();
    while asked.len() < 2 {
        asked.push(server.prove_request(Duration::from_secs(15)).unwrap_or_else(|| panic!("no prove request; got {asked:?}")));
    }
    asked.sort();
    assert_eq!(asked, ["hostkeys-prove openssh: ecdsa-sha2-nistp256", "hostkeys-prove openssh: ssh-rsa"], "one proof per new type, never the pinned one");
    let learned = wait_rows(&env.db, 3);
    let pairs: Vec<(&str, &str)> = learned.iter().map(|(t, f, _)| (t.as_str(), f.as_str())).collect();
    assert_eq!(
        pairs,
        [(ECDSA, fingerprint(&env.keys, ECDSA).as_str()), (ED25519, fingerprint(&env.keys, ED25519).as_str()), (RSA, fingerprint(&env.keys, RSA).as_str())],
        "learned: {learned:?}"
    );
    assert!(learned.contains(&pinned[0]), "the old pin (fingerprint and first-trusted date) is unchanged");
    let mut events = history(&env.db);
    events[1..].sort();
    assert_eq!(
        events,
        [
            (ED25519.into(), "trusted".into(), "dialog".into()),
            (ECDSA.into(), "learned".into(), "hostkeys-prove".into()),
            (RSA.into(), "learned".into(), "hostkeys-prove".into()),
        ]
    );
    let pins = host_key_policy::load_pins(&env.db, &host_id(port)).unwrap();
    assert_eq!(host_key_policy::offered_algorithms(&pins, false)[0], ED25519, "the pinned type is still offered first");
    assert_usable!(env, handle);
    drop(handle);

    let again = russh_connect!(env, port, None).expect("pinned key");
    assert_eq!(server.prove_request(Duration::from_secs(3)), None, "every type is pinned now: nothing to prove");
    drop(again);
    drop(server);

    // (6) The Ed25519 key is gone: the server answers with the learned ECDSA key, then with the learned RSA key.
    for types in [&[ECDSA, RSA][..], &[RSA][..]] {
        let server = start(&env.keys, types, None, &env.root, port);
        let handle = russh_connect!(env, port, None).unwrap_or_else(|e| panic!("russh with {types:?}: {e}"));
        assert_usable!(env, handle);
        ssh2(&env.db, port).unwrap_or_else(|e| panic!("ssh2 with {types:?}: {e}"));
        drop(handle);
        drop(server);
    }
    assert_eq!(rows(&env.db).len(), 3, "nothing else was stored");
}

/// RSA proofs: SHA-1 (`ssh-rsa`) signatures count only for a host with the per-host override; ECDSA is learned
/// either way.
#[test]
fn an_rsa_proof_signed_with_sha1_counts_only_where_the_host_allows_ssh_rsa() {
    let env = env();
    let server = start(&env.keys, &[ED25519, ECDSA, RSA], Some("asyncssh"), &env.root, 0);
    let port = server.port;
    pin(&env.db, port, ED25519, &fingerprint(&env.keys, ED25519));

    let handle = russh_connect!(env, port, None).expect("pinned key");
    let mut asked = vec![server.prove_request(Duration::from_secs(15)), server.prove_request(Duration::from_secs(15))];
    asked.sort();
    assert_eq!(asked, [Some("hostkeys-prove asyncssh: ecdsa-sha2-nistp256".into()), Some("hostkeys-prove asyncssh: ssh-rsa".into())]);
    std::thread::sleep(SETTLE);
    let types: Vec<String> = rows(&env.db).into_iter().map(|r| r.0).collect();
    assert_eq!(types, [ECDSA, ED25519], "the SHA-1 RSA proof must not count without the override");
    assert_usable!(env, handle);
    drop(handle);

    app_db::set_setting_json(&env.db, host_key_policy::SSH_RSA_HOSTS_SETTING, &serde_json::json!([host_id(port)]).to_string()).unwrap();
    let handle = russh_connect!(env, port, None).expect("pinned key");
    assert_eq!(server.prove_request(Duration::from_secs(15)).as_deref(), Some("hostkeys-prove asyncssh: ssh-rsa"));
    let types: Vec<String> = wait_rows(&env.db, 3).into_iter().map(|r| r.0).collect();
    assert_eq!(types, [ECDSA, ED25519, RSA], "with the override the SHA-1 proof counts");
    drop(handle);
}

/// (2) A key the server cannot prove (bad signature): nothing stored, the connection is fine.
/// (5) The server refuses the prove request, or never answers it: nothing stored, the connection is fine.
#[test]
fn a_bad_refused_or_missing_proof_stores_nothing_and_the_connection_is_fine() {
    for mode in ["bad-sig", "refuse", "silent"] {
        let env = env();
        let server = start(&env.keys, &[ED25519, ECDSA], Some(mode), &env.root, 0);
        let port = server.port;
        pin(&env.db, port, ED25519, &fingerprint(&env.keys, ED25519));
        let pinned = rows(&env.db);

        let started = Instant::now();
        let handle = russh_connect!(env, port, None).unwrap_or_else(|e| panic!("{mode}: {e}"));
        assert!(started.elapsed() < Duration::from_secs(5), "{mode}: connect took {:?}", started.elapsed());
        assert_eq!(server.prove_request(Duration::from_secs(15)), Some(format!("hostkeys-prove {mode}: {ECDSA}")), "{mode}");
        assert_usable!(env, handle);
        // silent: the engine gives up after its 5 s bound
        std::thread::sleep(if mode == "silent" { Duration::from_secs(6) } else { SETTLE });
        assert_eq!(rows(&env.db), pinned, "{mode}: nothing may be stored");
        assert_eq!(history(&env.db).len(), 1, "{mode}: no history row");
        assert_usable!(env, handle);
    }
}

/// (3) A changed key of a pinned type (ECDSA pinned with another key) is never asked for or stored; the RSA key of
/// the same announcement is.
#[test]
fn an_announced_key_of_a_pinned_type_is_never_stored() {
    let env = env();
    let server = start(&env.keys, &[ED25519, ECDSA, RSA], Some("openssh"), &env.root, 0);
    let port = server.port;
    let old_ecdsa = "ab".repeat(32);
    pin(&env.db, port, ECDSA, &old_ecdsa);
    std::thread::sleep(Duration::from_millis(20)); // the Ed25519 pin is the newest, so its type is offered first
    pin(&env.db, port, ED25519, &fingerprint(&env.keys, ED25519));
    let pins = host_key_policy::load_pins(&env.db, &host_id(port)).unwrap();
    assert_eq!(host_key_policy::offered_algorithms(&pins, false)[0], ED25519);

    let handle = russh_connect!(env, port, None).expect("pinned Ed25519");
    assert_eq!(server.prove_request(Duration::from_secs(15)).as_deref(), Some("hostkeys-prove openssh: ssh-rsa"));
    assert_eq!(server.prove_request(SETTLE), None, "the ECDSA key of a pinned type is never asked for");
    let stored: Vec<(String, String)> = wait_rows(&env.db, 3).into_iter().map(|(t, f, _)| (t, f)).collect();
    assert_eq!(
        stored,
        [(ECDSA.to_string(), old_ecdsa), (ED25519.to_string(), fingerprint(&env.keys, ED25519)), (RSA.to_string(), fingerprint(&env.keys, RSA))]
    );
    drop(handle);
}

/// (4) Nothing is learned on a connection whose own key was unknown, mismatched, only matched a fingerprint supplied
/// for that connect, or matched an untyped (legacy) row.
#[test]
fn nothing_is_learned_unless_the_connection_key_matched_a_typed_pin() {
    let env = env();
    let server = start(&env.keys, &[ED25519, ECDSA], Some("openssh"), &env.root, 0);
    let port = server.port;
    let ed = fingerprint(&env.keys, ED25519);

    let unknown = russh_connect!(env, port, None).err().expect("unknown host refused");
    assert!(unknown.to_string().contains("HOST_KEY_UNKNOWN"), "{unknown}");
    let supplied = russh_connect!(env, port, Some(ed.as_str())).expect("a supplied fingerprint connects");
    assert_eq!(server.prove_request(Duration::from_secs(3)), None, "supplied fingerprint: nothing may be asked");
    assert!(rows(&env.db).is_empty(), "supplied fingerprint: nothing stored");
    drop(supplied);

    pin(&env.db, port, ED25519, &"00".repeat(32));
    let mismatch = russh_connect!(env, port, None).err().expect("mismatch refused");
    assert!(mismatch.to_string().contains("HOST_KEY_MISMATCH"), "{mismatch}");
    assert_eq!(server.prove_request(Duration::from_secs(3)), None, "mismatch: nothing may be asked");
    assert_eq!(rows(&env.db).len(), 1, "mismatch: nothing stored");

    host_key_policy::remove(&env.db, &host_id(port), Some(ED25519), &"00".repeat(32)).unwrap();
    app_db::save_host_key(&env.db, &host_id(port), &ed).unwrap(); // legacy row: no key type
    let legacy = russh_connect!(env, port, None).expect("legacy row");
    assert_eq!(server.prove_request(Duration::from_secs(3)), None, "legacy row: nothing may be asked");
    let types: Vec<String> = rows(&env.db).into_iter().map(|r| r.0).collect();
    assert_eq!(types, [ED25519], "the legacy row got its type, nothing was added");
    drop(legacy);
}
