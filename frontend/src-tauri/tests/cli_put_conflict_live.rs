//! Round 31, item 1: `firesend put` onto an existing remote file honours the connection's upload conflict policy
//! (the same rule the app's queue applies), run as a process against tools/sftp_test_server.py (ephemeral port).
//! The profile is saved in a temp database and the password is given on the command line, so nothing is written
//! to the OS keyring.

mod common;

use firesend_desktop::{
    app_db,
    models::{ProfileInput, TransferSettings},
};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Server(Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server(root: &Path) -> Server {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/sftp_test_server.py");
    let mut child = Command::new("python")
        .arg(&script)
        .args(["--host", "127.0.0.1", "--port", "0", "--username", "user", "--password", "pass", "--root"])
        .arg(root)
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
    std::thread::spawn(move || for _ in reader.lines() {});
    Server(child, port)
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// (name, SHA-256) of every file in `dir`, sorted by name.
fn hashed_files(dir: &Path) -> Vec<(String, String)> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| (path.file_name().unwrap().to_string_lossy().into_owned(), sha256(&std::fs::read(&path).unwrap())))
        .collect();
    files.sort();
    files
}

const THEIRS: &[u8] = b"the file already on the server";
const MINE: &[u8] = b"the local file being put";

/// `firesend put <local> /file.bin --profile p --password pass --db <db>` onto a server holding `/file.bin`, the
/// profile's "If an uploaded file already exists" set to `policy`. Returns (success, output, server files).
fn put_onto_existing(policy: Option<&str>) -> (bool, String, Vec<(String, String)>) {
    put_onto_existing_via(Via::Profile(policy), None)
}

/// How the CLI connects: the saved profile `p` with its own policy, or ad-hoc (`--host`, no saved profile).
#[derive(Clone, Copy)]
enum Via<'a> {
    Profile(Option<&'a str>),
    AdHoc,
}

/// As `put_onto_existing`, with the app-wide "If an uploaded file already exists" set to `app_policy`.
fn put_onto_existing_via(via: Via, app_policy: Option<&str>) -> (bool, String, Vec<(String, String)>) {
    let tmp = firesend_desktop::test_dir::tempdir().unwrap();
    let root = tmp.path().join("server_root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("file.bin"), THEIRS).unwrap();
    let local = tmp.path().join("mine.bin");
    std::fs::write(&local, MINE).unwrap();
    let server = start_server(&root);

    let db = tmp.path().join("cli.sqlite");
    app_db::init(&db).unwrap();
    common::trust_test_server(&db, "127.0.0.1", server.1);
    if let Some(app_policy) = app_policy {
        let app = TransferSettings { upload_conflict_policy: Some(app_policy.into()), ..Default::default() };
        app_db::set_transfer_settings(&db, &app).unwrap();
    }
    let (policy, connect): (Option<&str>, Vec<String>) = match via {
        Via::Profile(policy) => (policy, ["--profile", "p"].map(String::from).to_vec()),
        Via::AdHoc => (
            None,
            ["--host", "127.0.0.1", "--port", &server.1.to_string(), "--user", "user"].map(String::from).to_vec(),
        ),
    };
    let profile = ProfileInput {
        id: Some("p".into()),
        name: "p".into(),
        host: "127.0.0.1".into(),
        port: server.1 as i64,
        username: "user".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        transfer_settings: TransferSettings { upload_conflict_policy: policy.map(str::to_string), ..Default::default() },
        protocol: Some(Some("sftp".into())),
        ..Default::default()
    };
    app_db::save_profile(&db, &profile).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_firesend"))
        .arg("put")
        .arg(&local)
        .arg("/file.bin")
        .args(&connect)
        .args(["--password", "pass", "--db"])
        .arg(&db)
        .env("FIRESEND_DATA_DIR", tmp.path())
        .env("SSH_AUTH_SOCK", tmp.path().join("no-agent"))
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
            panic!("firesend put did not finish in 90 s");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut output = String::new();
    child.stdout.take().unwrap().read_to_string(&mut output).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut output).unwrap();
    (status.success(), output, hashed_files(&root))
}

#[test]
fn cli_put_honours_the_connection_upload_conflict_policy() {
    let (ok, output, files) = put_onto_existing(Some("skip"));
    assert!(ok, "{output}");
    assert!(output.contains("Skipped: /file.bin already exists"), "{output}");
    assert_eq!(files, vec![("file.bin".to_string(), sha256(THEIRS))], "{output}");

    let (ok, output, files) = put_onto_existing(Some("rename"));
    assert!(ok, "{output}");
    assert!(output.contains("Uploaded /file (1).bin"), "{output}");
    assert_eq!(files, vec![("file (1).bin".to_string(), sha256(MINE)), ("file.bin".to_string(), sha256(THEIRS))], "{output}");

    let (ok, output, files) = put_onto_existing(Some("overwrite"));
    assert!(ok, "{output}");
    assert_eq!(files, vec![("file.bin".to_string(), sha256(MINE))], "{output}");
}

/// Round 39 item 4: `put --host` (ad-hoc, no saved profile) follows the same rule as `put --profile`: the
/// connection's own policy, else the app-wide one. An ad-hoc connection has none of its own, so the app-wide policy
/// decides; with none set, the upload replaces the file (as a saved profile with none does).
#[test]
fn cli_put_ad_hoc_honours_the_app_wide_upload_conflict_policy_like_a_profile() {
    for via in [Via::AdHoc, Via::Profile(None)] {
        let how = match via { Via::AdHoc => "--host", Via::Profile(_) => "--profile" };
        let (ok, output, files) = put_onto_existing_via(via, Some("skip"));
        assert!(ok, "{how}: {output}");
        assert!(output.contains("Skipped: /file.bin already exists"), "{how}: {output}");
        assert_eq!(files, vec![("file.bin".to_string(), sha256(THEIRS))], "{how}: {output}");

        let (ok, output, files) = put_onto_existing_via(via, Some("rename"));
        assert!(ok, "{how}: {output}");
        assert!(output.contains("Uploaded /file (1).bin"), "{how}: {output}");
        assert_eq!(files, vec![("file (1).bin".to_string(), sha256(MINE)), ("file.bin".to_string(), sha256(THEIRS))], "{how}: {output}");

        let (ok, output, files) = put_onto_existing_via(via, None);
        assert!(ok, "{how}: {output}");
        assert_eq!(files, vec![("file.bin".to_string(), sha256(MINE))], "{how}: {output}");
    }
    // The connection's own policy still comes first.
    let (ok, output, files) = put_onto_existing_via(Via::Profile(Some("overwrite")), Some("skip"));
    assert!(ok, "{output}");
    assert_eq!(files, vec![("file.bin".to_string(), sha256(MINE))], "{output}");
}
