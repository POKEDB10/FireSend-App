//! Known defect 3 / B6: russh logs in through a real SSH agent, with no password and no key file.
//! Runs where `SSH_AUTH_SOCK` names a running agent (linux-test.sh starts `ssh-agent`); skipped otherwise.
//! Skipped on Windows: russh talks to the OpenSSH agent service there, which is stopped and may not be started.

mod common;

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

/// The fixture with `authorized_key` as the only accepted public key (password auth stays on, but none is sent).
fn start_server(root: &Path, authorized_key: &Path) -> Server {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/sftp_test_server.py");
    let mut child = Command::new("python")
        .arg(&script)
        .args(["--host", "127.0.0.1", "--port", "0", "--username", "user", "--password", "pass", "--root"])
        .arg(root)
        .arg("--authorized-key")
        .arg(authorized_key)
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

fn run(cmd: &mut Command) {
    let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
    assert!(out.status.success(), "{cmd:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn keygen(path: &Path) {
    run(Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-C", "firesend-agent-test", "-f"]).arg(path));
}

/// Removes the test keys from the agent again, also when an assertion fails.
struct AgentKeys(Vec<PathBuf>);

impl Drop for AgentKeys {
    fn drop(&mut self) {
        for key in &self.0 {
            let _ = Command::new("ssh-add").arg("-d").arg(key).output();
        }
    }
}

fn login(db: &Path, port: u16) -> Result<(), String> {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(firesend_desktop::russh_client::open_russh_session_raw_verified(
        "127.0.0.1", port, "user", None, None, None, db, None,
    ))
    .map(drop)
    .map_err(|e| e.to_string())
}

#[test]
#[cfg_attr(windows, ignore = "the OpenSSH agent service is stopped on Windows and may not be started")]
fn russh_logs_in_through_a_real_ssh_agent_and_a_wrong_agent_key_fails_cleanly() {
    if std::env::var_os("SSH_AUTH_SOCK").is_none() {
        eprintln!("skipped: SSH_AUTH_SOCK is not set (no SSH agent)");
        return;
    }
    let tmp = firesend_desktop::test_dir::tempdir().unwrap();
    let (right, wrong) = (tmp.path().join("right"), tmp.path().join("wrong"));
    keygen(&right);
    keygen(&wrong);
    let root = tmp.path().join("server_root");
    std::fs::create_dir_all(&root).unwrap();
    let server = start_server(&root, &right.with_extension("pub"));
    let db = tmp.path().join("agent.db");
    firesend_desktop::app_db::init(&db).unwrap();
    common::trust_test_server(&db, "127.0.0.1", server.1);

    let mut keys = AgentKeys(Vec::new());
    run(Command::new("ssh-add").arg("-q").arg(&wrong));
    keys.0.push(wrong.clone());
    let err = login(&db, server.1).expect_err("the agent holds no key this server accepts");
    assert!(err.contains("it holds no key the server accepts"), "{err}");

    run(Command::new("ssh-add").arg("-q").arg(&right));
    keys.0.push(right.clone());
    login(&db, server.1).expect("the agent's key is the server's only accepted key");
}
