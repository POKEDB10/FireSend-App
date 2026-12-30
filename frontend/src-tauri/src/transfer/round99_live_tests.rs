//! What the review of rounds 91 to 93 found: rare moments in which a file of somebody else was replaced or sent.
use super::stall_watchdog::tests::live::{content, live, pinned, Live, SIZE};
use crate::{app_db, archive, models::*};
use std::{fs, path::Path, sync::Arc, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(30);

fn write(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn make_archive(l: &Live) -> ApiResponse<ArchiveCreatePayload> {
    let request = ArchiveCreateRequest {
        source: "remote".into(),
        source_paths: vec!["/d".into()],
        destination_source: "remote".into(),
        archive_path: "/d.zip".into(),
        overwrite: None,
        profile_id: Some(l.profile_id.clone()),
    };
    archive::create_archive(&l.state, request)
}

/// Between the last look at the name and the rename another program may take it.
#[test]
fn an_archive_does_not_replace_a_file_that_came_at_the_last_moment() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--file-before-rename", "d.zip"], false, TIMEOUT);
        write(&l.server_root.join("d/a.txt"), b"a");
        let made = make_archive(&l);
        assert!(!made.ok && made.code.as_deref() == Some(archive::TARGET_EXISTS), "{engine}: {:?} {:?}", made.code, made.error);
        assert_eq!(fs::read(l.server_root.join("d.zip")).unwrap(), b"theirs", "{engine}");
        assert_eq!(fs::read_dir(&l.server_root).unwrap().count(), 2, "{engine}: the partial file is gone");
    }
    let dir = crate::test_dir::tempdir().unwrap();
    let (new, there) = (dir.path().join("new"), dir.path().join("there"));
    write(&new, b"new");
    write(&there, b"theirs");
    let refused = super::mcp_guard::rename_new(&new, &there).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&there).unwrap(), b"theirs");
    super::mcp_guard::rename_new(&new, &dir.path().join("free")).unwrap();
}

/// The connection was changed to another server while the archive was made: it went there.
#[test]
fn an_archive_does_not_go_to_a_server_the_connection_was_changed_to() {
    let _pin = pinned("russh");
    let (l, other) = (live(&["--stall-after-bytes", "1048576", "--stall-secs", "2"], false, TIMEOUT), live(&[], false, TIMEOUT));
    write(&l.server_root.join("d/a.bin"), &content());
    write(&other.server_root.join("d/a.bin"), b"of the other one");
    let mut now = app_db::get_profile(&l.state.db_path, &l.profile_id).unwrap().unwrap();
    now.port = i64::from(other.server_port());
    let key = crate::app_db::list_host_keys(&other.state.db_path, &app_db::canonical_host_key_id("127.0.0.1", other.server_port())).unwrap().remove(0);
    let host = app_db::canonical_host_key_id("127.0.0.1", other.server_port());
    app_db::add_host_key(&l.state.db_path, &host, key.key_type.as_deref().unwrap_or_default(), &key.fingerprint, "test", false).unwrap();
    let state = Arc::clone(&l.state);
    let change = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1000));
        let password = Arc::new(secrecy::SecretString::from("pass".to_string()));
        crate::ssh::prime_session_pool(&state, &now, Some(password), None, None);
    });
    let made = make_archive(&l);
    change.join().unwrap();
    assert!(!made.ok && made.error.as_deref().is_some_and(|e| e.contains("now leads to")), "{:?}", made.error);
    assert!(!other.server_root.join("d.zip").exists() && !l.server_root.join("d.zip").exists());
}

/// Without a time two files of the same size look the same: the end of the new one was put behind the start of the old one.
#[test]
fn a_part_is_not_continued_when_the_server_tells_no_time() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--no-times"], false, TIMEOUT);
        let dest = l.put("down", &content());
        l.state.default_transfer_settings.lock().unwrap().download_bandwidth_limit_kbps = Some(1024);
        let id = l.start("down");
        l.wait_moving(&id);
        std::thread::sleep(Duration::from_millis(400));
        assert!(super::bulk_action(l.observer(), Arc::clone(&l.state), "pauseAll", None).ok);
        assert_eq!(l.settle(&id).status, "paused", "{engine}");
        l.state.default_transfer_settings.lock().unwrap().download_bandwidth_limit_kbps = None;
        let newer = vec![7u8; SIZE];
        write(&l.server_root.join("f.bin"), &newer);
        assert!(super::bulk_action(l.observer(), Arc::clone(&l.state), "resumeAll", None).ok);
        assert_eq!(l.settle(&id).status, "completed", "{engine}");
        assert!(fs::read(&dest).unwrap() == newer, "{engine}: two versions in one file");
    }
}

/// "Retry" of a folder that is a link by now sent what the link leads to.
#[test]
fn a_folder_that_became_a_link_is_not_sent_by_retry() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    write(&l.local.join("private/key.txt"), b"secret");
    fs::create_dir_all(l.local.join("all")).unwrap();
    crate::mcp::security::tests::make_dir_link(&l.local.join("all").join("sub"), &l.local.join("private"));
    let mut row = l.other("up", "sub", Some(l.local.join("all").join("sub")), "/all/sub".into(), None, 0);
    row.batch_kind = Some("folder_upload".into());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(l.local.join("private/key.txt"), l.local.join("all/file.txt")).unwrap();
        let mut file = row.clone();
        (file.id, file.local_path, file.remote_path) = ("file".into(), Some(l.local.join("all/file.txt").to_string_lossy().into_owned()), "/file.txt".into());
        assert_eq!(l.settle(&l.start_item(file)).status, "permanently_failed");
        app_db::delete_transfer(&l.state.db_path, "file").unwrap();
    }
    // A file below it: the link is above the file.
    let mut below = row.clone();
    (below.id, below.batch_name, below.relative_path) = ("below".into(), Some("all".into()), Some("sub/key.txt".into()));
    (below.local_path, below.remote_path) = (Some(l.local.join("all").join("sub").join("key.txt").to_string_lossy().into_owned()), "/key.txt".into());
    // A folder in one of the same name, and a file of a sync.
    let mut twice = below.clone();
    (twice.batch_name, twice.relative_path) = (Some("sub".into()), Some("sub/key.txt".into()));
    assert!(super::upload::became_a_link(&twice));
    (twice.batch_kind, twice.batch_name) = (None, None);
    assert!(super::upload::became_a_link(&twice));
    twice.relative_path = Some("key.txt".into());
    assert!(!super::upload::became_a_link(&twice), "the folder of the sync itself may be a link");
    // The folder that was chosen may be a link.
    let mut chosen = below.clone();
    (chosen.batch_name, chosen.relative_path) = (Some("sub".into()), Some("key.txt".into()));
    assert!(!super::upload::became_a_link(&chosen));
    assert_eq!(l.settle(&l.start_item(below)).status, "permanently_failed");
    app_db::delete_transfer(&l.state.db_path, "below").unwrap();
    let row = l.settle(&l.start_item(row));
    assert_eq!(row.status, "permanently_failed");
    assert!(row.error.as_deref().is_some_and(|e| e.contains("is a link now")), "{:?}", row.error);
    assert_eq!(app_db::list_transfers(&l.state.db_path).unwrap().len(), 1);
    assert_eq!(fs::read_dir(&l.server_root).unwrap().count(), 0);
}

/// The program ended between the two renames of a first try: the old file stayed away under its other name.
#[test]
fn a_file_put_aside_comes_back_after_a_restart() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        let temp = "/f.bin.firesend-uploading-r99";
        let aside = super::upload::remote_backup_path(temp, "/f.bin");
        write(&l.server_root.join(&aside[1..]), b"the old file");
        // Refused at once, so there is no second try that would look.
        fs::create_dir_all(l.local.join("private")).unwrap();
        crate::mcp::security::tests::make_dir_link(&l.local.join("link"), &l.local.join("private"));
        let mut row = l.other("up", "f.bin", Some(l.local.join("link")), "/f.bin".into(), None, 12);
        row.batch_kind = Some("folder_upload".into());
        row.remote_temp_path = Some(temp.into());
        app_db::upsert_transfer(&l.state.db_path, &l.profile_id, &row, None, Some(temp)).unwrap();
        super::maybe_start_next(l.observer(), Arc::clone(&l.state));
        assert_eq!(l.settle(&row.id).status, "permanently_failed", "{engine}");
        assert_eq!(fs::read(l.server_root.join("f.bin")).unwrap(), b"the old file", "{engine}");
    }
}

/// The interrupted try sent 10 bytes; 20 are somebody else's, also when the file here has 20 by now.
#[test]
fn a_newer_file_as_big_as_the_changed_source_stays() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        let temp = "/f.bin.firesend-uploading-r100";
        let theirs = [7u8; 20];
        fs::write(l.server_root.join(super::upload::remote_backup_path(temp, "/f.bin").trim_start_matches('/')), b"the old file").unwrap();
        fs::write(l.server_root.join("f.bin"), theirs).unwrap();
        write(&l.local.join("private/f.bin"), &[1; 20]);
        crate::mcp::security::tests::make_dir_link(&l.local.join("sub"), &l.local.join("private"));
        // Stopped right after the look at the old file: the source is below a link now.
        let mut row = l.other("up", "f.bin", Some(l.local.join("sub").join("f.bin")), "/f.bin".into(), None, 10);
        (row.batch_kind, row.batch_name, row.relative_path) = (Some("folder_upload".into()), Some("all".into()), Some("sub/f.bin".into()));
        row.remote_temp_path = Some(temp.into());
        app_db::upsert_transfer(&l.state.db_path, &l.profile_id, &row, None, Some(temp)).unwrap();
        super::maybe_start_next(l.observer(), Arc::clone(&l.state));
        assert_eq!(l.settle(&row.id).status, "permanently_failed", "{engine}");
        assert_eq!(fs::read(l.server_root.join("f.bin")).unwrap(), theirs, "{engine}");
    }
}

/// Segments that were finished belong to the file only when the server says it is the same one.
#[test]
fn finished_segments_need_a_time_to_be_used_again() {
    let state = |remote_mtime| super::types::RangeTransferState {
        version: 1, transfer_id: "id".into(), direction: "down".into(), source_path: "/f".into(), temp_path: "t".into(), final_path: "f".into(),
        size: 10, segment_size: 5, completed_segments: vec![true, false], updated_at: 0, remote_mtime,
    };
    for (then, now, same) in [(Some(5), Some(5), true), (Some(5), Some(6), false), (Some(0), Some(0), false), (None, None, false), (Some(5), None, false)] {
        assert_eq!(super::types::range_state_matches(&state(then), "down", "id", "/f", "t", "f", 10, 5, now), same, "{then:?} {now:?}");
        let up = super::types::RangeTransferState { direction: "up".into(), ..state(then) };
        assert_eq!(super::types::range_state_matches(&up, "up", "id", "/f", "t", "f", 10, 5, now), same, "up {then:?} {now:?}");
    }
}

/// A size the server does not tell was taken for 0: the ZIP held empty files and passed its check.
#[test]
fn a_zip_holds_no_empty_copy_of_a_file_of_unknown_size() {
    let _pin = pinned("russh");
    let l = live(&["--no-stat-size", "--no-list-size"], false, TIMEOUT);
    write(&l.server_root.join("d/a.txt"), b"something");
    let request = DownloadArchiveRequest { remote_paths: vec!["/d".into()], local_dir: l.local.to_string_lossy().into_owned(), archive_name: "all".into() };
    let queued = super::enqueue_download_zip(l.observer(), Arc::clone(&l.state), request).data.unwrap();
    let row = l.settle(&queued.id);
    assert_eq!(row.status, "permanently_failed", "{:?}", row.error);
    assert!(row.error.as_deref().is_some_and(|e| e.contains("a.txt")), "{:?}", row.error);
    assert!(!l.local.join("all.zip").exists());
}
