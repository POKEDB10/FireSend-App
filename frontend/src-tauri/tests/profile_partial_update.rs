//! Round 34 (D2): a profile save keeps every nullable field the caller leaves out, clears one it sends as null (or
//! ""), and sets one it sends with a value: protocol, compression, proxyJump, identityFile, folderId, tags. One test
//! per caller that updates an existing profile: profiles_save (ssh::save_profile), connection_open,
//! connection_open_secondary (live, against tests/fixtures/host_key_server.py on a port the OS picks) and the
//! ssh_config import with Overwrite. Bodies are built from JSON as the frontend sends them.

use firesend_desktop::{
    app_db, mcp,
    models::{ConnectionOpenInput, HostKeyTrustInput, ProfileInput, ProfileRecord},
    profile_tree, ssh,
    ssh_config::{import_ssh_config_entries, SshConfigImportItem, SshConfigImportStrategy},
};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// A port nothing listens on: the connect fails at once.
fn closed_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// The six fields set, in profile `id` at `port`, with a folder.
fn full_profile(db: &Path, id: &str, port: u16) -> String {
    let folder = profile_tree::folder_create(db, "Servers", None).unwrap().id;
    let input: ProfileInput = serde_json::from_value(json!({
        "id": id, "name": "Full", "host": "127.0.0.1", "port": port, "username": "user",
        "authKind": "password", "defaultRemotePath": "/",
        "protocol": "sftp", "compression": "zlib", "proxyJump": "jump@bastion:2222",
        "identityFile": "C:/keys/id_ed25519", "folderId": folder, "tags": ["prod", "eu"],
    }))
    .unwrap();
    app_db::save_profile(db, &input).unwrap();
    folder
}

fn fields(record: &ProfileRecord) -> Value {
    json!({
        "protocol": record.protocol, "compression": record.compression, "proxyJump": record.proxy_jump,
        "identityFile": record.identity_file, "folderId": record.folder_id,
        "tags": record.tags.clone().filter(|t| !t.is_empty()),
    })
}

fn stored(db: &Path, id: &str) -> Value {
    fields(&app_db::get_profile(db, id).unwrap().unwrap())
}

fn kept(folder: &str) -> Value {
    json!({
        "protocol": "sftp", "compression": "zlib", "proxyJump": "jump@bastion:2222",
        "identityFile": "C:/keys/id_ed25519", "folderId": folder, "tags": ["eu", "prod"],
    })
}

fn cleared() -> Value {
    json!({"protocol": null, "compression": null, "proxyJump": null, "identityFile": null, "folderId": null, "tags": null})
}

/// A body as the sidebar's Save / Connect sends it (no nullable field), plus `extra`.
fn body(id: &str, port: u16, extra: Value) -> Value {
    let mut body = json!({
        "id": id, "name": "Renamed", "host": "127.0.0.1", "port": port, "username": "user",
        "authKind": "password", "defaultRemotePath": "/",
    });
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    body
}

fn all_null() -> Value {
    cleared()
}

/// profiles_save: a body without the fields keeps them (and the returned record says so); explicit nulls clear them.
#[test]
fn profiles_save_keeps_what_is_left_out_and_clears_what_is_null() {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    app_db::init(&db).unwrap();
    let folder = full_profile(&db, "p1", 22);

    let partial: ProfileInput = serde_json::from_value(body("p1", 22, json!({}))).unwrap();
    let saved = ssh::save_profile(&db, &partial, None, None, None);
    assert!(saved.ok, "{:?}", saved.error);
    let saved = saved.data.unwrap();
    assert_eq!(saved.name, "Renamed");
    assert_eq!(fields(&saved), kept(&folder), "the returned record is what is stored");
    assert_eq!(stored(&db, "p1"), kept(&folder));

    let empty: ProfileInput = serde_json::from_value(body(
        "p1",
        22,
        json!({"compression": "", "proxyJump": "", "identityFile": " ", "folderId": "", "tags": []}),
    ))
    .unwrap();
    let saved = ssh::save_profile(&db, &empty, None, None, None).data.unwrap();
    assert_eq!(fields(&saved), json!({
        "protocol": "sftp", "compression": null, "proxyJump": null, "identityFile": null, "folderId": null, "tags": null,
    }), "\"\" and [] clear; the left-out protocol is kept");

    full_profile(&db, "p1", 22);
    let nulls: ProfileInput = serde_json::from_value(body("p1", 22, all_null())).unwrap();
    assert_eq!(fields(&ssh::save_profile(&db, &nulls, None, None, None).data.unwrap()), cleared());
    assert_eq!(stored(&db, "p1"), cleared());
}

/// A connection to `port` ends at the server on `real`: its key is trusted there, too.
fn trust_as(db: &Path, real: u16, port: u16) {
    let id = |port| app_db::canonical_host_key_id("127.0.0.1", port);
    for key in app_db::list_host_keys(db, &id(real)).unwrap() {
        app_db::add_host_key(db, &id(port), key.key_type.as_deref().unwrap_or(""), &key.fingerprint, "test", false).unwrap();
    }
}

fn open_input(profile: Value) -> ConnectionOpenInput {
    serde_json::from_value(json!({"profile": profile, "secret": {"password": "pass"}, "fingerprint": null})).unwrap()
}

fn trust(db: &Path, port: u16) {
    let refused = ssh::open_session_raw_verified("127.0.0.1", port as i64, "user", None, None, None, None).err().unwrap();
    let details: Value = serde_json::from_str(&refused).unwrap();
    let trust = HostKeyTrustInput {
        host: details["host"].as_str().unwrap().into(),
        fingerprint: details["receivedFingerprint"].as_str().unwrap().into(),
    };
    assert!(ssh::trust_host_key(db, &trust).ok);
}

/// `kept`, but for the jump host, which these logins do without.
fn kept_without_jump(folder: &str) -> Value {
    let mut fields = kept(folder);
    fields["proxyJump"] = Value::Null;
    fields
}

/// connection_open saves the profile it is given once the login worked: the sidebar's Connect body (no nullable
/// field) keeps them, explicit nulls clear them. A login that fails changes nothing.
#[test]
fn connection_open_keeps_what_is_left_out_and_clears_what_is_null() {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    let _forget = firesend_desktop::test_dir::ForgetProfiles(db.clone());
    let state = mcp::create_headless_app_state(db.clone());
    let server = start(dir.path());
    trust(&db, server.1);
    let id = format!("prof_r34_open_{}", uuid::Uuid::new_v4().simple());
    let folder = full_profile(&db, &id, server.1);
    let name = || app_db::get_profile(&db, &id).unwrap().unwrap().name;

    assert!(!ssh::connection_open(&state, open_input(body(&id, closed_port(), all_null()))).ok);
    assert_eq!((name().as_str(), stored(&db, &id)), ("Full", kept(&folder)), "a failed connect changes nothing");

    let opened = ssh::connection_open(&state, open_input(body(&id, server.1, json!({"proxyJump": null}))));
    assert!(opened.ok, "{:?}", opened.error);
    assert_eq!((name().as_str(), stored(&db, &id)), ("Renamed", kept_without_jump(&folder)));
    let opened = ssh::connection_open(&state, open_input(body(&id, server.1, all_null())));
    assert!(opened.ok, "{:?}", opened.error);
    assert_eq!(stored(&db, &id), cleared());

    assert!(ssh::connection_close(&state).ok);
    ssh::delete_profile(&db, &id); // removes the test's keyring entry
}

struct Server(Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(dir: &Path) -> Server {
    let root = dir.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/host_key_server.py");
    let mut child = Command::new("python")
        .arg(script)
        .args(["--host", "127.0.0.1", "--port", "0", "--root"])
        .arg(&root)
        .args(["--username", "user", "--password", "pass"])
        .env("HOST_KEY_DIR", dir.join("keys"))
        .env("HOST_KEY_TYPES", "ssh-ed25519")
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
    Server(child, port)
}

/// connection_open_secondary (relay target) saves its profile the same way; it needs a primary session.
#[test]
fn connection_open_secondary_keeps_what_is_left_out_and_clears_what_is_null() {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    let _forget = firesend_desktop::test_dir::ForgetProfiles(db.clone());
    let state = mcp::create_headless_app_state(db.clone());
    let server = start(dir.path());
    trust(&db, server.1);
    let primary = format!("prof_r34_primary_{}", uuid::Uuid::new_v4().simple());
    let opened = ssh::connection_open(&state, open_input(body(&primary, server.1, json!({"protocol": "sftp"}))));
    assert!(opened.ok, "{:?}", opened.error);

    let id = format!("prof_r34_secondary_{}", uuid::Uuid::new_v4().simple());
    let folder = full_profile(&db, &id, server.1);
    assert!(!ssh::connection_open_secondary(&state, open_input(body(&id, closed_port(), all_null()))).ok);
    assert_eq!(app_db::get_profile(&db, &id).unwrap().unwrap().name, "Full", "a failed connect changes nothing");
    assert_eq!(stored(&db, &id), kept(&folder));
    let opened = ssh::connection_open_secondary(&state, open_input(body(&id, server.1, json!({"proxyJump": null}))));
    assert!(opened.ok, "{:?}", opened.error);
    assert_eq!(app_db::get_profile(&db, &id).unwrap().unwrap().name, "Renamed");
    assert_eq!(stored(&db, &id), kept_without_jump(&folder));
    let opened = ssh::connection_open_secondary(&state, open_input(body(&id, server.1, all_null())));
    assert!(opened.ok, "{:?}", opened.error);
    assert_eq!(stored(&db, &id), cleared());

    assert!(ssh::connection_close(&state).ok);
    ssh::delete_profile(&db, &id);
    ssh::delete_profile(&db, &primary);
}

/// The first server was disconnected while the second one was still signing in: it must not appear with the next one.
#[test]
fn a_second_server_that_is_ready_after_the_disconnect_is_not_kept() {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    let _forget = firesend_desktop::test_dir::ForgetProfiles(db.clone());
    let state = mcp::create_headless_app_state(db.clone());
    let server = start(dir.path());
    trust(&db, server.1);
    let [primary, second] = ["primary", "second"].map(|name| format!("prof_r98_{name}_{}", uuid::Uuid::new_v4().simple()));
    assert!(ssh::connection_open(&state, open_input(body(&primary, server.1, json!({})))).ok);
    // The line to the second one lets the greeting through only after the disconnect.
    let line = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = line.local_addr().unwrap().port();
    trust_as(&db, server.1, port);
    let closing = std::sync::Arc::clone(&state);
    let to = server.1;
    std::thread::spawn(move || {
        for client in line.incoming().flatten() {
            ssh::connection_close(&closing);
            let there = std::net::TcpStream::connect(("127.0.0.1", to)).unwrap();
            for (mut from, mut to) in [(client.try_clone().unwrap(), there.try_clone().unwrap()), (there, client)] {
                std::thread::spawn(move || std::io::copy(&mut from, &mut to));
            }
        }
    });
    let opened = ssh::connection_open_secondary(&state, open_input(body(&second, port, json!({}))));
    assert!(!opened.ok && opened.error.unwrap().contains("disconnected"));
    assert!(state.secondary_session_id.lock().unwrap().is_none());
    assert!(app_db::get_profile(&db, &second).unwrap().is_none(), "nor is it saved: it may have been changed since");

    // The same first server again meanwhile: that is another connection, and the second one belongs to the old one.
    let slow = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = slow.local_addr().unwrap().port();
    trust_as(&db, server.1, port);
    let again = std::sync::Arc::clone(&state);
    assert!(ssh::connection_open(&state, open_input(body(&primary, server.1, json!({})))).ok);
    let reopened = primary.clone();
    std::thread::spawn(move || {
        for client in slow.incoming().flatten() {
            ssh::connection_close(&again);
            assert!(ssh::connection_open(&again, open_input(body(&reopened, to, json!({})))).ok);
            let there = std::net::TcpStream::connect(("127.0.0.1", to)).unwrap();
            for (mut from, mut to) in [(client.try_clone().unwrap(), there.try_clone().unwrap()), (there, client)] {
                std::thread::spawn(move || std::io::copy(&mut from, &mut to));
            }
        }
    });
    let opened = ssh::connection_open_secondary(&state, open_input(body(&second, port, json!({}))));
    assert!(!opened.ok && opened.error.unwrap().contains("disconnected"));
    assert!(state.secondary_session_id.lock().unwrap().is_none());
}

/// ssh_config import with Overwrite replaces what the config describes (host, user, port, ProxyJump and
/// IdentityFile as the config has them, compression off, protocol sftp) and keeps the folder and the tags.
#[test]
fn ssh_config_overwrite_keeps_folder_and_tags() {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    app_db::init(&db).unwrap();
    let folder = full_profile(&db, "p1", 22);
    let item = |proxy_jump: Option<&str>| SshConfigImportItem {
        alias: "Full".into(),
        host_name: "10.9.9.9".into(),
        user: Some("deploy".into()),
        port: 2200,
        identity_file: None,
        proxy_jump: proxy_jump.map(str::to_string),
    };
    let report = import_ssh_config_entries(&db, vec![item(Some("hop@gw:22"))], SshConfigImportStrategy::Overwrite).unwrap();
    assert_eq!(report.overwritten_count, 1, "{report:?}");
    let saved = app_db::get_profile(&db, "p1").unwrap().unwrap();
    assert_eq!((saved.host.as_str(), saved.port, saved.username.as_str()), ("10.9.9.9", 2200, "deploy"));
    assert_eq!(fields(&saved), json!({
        "protocol": "sftp", "compression": null, "proxyJump": "hop@gw:22", "identityFile": null,
        "folderId": folder, "tags": ["eu", "prod"],
    }));
    // A watched folder would send its files to the new address from then on.
    let watch = json!({"id": "w", "profileId": "p1", "localPath": "C:/w", "remotePath": "/w", "mirrorDeletions": false, "active": true, "createdAt": 1});
    app_db::save_auto_sync(&db, &serde_json::from_value(watch).unwrap()).unwrap();
    let report = import_ssh_config_entries(&db, vec![item(None)], SshConfigImportStrategy::Overwrite).unwrap();
    assert!(report.overwritten_count == 0 && report.errors[0].contains("watched folder"), "{report:?}");
    app_db::delete_auto_sync(&db, "w").unwrap();
    import_ssh_config_entries(&db, vec![item(None)], SshConfigImportStrategy::Overwrite).unwrap();
    assert_eq!(stored(&db, "p1")["proxyJump"], Value::Null, "no ProxyJump in the config: none in the profile");
    assert_eq!(stored(&db, "p1")["folderId"], json!(folder));
}

/// Round 39 item 3: the sidebar's Save and Connect send only the three transfer settings they edit
/// (uploadConflictPolicy, downloadConflictPolicy, integrityVerifySha256); every other stored setting is kept. Per
/// key, like the fields above: left out keeps, null clears, a value sets.
#[test]
fn a_sidebar_save_or_connect_keeps_the_transfer_settings_it_does_not_send() {
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("app.sqlite");
    let _forget = firesend_desktop::test_dir::ForgetProfiles(db.clone());
    let state = mcp::create_headless_app_state(db.clone());
    let server = start(dir.path());
    trust(&db, server.1);
    let port = server.1;
    let id = format!("prof_r39_settings_{}", uuid::Uuid::new_v4().simple());
    let full = || -> ProfileInput {
        serde_json::from_value(body(&id, port, json!({"transferSettings": {
            "retryCap": 9, "sessionPoolSize": 4, "statusTimeoutSecs": 300, "uploadBandwidthLimitKbps": 512,
            "uploadConflictPolicy": "skip", "integrityVerifySha256": true,
        }})))
        .unwrap()
    };
    let settings = || app_db::get_profile(&db, &id).unwrap().unwrap().transfer_settings;
    let assert_others_kept = |what: &str| {
        let s = settings();
        assert_eq!(
            (s.retry_cap, s.session_pool_size, s.status_timeout_secs, s.upload_bandwidth_limit_kbps),
            (Some(9), Some(4), Some(300), Some(512)),
            "{what}: the settings it did not send are kept"
        );
    };
    let sidebar = |policy: Value, sha: Value| {
        body(&id, port, json!({"transferSettings": {
            "uploadConflictPolicy": policy, "downloadConflictPolicy": null, "integrityVerifySha256": sha,
        }}))
    };

    app_db::save_profile(&db, &full()).unwrap();
    let saved = ssh::save_profile(&db, &serde_json::from_value(sidebar(json!("rename"), json!(false))).unwrap(), None, None, None);
    assert!(saved.ok, "{:?}", saved.error);
    assert_others_kept("profiles_save");
    let s = settings();
    assert_eq!((s.upload_conflict_policy.as_deref(), s.integrity_verify_sha256), (Some("rename"), Some(false)), "sent values set");

    let opened = ssh::connection_open(&state, open_input(sidebar(json!(null), json!(null))));
    assert!(opened.ok, "{:?}", opened.error);
    assert!(ssh::connection_close(&state).ok);
    assert_others_kept("connection_open");
    let s = settings();
    assert_eq!((s.upload_conflict_policy, s.integrity_verify_sha256), (None, None), "sent nulls clear");

    // No transferSettings at all keeps every key; a Rust-built input (no JSON) still writes the whole set.
    ssh::save_profile(&db, &serde_json::from_value(body(&id, port, json!({}))).unwrap(), None, None, None);
    assert_others_kept("a save without transferSettings");
    let mut rust_built = full();
    rust_built.transfer_settings = firesend_desktop::models::TransferSettings { retry_cap: Some(2), ..Default::default() };
    app_db::save_profile(&db, &rust_built).unwrap();
    assert_eq!((settings().retry_cap, settings().session_pool_size), (Some(2), None));

    ssh::delete_profile(&db, &id);
}
