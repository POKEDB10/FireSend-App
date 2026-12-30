//! F1b: the `firesend` CLI's host-key flags, run as a process against tests/fixtures/host_key_server.py (ephemeral
//! port). No password is given, so the CLI never stores a secret in the OS keyring; the host-key step runs before
//! any login, so its effect is visible in the database whether or not the login then fails.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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

fn start(keys: &Path, types: &[&str], root: &Path) -> Server {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/host_key_server.py");
    let mut child = Command::new("python")
        .arg(script)
        .args(["--host", "127.0.0.1", "--port", "0", "--root"])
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

/// `firesend ls / --host 127.0.0.1 --port <port> --user user --db <db> <extra>`: (success, stdout + stderr).
fn cli(dir: &Path, db: &Path, port: u16, extra: &[&str]) -> (bool, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_firesend"))
        .args(["ls", "/", "--host", "127.0.0.1", "--port", &port.to_string(), "--user", "user", "--db"])
        .arg(db)
        .args(extra)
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
        if started.elapsed() > Duration::from_secs(90) {
            let _ = child.kill();
            panic!("firesend {extra:?} did not finish in 90 s");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut output = String::new();
    child.stdout.take().unwrap().read_to_string(&mut output).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut output).unwrap();
    (status.success(), output)
}

fn rows(db: &Path, port: u16) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn.prepare("SELECT key_type, fingerprint FROM host_keys WHERE host = ?1 ORDER BY key_type").unwrap();
    stmt.query_map([format!("[127.0.0.1]:{port}")], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

fn fingerprint(keys: &Path, key_type: &str) -> String {
    std::fs::read_to_string(keys.join(format!("{key_type}.sha256"))).unwrap().trim().to_string()
}

fn history(db: &Path, port: u16) -> Vec<(String, String, String, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare("SELECT key_type, fingerprint, event, source FROM host_key_history WHERE host = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([format!("[127.0.0.1]:{port}")], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Round 21b (human rule 5): the test runs the CLI with stdin from the null device, so it is in batch mode. An unknown
/// host is refused; `--hostkey` only compares and never stores a key (unpinned or pinned host); `--accept-new` is
/// refused in batch mode, alone or with `--hostkey`. Nothing is ever written to `host_keys` or its history.
#[test]
fn cli_live_hostkey_only_compares_and_batch_mode_refuses_accept_new() {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let keys = dir.path().join("keys");
    let server = start(&keys, &["ecdsa-sha2-nistp256", "ssh-ed25519"], &root);
    let port = server.port;
    let ec = fingerprint(&keys, "ecdsa-sha2-nistp256");
    let ed = fingerprint(&keys, "ssh-ed25519");
    let openssh = |hex: &str| firesend_desktop::host_key_policy::openssh_sha256(hex).unwrap();
    let db = dir.path().join("cli.sqlite");

    // No flag: an unknown host is refused before any login, with the fingerprint and what to do.
    let (ok, out) = cli(dir.path(), &db, port, &[]);
    assert!(!ok, "{out}");
    assert!(out.contains("HOST_KEY_UNKNOWN") && out.contains(&openssh(&ed)), "{out}");
    assert!(rows(&db, port).is_empty(), "{out}");

    // A --hostkey the server cannot prove: HOST_KEY_MISMATCH, nothing stored.
    let (ok, out) = cli(dir.path(), &db, port, &["--hostkey", &openssh(&"00".repeat(32))]);
    assert!(!ok && out.contains("HOST_KEY_MISMATCH"), "{out}");
    assert!(rows(&db, port).is_empty(), "{out}");

    // --hostkey naming the server's ECDSA key: the key matches, but --hostkey only compares, so nothing is stored
    // and the unknown host is still refused.
    let (ok, out) = cli(dir.path(), &db, port, &["--hostkey", &openssh(&ec)]);
    assert!(!ok && out.contains("HOST_KEY_UNKNOWN") && out.contains("only compares"), "{out}");
    assert!(rows(&db, port).is_empty() && history(&db, port).is_empty(), "--hostkey wrote a pin: {out}");

    // Batch mode: --accept-new is refused, alone or with a matching --hostkey; nothing stored.
    let ec_openssh = openssh(&ec);
    for extra in [vec!["--accept-new"], vec!["--hostkey", ec_openssh.as_str(), "--accept-new"]] {
        let (ok, out) = cli(dir.path(), &db, port, &extra);
        assert!(!ok && out.contains("--accept-new") && out.contains("batch mode"), "{extra:?}: {out}");
        assert!(rows(&db, port).is_empty() && history(&db, port).is_empty(), "{extra:?} wrote a pin: {out}");
    }

    // A pinned host (pinned here through the library, as the app's Trust step would): --hostkey of the pinned key
    // passes the comparison, --hostkey of another key is HOST_KEY_MISMATCH; neither changes the pin or its history.
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO host_keys (host, key_type, fingerprint, updated_at, first_trusted_at) VALUES (?1, 'ssh-ed25519', ?2, 1, 1)",
        [format!("[127.0.0.1]:{port}"), ed.clone()],
    )
    .unwrap();
    let pinned = vec![("ssh-ed25519".to_string(), ed.clone())];
    let (_, out) = cli(dir.path(), &db, port, &["--hostkey", &openssh(&ed)]);
    assert!(!out.contains("HOST_KEY_"), "the pinned key passes the comparison: {out}");
    let (ok, out) = cli(dir.path(), &db, port, &["--hostkey", &openssh(&ec)]);
    assert!(!ok && out.contains("HOST_KEY_MISMATCH"), "{out}");
    assert_eq!(rows(&db, port), pinned, "{out}");
    assert!(history(&db, port).is_empty(), "{out}");
}
