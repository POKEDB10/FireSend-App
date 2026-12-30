//! Round 35 (russh 0.66): the private-key formats users store still log in through russh, and an Ed25519 key in the
//! old russh (< 0.43) PKCS#8 layout, which russh 0.64 stopped reading, fails with a message that says what to do.
//! Keys come from `ssh-keygen` and russh's own PKCS#8 writer at run time; none is committed.

mod common;

use firesend_desktop::{russh_client, ssh};
use russh::keys::ssh_encoding::base64::{Base64, Encoding};
use russh::keys::ssh_key::{private::Ed25519Keypair, PrivateKey, PublicKey};
use secrecy::SecretString;
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

struct Server(Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The fixture on a port it picks, accepting only the keys in `authorized_keys`.
fn start_server(root: &Path, authorized_keys: &Path, extra: &[&str]) -> Server {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/sftp_test_server.py");
    let mut child = Command::new("python")
        .arg(&script)
        .args(["--host", "127.0.0.1", "--port", "0", "--username", "user", "--password", "pass", "--root"])
        .arg(root)
        .arg("--authorized-key")
        .arg(authorized_keys)
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start sftp_test_server.py");
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).expect("server startup line");
    let port = line
        .split("127.0.0.1:")
        .nth(1)
        .and_then(|rest| rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok())
        .unwrap_or_else(|| panic!("no port in: {line}"));
    std::thread::spawn(move || {
        let mut sink = String::new();
        while reader.read_line(&mut sink).map(|n| n > 0).unwrap_or(false) {
            sink.clear();
        }
    });
    Server(child, port)
}

/// `ssh-keygen -q -C r35 -f <dir>/<name> -N <phrase> <args>`; returns (private key text, public key line).
fn keygen(dir: &Path, name: &str, phrase: &str, args: &[&str]) -> (String, String) {
    let path = dir.join(name);
    let out = Command::new("ssh-keygen")
        .args(["-q", "-C", "r35", "-N", phrase])
        .args(args)
        .arg("-f")
        .arg(&path)
        .output()
        .expect("ssh-keygen");
    assert!(out.status.success(), "ssh-keygen {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    (std::fs::read_to_string(&path).unwrap(), std::fs::read_to_string(path.with_extension("pub")).unwrap())
}

fn pem(label: &str, der: &[u8]) -> String {
    let b64 = Base64::encode_string(der);
    let lines: Vec<&str> = b64.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).unwrap()).collect();
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", lines.join("\n"))
}

/// The layout russh < 0.43 wrote for Ed25519 (64-byte seed+public inside the private OCTET STRING, explicit [1]).
fn legacy_russh_ed25519(seed: [u8; 32]) -> (String, String) {
    let pair = Ed25519Keypair::from_seed(&seed);
    let public = pair.public.0;
    let mut der = vec![0x30, 0x73, 0x02, 0x01, 0x01, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x42, 0x04, 0x40];
    der.extend_from_slice(&seed);
    der.extend_from_slice(&public);
    der.extend_from_slice(&[0xa1, 0x23, 0x03, 0x21, 0x00]);
    der.extend_from_slice(&public);
    (pem("PRIVATE KEY", &der), PublicKey::from(pair.public).to_openssh().unwrap())
}

fn russh_login(db: &Path, port: u16, key: &str, phrase: Option<&str>) -> Result<(), String> {
    let key = SecretString::from(key.to_string());
    let phrase = phrase.map(|p| SecretString::from(p.to_string()));
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(russh_client::open_russh_session_raw_verified(
        "127.0.0.1", port, "user", None, Some(&key), phrase.as_ref(), db, None,
    ))
    .map(drop)
    .map_err(|e| e.to_string())
}

#[test]
fn stored_key_formats_log_in_with_russh_and_an_old_russh_ed25519_key_says_what_to_do() {
    let tmp = firesend_desktop::test_dir::tempdir().unwrap();
    let dir = tmp.path();
    let phrase = "fake-r35-phrase";
    let mut keys: Vec<(&str, String, Option<&str>, String)> = Vec::new();
    for (name, args, with_phrase) in [
        ("ed25519", vec!["-t", "ed25519"], false),
        ("ed25519_phrase", vec!["-t", "ed25519"], true),
        ("ecdsa", vec!["-t", "ecdsa", "-b", "256"], false),
        ("ecdsa_pkcs8", vec!["-t", "ecdsa", "-b", "256", "-m", "PKCS8"], false),
        ("rsa", vec!["-t", "rsa", "-b", "2048"], false),
        ("rsa_pem", vec!["-t", "rsa", "-b", "2048", "-m", "PEM"], false),
    ] {
        let (private, public) = keygen(dir, name, if with_phrase { phrase } else { "" }, &args);
        keys.push((name, private, with_phrase.then_some(phrase), public));
    }
    // PKCS#8 as russh >= 0.43 writes it (russh::keys::encode_pkcs8_pem).
    let modern = PrivateKey::from(Ed25519Keypair::from_seed(&[3; 32]));
    let mut modern_pem = Vec::new();
    russh::keys::encode_pkcs8_pem(&modern, &mut modern_pem).unwrap();
    keys.push(("russh_pkcs8_ed25519", String::from_utf8(modern_pem).unwrap(), None, modern.public_key().to_openssh().unwrap()));
    let (legacy, legacy_public) = legacy_russh_ed25519([9; 32]);

    let mut authorized: Vec<String> = keys.iter().map(|k| k.3.trim().to_string()).collect();
    authorized.push(legacy_public);
    std::fs::write(dir.join("authorized_keys"), authorized.join("\n") + "\n").unwrap();
    let root = dir.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let server = start_server(&root, &dir.join("authorized_keys"), &[]);
    let db = dir.join("keys.db");
    firesend_desktop::app_db::init(&db).unwrap();
    common::trust_test_server(&db, "127.0.0.1", server.1);

    for (name, private, with_phrase, _) in &keys {
        russh_login(&db, server.1, private, *with_phrase).unwrap_or_else(|e| panic!("{name} must log in with russh: {e}"));
    }

    // The new parser refuses the old layout; the message names the cause and the way out on both engines.
    let russh_err = russh_login(&db, server.1, &legacy, None).expect_err("russh >= 0.64 cannot read the old layout");
    assert!(russh_err.contains("ssh-keygen -t ed25519"), "{russh_err}");
    let probe = ssh::open_session_raw_verified("127.0.0.1", server.1 as i64, "user", None, None, None, None).err().unwrap();
    let fingerprint = serde_json::from_str::<serde_json::Value>(&probe).unwrap()["receivedFingerprint"].as_str().unwrap().to_string();
    let ssh2_err = ssh::open_session_raw_verified("127.0.0.1", server.1 as i64, "user", None, Some(&legacy), None, Some(&fingerprint))
        .err()
        .expect("libssh2 cannot read the old layout either");
    assert!(ssh2_err.contains("ssh-keygen -t ed25519"), "{ssh2_err}");
}

/// Round 56: libssh2 1.11.2 leaves these out unless it is built with the flags in `.cargo/config.toml`. Without them a
/// server from before 2016 or an old RSA key with a passphrase ("Proc-Type: 4,ENCRYPTED") could not be used any more.
/// The library lists the old methods last, so a current server never gets them.
#[test]
fn old_servers_and_old_encrypted_keys_still_work_on_ssh2() {
    let session = ssh2::Session::new().unwrap();
    for (methods, old) in [
        (ssh2::MethodType::HostKey, "ssh-rsa"),
        (ssh2::MethodType::Kex, "diffie-hellman-group14-sha1"),
        (ssh2::MethodType::MacCs, "hmac-sha1"),
    ] {
        let known = session.supported_algs(methods).unwrap();
        let at = known.iter().position(|name| *name == old).unwrap_or_else(|| panic!("{old} is missing: {known:?}"));
        assert!(known[..at].iter().any(|name| name.contains("sha2")), "{old} comes before the strong ones: {known:?}");
    }

    let tmp = firesend_desktop::test_dir::tempdir().unwrap();
    let dir = tmp.path();
    let (private, public) = keygen(dir, "rsa_pem_phrase", "fake-r56-phrase", &["-t", "rsa", "-b", "2048", "-m", "PEM"]);
    assert!(private.contains("Proc-Type: 4,ENCRYPTED"), "ssh-keygen wrote another format");
    std::fs::write(dir.join("authorized_keys"), public).unwrap();
    let root = dir.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let server = start_server(&root, &dir.join("authorized_keys"), &[]);
    let db = dir.join("keys.db");
    firesend_desktop::app_db::init(&db).unwrap();
    common::trust_test_server(&db, "127.0.0.1", server.1);
    ssh::open_session_pinned(&db, "127.0.0.1", server.1 as i64, "user", None, Some(&private), Some("fake-r56-phrase"), None)
        .map(drop)
        .expect("ssh2 login with an old encrypted RSA key");
}

/// Round 56: every key exchange ssh2 offers must work, or a server that picks it cannot be reached. The library puts the
/// post-quantum ones first and has them only with OpenSSL 3.5 or newer.
#[test]
fn ssh2_connects_with_every_key_exchange_it_offers() {
    let tmp = firesend_desktop::test_dir::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::create_dir_all(dir.join("root")).unwrap();
    std::fs::write(dir.join("authorized_keys"), keygen(dir, "unused", "", &["-t", "ed25519"]).1).unwrap();
    let offered = ssh::offered_key_exchanges(&ssh2::Session::new().unwrap()).unwrap();
    assert!(!offered.iter().any(|name| name.starts_with("mlkem") && name.contains("nistp")), "{offered:?}");
    let methods: Vec<&str> = offered.into_iter().filter(|name| !name.starts_with("ext-info") && !name.starts_with("kex-strict")).collect();
    let failed: Vec<String> = std::thread::scope(|scope| {
        let runs: Vec<_> = methods
            .iter()
            .map(|method| {
                scope.spawn(move || {
                    let server = start_server(&dir.join("root"), &dir.join("authorized_keys"), &["--kex", method]);
                    let login = |pin: Option<&str>| {
                        ssh::open_session_raw_verified("127.0.0.1", server.1 as i64, "user", Some("pass"), None, None, pin)
                    };
                    let unknown = login(None).err().unwrap_or_default();
                    let seen = serde_json::from_str::<serde_json::Value>(&unknown).ok().and_then(|v| v["receivedFingerprint"].as_str().map(String::from));
                    match seen {
                        None => Some(format!("{method}: {unknown}")),
                        Some(pin) => login(Some(&pin)).err().map(|e| format!("{method}: {e}")),
                    }
                })
            })
            .collect();
        runs.into_iter().filter_map(|run| run.join().unwrap()).collect()
    });
    println!("tried {methods:?}");
    assert!(failed.is_empty(), "{failed:#?}");
}
