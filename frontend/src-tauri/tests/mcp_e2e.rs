//! End-to-end MCP tool call test suite.
//!
//! Verifies:
//! - firesend_write_remote_file
//! - firesend_read_remote_file (tail_bytes)
//! - firesend_list_remote_dir cursor pagination
//! - firesend_delete_preview -> firesend_delete_remote (two-phase verified deletion)
//!
//! Run with:
//!   cargo test --test mcp_e2e -- --nocapture --ignored

mod common;

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        Arc, Mutex,
    },
    thread,
    time::Instant,
};

use firesend_desktop::{
    app_db,
    mcp::{
        self,
        security::{self, McpAccessMode, ProfileMcpPolicy},
        tools, McpServerContext,
    },
    models::{ProfileInput, TransferSettings},
    progress_batcher::ProgressBatcher,
    ssh::prime_session_pool,
    state::{AppState, TransferAutotuneState},
};
use secrecy::SecretString;
use serde_json::json;

struct SftpServerFixture {
    child: Child,
    port: u16,
    _root: PathBuf,
}

impl Drop for SftpServerFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn python_executable() -> PathBuf {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let repo_root = PathBuf::from(manifest).parent().unwrap().parent().unwrap().to_path_buf();
    let venv_python = repo_root.join(".venv/Scripts/python.exe");
    if venv_python.exists() {
        venv_python
    } else {
        PathBuf::from("python")
    }
}

fn start_sftp_server(root: &Path) -> SftpServerFixture {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let script = PathBuf::from(manifest)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tools/sftp_test_server.py");

    let mut cmd = Command::new(python_executable());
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
    reader.read_line(&mut line).expect("Failed to read server startup line");

    let mut port = None;
    for prefix in &["127.0.0.1:", "127.0.0.2:"] {
        if let Some(pos) = line.find(prefix) {
            let after = &line[pos + prefix.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            port = digits.parse::<u16>().ok();
            break;
        }
    }
    let port = port.unwrap_or_else(|| panic!("Could not parse port from: {line}"));

    thread::spawn(move || {
        let mut r = BufReader::new(reader.into_inner());
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 { break; }
            eprint!("[SFTP_OUT] {l}");
            l.clear();
        }
    });

    thread::spawn(move || {
        let mut r = BufReader::new(stderr);
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 { break; }
            eprint!("[SFTP_ERR] {l}");
            l.clear();
        }
    });

    SftpServerFixture {
        child,
        port,
        _root: root.to_path_buf(),
    }
}

#[tokio::test]
#[ignore]
async fn test_mcp_e2e_tools_against_live_sftp() {
    let tmp_root = firesend_desktop::test_dir::tempdir().expect("Failed to create sftp root tempdir");
    let sftp = start_sftp_server(tmp_root.path());

    // Pre-populate several files for cursor pagination testing
    for i in 0..5 {
        let file_path = tmp_root.path().join(format!("existing_file_{i:02}.txt"));
        fs::write(&file_path, format!("File number {i}\n")).unwrap();
    }

    let tmp_db = firesend_desktop::test_dir::tempdir().expect("Failed to create db tempdir");
    let db_path = tmp_db.path().join("mcp_e2e.sqlite");
    app_db::init(&db_path).expect("Failed to init SQLite db");

    let profile_id = "prof_mcp_e2e";
    let prof_input = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "MCP-E2E-Server".to_string(),
        host: "127.0.0.1".to_string(),
        port: sftp.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        folder_id: None,
        tags: None,
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    let prof = app_db::save_profile(&db_path, &prof_input).expect("Failed to save profile");
    common::trust_test_server(&db_path, &prof_input.host, prof_input.port as u16);

    // Grant FullAccess so all tools including delete are allowed
    security::set_profile_policy(
        &db_path,
        &prof.id,
        &ProfileMcpPolicy {
            access_mode: McpAccessMode::FullAccess,
            allowed_remote_root: None,
            allowed_local_root: None,
        },
    )
    .expect("Failed to set FullAccess policy");

    let state = Arc::new(AppState {
        db_path: db_path.clone(),
        started_at: chrono::Utc::now().timestamp_millis(),
        sessions: Mutex::new(HashMap::new()),
        session_pools: Mutex::new(HashMap::new()),
        active_session_id: Mutex::new(None),
        active_profile_id: Mutex::new(None),
        secondary_session_id: Mutex::new(None),
        active_transfers: Mutex::new(HashMap::new()),
        queue_enqueue_lock: Mutex::new(()),
        auto_sync_jobs: Mutex::new(HashMap::new()),
        active_terminals: Mutex::new(HashMap::new()),
        active_transfer_count: AtomicUsize::new(0),
        is_quitting: AtomicBool::new(false),
        close_to_tray_when_idle: AtomicBool::new(false),
        default_transfer_settings: Mutex::new(TransferSettings::default()),
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    let profiles = app_db::list_profiles(&state.db_path).unwrap();
    let prof_rec = profiles.into_iter().find(|p| p.id == profile_id).unwrap();
    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let mcp_ctx = Arc::new(McpServerContext::new(Arc::clone(&state), None));

    // 1. Test firesend_write_remote_file
    let test_content = "Line 1: Alpha\nLine 2: Beta\nLine 3: Gamma\nLine 4: Delta\n";
    let write_args = json!({
        "profile_id": prof.id,
        "path": "/test_mcp_e2e.txt",
        "content": test_content,
        "is_base64": false,
    });
    let write_res = tools::dispatch_tool_call(&mcp_ctx, "firesend_write_remote_file", &write_args)
        .await
        .expect("firesend_write_remote_file failed");
    assert_eq!(write_res["status"], "written");

    // Verify file exists on disk
    let disk_file = tmp_root.path().join("test_mcp_e2e.txt");
    assert!(disk_file.exists(), "File was not written to disk");
    assert_eq!(fs::read_to_string(&disk_file).unwrap(), test_content);

    // 2. Test firesend_read_remote_file (tail_bytes mode)
    let read_args = json!({
        "profile_id": prof.id,
        "path": "/test_mcp_e2e.txt",
        "mode": "tail_bytes",
        "length_bytes": 20,
    });
    let read_res = tools::dispatch_tool_call(&mcp_ctx, "firesend_read_remote_file", &read_args)
        .await
        .expect("firesend_read_remote_file failed");
    let read_text = read_res["content"].as_str().unwrap();
    assert!(read_text.contains("Delta"), "tail_bytes did not return expected suffix: {read_text}");

    // 3. Test firesend_list_remote_dir cursor pagination
    let list_p1_args = json!({
        "profile_id": prof.id,
        "path": "/",
        "max_results": 2,
    });
    let list_p1 = tools::dispatch_tool_call(&mcp_ctx, "firesend_list_remote_dir", &list_p1_args)
        .await
        .expect("firesend_list_remote_dir page 1 failed");
    let entries_p1 = list_p1["entries"].as_array().unwrap();
    assert_eq!(entries_p1.len(), 2, "Page 1 should have 2 entries");
    let cursor = list_p1["next_cursor"].as_str().expect("next_cursor must be present for page 1");
    assert!(!cursor.is_empty());

    let list_p2_args = json!({
        "profile_id": prof.id,
        "path": "/",
        "max_results": 2,
        "cursor": cursor,
    });
    let list_p2 = tools::dispatch_tool_call(&mcp_ctx, "firesend_list_remote_dir", &list_p2_args)
        .await
        .expect("firesend_list_remote_dir page 2 failed");
    let entries_p2 = list_p2["entries"].as_array().unwrap();
    assert!(!entries_p2.is_empty(), "Page 2 should contain remaining entries");
    assert_ne!(entries_p1[0]["name"], entries_p2[0]["name"], "Cursor pagination must return distinct entries");

    // 4. Test Two-Phase Deletion: firesend_delete_preview -> firesend_delete_remote
    let preview_args = json!({
        "profile_id": prof.id,
        "paths": ["/test_mcp_e2e.txt"],
    });
    let preview_res = tools::dispatch_tool_call(&mcp_ctx, "firesend_delete_preview", &preview_args)
        .await
        .expect("firesend_delete_preview failed");
    let token = preview_res["confirmation_token"].as_str().expect("Missing confirmation_token");
    assert_eq!(preview_res["total_files"], 1);

    // Phase 2: Execute deletion using the valid token
    let delete_args = json!({
        "profile_id": prof.id,
        "paths": ["/test_mcp_e2e.txt"],
        "confirmation_token": token,
    });
    let delete_res = tools::dispatch_tool_call(&mcp_ctx, "firesend_delete_remote", &delete_args)
        .await
        .expect("firesend_delete_remote failed");
    assert_eq!(delete_res["status"], "deleted");

    // Verify file is gone
    assert!(!disk_file.exists(), "File should be deleted on disk");
}
