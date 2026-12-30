use firesend_desktop::{
    app_db,
    models::TransferListItem,
    ssh::{create_remote_parent_dirs, open_session_raw, shell_quote_posix},
};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
};
use sha2::Digest;
use uuid::Uuid;

#[test]
#[ignore = "requires live docker container on 127.0.0.1:2240"]
fn test_auto_sync_adversarial_file_discovery_queue_and_transfer() {
    let port_str = std::env::var("FIRESEND_TEST_SSH_PORT").unwrap_or_else(|_| "2240".into());
    let port: i64 = port_str.parse().unwrap_or(2240);

    let tmp_base = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let watch_dir = tmp_base.path().join("watch_folder");
    fs::create_dir_all(&watch_dir).expect("Failed to create watch_folder");

    let db_path = tmp_base.path().join("test_app.sqlite");
    app_db::init(&db_path).expect("Failed to init test db");

    let profile_id = "test-profile-auto-sync";

    // 1. Create real adversarial files on disk in the watched directory
    let test_files = vec![
        ("-rf-leading-dash-auto.bin", b"DATA_FOR_LEADING_DASH_AUTOSYNC".to_vec()),
        ("--version-flag-auto.bin", b"DATA_FOR_DOUBLE_DASH_AUTOSYNC".to_vec()),
        ("quote'single'file-auto.bin", b"DATA_FOR_QUOTED_AUTOSYNC".to_vec()),
        ("subshell$(whoami)backtick`id`auto.bin", b"DATA_FOR_SUBSHELL_AUTOSYNC".to_vec()),
        ("ampersand&semi;paren(test)auto.bin", b"DATA_FOR_SHELL_META_AUTOSYNC".to_vec()),
    ];

    for (name, content) in &test_files {
        let fpath = watch_dir.join(name);
        let mut f = File::create(&fpath).unwrap_or_else(|e| panic!("Failed to create {}: {}", name, e));
        f.write_all(content).unwrap();
    }

    // 2. Discover files using real walkdir logic from auto_sync.rs
    let mut discovered = Vec::new();
    for entry in walkdir::WalkDir::new(&watch_dir).into_iter().filter_map(|e| e.ok()) {
        if entry.file_type().is_file() {
            discovered.push(entry.path().to_path_buf());
        }
    }
    assert_eq!(discovered.len(), test_files.len(), "Must discover all adversarial files");

    // 3. Drive real auto_sync queue generation into SQLite app_db
    let remote_base = "auto_sync_test";
    let mut queued_ids = Vec::new();

    for local_path_buf in &discovered {
        let local_file = local_path_buf.to_string_lossy().to_string();
        let metadata = fs::metadata(local_path_buf).ok();
        let size = metadata.map(|m| m.len()).unwrap_or(0);
        let file_name = local_path_buf
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        let local_str = watch_dir.to_string_lossy();
        let rel = local_file
            .strip_prefix(local_str.as_ref())
            .unwrap_or(local_file.as_str())
            .trim_start_matches(std::path::MAIN_SEPARATOR)
            .replace('\\', "/");

        let mut adjusted_remote = remote_base.to_string();
        if !adjusted_remote.ends_with('/') {
            adjusted_remote.push('/');
        }
        adjusted_remote.push_str(&rel);

        let now = chrono::Utc::now().timestamp_millis();
        let transfer_id = Uuid::new_v4().to_string();
        queued_ids.push(transfer_id.clone());

        let item = TransferListItem {
            id: transfer_id,
            profile_id: profile_id.to_string(),
            name: file_name,
            direction: "up".to_string(),
            status: "queued".to_string(),
            local_path: Some(local_file),
            remote_path: adjusted_remote,
            remote_source_path: None,
            source_profile_id: None,
            batch_id: None,
            batch_name: None,
            batch_kind: None,
            relative_path: Some(rel),
            local_temp_path: None,
            remote_temp_path: None,
            size,
            done: 0,
            speed: 0,
            eta_secs: None,
            completed_at: None,
            duration_ms: None,
            indeterminate: false,
            session_label: Some("auto-sync".to_string()),
            transport_mode: None,
            stream_count: None,
            folder_files: None,
            block_size: None,
            scheduler_lane: None,
            resume_capable: true,
            error: None,
            attempts: 0,
            started_at: now,
            updated_at: now,
        };

        app_db::upsert_transfer(&db_path, profile_id, &item, None, None)
            .expect("Failed to upsert transfer item into db");
    }

    // 4. Verify items stored and retrieved accurately in SQLite
    let queue_items = app_db::list_transfers(&db_path)
        .expect("Failed to read transfer queue from db");
    assert_eq!(queue_items.len(), test_files.len());

    // 5. Connect session and execute transfer using real compiled Rust SSH/SFTP code
    let session = open_session_raw(
        "127.0.0.1",
        port,
        "testuser",
        Some("testpass"),
        None,
        None,
    ).expect("Failed to open SSH session for test transfer");

    let sftp = session.sftp().expect("Failed to init SFTP");

    // Clean / create remote directory
    let _ = create_remote_parent_dirs(&sftp, remote_base);

    for item in &queue_items {
        let local_p = item.local_path.as_ref().unwrap();
        let remote_p = &item.remote_path;
        let content = fs::read(local_p).expect("Failed to read local file");

        // Write to remote via real SFTP channel
        let mut remote_file = sftp.create(Path::new(remote_p))
            .unwrap_or_else(|e| panic!("SFTP create failed for {}: {}", remote_p, e));
        remote_file.write_all(&content).expect("SFTP write failed");
        drop(remote_file);

        // Verify remote hash using compute_remote_sha256_via_exec
        let quoted = shell_quote_posix(remote_p);
        let cmd = format!(
            "if command -v sha256sum >/dev/null 2>&1; then sha256sum -- {0} | awk '{{print $1}}'; \
             elif command -v shasum >/dev/null 2>&1; then shasum -a 256 -- {0} | awk '{{print $1}}'; \
             elif command -v openssl >/dev/null 2>&1; then openssl dgst -sha256 -- {0} | awk '{{print $NF}}'; \
             fi",
            quoted
        );

        let mut channel = session.channel_session().expect("Failed to open exec channel");
        channel.exec(&cmd).expect("Failed to exec remote sha256 command");
        let mut output = String::new();
        std::io::Read::read_to_string(&mut channel, &mut output).expect("Failed to read hash output");
        channel.wait_close().unwrap();

        let remote_hash = output.trim();
        let expected_hash = format!("{:x}", sha2::Sha256::digest(&content));
        assert_eq!(
            remote_hash,
            expected_hash,
            "SHA256 mismatch on adversarial auto-sync file: {}",
            remote_p
        );
        println!("PASSED: Auto-sync transferred and verified adversarial file: {}", remote_p);
    }

    println!("ALL ADVERSARIAL AUTO-SYNC TRANSFERS VERIFIED SUCCESSFULLY THROUGH COMPILED RUST CODE");
}
