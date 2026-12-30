use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::{models::*, ssh};
use std::{fs, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(30);

fn open(l: &Live, id: Option<&str>, secret: serde_json::Value) -> ApiResponse<ConnectionInfo> {
    let kind = if secret.get("privateKey").is_some() { "key" } else { "password" };
    let input = serde_json::from_value(serde_json::json!({
        "profile": {"id": id, "name": "n", "host": "127.0.0.1", "port": l.server_port(), "username": "user",
                    "authKind": kind, "defaultRemotePath": "/", "protocol": "sftp"},
        "secret": secret, "fingerprint": null
    }))
    .unwrap();
    ssh::connection_open(&l.state, input)
}

/// On Windows no RSA key could be used at all: the login worked, storing the key failed, the connection was dropped.
/// The fixture lists its signature names twice (asyncssh's default): with libssh2 1.11.1 that wrote past a buffer and
/// ended the program with heap corruption.
#[test]
fn connecting_with_an_rsa_key_works() {
    let _pin = pinned("russh");
    let keys = crate::test_dir::tempdir().unwrap();
    let key = keys.path().join("id_rsa");
    let made = std::process::Command::new("ssh-keygen").args(["-q", "-t", "rsa", "-b", "4096", "-N", "", "-f"]).arg(&key).status().unwrap();
    assert!(made.success());
    let l = live(&["--authorized-key", key.with_extension("pub").to_str().unwrap()], false, TIMEOUT);
    let opened = open(&l, None, serde_json::json!({ "privateKey": fs::read_to_string(&key).unwrap() }));
    assert!(opened.ok, "{:?}", opened.error);
    let info = opened.data.unwrap();
    let removed = ssh::delete_profile(&l.state.db_path, &info.profile_id).ok; // also the test's entries in the credential store
    assert!(removed && ssh::connection_close(&l.state).ok);
    assert_eq!(info.secret_not_saved, None);
}

/// Without a place for passwords (here: a name the Windows store refuses) the server could not be used at all.
#[cfg(windows)]
#[test]
fn a_password_that_cannot_be_stored_does_not_cost_the_connection() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    let id = "x".repeat(600);
    let opened = open(&l, Some(&id), serde_json::json!({ "password": "pass" }));
    assert!(opened.ok, "{:?}", opened.error);
    assert!(opened.data.unwrap().secret_not_saved.is_some_and(|why| !why.is_empty() && !why.contains("pass")));
    assert!(ssh::load_profile_secret(&id).unwrap().0.is_some(), "kept for this run");
    assert!(ssh::connection_close(&l.state).ok);
}
