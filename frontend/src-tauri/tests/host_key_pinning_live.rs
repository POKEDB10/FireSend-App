//! F1a: host keys pinned by key type, the same for ssh2 and russh. Live against tests/fixtures/host_key_server.py
//! (tools/sftp_test_server.py with chosen host keys) on ephemeral ports. Every scenario is a connect the way the app
//! makes it (ssh::connection_test for ssh2, russh_client::open_russh_session_raw_verified for russh) and reads the
//! stored rows straight from SQLite.

use firesend_desktop::{app_db, models::ConnectionTestInput, models::HostKeyDetailsInput, models::HostKeyTrustInput, russh_client, ssh};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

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

/// Starts the fixture with the key types in `types` (keys kept in `keys`), on `port` (0 = any free port).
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

fn fingerprint(keys: &Path, key_type: &str, hash: &str) -> String {
    std::fs::read_to_string(keys.join(format!("{key_type}.{hash}"))).unwrap().trim().to_string()
}

struct Env {
    _dir: firesend_desktop::test_dir::TestDir,
    db: PathBuf,
    root: PathBuf,
    keys: PathBuf,
    mitm_keys: PathBuf,
}

fn env() -> Env {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    app_db::init(&db).unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    Env { db, root, keys: dir.path().join("keys"), mitm_keys: dir.path().join("mitm_keys"), _dir: dir }
}

fn host_id(port: u16) -> String {
    app_db::canonical_host_key_id("127.0.0.1", port)
}

/// ssh2 connect as the connection dialog makes it. Err = "<code> <error>".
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

fn russh(db: &Path, port: u16) -> Result<(), String> {
    let password = secrecy::SecretString::from("pass".to_string());
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        russh_client::open_russh_session_raw_verified("127.0.0.1", port, "user", Some(&password), None, None, db, None)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    })
}

/// (key_type, fingerprint) rows of a host, key type "" for a legacy row.
fn rows(db: &Path, port: u16) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn.prepare("SELECT key_type, fingerprint FROM host_keys WHERE host = ?1 ORDER BY key_type").unwrap();
    stmt.query_map([host_id(port)], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
}

/// The UI's trust step: the refusal's host and fingerprint go back to trust_host_key.
fn trust_from_refusal(db: &Path, refusal: &str) {
    let json = refusal.find('{').map(|at| &refusal[at..]).unwrap_or_else(|| panic!("not HOST_KEY_UNKNOWN: {refusal}"));
    let details: serde_json::Value = serde_json::from_str(json).unwrap_or_else(|_| panic!("not HOST_KEY_UNKNOWN: {refusal}"));
    assert_eq!(details["code"], "HOST_KEY_UNKNOWN", "{refusal}");
    let trusted = ssh::trust_host_key(
        db,
        &HostKeyTrustInput {
            host: details["host"].as_str().unwrap().to_string(),
            fingerprint: details["receivedFingerprint"].as_str().unwrap().to_string(),
        },
    );
    assert!(trusted.ok, "{:?}", trusted.error);
}

fn assert_mismatch(result: Result<(), String>, what: &str) {
    let err = result.expect_err(what);
    assert!(err.contains("HOST_KEY_MISMATCH"), "{what}: {err}");
}

/// A server with ECDSA and Ed25519 keys: a new host gets the default order (Ed25519 first) and the trusted key is
/// stored with its type, on both engines.
#[test]
fn new_host_with_ecdsa_and_ed25519_is_pinned_to_ed25519_with_its_type() {
    let e = env();
    let server = start(&e.keys, &[ECDSA, ED25519], &e.root, 0);
    let refusal = ssh2(&e.db, server.port).expect_err("unknown host");
    assert!(refusal.contains(&fingerprint(&e.keys, ED25519, "sha256")), "ssh2 offers Ed25519 first: {refusal}");
    let russh_refusal = russh(&e.db, server.port).expect_err("unknown host");
    assert!(russh_refusal.contains(&fingerprint(&e.keys, ED25519, "sha256")), "{russh_refusal}");
    assert!(rows(&e.db, server.port).is_empty(), "a refusal stores nothing");

    trust_from_refusal(&e.db, &refusal);
    assert_eq!(rows(&e.db, server.port), vec![(ED25519.to_string(), fingerprint(&e.keys, ED25519, "sha256"))]);
    ssh2(&e.db, server.port).unwrap();
    russh(&e.db, server.port).unwrap();
}

/// A pin an older ssh2 build stored (legacy row: no type, libssh2's ECDSA-first order picked the ECDSA key) keeps
/// working on russh, which offers Ed25519 first: the legacy key is found by type, then recorded with its type, and
/// both engines then offer ECDSA first.
#[test]
fn ssh2_pinned_legacy_host_then_russh_connects_and_the_row_gets_its_type() {
    let e = env();
    let server = start(&e.keys, &[ECDSA, ED25519], &e.root, 0);
    let ecdsa = fingerprint(&e.keys, ECDSA, "sha256");
    app_db::save_host_key(&e.db, &host_id(server.port), &ecdsa).unwrap();

    russh(&e.db, server.port).unwrap();
    assert_eq!(rows(&e.db, server.port), vec![(ECDSA.to_string(), ecdsa.clone())]);
    ssh2(&e.db, server.port).unwrap();
    russh(&e.db, server.port).unwrap();
    assert_eq!(rows(&e.db, server.port), vec![(ECDSA.to_string(), ecdsa)], "the pin never changes");
}

/// The server stops presenting the pinned key type (or a MITM shows another type, or another key of the same type):
/// HOST_KEY_MISMATCH on both engines, never trust on first use, and the pin stays as it was.
#[test]
fn a_pinned_host_answering_with_another_type_or_key_is_refused() {
    let e = env();
    let server = start(&e.keys, &[ECDSA, ED25519], &e.root, 0);
    let port = server.port;
    let ecdsa = fingerprint(&e.keys, ECDSA, "sha256");
    app_db::save_host_key(&e.db, &host_id(port), &ecdsa).unwrap();
    russh(&e.db, port).unwrap();
    let pinned = vec![(ECDSA.to_string(), ecdsa)];
    assert_eq!(rows(&e.db, port), pinned);
    drop(server);

    // Stored type dropped by the server: only its Ed25519 key is left.
    let server = start(&e.keys, &[ED25519], &e.root, port);
    assert_mismatch(russh(&e.db, port), "russh, pinned type dropped");
    assert_mismatch(ssh2(&e.db, port), "ssh2, pinned type dropped");
    assert_eq!(rows(&e.db, port), pinned);
    drop(server);

    // MITM with the pinned type but another key.
    let server = start(&e.mitm_keys, &[ECDSA], &e.root, port);
    assert_mismatch(russh(&e.db, port), "russh, other ECDSA key");
    assert_mismatch(ssh2(&e.db, port), "ssh2, other ECDSA key");
    assert_eq!(rows(&e.db, port), pinned);
    drop(server);

    // MITM with another type while a pin is present.
    let _server = start(&e.mitm_keys, &[ED25519], &e.root, port);
    assert_mismatch(russh(&e.db, port), "russh, other type");
    assert_mismatch(ssh2(&e.db, port), "ssh2, other type");
    assert_eq!(rows(&e.db, port), pinned);
}

/// Legacy rows with a SHA-256 or an MD5 fingerprint: accepted only for the exact key (found by offering one key type
/// at a time), then upgraded to the key type and the SHA-256 fingerprint; a legacy row no key matches is a mismatch
/// and stays.
#[test]
fn legacy_rows_sha256_and_md5_are_resolved_and_upgraded() {
    let e = env();
    let server = start(&e.keys, &[ECDSA, ED25519], &e.root, 0);
    let port = server.port;
    let ecdsa = fingerprint(&e.keys, ECDSA, "sha256");
    let upgraded = vec![(ECDSA.to_string(), ecdsa.clone())];

    for (engine, md5) in [("russh", false), ("russh", true), ("ssh2", false), ("ssh2", true)] {
        let stored = if md5 { fingerprint(&e.keys, ECDSA, "md5") } else { ecdsa.clone() };
        let conn = rusqlite::Connection::open(&e.db).unwrap();
        conn.execute("DELETE FROM host_keys", []).unwrap();
        app_db::save_host_key(&e.db, &host_id(port), &stored).unwrap();
        assert_eq!(rows(&e.db, port), vec![(String::new(), stored.clone())]);
        match engine {
            "russh" => russh(&e.db, port),
            _ => ssh2(&e.db, port),
        }
        .unwrap_or_else(|err| panic!("{engine} md5={md5}: {err}"));
        assert_eq!(rows(&e.db, port), upgraded, "{engine} md5={md5}");
    }

    let conn = rusqlite::Connection::open(&e.db).unwrap();
    conn.execute("DELETE FROM host_keys", []).unwrap();
    let wrong = "00".repeat(32);
    app_db::save_host_key(&e.db, &host_id(port), &wrong).unwrap();
    assert_mismatch(russh(&e.db, port), "russh, legacy row of no key");
    assert_mismatch(ssh2(&e.db, port), "ssh2, legacy row of no key");
    assert_eq!(rows(&e.db, port), vec![(String::new(), wrong)]);
}

/// F1b: a pinned server that adds a key type learns nothing (the pin stays, nothing is added); a MITM that shows a
/// new key is refused on both engines and the pin stays; the mismatch screen data names the stored key with its
/// dates and the refused key with its type, OpenSSH fingerprint and weak-type notice, and checks a pasted value.
#[test]
fn a_server_that_adds_or_changes_keys_never_changes_the_pin_and_the_screen_data_names_both_keys() {
    let e = env();
    let server = start(&e.keys, &[ED25519], &e.root, 0);
    let port = server.port;
    trust_from_refusal(&e.db, &ssh2(&e.db, port).expect_err("unknown host"));
    let ed = fingerprint(&e.keys, ED25519, "sha256");
    let pinned = vec![(ED25519.to_string(), ed.clone())];
    assert_eq!(rows(&e.db, port), pinned);
    drop(server);

    let server = start(&e.keys, &[ECDSA, ED25519], &e.root, port);
    ssh2(&e.db, port).unwrap();
    russh(&e.db, port).unwrap();
    assert_eq!(rows(&e.db, port), pinned, "an added key type is not learned");
    drop(server);

    let _server = start(&e.mitm_keys, &[ECDSA], &e.root, port);
    let mitm = fingerprint(&e.mitm_keys, ECDSA, "sha256");
    assert_mismatch(ssh2(&e.db, port), "ssh2, MITM ECDSA key");
    assert_mismatch(russh(&e.db, port), "russh, MITM ECDSA key");
    assert_eq!(rows(&e.db, port), pinned);

    let mitm_openssh = firesend_desktop::host_key_policy::openssh_sha256(&mitm).unwrap();
    let response = ssh::known_host_details(&e.db, &HostKeyDetailsInput { host: host_id(port), pasted: Some(mitm_openssh.clone()) });
    let details = response.data.unwrap_or_else(|| panic!("{:?}", response.error));
    assert_eq!(details.host, host_id(port));
    assert_eq!(details.known_keys.len(), 1);
    let old = &details.known_keys[0];
    assert_eq!((old.key_type.as_deref(), old.fingerprint.as_str()), (Some(ED25519), ed.as_str()));
    assert!(old.first_trusted_at.is_some() && old.last_seen_at.is_some(), "{old:?}");
    let received = details.received.clone().expect("the refused key");
    assert_eq!((received.key_type.as_deref(), received.fingerprint.as_str()), (Some(ECDSA), mitm.as_str()));
    assert_eq!(received.fingerprint_sha256.as_deref(), Some(mitm_openssh.as_str()));
    assert_eq!(details.received_notice.map(|n| n.key_type), Some(ECDSA.to_string()));
    assert_eq!(details.pasted_matches, Some(true));
    assert!(!details.trust_replaces, "Trust only adds (round 21b)");
    assert!(details.can_trust && details.reason.is_none(), "an ECDSA key next to the Ed25519 pin may be added");
    let other = ssh::known_host_details(&e.db, &HostKeyDetailsInput { host: host_id(port), pasted: Some(ed.clone()) });
    assert_eq!(other.data.unwrap().pasted_matches, Some(false));
    assert_eq!(history(&e.db, port), vec![(ED25519.to_string(), ed, "trusted".to_string(), "dialog".to_string())]);
}

/// Weak-type nudge: a host that only has an ECDSA key connects normally and the result carries an info notice.
#[test]
fn an_ecdsa_only_host_connects_with_an_info_notice() {
    let e = env();
    let _server = start(&e.keys, &[ECDSA], &e.root, 0);
    let port = _server.port;
    let refusal = ssh2(&e.db, port).expect_err("unknown host");
    let json: serde_json::Value = serde_json::from_str(&refusal[refusal.find('{').unwrap()..]).unwrap();
    assert_eq!(json["receivedKeyType"], ECDSA, "{json}");
    assert_eq!(json["receivedNotice"]["code"], "HOST_KEY_WEAK_TYPE", "{json}");
    assert!(json["receivedFingerprintSha256"].as_str().unwrap().starts_with("SHA256:"), "{json}");
    trust_from_refusal(&e.db, &refusal);
    let input: ConnectionTestInput =
        serde_json::from_value(serde_json::json!({"host": "127.0.0.1", "port": port, "username": "user", "password": "pass"}))
            .unwrap();
    let response = ssh::connection_test(&e.db, input);
    assert!(response.ok, "{:?}", response.error);
    let notice = response.data.unwrap().host_key_notice.expect("info notice");
    assert_eq!((notice.code.as_str(), notice.key_type.as_str()), ("HOST_KEY_WEAK_TYPE", ECDSA));
}

/// CLI host-key step (`ssh::host_key_preflight`) after round 21b: `--hostkey` only compares (never stores, also not
/// on a host with no pin); `--accept-new` is refused in batch mode and adds only to a host with no pin, with
/// `--hostkey` only that key; a pinned host must also prove the `--hostkey` key.
#[test]
fn cli_preflight_hostkey_compares_only_and_accept_new_needs_a_terminal() {
    let e = env();
    let server = start(&e.keys, &[ECDSA, ED25519], &e.root, 0);
    let port = server.port;
    let p = port as i64;
    let openssh = |hex: &str| firesend_desktop::host_key_policy::openssh_sha256(hex).unwrap();
    let ed = fingerprint(&e.keys, ED25519, "sha256");
    let ec = fingerprint(&e.keys, ECDSA, "sha256");

    let refused = ssh::host_key_preflight(&e.db, "127.0.0.1", p, None, false, true).expect_err("unknown host");
    assert!(refused.contains("HOST_KEY_UNKNOWN") && refused.contains(&openssh(&ed)), "{refused}");
    assert_mismatch(ssh::host_key_preflight(&e.db, "127.0.0.1", p, Some(&openssh(&"00".repeat(32))), false, true), "wrong --hostkey");
    // --hostkey of the ECDSA key (found by type): it matches, but nothing is stored and the host stays unknown.
    for interactive in [false, true] {
        let err = ssh::host_key_preflight(&e.db, "127.0.0.1", p, Some(&openssh(&ec)), false, interactive).expect_err("compare only");
        assert!(err.contains("HOST_KEY_UNKNOWN") && err.contains("only compares"), "{err}");
    }
    // Batch mode: --accept-new is refused before any handshake, with or without --hostkey.
    for hostkey in [None, Some(openssh(&ec))] {
        let err = ssh::host_key_preflight(&e.db, "127.0.0.1", p, hostkey.as_deref(), true, false).expect_err("batch");
        assert!(err.contains("batch mode") && err.contains("Nothing was stored"), "{err}");
    }
    assert!(rows(&e.db, port).is_empty() && history(&e.db, port).is_empty());

    // Interactive --hostkey + --accept-new: exactly the named key is stored.
    ssh::host_key_preflight(&e.db, "127.0.0.1", p, Some(&openssh(&ec)), true, true).unwrap();
    assert_eq!(rows(&e.db, port), vec![(ECDSA.to_string(), ec.clone())]);
    ssh2(&e.db, port).unwrap();
    russh(&e.db, port).unwrap();

    // Pinned: --hostkey must be the pinned key; --accept-new adds nothing.
    assert_mismatch(ssh::host_key_preflight(&e.db, "127.0.0.1", p, Some(&openssh(&ed)), false, true), "--hostkey of another key");
    ssh::host_key_preflight(&e.db, "127.0.0.1", p, Some(&ec), false, false).unwrap();
    ssh::host_key_preflight(&e.db, "127.0.0.1", p, None, true, true).unwrap();
    assert_eq!(rows(&e.db, port), vec![(ECDSA.to_string(), ec.clone())]);
    drop(server);

    // MITM with the pinned type: --accept-new and --hostkey of the MITM key are refused, the pin stays.
    let _server = start(&e.mitm_keys, &[ECDSA], &e.root, port);
    let mitm = fingerprint(&e.mitm_keys, ECDSA, "sha256");
    assert_mismatch(ssh::host_key_preflight(&e.db, "127.0.0.1", p, Some(&openssh(&mitm)), true, true), "MITM, --hostkey and --accept-new");
    assert_mismatch(russh(&e.db, port), "russh after --accept-new");
    assert_eq!(rows(&e.db, port), vec![(ECDSA.to_string(), ec.clone())]);
    assert_eq!(history(&e.db, port), vec![(ECDSA.to_string(), ec, "trusted".to_string(), "cli-accept-new".to_string())]);

    // Interactive --accept-new on a host with no pin: the key the server proves (default order, Ed25519 first).
    let fresh = env();
    let server = start(&e.keys, &[ECDSA, ED25519], &fresh.root, 0);
    ssh::host_key_preflight(&fresh.db, "127.0.0.1", server.port as i64, None, true, true).unwrap();
    assert_eq!(rows(&fresh.db, server.port), vec![(ED25519.to_string(), ed.clone())]);
    assert_eq!(history(&fresh.db, server.port), vec![(ED25519.to_string(), ed, "trusted".to_string(), "cli-accept-new".to_string())]);
}

/// Human rule 3: Known Hosts (app IPC bodies) lists the pin, refuses a stale confirm, removes the confirmed pin with
/// a history row, and the next connect on either engine is HOST_KEY_UNKNOWN again (TOFU), never accepted.
#[test]
fn known_hosts_removal_makes_the_next_connect_unknown_again_on_both_engines() {
    use firesend_desktop::models::KnownHostRemoveInput;
    let e = env();
    let _server = start(&e.keys, &[ED25519], &e.root, 0);
    let port = _server.port;
    trust_from_refusal(&e.db, &ssh2(&e.db, port).expect_err("unknown host"));
    let ed = fingerprint(&e.keys, ED25519, "sha256");
    ssh2(&e.db, port).unwrap();

    let listed = ssh::known_hosts_list(&e.db).data.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].host, host_id(port));
    let key = &listed[0].keys[0];
    assert_eq!((key.key_type.as_deref(), key.fingerprint.as_str()), (Some(ED25519), ed.as_str()));
    assert!(key.first_trusted_at.is_some() && key.last_seen_at.is_some(), "{key:?}");

    let remove = |fingerprint: &str| {
        ssh::known_host_remove(
            &e.db,
            &KnownHostRemoveInput { host: listed[0].host.clone(), key_type: key.key_type.clone(), fingerprint: fingerprint.to_string() },
        )
    };
    let stale = remove(&"11".repeat(32));
    assert!(!stale.ok && stale.code.as_deref() == Some("HOST_KEY_REMOVE_REFUSED"), "{:?}", stale.error);
    assert_eq!(rows(&e.db, port), vec![(ED25519.to_string(), ed.clone())]);
    let removed = remove(key.fingerprint_sha256.as_deref().unwrap());
    assert!(removed.ok, "{:?}", removed.error);
    assert!(rows(&e.db, port).is_empty());
    assert_eq!(history(&e.db, port).last().map(|h| (h.2.as_str(), h.3.as_str())), Some(("removed", "known-hosts")));

    for (engine, result) in [("ssh2", ssh2(&e.db, port)), ("russh", russh(&e.db, port))] {
        let err = result.expect_err(engine);
        assert!(err.contains("HOST_KEY_UNKNOWN"), "{engine}: {err}");
    }
    assert!(rows(&e.db, port).is_empty(), "a refusal stores nothing");
}

/// Every column of a host's pin rows (key type, fingerprint, updated, first trusted, last seen), to prove a row is
/// left exactly as it was.
type PinRow = (String, String, i64, Option<i64>, Option<i64>);
fn pin_rows(db: &Path, port: u16) -> Vec<PinRow> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare("SELECT key_type, fingerprint, updated_at, first_trusted_at, last_seen_at FROM host_keys WHERE host = ?1 ORDER BY key_type")
        .unwrap();
    stmt.query_map([host_id(port)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap().map(Result::unwrap).collect()
}

/// Round 21b (human rules 1, 2, 6): after a HOST_KEY_MISMATCH the Trust step only adds a key of a type the host has
/// no pin for. A changed key of the pinned type is refused on either engine's refusal and nothing is written; a key
/// of a new type is added and the old pin row stays exactly as it was.
#[test]
fn trust_after_a_mismatch_only_adds_a_key_of_a_new_type_on_both_engines() {
    for engine in ["ssh2", "russh"] {
        let connect = |db: &Path, port: u16| if engine == "ssh2" { ssh2(db, port) } else { russh(db, port) };
        let trust = |db: &Path, port: u16, fingerprint: &str| {
            ssh::trust_host_key(db, &HostKeyTrustInput { host: host_id(port), fingerprint: fingerprint.to_string() })
        };
        let e = env();
        let server = start(&e.keys, &[ED25519], &e.root, 0);
        let port = server.port;
        trust_from_refusal(&e.db, &connect(&e.db, port).expect_err("unknown host"));
        let ed = fingerprint(&e.keys, ED25519, "sha256");
        let pinned = pin_rows(&e.db, port);
        assert_eq!(pinned.len(), 1, "{engine}");
        drop(server);

        // Same type, another key (rotated Ed25519 key or a MITM): no Trust from the connect flow, nothing written.
        let server = start(&e.mitm_keys, &[ED25519], &e.root, port);
        let rotated = fingerprint(&e.mitm_keys, ED25519, "sha256");
        assert_mismatch(connect(&e.db, port), engine);
        let refused = trust(&e.db, port, &rotated);
        assert!(!refused.ok, "{engine}: a same-type change was trusted");
        let reason = refused.error.unwrap_or_default();
        assert!(reason.starts_with("HOST_KEY_TRUST_REFUSED:") && reason.contains("Known Hosts"), "{engine}: {reason}");
        assert_eq!(pin_rows(&e.db, port), pinned, "{engine}: the pin row is unchanged");
        assert_eq!(history(&e.db, port).len(), 1, "{engine}: no history row for a refused trust");
        assert_mismatch(connect(&e.db, port), engine);
        drop(server);

        // A key of a type the host has no pin for (the server now shows only ECDSA): Trust adds it, the Ed25519 row
        // stays exactly as it was, and the host now connects with either key.
        let server = start(&e.mitm_keys, &[ECDSA], &e.root, port);
        let ec = fingerprint(&e.mitm_keys, ECDSA, "sha256");
        assert_mismatch(connect(&e.db, port), engine);
        let added = trust(&e.db, port, &ec);
        assert!(added.ok, "{engine}: {:?}", added.error);
        let now = pin_rows(&e.db, port);
        assert!(now.contains(&pinned[0]), "{engine}: the Ed25519 row changed: {now:?}");
        assert_eq!(rows(&e.db, port), vec![(ECDSA.to_string(), ec.clone()), (ED25519.to_string(), ed.clone())], "{engine}");
        connect(&e.db, port).unwrap_or_else(|err| panic!("{engine}: {err}"));
        drop(server);
        let _server = start(&e.keys, &[ED25519], &e.root, port);
        connect(&e.db, port).unwrap_or_else(|err| panic!("{engine}, old key: {err}"));
        assert_eq!(
            history(&e.db, port),
            vec![
                (ED25519.to_string(), ed, "trusted".to_string(), "dialog".to_string()),
                (ECDSA.to_string(), ec, "trusted".to_string(), "dialog".to_string()),
            ],
            "{engine}"
        );
    }
}

fn history(db: &Path, port: u16) -> Vec<(String, String, String, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare("SELECT key_type, fingerprint, event, source FROM host_key_history WHERE host = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([host_id(port)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
}
