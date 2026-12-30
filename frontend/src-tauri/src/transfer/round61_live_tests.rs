//! Connecting with a typed "Expected host key fingerprint" to a server with no stored key.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::{app_db, host_key_policy, models::*, ssh};
use std::time::Duration;

fn connect(l: &Live, fingerprint: &str) -> ApiResponse<ConnectionInfo> {
    let input = serde_json::from_value(serde_json::json!({
        "profile": {"id": l.profile_id, "name": "n", "host": "127.0.0.1", "port": l.server_port(), "username": "user",
                    "authKind": "password", "defaultRemotePath": "/", "protocol": "sftp"},
        "secret": {"password": "pass"}, "fingerprint": fingerprint
    }))
    .unwrap();
    ssh::connection_open(&l.state, input)
}

/// The connection opened, but the key was not stored, so the transfers' own logins were refused.
#[test]
fn a_typed_fingerprint_that_matches_is_stored_and_another_one_is_not() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        let db = &l.state.db_path;
        let host = app_db::canonical_host_key_id("127.0.0.1", l.server_port());
        let pins = app_db::list_host_keys(db, &host).unwrap();
        assert_eq!(pins.len(), 1);
        host_key_policy::remove(db, &host, pins[0].key_type.as_deref(), &pins[0].fingerprint).unwrap();

        let wrong = connect(&l, &host_key_policy::openssh_sha256(&"ab".repeat(32)).unwrap());
        assert!(!wrong.ok && app_db::list_host_keys(db, &host).unwrap().is_empty(), "{engine}: {:?}", wrong.error);

        let opened = connect(&l, &host_key_policy::openssh_sha256(&pins[0].fingerprint).unwrap());
        assert!(opened.ok, "{engine}: {:?}", opened.error);
        assert_eq!(app_db::list_host_keys(db, &host).unwrap(), pins, "{engine}");
        assert!(ssh::connection_close(&l.state).ok);
        // A stored key stays the only one that counts.
        assert!(connect(&l, "").ok && ssh::connection_close(&l.state).ok, "{engine}");
        assert_eq!(app_db::list_host_keys(db, &host).unwrap(), pins, "{engine}");
    }
}

/// The viewer opened a pipe like a file and waited for ever; a save put a normal file in the place of a device.
#[test]
fn the_viewer_leaves_pipes_and_devices_alone() {
    let l = live(&[], false, Duration::from_secs(30));
    std::fs::write(l.server_root.join("a.fake-fifo"), b"as it was").unwrap();
    ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let request = serde_json::json!({"source": "remote", "path": "/a.fake-fifo", "profileId": l.profile_id});
    let opened = crate::viewer::open(&l.state, serde_json::from_value(request).unwrap());
    assert!(!opened.ok && opened.error.as_deref().unwrap().contains(ssh::SPECIAL_FILE), "{:?}", opened.error);
    let unchecked = None::<fn(Option<(u64, u64)>) -> Result<(), String>>;
    let saved = crate::viewer::save_remote_file(&l.state, &l.profile_id, "/a.fake-fifo", std::io::Cursor::new(b"new".to_vec()), unchecked);
    assert!(saved.as_ref().is_err_and(|err| err.contains(ssh::SPECIAL_FILE)), "{saved:?}");
    assert_eq!(std::fs::read(l.server_root.join("a.fake-fifo")).unwrap(), b"as it was");
}

/// The new engine had removed the temp file already; then the old engine logged in to remove it again.
#[test]
fn cleaning_up_an_upload_takes_no_second_login() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    let pool = ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    std::fs::write(l.server_root.join("a.part"), b"x").unwrap();
    // The pool logs one session of the older engine in by itself: take it out, so a use of that engine shows.
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while pool.state.lock().unwrap().idle.is_empty() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let entry = ssh::checkout_pooled_session(&pool).unwrap();
    pool.state.lock().unwrap().peak_creating = 0;
    for _ in 0..2 {
        super::cleanup_upload_temp("/a.part", &l.profile_id, &l.state);
        assert!(!l.server_root.join("a.part").exists());
    }
    assert_eq!(pool.state.lock().unwrap().peak_creating, 0);
    let _ = ssh::return_pooled_session(&pool, entry);
}

/// With several streams per file a pause counted as a failed part: the part file was deleted and the download began again.
#[test]
fn a_paused_multistream_download_keeps_what_it_has() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, Duration::from_secs(60));
    let data: Vec<u8> = (0..40u32 << 20).map(|i| (i ^ (i >> 11)) as u8).collect();
    let dest = l.put("down", &data);
    let set = |limit: Option<i64>| {
        let mut settings = l.state.default_transfer_settings.lock().unwrap();
        settings.enable_experimental_multistream = Some(true);
        settings.download_bandwidth_limit_kbps = limit;
    };
    set(Some(8 * 1024));
    let item = l.other("down", "f.bin", Some(dest.clone()), "/f.bin".into(), None, data.len() as u64);
    let temp = super::download_temp_path(&dest.to_string_lossy(), &item.id, None);
    let id = l.start_item(item);
    l.wait_moving(&id);
    let request = TransferCommandRequest { transfer_id: id.clone() };
    assert!(super::pause(l.observer().as_ref(), &l.state, &request).ok);
    assert_eq!(l.settle(&id).status, "paused");
    assert!(std::path::Path::new(&temp).exists() && super::range_state_path(&l.state, &id).exists());
    assert_eq!(l.engines(&id), ["sftp_range_parallel"]);

    set(None);
    assert!(super::resume(l.observer(), std::sync::Arc::clone(&l.state), &request).ok);
    assert_eq!(l.settle(&id).status, "completed");
    assert!(std::fs::read(dest).unwrap() == data);
}

#[test]
fn a_cancelled_upload_leaves_nothing_on_the_server() {
    // A Windows server deletes no file that is still open there: it refuses until the close has got through. The big file
    // is open on several connections.
    for (engine, refusals, size) in [("russh", "0", 48 << 20), ("russh", "3", 48 << 20), ("russh", "3", 200 << 20), ("ssh2", "0", 48 << 20)] {
        let _pin = pinned(engine);
        let l = live(&["--latency-ms", "60", "--fail-remove-times", refusals], false, Duration::from_secs(30));
        std::fs::write(l.local.join("f.bin"), vec![7u8; size]).unwrap();
        let item = l.other("up", "f.bin", Some(l.local.join("f.bin")), "/f.bin".into(), None, size as u64);
        let id = l.start_item(item);
        l.wait_moving(&id);
        assert!(super::cancel(l.observer().as_ref(), &l.state, &TransferCommandRequest { transfer_id: id.clone() }).ok);
        assert_eq!(l.settle(&id).status, "cancelled", "{engine}");
        let left = || std::fs::read_dir(&l.server_root).unwrap().flatten().map(|entry| entry.file_name()).collect::<Vec<_>>();
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while !left().is_empty() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(left().is_empty(), "{engine}, {refusals} refusals, {size} bytes: {:?}", left());
    }
}

/// With "Skip" a folder that was there already was left out as a whole: what was missing in it never came, and nothing said so.
#[test]
fn skip_downloads_what_is_missing_in_a_folder_that_is_there() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    std::fs::create_dir_all(l.server_root.join("tree/sub")).unwrap();
    std::fs::create_dir_all(l.local.join("tree")).unwrap();
    for (file, text) in [("a.txt", "server a"), ("sub/b.txt", "server b")] {
        std::fs::write(l.server_root.join("tree").join(file), text).unwrap();
    }
    std::fs::write(l.local.join("tree/a.txt"), "mine").unwrap();
    let request = crate::models::DownloadBatchRequest {
        remote_paths: vec!["/tree".into()],
        local_dir: l.local.to_string_lossy().into_owned(),
        conflict_policy: Some("skip".into()),
        relative_paths: None,
        files_only: None,
    };
    let queued = super::enqueue_download_batch_for_profile(l.observer(), std::sync::Arc::clone(&l.state), &l.profile_id, request).data.unwrap();
    assert_eq!(queued.len(), 1, "the folder is queued");
    assert_eq!(l.settle(&queued[0].id).status, "completed");
    for row in crate::app_db::list_transfers(&l.state.db_path).unwrap() {
        l.settle(&row.id);
    }
    let here = |file: &str| std::fs::read_to_string(l.local.join("tree").join(file)).unwrap_or_default();
    assert_eq!((here("a.txt"), here("sub/b.txt")), ("mine".into(), "server b".into()));
}

/// Each packet was read as text by itself: a letter of two bytes at a packet's end became two question marks.
#[test]
fn a_command_s_output_keeps_every_letter() {
    let _pin = pinned("russh");
    let l = live(&[], true, Duration::from_secs(30));
    let text = format!("x{}", "\u{e4}".repeat(200_000));
    std::fs::write(l.server_root.join("letters.txt"), &text).unwrap();
    let answer = crate::russh_client::with_russh_pool_sync(&l.state, &l.profile_id, |pool| async move {
        crate::russh_client::russh_remote_exec(&pool, "", "cat letters.txt").await.map_err(|e| e.to_string())
    });
    assert!(answer.unwrap().output == text);
}
