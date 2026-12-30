//! What the review of round 88 found: a server that refuses one question must not cost anybody a file or its privacy.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::{app_db, models::*, sync_plan::*};
use std::{
    fs,
    path::Path,
    sync::{atomic::AtomicBool, Arc},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(30);

fn write(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn scan(l: &Live, root: &str, mode: SyncPlanMode) -> Result<(String, Vec<SyncItemStat>), String> {
    scan_remote(&l.state, &l.profile_id, root, mode, mode == SyncPlanMode::LocalToRemote, &AtomicBool::new(false), None)
}

/// Compares, lets `meanwhile` change something, sends everything and waits for it. Returns what each entry came to.
fn mirror(l: &Live, root: &str, meanwhile: impl FnOnce()) -> Vec<(String, String)> {
    let mode = SyncPlanMode::LocalToRemote;
    let local = walk_local_sync(&l.local, &AtomicBool::new(false), None).unwrap();
    let (remote_root, items) = scan(l, root, mode).unwrap();
    let entries = plan_sync_entries(&local, &items, mode, true);
    let plan = Arc::new(StoredSyncPlan {
        plan_id: uuid::Uuid::new_v4().to_string(),
        profile_id: l.profile_id.clone(),
        local_root: l.local.clone(),
        remote_root,
        mode,
        delete_extraneous: true,
        totals: compute_totals(&entries),
        entries,
        created_at: Instant::now(),
        expires_at: Instant::now() + PLAN_EXPIRY_DURATION,
        is_complete: true,
    });
    store_sync_plan(plan.clone());
    meanwhile();
    let input = SyncApplyInput {
        plan_id: plan.plan_id.clone(),
        selected_entry_ids: plan.entries.iter().map(|e| e.id.clone()).collect(),
        options: Some(SyncApplyOptions { delete_extraneous: Some(true), confirm_deletes: Some(true) }),
    };
    let answer = tauri::async_runtime::block_on(sync_apply_core(l.state.clone(), l.observer(), input)).unwrap();
    for item in app_db::list_transfers(&l.state.db_path).unwrap() {
        l.settle(&item.id);
    }
    answer.data.unwrap().results.into_iter().map(|r| (r.relative_path, r.status)).collect()
}

/// The server's word for where a folder really is was refused: a link to a home folder then passed for a folder to mirror.
#[test]
fn a_mirror_needs_to_know_where_its_folder_really_is() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--fail-realpath-matching", "site"], false, TIMEOUT);
        write(&l.server_root.join("site/a"), b"a");
        assert!(scan(&l, "/site", SyncPlanMode::LocalToRemote).is_err(), "{engine}");
        assert_eq!(scan(&l, "/site", SyncPlanMode::RemoteToLocal).unwrap().1.len(), 1, "{engine}: nothing is deleted there");
        assert!(scan(&l, "/site-new", SyncPlanMode::LocalToRemote).unwrap().1.is_empty(), "{engine}: not there yet");
    }
}

/// The folder of the sync itself became a link after the comparison.
#[test]
fn a_sync_does_not_follow_its_folder_to_another_place() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    write(&l.server_root.join("site/old"), b"theirs");
    write(&l.server_root.join("other/old"), b"theirs");
    let time = fs::metadata(l.server_root.join("site/old")).unwrap().modified().unwrap();
    fs::File::options().write(true).open(l.server_root.join("other/old")).unwrap().set_modified(time).unwrap();
    write(&l.local.join("sub/new"), b"mine");
    let done = mirror(&l, "/site", || {
        fs::rename(l.server_root.join("site"), l.server_root.join("moved")).unwrap();
        crate::mcp::security::tests::make_dir_link(&l.server_root.join("site"), &l.server_root.join("other"));
    });
    let names: Vec<_> = fs::read_dir(l.server_root.join("other")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, ["old"], "{done:?}");
}

/// ... or a folder above it.
#[test]
fn a_sync_does_not_follow_a_folder_above_its_own_to_another_place() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    write(&l.server_root.join("up/site/old"), b"theirs");
    write(&l.server_root.join("other/site/old"), b"theirs");
    let time = fs::metadata(l.server_root.join("up/site/old")).unwrap().modified().unwrap();
    fs::File::options().write(true).open(l.server_root.join("other/site/old")).unwrap().set_modified(time).unwrap();
    let done = mirror(&l, "/up/site", || {
        fs::rename(l.server_root.join("up"), l.server_root.join("moved")).unwrap();
        crate::mcp::security::tests::make_dir_link(&l.server_root.join("up"), &l.server_root.join("other"));
    });
    assert!(l.server_root.join("other/site/old").is_file(), "{done:?}");
}

/// A folder the server does not make: its files cannot arrive, so nothing is deleted either.
#[test]
fn a_mirror_deletes_nothing_when_a_folder_cannot_be_made() {
    let _pin = pinned("russh");
    let l = live(&["--fail-mkdir-matching", "refused"], false, TIMEOUT);
    write(&l.server_root.join("site/old"), b"only copy");
    write(&l.local.join("refused/new"), b"mine");
    write(&l.local.join("fine/new"), b"mine");
    let done = mirror(&l, "/site", || {});
    assert!(l.server_root.join("site/old").is_file(), "{done:?}");
    assert!(done.contains(&("refused/new".into(), "error".into())), "{done:?}");
    assert!(l.server_root.join("site/fine/new").is_file(), "{done:?}");
}

/// Also when the folders above the sync's own are missing.
#[test]
fn a_mirror_makes_its_folder_and_those_above_it() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    write(&l.local.join("sub/new"), b"mine");
    let done = mirror(&l, "/a/b/site", || {});
    assert_eq!(fs::read(l.server_root.join("a/b/site/sub/new")).unwrap(), b"mine", "{done:?}");
}

/// Folders were made for empty files that the settings leave out.
#[test]
fn no_folder_is_made_for_an_empty_file_that_is_left_out() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    l.state.default_transfer_settings.lock().unwrap().skip_zero_byte_files = Some(true);
    write(&l.local.join("empty/none"), b"");
    write(&l.local.join("full/some"), b"some");
    let done = mirror(&l, "/site", || {});
    assert!(l.server_root.join("site/full/some").is_file() && !l.server_root.join("site/empty").exists(), "{done:?}");
}

/// A size the server does not tell became 0: a file with something in it was "left out because it is empty".
#[test]
fn a_file_of_unknown_size_is_named_and_not_taken_for_an_empty_one() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--no-list-size"], false, TIMEOUT);
        write(&l.server_root.join("site/sub/a"), b"something");
        let found = scan(&l, "/site", SyncPlanMode::RemoteToLocal).unwrap().1;
        let file = found.iter().find(|item| item.relative_path == "sub/a").unwrap();
        assert!(file.unreadable.is_some(), "{engine}: {file:?}");
        assert!(found.iter().any(|item| item.relative_path == "sub" && item.unreadable.is_none()), "{engine}: {found:?}");
    }
}

/// A list of sizes shorter than the list of files: the rest was dropped without a word.
#[test]
fn a_download_without_a_size_is_still_queued() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    write(&l.server_root.join("a"), b"a");
    write(&l.server_root.join("b"), b"b");
    let request = DownloadBatchRequest {
        remote_paths: vec!["/a".into(), "/b".into()],
        local_dir: l.local.to_string_lossy().into_owned(),
        conflict_policy: None,
        files_only: Some(true),
        relative_paths: None,
    };
    let rows = super::enqueue_sync_downloads(l.observer(), l.state.clone(), &l.profile_id, request, None, vec![Some(1)]).data.unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(l.settle(&row.id).status, "completed");
    }
}

/// A link to nothing has its name all the same: with "skip" it stays.
#[test]
fn an_upload_with_skip_leaves_a_dead_link_alone() {
    for engine in ["russh", "ssh2"] {
        skips_a_dead_link(engine);
    }
}

/// The server does not say whether the name is taken: the file gets a row that says what became of it.
#[test]
fn a_file_nobody_could_ask_about_is_never_left_out_in_silence() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--fail-lstat-matching", "secret"], false, TIMEOUT);
        write(&l.local.join("secret.txt"), b"mine");
        let request = UploadRequest {
            local_paths: vec![l.local.join("secret.txt").to_string_lossy().into_owned()],
            remote_dir: "/".into(),
            conflict_policy: Some("skip".into()),
            relative_paths: None,
        };
        let rows = super::queue::enqueue_checked_uploads(l.observer(), l.state.clone(), &l.profile_id, request, None, false).data.unwrap();
        assert_eq!(rows.len(), 1, "{engine}");
        let row = l.settle(&rows[0].id);
        let why = row.error.unwrap_or_default();
        assert!(row.status == "permanently_failed" && why.contains("does not say"), "{engine}: {} {why}", row.status);
    }
}

fn skips_a_dead_link(engine: &'static str) {
    let _pin = pinned(engine);
    let l = live(&["--rename-replaces"], false, TIMEOUT);
    write(&l.server_root.join("x.fake-dead"), b"a link");
    write(&l.local.join("x"), b"mine");
    let request = UploadRequest {
        local_paths: vec![l.local.join("x").to_string_lossy().into_owned()],
        remote_dir: "/".into(),
        conflict_policy: Some("skip".into()),
        relative_paths: Some(vec!["x.fake-dead".into()]),
    };
    let rows = super::queue::enqueue_checked_uploads(l.observer(), l.state.clone(), &l.profile_id, request, None, true).data.unwrap();
    let row = l.settle(&rows[0].id);
    assert_eq!((row.status.as_str(), fs::read(l.server_root.join("x.fake-dead")).unwrap().as_slice()), ("skipped", &b"a link"[..]), "{:?}", row.error);
}

#[cfg(unix)]
fn replace(l: &Live, mode: u32) -> TransferListItem {
    use std::os::unix::fs::PermissionsExt;
    write(&l.local.join("f.bin"), b"secret");
    write(&l.server_root.join("f.bin"), b"old");
    fs::set_permissions(l.server_root.join("f.bin"), fs::Permissions::from_mode(mode)).unwrap();
    l.settle(&l.start("up"))
}

/// The partial file that everyone may read cannot be removed: what replaces a private file must not go into it.
#[cfg(unix)]
#[test]
fn a_private_file_is_never_sent_into_a_partial_file_others_can_read() {
    let _pin = pinned("russh");
    let l = live(&["--fail-remove-matching", ".firesend-"], false, TIMEOUT);
    let row = replace(&l, 0o600);
    assert_eq!(row.status, "permanently_failed", "{:?}", row.error);
    assert_eq!(fs::read(l.server_root.join("f.bin")).unwrap(), b"old");
    for entry in fs::read_dir(&l.server_root).unwrap().flatten().filter(|entry| entry.file_name() != "f.bin") {
        assert_eq!(entry.metadata().unwrap().len(), 0, "{entry:?}");
    }
}

/// A partial file of an older version, open to everyone, is not gone on with when the file there is private.
#[cfg(unix)]
#[test]
fn a_private_file_does_not_go_on_in_an_open_partial_file() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use super::stall_watchdog::tests::live::{content, SIZE};
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    let dest = l.put("up", &content());
    fs::write(&dest, b"old").unwrap();
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o600)).unwrap();
    l.state.default_transfer_settings.lock().unwrap().upload_bandwidth_limit_kbps = Some(1024);
    let id = l.start("up");
    l.wait_moving(&id);
    std::thread::sleep(Duration::from_millis(400));
    assert!(super::bulk_action(l.observer(), l.state.clone(), "pauseAll", None).ok);
    l.state.default_transfer_settings.lock().unwrap().upload_bandwidth_limit_kbps = None;
    assert_eq!(l.settle(&id).status, "paused");
    let part = fs::read_dir(&l.server_root).unwrap().map(|e| e.unwrap().path()).find(|path| path.to_string_lossy().contains(".firesend-")).unwrap();
    fs::set_permissions(&part, fs::Permissions::from_mode(0o644)).unwrap();
    let open = fs::File::open(&part).unwrap();
    let before = open.metadata().unwrap().len();
    assert!(before < SIZE as u64);
    assert!(super::bulk_action(l.observer(), l.state.clone(), "resumeAll", None).ok);
    assert_eq!(l.settle(&id).status, "completed");
    assert_eq!(open.metadata().unwrap().len(), before, "nothing more went into the open one");
    assert_ne!(fs::metadata(&dest).unwrap().ino(), open.metadata().unwrap().ino());
    assert_eq!(fs::read(&dest).unwrap(), content());
}

/// A script on a server that does not change permissions afterwards could not be run any more.
#[cfg(unix)]
#[test]
fn a_replaced_script_can_still_be_run_where_permissions_cannot_be_set() {
    use std::os::unix::fs::PermissionsExt;
    let _pin = pinned("russh");
    let l = live(&["--no-modes"], false, TIMEOUT);
    for _ in 0..2 {
        let row = replace(&l, 0o755);
        assert_eq!(row.status, "completed", "{:?}", row.error);
        assert_eq!(fs::read(l.server_root.join("f.bin")).unwrap(), b"secret");
        assert_eq!(fs::metadata(l.server_root.join("f.bin")).unwrap().permissions().mode() & 0o777, 0o755);
    }
}
