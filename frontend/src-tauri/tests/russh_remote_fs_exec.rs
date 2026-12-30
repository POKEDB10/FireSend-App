//! Integration tests for Item 7 Phase 4: Remote FS & Exec via `russh` Channels.
//!
//! Exercises:
//! 1. Remote command execution (`russh_remote_exec`) verifying stdout output streaming and process exit code.
//! 2. Remote filesystem operations (`russh_remote_mkdir`, `russh_remote_list`, `russh_remote_stat`, `russh_remote_rename`).
//! 3. Recursive remote deletion (`russh_remote_delete`) of nested directory hierarchies.

mod common;

use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};

use secrecy::SecretString;
use firesend_desktop::{
    app_db,
    models::{ProfileRecord, TransferSettings},
    russh_client::{
        open_russh_session_raw_verified, open_russh_sftp_session, russh_remote_delete,
        russh_remote_exec, russh_remote_list, russh_remote_mkdir, russh_remote_rename,
        russh_remote_stat,
    },
    ssh::create_session_pool,
};

struct ServerFixture {
    child: Child,
    pub port: u16,
    pub logs: Arc<Mutex<Vec<String>>>,
}

impl Drop for ServerFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_port_from_line(line: &str) -> Option<u16> {
    if let Some(pos) = line.find("listening on ") {
        let rest = &line[pos + "listening on ".len()..];
        let colon = rest.find(':')?;
        let after_colon = &rest[colon + 1..];
        let digits: String = after_colon.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u16>().ok()
    } else {
        None
    }
}

fn start_sftp_test_server(root: &Path) -> ServerFixture {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let script = PathBuf::from(manifest)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tools/sftp_test_server.py");

    let mut cmd = Command::new("python");
    cmd.args([
        script.to_str().unwrap(),
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--root",
        root.to_str().unwrap(),
        "--username",
        "user",
        "--password",
        "pass",
    ]);

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start tools/sftp_test_server.py");

    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");
    let mut reader = BufReader::new(stdout);

    let mut line = String::new();
    reader
        .read_line(&mut line)
        .expect("Failed to read server startup line");
    let port = parse_port_from_line(&line)
        .unwrap_or_else(|| panic!("Could not parse port from server line: {line}"));

    let server_logs = Arc::new(Mutex::new(vec![line.clone()]));
    let logs_out = Arc::clone(&server_logs);
    std::thread::spawn(move || {
        let mut out_line = String::new();
        while let Ok(n) = reader.read_line(&mut out_line) {
            if n == 0 {
                break;
            }
            if let Ok(mut l) = logs_out.lock() {
                l.push(out_line.clone());
            }
            out_line.clear();
        }
    });

    let logs_err = Arc::clone(&server_logs);
    std::thread::spawn(move || {
        let mut err_line = String::new();
        let mut err_reader = BufReader::new(stderr);
        while let Ok(n) = err_reader.read_line(&mut err_line) {
            if n == 0 {
                break;
            }
            if let Ok(mut l) = logs_err.lock() {
                l.push(err_line.clone());
            }
            err_line.clear();
        }
    });

    ServerFixture {
        child,
        port,
        logs: server_logs,
    }
}

#[tokio::test]
async fn test_russh_remote_exec_stdout_and_exit_code() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    let db_path = tmp.path().join("test_russh_exec.sqlite");
    app_db::init(&db_path).unwrap();

    let server = start_sftp_test_server(&server_root);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);
    let password = SecretString::from("pass".to_string());

    let profile = ProfileRecord {
        id: "test-russh-exec-prof".into(),
        host: "127.0.0.1".into(),
        port: i64::from(server.port),
        username: "user".into(),
        auth_kind: "password".into(),
        ..Default::default()
    };
    let pool = create_session_pool(db_path, profile, Some(Arc::new(password)), None, None, &TransferSettings::default());

    // 1. Success command
    let exec_res = russh_remote_exec(&pool, "/", "echo 'phase4_russh_exec_verified'")
        .await
        .expect("russh_remote_exec failed");
    assert_eq!(exec_res.exit_code, 0, "Exit code must be 0 for echo");
    assert_eq!(
        exec_res.output.trim(),
        "phase4_russh_exec_verified",
        "Output must match echo content"
    );

    // 2. Non-zero exit code command
    let exit_res = russh_remote_exec(&pool, "/", "exit 42")
        .await
        .expect("russh_remote_exec with exit code failed");
    assert_eq!(exit_res.exit_code, 42, "Exit code must match remote exit status 42");
}

#[tokio::test]
async fn test_russh_remote_fs_lifecycle() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    let db_path = tmp.path().join("test_russh_fs.sqlite");
    app_db::init(&db_path).unwrap();

    let server = start_sftp_test_server(&server_root);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);
    let password = SecretString::from("pass".to_string());

    let handle = open_russh_session_raw_verified(
        "127.0.0.1",
        server.port,
        "user",
        Some(&password),
        None,
        None,
        &db_path,
        None,
    )
    .await
    .expect("russh connection failed");

    let mut sftp = open_russh_sftp_session(&handle)
        .await
        .expect("Failed to open initialized SFTP session");

    // 1. Mkdir: create "remote_subfolder"
    let mkdir_res = russh_remote_mkdir(&mut sftp, "/", "remote_subfolder")
        .await
        .expect("russh_remote_mkdir failed");
    assert_eq!(
        mkdir_res.get("path").and_then(|v| v.as_str()),
        Some("/remote_subfolder")
    );

    // 2. Stat: verify "remote_subfolder" is recognized as directory
    let stat = russh_remote_stat(&mut sftp, "/remote_subfolder")
        .await
        .expect("russh_remote_stat failed");
    assert_eq!(stat.entry_type, "d");

    // 3. List: verify "remote_subfolder" appears in listing
    let list_res = russh_remote_list(&mut sftp, "/")
        .await
        .expect("russh_remote_list failed");
    let found = list_res
        .list
        .iter()
        .find(|e| e.name == "remote_subfolder");
    assert!(found.is_some(), "remote_subfolder must appear in root listing");
    assert_eq!(found.unwrap().entry_type, "d");

    // 4. Rename: rename "remote_subfolder" -> "renamed_folder"
    let rename_res = russh_remote_rename(&mut sftp, "/", "remote_subfolder", "renamed_folder")
        .await
        .expect("russh_remote_rename failed");
    assert_eq!(
        rename_res.get("path").and_then(|v| v.as_str()),
        Some("/renamed_folder")
    );

    // 5. Stat renamed folder
    let stat_renamed = russh_remote_stat(&mut sftp, "/renamed_folder")
        .await
        .expect("russh_remote_stat renamed_folder failed");
    assert_eq!(stat_renamed.entry_type, "d");

    // 6. List again: verify "renamed_folder" exists and "remote_subfolder" is gone
    let list_after = russh_remote_list(&mut sftp, "/")
        .await
        .expect("russh_remote_list after rename failed");
    assert!(
        list_after.list.iter().any(|e| e.name == "renamed_folder"),
        "renamed_folder must appear in listing"
    );
    assert!(
        !list_after.list.iter().any(|e| e.name == "remote_subfolder"),
        "old remote_subfolder must not appear in listing"
    );
}

#[tokio::test]
async fn test_russh_remote_recursive_delete() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).unwrap();

    // Create nested directory tree on server: to_delete/level1/level2/file.txt
    let nested_dir = server_root.join("to_delete/level1/level2");
    fs::create_dir_all(&nested_dir).unwrap();
    let mut f = File::create(nested_dir.join("test_file.txt")).unwrap();
    f.write_all(b"sample file content for recursive delete").unwrap();

    let db_path = tmp.path().join("test_russh_delete.sqlite");
    app_db::init(&db_path).unwrap();

    let server = start_sftp_test_server(&server_root);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);
    let password = SecretString::from("pass".to_string());

    let handle = open_russh_session_raw_verified(
        "127.0.0.1",
        server.port,
        "user",
        Some(&password),
        None,
        None,
        &db_path,
        None,
    )
    .await
    .expect("russh connection failed");

    let mut sftp = open_russh_sftp_session(&handle)
        .await
        .expect("Failed to open initialized SFTP session");

    // Verify to_delete exists
    let pre_stat = russh_remote_stat(&mut sftp, "/to_delete")
        .await
        .expect("to_delete must exist before deletion");
    assert_eq!(pre_stat.entry_type, "d");

    // Recursively delete to_delete
    let del_res = russh_remote_delete(&mut sftp, "/", "to_delete")
        .await
        .expect("russh_remote_delete failed");
    assert_eq!(
        del_res.get("deleted").and_then(|v| v.as_str()),
        Some("/to_delete")
    );

    // Verify to_delete no longer exists via stat
    let post_stat = russh_remote_stat(&mut sftp, "/to_delete").await;
    assert!(post_stat.is_err(), "to_delete must fail stat after recursive delete");

    // Verify to_delete is absent from root listing
    let post_list = russh_remote_list(&mut sftp, "/")
        .await
        .expect("russh_remote_list failed");
    assert!(
        !post_list.list.iter().any(|e| e.name == "to_delete"),
        "to_delete must be completely removed from listing"
    );
}
