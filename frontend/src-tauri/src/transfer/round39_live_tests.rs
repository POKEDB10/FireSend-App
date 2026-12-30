//! Round 39 live tests against `tools/sftp_test_server.py` (port 0), on the stall watchdog's harness.

use super::round33_live_tests::{relay, second};
use super::stall_watchdog::stall_error;
use super::stall_watchdog::tests::live::{assert_reset_once_and_completed, content, live, pinned, Live};
use super::upload::folder_target_error;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

// ── Item 1: special files in a delete walk ──────────────────────────────────

/// A folder holding a socket, block device, FIFO and char device (the fixture reports `*.fake-*` files with those
/// types, in STAT, LSTAT and READDIR) is deleted with each special entry removed as a file: never listed, never
/// RMDIR'd, no failure, no fallback to the other engine.
fn delete_walk_removes_special_files_as_files(engine: &str) {
    let _pin = pinned(engine);
    let l = live(&[], false, Duration::from_secs(30));
    let tree = l.server_root.join("tree");
    std::fs::create_dir_all(tree.join("sub")).unwrap();
    for name in ["a.fake-sock", "b.fake-blk", "c.fake-fifo", "d.fake-chr", "sub/e.fake-sock", "sub/f.txt"] {
        std::fs::write(tree.join(name), b"x").unwrap();
    }
    let status = crate::delete_engine::run_delete_job_sync(Arc::clone(&l.state), &l.profile_id, vec!["/tree".into()]).unwrap();
    assert_eq!((status.status.as_str(), status.failed_items), ("completed", 0), "{:?}", status.errors);
    assert_eq!((status.deleted_files, status.deleted_dirs), (6, 2), "{status:?}");
    assert!(!tree.exists(), "the folder is gone");
    assert_eq!(l.state.russh_fallback_count.load(Ordering::SeqCst), 0, "no russh -> ssh2 fallback");
}

#[test]
fn ssh2_delete_walk_removes_special_files_as_files() {
    delete_walk_removes_special_files_as_files("ssh2");
}

#[test]
fn russh_delete_walk_removes_special_files_as_files() {
    delete_walk_removes_special_files_as_files("russh");
}

/// A special file as the root of a delete is removed itself.
#[test]
fn russh_delete_of_a_special_root_removes_it() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    std::fs::write(l.server_root.join("s.fake-sock"), b"x").unwrap();
    let status = crate::delete_engine::run_delete_job_sync(Arc::clone(&l.state), &l.profile_id, vec!["/s.fake-sock".into()]).unwrap();
    assert_eq!((status.status.as_str(), status.deleted_files, status.deleted_dirs), ("completed", 1, 0), "{status:?}");
    assert!(!l.server_root.join("s.fake-sock").exists());
}

/// The MCP remote delete (`remote_jail::remove`, no root and with a root) removes special entries as files.
#[test]
fn mcp_remote_delete_removes_special_files_as_files() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    for dir in ["t1", "j/t2"] {
        let tree = l.server_root.join(dir);
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        for name in ["a.fake-sock", "b.fake-blk", "sub/c.fake-fifo", "sub/d.txt"] {
            std::fs::write(tree.join(name), b"x").unwrap();
        }
    }
    let pool = crate::ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let policy = crate::mcp::security::ProfileMcpPolicy { allowed_remote_root: Some("/j".into()), ..Default::default() };
    tauri::async_runtime::block_on(async {
        let mut stream = crate::russh_client::russh_pool_open_sftp(&pool).await.unwrap();
        crate::mcp::remote_jail::remove(&mut stream, None, "/t1").await.unwrap();
        let jail = crate::mcp::remote_jail::RemoteJail::open(&mut stream, &policy).await.map_err(String::from).unwrap().expect("a root");
        crate::mcp::remote_jail::remove(&mut stream, Some(&jail), "/j/t2").await.unwrap();
    });
    assert!(!l.server_root.join("t1").exists() && !l.server_root.join("j/t2").exists());
}

// ── A folder that could not be made is an error ─────────────────────────────

/// With a file in the way the folder cannot exist: that used to count as made, so an upload or relay was queued for it.
/// The same goes for a server that is gone. Folders that are there, and new ones, are fine.
#[test]
fn a_remote_folder_that_could_not_be_made_is_an_error() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    std::fs::write(l.server_root.join("file"), b"x").unwrap();
    for (n, (path, made)) in [("/a/b", true), ("/a/b", true), ("/", true), ("/file/sub", false), ("/file", false)].into_iter().enumerate() {
        let ssh2 = crate::ssh::with_transfer_sftp(&l.state, &l.profile_id, |sftp| Ok(crate::ssh::create_remote_parent_dirs(sftp, path))).unwrap();
        assert_eq!(ssh2.is_ok(), made, "ssh2 {n} {path}: {ssh2:?}");
        let pool = crate::ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
        let russh = tauri::async_runtime::block_on(async {
            let mut stream = crate::russh_client::russh_pool_open_sftp(&pool).await.unwrap();
            crate::russh_client::russh_create_remote_parent_dirs(&mut stream, path).await
        });
        assert_eq!(russh.is_ok(), made, "russh {n} {path}: {russh:?}");
    }
    assert!(l.server_root.join("a/b").is_dir());
}

// ── Items 6 and 7: a folder at the target of an upload, copy, relay or auto-sync write ──────────────────────

/// The folder at `root/name` and its content are untouched, and nothing else named `name...` was left (no temp, no
/// moved-aside `.firesend-old`).
fn assert_folder_kept_and_nothing_left(root: &Path, name: &str) {
    assert_eq!(std::fs::read(root.join(name).join("keep.txt")).unwrap(), b"keep", "the folder and its content stay");
    let left: Vec<String> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(name) && n != name)
        .collect();
    assert!(left.is_empty(), "no temp or moved-aside entry may stay: {left:?}");
}

fn folder_at(root: &Path, name: &str) {
    std::fs::create_dir_all(root.join(name)).unwrap();
    std::fs::write(root.join(name).join("keep.txt"), b"keep").unwrap();
}

/// Refused at once and for good with a plain message, not retried, no fallback to the other engine.
fn assert_refused_for_good(l: &Live, row: &crate::models::TransferListItem, remote_path: &str) {
    assert_eq!(row.status, "permanently_failed", "{:?}; errors {:?}", row.error, l.errors(&row.id));
    assert_eq!(row.error.as_deref(), Some(folder_target_error(remote_path).as_str()));
    assert_eq!(row.attempts, 0, "not retried: {:?}", l.errors(&row.id));
}

fn upload_onto_a_folder_is_refused_for_good(engine: &str) {
    let _pin = pinned(engine);
    let l = live(&[], false, Duration::from_secs(30));
    l.put("up", &content());
    folder_at(&l.server_root, "f.bin");
    let id = l.start("up");
    let row = l.settle(&id);
    assert_refused_for_good(&l, &row, "/f.bin");
    assert_eq!(l.state.russh_fallback_count.load(Ordering::SeqCst), 0, "no russh -> ssh2 fallback");
    assert_folder_kept_and_nothing_left(&l.server_root, "f.bin");
}

#[test]
fn russh_upload_onto_a_folder_is_refused_for_good() {
    upload_onto_a_folder_is_refused_for_good("russh");
}

#[test]
fn ssh2_upload_onto_a_folder_is_refused_for_good() {
    upload_onto_a_folder_is_refused_for_good("ssh2");
}

#[test]
fn remote_copy_onto_a_folder_is_refused_for_good() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, Duration::from_secs(30));
    std::fs::write(l.server_root.join("src.bin"), content()).unwrap();
    folder_at(&l.server_root, "c.bin");
    let id = l.start_item(l.other("remote_copy", "c.bin", None, "/c.bin".into(), Some("/src.bin".into()), content().len() as u64));
    let row = l.settle(&id);
    assert_refused_for_good(&l, &row, "/c.bin");
    assert_folder_kept_and_nothing_left(&l.server_root, "c.bin");
}

fn relay_onto_a_folder_is_refused_for_good(engine: &str) {
    let _pin = pinned(engine);
    let l = live(&[], false, Duration::from_secs(30));
    let b = second(&l, &[]);
    l.put("down", &content());
    folder_at(&b.root.join("out"), "f.bin");
    let row = relay(&l, &b.profile_id, "/out", None);
    assert_refused_for_good(&l, &row, "/out/f.bin");
    assert_folder_kept_and_nothing_left(&b.root.join("out"), "f.bin");
}

#[test]
fn russh_relay_onto_a_folder_is_refused_for_good() {
    relay_onto_a_folder_is_refused_for_good("russh");
}

#[test]
fn ssh2_relay_onto_a_folder_is_refused_for_good() {
    relay_onto_a_folder_is_refused_for_good("ssh2");
}

/// The auto-sync fast path (small file, russh pool): a refused rename removes its own temp; the folder stays.
#[test]
fn auto_sync_fast_write_onto_a_folder_leaves_no_temp() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    let local = l.local.join("s.txt");
    std::fs::write(&local, b"small").unwrap();
    folder_at(&l.server_root, "s.txt");
    let error = crate::auto_sync::fast_put_small(&l.state, &l.profile_id, &local.to_string_lossy(), "/s.txt").unwrap_err();
    assert!(error.contains("is a folder on the server"), "{error}");
    assert_folder_kept_and_nothing_left(&l.server_root, "s.txt");
}

// ── Item 2: an overwrite whose finalize stalled after it moved the old file aside ───────────────────────────

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// SFTP v3 renames (no posix-rename, no overwrite), so the finalize moves the old f.bin aside; the rename of the temp
/// onto f.bin then stalls once. The watchdog resets, the retry finishes: exactly one f.bin, the new one.
fn stalled_overwrite_ends_with_the_new_file_only(engine: &str) {
    let _pin = pinned(engine);
    let l = live(&["--v3-rename", "--stall-rename-after-aside", "--stall-secs", "30"], false, Duration::from_secs(2));
    let data = content();
    let dest = l.put("up", &data);
    std::fs::write(&dest, b"the old file").unwrap();
    let started = Instant::now();
    let id = l.start("up");
    assert_reset_once_and_completed(&l, &id, started);
    assert!(std::fs::read(&dest).unwrap() == data, "the new file is in place");
    assert_eq!(names_in(&l.server_root), ["f.bin"], "one file, no .firesend-old, no temp");
}

#[test]
fn russh_stalled_overwrite_ends_with_the_new_file_only() {
    stalled_overwrite_ends_with_the_new_file_only("russh");
}

#[test]
fn ssh2_stalled_overwrite_ends_with_the_new_file_only() {
    stalled_overwrite_ends_with_the_new_file_only("ssh2");
}

/// The same stall, then every rename of the temp into place is refused, so the upload fails for good: the old file
/// is back at f.bin and nothing is left of its other name.
fn stalled_overwrite_that_then_fails_keeps_the_old_file(engine: &str) {
    let _pin = pinned(engine);
    let l = live(
        &["--v3-rename", "--stall-rename-after-aside", "--stall-secs", "30", "--fail-rename-matching", "firesend-uploading"],
        false,
        Duration::from_secs(2),
    );
    let dest = l.put("up", &content());
    std::fs::write(&dest, b"the old file").unwrap();
    let id = l.start("up");
    let row = l.settle(&id);
    assert_eq!(row.status, "permanently_failed", "{:?}; errors {:?}", row.error, l.errors(&id));
    assert_eq!(l.errors(&id).first(), Some(&stall_error(2, true)), "{:?}", l.errors(&id));
    assert_eq!(std::fs::read(&dest).unwrap(), b"the old file", "the old file is back");
    assert!(!names_in(&l.server_root).iter().any(|n| n.contains(".firesend-old")), "{:?}", names_in(&l.server_root));
}

#[test]
fn russh_stalled_overwrite_that_then_fails_keeps_the_old_file() {
    stalled_overwrite_that_then_fails_keeps_the_old_file("russh");
}

#[test]
fn ssh2_stalled_overwrite_that_then_fails_keeps_the_old_file() {
    stalled_overwrite_that_then_fails_keeps_the_old_file("ssh2");
}

/// Review fix: the moved-aside file next to a target that is not this upload's data (a newer file the user put at the
/// target since) stays as it is: the retry's
/// restore keeps both files. A target of exactly the upload's size is the interrupted rename's and is replaced.
fn a_retry_keeps_a_target_that_is_not_this_uploads_data(engine: &str) {
    use sha2::{Digest, Sha256};
    let _pin = pinned(engine);
    let l = live(&["--v3-rename"], false, Duration::from_secs(2));
    let (dest, backup) = (l.server_root.join("f.bin"), l.server_root.join("f.bin.firesend-old-r39"));
    let restore = |size: u64| super::upload::restore_moved_aside_target(&l.state, "r39-review", &l.profile_id, "/f.bin.firesend-uploading-r39", "/f.bin", size);

    let users = b"the user's newer file".to_vec();
    std::fs::write(&dest, &users).unwrap();
    std::fs::write(&backup, b"a stale backup").unwrap();
    restore(4096);
    assert_eq!(Sha256::digest(std::fs::read(&dest).unwrap()), Sha256::digest(&users), "the user's file keeps its bytes");
    assert_eq!(std::fs::read(&backup).unwrap(), b"a stale backup", "the backup is left alone");

    // Of the same size by chance: our temp is still there, so it never took the name.
    std::fs::write(&dest, vec![9u8; 4096]).unwrap();
    let temp = l.server_root.join("f.bin.firesend-uploading-r39");
    std::fs::write(&temp, b"ours").unwrap();
    restore(4096);
    assert_eq!(std::fs::read(&dest).unwrap(), vec![9u8; 4096], "somebody else's file of the same size stays");
    assert_eq!(std::fs::read(&backup).unwrap(), b"a stale backup");
    std::fs::remove_file(&temp).unwrap();

    std::fs::write(&dest, vec![7u8; 4096]).unwrap();
    restore(4096);
    assert_eq!(std::fs::read(&dest).unwrap(), b"a stale backup", "this upload's data is replaced by the backup");
    assert_eq!(names_in(&l.server_root), ["f.bin"], "no .firesend-old left");

    std::fs::write(&backup, b"moved aside").unwrap();
    std::fs::remove_file(&dest).unwrap();
    restore(4096);
    assert_eq!(std::fs::read(&dest).unwrap(), b"moved aside", "a missing target gets the backup back");
}

#[test]
fn russh_retry_keeps_a_target_that_is_not_this_uploads_data() {
    a_retry_keeps_a_target_that_is_not_this_uploads_data("russh");
}

#[test]
fn ssh2_retry_keeps_a_target_that_is_not_this_uploads_data() {
    a_retry_keeps_a_target_that_is_not_this_uploads_data("ssh2");
}

// ── Item 13: the start-time host key check runs on the item's engine ─────────

/// A fixture that offers only `diffie-hellman-group15-sha512` (russh has it, libssh2 1.11.2 does not), trusted through a
/// refused russh connect, with a profile whose pool is primed: (state, profile id, host id, server, temp folder).
fn russh_only_server() -> (Arc<crate::state::AppState>, String, String, super::stall_watchdog::tests::live::Server, crate::test_dir::TestDir) {
    let base = crate::test_dir::tempdir().unwrap();
    let root = base.path().join("server");
    std::fs::create_dir_all(&root).unwrap();
    let server = super::stall_watchdog::tests::live::start_server(&root, &["--kex", "diffie-hellman-group15-sha512"]);
    let state = crate::mcp::create_headless_app_state(base.path().join("t.sqlite"));
    let port = server.1;
    let db = state.db_path.clone();
    let refused = tauri::async_runtime::block_on(async move {
        crate::russh_client::open_russh_session_raw_verified("127.0.0.1", port, "probe", None, None, None, &db, None).await
    });
    let Err(crate::russh_client::RusshClientError::HostKeyUnknown { host, received }) = refused else {
        panic!("an untrusted host must be refused by russh: {:?}", refused.map(|_| ()));
    };
    let trust = crate::models::HostKeyTrustInput { host: host.clone(), fingerprint: received };
    assert!(crate::ssh::trust_host_key(&state.db_path, &trust).ok);
    let profile_id = format!("p-r39-kex-{}", uuid::Uuid::new_v4().simple());
    let profile = crate::models::ProfileInput {
        id: Some(profile_id.clone()),
        name: profile_id.clone(),
        host: "127.0.0.1".into(),
        port: port as i64,
        username: "user".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        protocol: Some(Some("sftp".to_string())),
        ..Default::default()
    };
    crate::app_db::save_profile(&state.db_path, &profile).unwrap();
    let record = crate::app_db::get_profile(&state.db_path, &profile_id).unwrap().unwrap();
    let password = Arc::new(secrecy::SecretString::from("pass".to_string()));
    crate::ssh::prime_session_pool(&state, &record, Some(password), None, None);
    (state, profile_id, host, server, base)
}

/// A relay or URL item to a server only russh can reach passes its start check on russh (no ssh2 login is opened),
/// and a key that no longer matches the pins is still refused for good. On ssh2 the same server cannot be reached
/// at all (which is what the old check always opened).
#[test]
fn start_host_key_check_uses_russh_when_the_item_runs_on_russh() {
    let (state, profile_id, _host, _server, _base) = {
        let _pin = pinned("russh");
        let setup = russh_only_server();
        let (state, profile_id) = (&setup.0, &setup.1);
        crate::ssh::recheck_host_key_at_start(state, profile_id).expect("a russh-only server passes on russh");

        // The pin is replaced by another key while the russh connection stays open: refused, permanent.
        let conn = crate::app_db::open(&state.db_path).unwrap();
        conn.execute("UPDATE host_keys SET fingerprint = ?1 WHERE host = ?2", rusqlite::params!["00".repeat(32), setup.2])
            .unwrap();
        drop(conn);
        let refused = crate::ssh::recheck_host_key_at_start(state, profile_id).unwrap_err();
        assert!(refused.starts_with("__PERMANENT__:") && refused.contains("HOST_KEY_MISMATCH"), "{refused}");
        setup
    };
    let _pin = pinned("ssh2");
    let ssh2 = crate::ssh::with_transfer_sftp(&state, &profile_id, |_| Ok(()));
    assert!(ssh2.is_err(), "ssh2 cannot negotiate with this fixture");
}

// ── Item 12: the ssh2 pipelined download's CLOSE and channel free are bounded ─

/// The server goes deaf (no CLOSE reply, no CHANNEL_CLOSE) right after the last byte of a download was read: the
/// ssh2 pipelined download still completes, byte-identical and not retried, within two engine give-ups (2 s + 2 s
/// each here), not after the server's 25 s silence.
#[test]
fn ssh2_pipelined_download_does_not_wait_on_a_deaf_close() {
    let _pin = pinned("ssh2");
    let l = live(&["--deaf-on-close-after-read", "--stall-secs", "25"], false, Duration::from_secs(2));
    let data = content();
    let dest = l.put("down", &data);
    let started = Instant::now();
    let id = l.start("down");
    let row = l.settle(&id);
    let took = started.elapsed();
    assert_eq!(row.status, "completed", "{:?}; errors {:?}", row.error, l.errors(&id));
    assert_eq!((row.attempts, l.errors(&id)), (0, Vec::<String>::new()), "not failed, not retried");
    assert_eq!(l.engines(&id), vec!["sftp_pipelined".to_string()]);
    assert!(took < Duration::from_secs(15), "bounded by the give-up, not the 25 s silence: {took:?}");
    assert!(std::fs::read(dest).unwrap() == data, "byte-identical");
}
