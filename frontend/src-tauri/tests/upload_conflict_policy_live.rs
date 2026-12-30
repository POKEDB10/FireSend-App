//! Round 29 (found on the lab box against OpenSSH): a single-file upload ignored its conflict policy, so "skip"
//! and "rename" replaced the existing remote file. Live against tools/sftp_test_server.py (port 0), both engines.

mod common;

use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use firesend_desktop::{app_db, models::{ProfileInput, UploadRequest}, ssh, transfer, transfer_observer::MockTransferObserver};

struct Server(Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn server(root: &Path) -> Server {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/sftp_test_server.py");
    let mut child = Command::new("python")
        .arg(script)
        .args(["--host", "127.0.0.1", "--port", "0", "--username", "user", "--password", "pass", "--root"])
        .arg(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start tools/sftp_test_server.py");
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let port = loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "fixture exited before listening");
        if let Some(rest) = line.split("listening on 127.0.0.1:").nth(1) {
            break rest.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap();
        }
    };
    std::thread::spawn(move || for _ in reader.lines() {});
    Server(child, port)
}

#[test]
fn live_single_file_upload_honours_skip_and_rename_on_both_engines() {
    let tmp = firesend_desktop::test_dir::tempdir().unwrap();
    let remote_root = tmp.path().join("remote");
    std::fs::create_dir_all(&remote_root).unwrap();
    let srv = server(&remote_root);
    let local = tmp.path().join("c.txt");

    for engine in ["russh", "ssh2"] {
        std::env::set_var("FIRESEND_SSH_ENGINE", engine);
        let state = firesend_desktop::mcp::create_headless_app_state(tmp.path().join(format!("{engine}.sqlite")));
        common::trust_test_server(&state.db_path, "127.0.0.1", srv.1);
        let pid = format!("conflict-{engine}");
        app_db::save_profile(&state.db_path, &ProfileInput {
            id: Some(pid.clone()), name: pid.clone(), host: "127.0.0.1".into(), port: srv.1 as i64, username: "user".into(),
            auth_kind: "password".into(), default_remote_path: "/".into(), protocol: Some(Some("sftp".into())), ..Default::default()
        })
        .unwrap();
        let record = app_db::list_profiles(&state.db_path).unwrap().into_iter().find(|p| p.id == pid).unwrap();
        ssh::prime_session_pool(&state, &record, Some(Arc::new(secrecy::SecretString::from("pass".to_string()))), None, None);
        let dir = format!("/{engine}");
        std::fs::create_dir_all(remote_root.join(engine)).unwrap();
        std::fs::write(remote_root.join(engine).join("c.txt"), "remote-old").unwrap();

        let upload = |content: &str, policy: &str| {
            std::fs::write(&local, content).unwrap();
            let r = transfer::enqueue_uploads(Arc::new(MockTransferObserver::new()), Arc::clone(&state), UploadRequest {
                local_paths: vec![local.to_string_lossy().into_owned()],
                remote_dir: dir.clone(),
                conflict_policy: Some(policy.into()),
                relative_paths: None,
            });
            assert!(r.ok, "{engine} {policy}: {:?}", r.error);
            let started = Instant::now();
            loop {
                let rows = app_db::list_transfers(&state.db_path).unwrap();
                let busy = rows.iter().any(|r| matches!(r.status.as_str(), "queued" | "running" | "retry_wait"))
                    || state.active_transfer_count.load(std::sync::atomic::Ordering::SeqCst) > 0;
                if !busy {
                    assert!(rows.iter().all(|r| r.status == "completed"), "{engine} {policy}: {rows:?}");
                    break;
                }
                assert!(started.elapsed() < Duration::from_secs(30), "{engine} {policy}: upload did not end");
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let read = |name: &str| std::fs::read_to_string(remote_root.join(engine).join(name)).unwrap_or_default();

        upload("new-skip", "skip");
        assert_eq!(read("c.txt"), "remote-old", "{engine}: skip replaced the existing remote file");
        upload("new-rename", "rename");
        assert_eq!(read("c.txt"), "remote-old", "{engine}: rename replaced the existing remote file");
        let names: Vec<String> =
            std::fs::read_dir(remote_root.join(engine)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        let copy = names.iter().find(|n| n.as_str() != "c.txt").unwrap_or_else(|| panic!("{engine}: rename made no copy: {names:?}"));
        assert_eq!(read(copy), "new-rename", "{engine}: {copy}");
        upload("new-overwrite", "overwrite");
        assert_eq!(read("c.txt"), "new-overwrite", "{engine}: overwrite");
        ssh::clear_session_pools(&state);
    }
    std::env::remove_var("FIRESEND_SSH_ENGINE");
}
