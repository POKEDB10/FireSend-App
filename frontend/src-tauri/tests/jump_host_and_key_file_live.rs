//! Round 70: the main connection goes through the connection's jump host, and a key file named by a connection (as an
//! imported SSH config does) is used by both engines and never copied into the password store. Before, the main
//! connection went straight to the server and the key file was ignored.

mod common;

use firesend_desktop::{app_db, mcp::create_headless_app_state, models::*, russh_client, ssh, state::AppState, test_dir};
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct Server {
    process: Child,
    port: u16,
    log: Arc<Mutex<String>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Server {
    fn logins(&self) -> usize {
        self.log.lock().unwrap().matches("AUTH_EVENT: begin_auth").count()
    }
}

fn start_server(root: &Path, user: &str, extra: &[&str]) -> Server {
    std::fs::create_dir_all(root).unwrap();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/sftp_test_server.py");
    let mut process = Command::new("python")
        .arg(&script)
        .args(["--host", "127.0.0.1", "--port", "0", "--username", user, "--password", "pass", "--root"])
        .arg(root)
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start sftp_test_server.py");
    let mut reader = BufReader::new(process.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).expect("server startup line");
    let port = line
        .split("127.0.0.1:")
        .nth(1)
        .and_then(|rest| rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok())
        .unwrap_or_else(|| panic!("no port in: {line}"));
    let log = Arc::new(Mutex::new(String::new()));
    let seen = Arc::clone(&log);
    std::thread::spawn(move || {
        let mut line = String::new();
        while reader.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
            seen.lock().unwrap().push_str(&line);
            line.clear();
        }
    });
    Server { process, port, log }
}

fn profile(port: u16) -> ProfileInput {
    ProfileInput {
        name: "r70".into(),
        host: "127.0.0.1".into(),
        port: port as i64,
        username: "user".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        ..Default::default()
    }
}

fn open(state: &AppState, profile: &ProfileInput, secret: serde_json::Value) -> ApiResponse<ConnectionInfo> {
    let input = serde_json::json!({ "profile": profile, "secret": secret, "fingerprint": null });
    ssh::connection_open(state, serde_json::from_value(input).unwrap())
}

/// Trusts the key an unknown-host refusal shows, as the page does, and returns the host it named.
fn trust(state: &AppState, refused: Option<&str>) -> String {
    let refused = refused.expect("an unknown host is refused");
    let details: serde_json::Value = serde_json::from_str(refused).unwrap_or_else(|_| panic!("not HOST_KEY_UNKNOWN: {refused}"));
    let input = HostKeyTrustInput {
        host: details["host"].as_str().unwrap().into(),
        fingerprint: details["receivedFingerprint"].as_str().unwrap().into(),
    };
    let trusted = ssh::trust_host_key(&state.db_path, &input);
    assert!(trusted.ok, "{:?}", trusted.error);
    input.host
}

fn stat_through_the_pool(state: &AppState, profile_id: &str) -> Result<u64, String> {
    russh_client::with_russh_transfer_sftp_sync(state, profile_id, |mut stream| async move {
        russh_client::russh_remote_stat(&mut stream, "/file.txt").await.map(|stat| stat.size).map_err(|e| e.to_string())
    })
}

#[test]
fn the_main_connection_goes_through_the_jump_host() {
    let tmp = test_dir::tempdir().unwrap();
    let state = create_headless_app_state(tmp.path().join("app.sqlite"));
    let _forget = test_dir::ForgetProfiles(state.db_path.clone());
    let target = start_server(&tmp.path().join("target"), "user", &[]);
    std::fs::write(tmp.path().join("target/file.txt"), b"behind the jump host").unwrap();
    let jump = start_server(&tmp.path().join("jump"), "jumper", &[]);
    let jump_id = app_db::canonical_host_key_id("127.0.0.1", jump.port);
    let target_id = app_db::canonical_host_key_id("127.0.0.1", target.port);

    let input = ProfileInput { proxy_jump: Some(Some(format!("jumper@127.0.0.1:{}", jump.port))), ..profile(target.port) };
    let password = serde_json::json!({ "password": "pass" });
    assert_eq!(trust(&state, open(&state, &input, password.clone()).error.as_deref()), jump_id, "the jump host comes first");
    assert_eq!(target.logins(), 0);
    assert_eq!(trust(&state, open(&state, &input, password.clone()).error.as_deref()), target_id);

    let before = jump.logins();
    let opened = open(&state, &input, password.clone());
    assert!(opened.ok, "{:?}", opened.error);
    assert_eq!(jump.logins(), before + 1, "the connection must pass the jump host");
    let listed = ssh::remote_list(&state, "/");
    assert!(listed.ok, "{:?}", listed.error);
    assert_eq!(stat_through_the_pool(&state, &opened.data.unwrap().profile_id).unwrap(), 20);

    // The form's test takes the jump host it shows, saved or not.
    let before = jump.logins();
    let test = |jump_spec: &str| -> ConnectionTestInput {
        serde_json::from_value(serde_json::json!({
            "profileId": null, "host": "127.0.0.1", "port": target.port, "username": "user", "password": "pass", "proxyJump": jump_spec,
        }))
        .unwrap()
    };
    let spec = format!("jumper@127.0.0.1:{}", jump.port);
    assert!(ssh::connection_probe(&state.db_path, &test(&spec)).ok);
    let tested = ssh::connection_test(&state.db_path, test(&spec));
    assert!(tested.ok, "{:?}", tested.error);
    assert_eq!(jump.logins(), before + 2);
    assert!(ssh::connection_test(&state.db_path, test("")).ok);
    assert_eq!(jump.logins(), before + 2, "no jump host given, none used");

    // A refused login names the jump host, not the server.
    let wrong = ProfileInput { proxy_jump: Some(Some(format!("nobody@127.0.0.1:{}", jump.port))), ..profile(target.port) };
    let error = open(&state, &wrong, password).error.unwrap();
    assert!(error.contains(&format!("jump host 127.0.0.1:{}", jump.port)), "{error}");
    ssh::clear_session_pools(&state);
}

/// Every reconnect signs in to the jump host again; the old login there must end with its connection.
#[test]
fn a_closed_connection_leaves_the_jump_host() {
    let tmp = test_dir::tempdir().unwrap();
    let state = create_headless_app_state(tmp.path().join("app.sqlite"));
    let _forget = test_dir::ForgetProfiles(state.db_path.clone());
    let target = start_server(&tmp.path().join("target"), "user", &[]);
    let jump = start_server(&tmp.path().join("jump"), "jumper", &["--max-connections", "1"]);
    let input = ProfileInput { proxy_jump: Some(Some(format!("jumper@127.0.0.1:{}", jump.port))), ..profile(target.port) };
    let saved = app_db::save_profile(&state.db_path, &input).unwrap();
    ssh::set_ephemeral_secret(&saved.id, Some(Arc::new("pass".to_string().into())), None, None);
    common::trust_test_server(&state.db_path, "127.0.0.1", jump.port);
    common::trust_test_server(&state.db_path, "127.0.0.1", target.port);
    for round in 1..=3 {
        // The one place on the jump host is free a moment after the last connection ended.
        let started = Instant::now();
        loop {
            match ssh::open_fresh_session_for_profile(&state.db_path, &saved.id) {
                Ok((_, session)) => {
                    session.sftp().unwrap();
                    break;
                }
                Err(e) if started.elapsed() > Duration::from_secs(10) => panic!("connection {round}: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }
    assert!(jump.logins() >= 3, "every connection must pass the jump host");
}

#[test]
fn a_connections_key_file_is_used_and_never_stored() {
    let tmp = test_dir::tempdir().unwrap();
    let dir = tmp.path();
    let state = create_headless_app_state(dir.join("app.sqlite"));
    let _forget = test_dir::ForgetProfiles(state.db_path.clone());
    let mut public = String::new();
    for (name, phrase) in [("plain", ""), ("locked", "fake-r70-phrase")] {
        let made = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-C", "r70", "-N", phrase, "-f"]).arg(dir.join(name)).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        public += &std::fs::read_to_string(dir.join(format!("{name}.pub"))).unwrap();
    }
    std::fs::write(dir.join("authorized_keys"), public).unwrap();
    let keys = dir.join("authorized_keys").to_string_lossy().into_owned();
    let server = start_server(&dir.join("root"), "user", &["--authorized-key", &keys]);
    std::fs::write(dir.join("root/file.txt"), b"key file").unwrap();
    common::trust_test_server(&state.db_path, "127.0.0.1", server.port);
    let with_file = |name: &str| ProfileInput {
        auth_kind: "key".into(),
        identity_file: Some(Some(dir.join(name).to_string_lossy().into_owned())),
        ..profile(server.port)
    };

    for (name, secret) in [("plain", serde_json::json!({})), ("locked", serde_json::json!({ "passphrase": "fake-r70-phrase" }))] {
        let opened = open(&state, &with_file(name), secret);
        assert!(opened.ok, "{name}: {:?}", opened.error);
        let id = opened.data.unwrap().profile_id;
        assert_eq!(stat_through_the_pool(&state, &id).unwrap(), 8, "{name}: the transfer engine");
        let stored = ssh::load_profile_secret(&id).unwrap().1;
        assert!(stored.is_none(), "{name}: the key was copied into the password store");
    }

    for (name, reason) in [("locked", "passphrase"), ("gone", "cannot be read"), ("plain.pub", ".pub")] {
        let error = open(&state, &with_file(name), serde_json::json!({})).error.unwrap_or_default();
        assert!(error.contains(reason) && error.contains(name), "{name}: {error}");
    }
    // A key pasted into the form wins over the file, and a connection by password never opens it.
    let pasted = std::fs::read_to_string(dir.join("plain")).unwrap();
    assert!(open(&state, &with_file("gone"), serde_json::json!({ "privateKey": pasted })).ok);
    let by_password = ProfileInput { auth_kind: "password".into(), ..with_file("gone") };
    assert!(open(&state, &by_password, serde_json::json!({ "password": "pass" })).ok);
    ssh::clear_session_pools(&state);
}
