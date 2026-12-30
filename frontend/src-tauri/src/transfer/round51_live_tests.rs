//! Sync never acts on what it does not know: unread folders, a missing root, links, names that are one file on
//! Windows, and anything that changed between the scan, the click and the delete.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::app_db;
use crate::auto_sync::{send_changes, WatchedFolder};
use crate::sync_plan::*;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{atomic::AtomicBool, Arc};
use std::time::{Duration, Instant};

fn server(extra: &[&str]) -> Live {
    live(extra, false, Duration::from_secs(30))
}

fn write(root: &Path, rel: &str, data: &[u8]) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, data).unwrap();
    path
}

/// The server has this same file, with the same time.
fn same_on_both(l: &Live, rel: &str) {
    let time = std::time::SystemTime::now() - Duration::from_secs(3600);
    for root in [&l.local, &l.server_root] {
        let path = write(root, rel, b"same");
        fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    }
}

/// Scans the sync of `local` with the server's `/remote` and stores the plan.
fn scan(l: &Live, remote: &str, mode: SyncPlanMode) -> Arc<StoredSyncPlan> {
    let cancel = AtomicBool::new(false);
    let local = walk_local_sync(&l.local, &cancel, None).unwrap();
    let (remote_root, items) = scan_remote(&l.state, &l.profile_id, remote, mode, false, &cancel, None).unwrap();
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
    plan
}

/// Applies every entry of the plan; the status of each path.
fn apply(l: &Live, plan: &StoredSyncPlan) -> HashMap<String, SyncApplyEntryResult> {
    let input = SyncApplyInput {
        plan_id: plan.plan_id.clone(),
        selected_entry_ids: plan.entries.iter().map(|e| e.id.clone()).collect(),
        options: Some(SyncApplyOptions { delete_extraneous: Some(true), confirm_deletes: Some(true) }),
    };
    let response = tauri::async_runtime::block_on(sync_apply_core(l.state.clone(), l.observer(), input)).unwrap();
    let results = response.data.unwrap_or_else(|| panic!("{:?}", response.error)).results;
    for item in app_db::list_transfers(&l.state.db_path).unwrap() {
        l.settle(&item.id);
    }
    results.into_iter().map(|r| (r.relative_path.clone(), r)).collect()
}

fn kinds(plan: &StoredSyncPlan) -> HashMap<&str, &str> {
    plan.entries.iter().map(|e| (e.relative_path.as_str(), e.action_kind.as_str())).collect()
}

/// A folder whose listing breaks off is unknown, not empty: nothing in it is deleted or copied, on either side.
#[test]
fn a_folder_the_server_will_not_list_is_left_alone() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = server(&["--fail-list-matching", "secret"]);
        for name in ["a", "b"] {
            write(&l.server_root, &format!("secret/deep/{name}"), b"keep");
            write(&l.local, &format!("secret/{name}"), b"keep too");
        }
        write(&l.server_root, "open/old", b"extra");
        for mode in [SyncPlanMode::LocalToRemote, SyncPlanMode::RemoteToLocal, SyncPlanMode::TwoWay] {
            let plan = scan(&l, "/", mode);
            let kinds = kinds(&plan);
            assert!(kinds.contains_key("open/old"), "{engine} the other folders are scanned: {kinds:?}");
            for (path, kind) in &kinds {
                assert!(!path.starts_with("secret") || *kind == "Skipped", "{engine} {mode:?} {path}: {kind}");
            }
            let folder = plan.entries.iter().find(|e| e.relative_path == "secret").unwrap();
            assert!(folder.skip_reason.as_deref().unwrap().contains("unreadable"), "{folder:?}");
        }
        apply(&l, &scan(&l, "/", SyncPlanMode::LocalToRemote));
        apply(&l, &scan(&l, "/", SyncPlanMode::RemoteToLocal));
        assert!(l.server_root.join("secret/deep/a").exists() && l.local.join("secret/a").exists(), "{engine}");
        let cancel = AtomicBool::new(false);
        let root = walk_remote_sync(&l.state, &l.profile_id, "/secret", &cancel, None);
        assert!(root.is_err(), "{engine}: a root that cannot be listed is an error, not an empty folder");
    }
}

#[test]
fn a_missing_root_is_an_error_for_a_pull_and_empty_for_a_push() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = server(&[]);
        write(&l.local, "mine", b"keep");
        let cancel = AtomicBool::new(false);
        let scan_as = |mode| scan_remote(&l.state, &l.profile_id, "/not/there", mode, false, &cancel, None);
        let error = scan_as(SyncPlanMode::RemoteToLocal).err().unwrap();
        assert!(error.contains("does not exist"), "{engine} {error}");
        let (root, items) = scan_as(SyncPlanMode::LocalToRemote).unwrap();
        assert_eq!((root.as_str(), items.len()), ("/not/there", 0), "{engine}");
        assert!(walk_local_sync(&l.local.join("gone"), &cancel, None).is_err());

        // A relative root is the login folder's, and "/" must not be mirrored away through one.
        fs::create_dir(l.server_root.join("site")).unwrap();
        let (root, _) = scan_remote(&l.state, &l.profile_id, "site", SyncPlanMode::LocalToRemote, true, &cancel, None).unwrap();
        assert_eq!(root, "/site", "{engine}");
        let refused = scan_remote(&l.state, &l.profile_id, ".", SyncPlanMode::LocalToRemote, true, &cancel, None);
        assert!(refused.err().unwrap().contains("Refusing deletion"), "{engine}");
        let relative = crate::delete_engine::delete_remote_entry_non_recursive(&l.state, &l.profile_id, "site", true);
        assert!(relative.is_err() && l.server_root.join("site").exists(), "{engine}: a relative delete path is refused");
    }
}

#[test]
fn a_link_on_the_server_is_skipped_with_what_is_behind_it() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = server(&[]);
        write(&l.server_root, "a.fake-link", b"target");
        write(&l.local, "a.fake-link", b"mine");
        for mode in [SyncPlanMode::LocalToRemote, SyncPlanMode::RemoteToLocal] {
            let plan = scan(&l, "/", mode);
            assert_eq!(kinds(&plan)["a.fake-link"], "Skipped", "{engine} {mode:?}");
        }
    }
}

/// The check ran only for plans of up to 100 entries.
#[test]
fn a_big_plan_does_not_overwrite_what_changed_since_the_scan() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = server(&[]);
        (0..110).for_each(|i| same_on_both(&l, &format!("same/{i}")));
        write(&l.local, "new", b"mine");
        write(&l.local, "fine", b"mine");
        same_on_both(&l, "newer");
        write(&l.local, "newer", b"mine, newer");
        let plan = scan(&l, "/", SyncPlanMode::LocalToRemote);
        write(&l.server_root, "new", b"someone else's");
        write(&l.server_root, "newer", b"someone else's newer one");
        let results = apply(&l, &plan);
        assert_eq!([&results["new"].status, &results["newer"].status, &results["fine"].status], ["stale", "stale", "queued"], "{engine}");
        assert_eq!(fs::read(l.server_root.join("new")).unwrap(), b"someone else's");
        assert_eq!(fs::read(l.server_root.join("newer")).unwrap(), b"someone else's newer one");
        assert_eq!(fs::read(l.server_root.join("fine")).unwrap(), b"mine");

        same_on_both(&l, "pulled");
        write(&l.server_root, "pulled", b"newer there");
        let plan = scan(&l, "/", SyncPlanMode::RemoteToLocal);
        assert_eq!(kinds(&plan)["pulled"], "DownloadNewer", "{engine}");
        write(&l.local, "pulled", b"edited meanwhile");
        let results = apply(&l, &plan);
        assert_eq!(results["pulled"].status, "stale", "{engine}");
        assert_eq!(fs::read(l.local.join("pulled")).unwrap(), b"edited meanwhile");
    }
}

/// A file that comes back on the other side after the scan is not extraneous any more; nor is anything when that
/// side's whole folder is gone (an unplugged drive, a renamed folder on the server).
#[test]
fn a_delete_needs_the_other_side_to_be_still_without_it() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = server(&[]);
        write(&l.server_root, "site/back", b"server");
        write(&l.server_root, "site/old/x", b"server");
        let plan = scan(&l, "/site", SyncPlanMode::LocalToRemote);
        write(&l.local, "back", b"came back");
        let results = apply(&l, &plan);
        assert_eq!([&results["back"].status, &results["old/x"].status, &results["old"].status], ["stale", "deleted", "deleted"], "{engine}: {results:?}");
        assert!(l.server_root.join("site/back").exists() && !l.server_root.join("site/old").exists());

        write(&l.server_root, "site/old2", b"server");
        let plan = scan(&l, "/site", SyncPlanMode::LocalToRemote);
        let away = l.local.with_file_name("unplugged");
        fs::rename(&l.local, &away).unwrap();
        let results = apply(&l, &only(&plan, "old2"));
        assert_eq!(results["old2"].status, "stale", "{engine}: {results:?}");
        assert!(l.server_root.join("site/old2").exists());
        fs::rename(&away, &l.local).unwrap();

        write(&l.local, "extra", b"local");
        let plan = scan(&l, "/site", SyncPlanMode::RemoteToLocal);
        assert_eq!(kinds(&plan)["extra"], "DeleteExtraneous");
        write(&l.server_root, "site/extra", b"came back");
        assert_eq!(apply(&l, &only(&plan, "extra"))["extra"].status, "stale", "{engine}");
        fs::remove_file(l.server_root.join("site/extra")).unwrap();
        fs::rename(l.server_root.join("site"), l.server_root.join("moved")).unwrap();
        assert_eq!(apply(&l, &only(&plan, "extra"))["extra"].status, "error", "{engine}");
        assert!(l.local.join("extra").exists(), "{engine}");
    }
}

/// The plan with one entry only, stored under its own id.
fn only(plan: &StoredSyncPlan, path: &str) -> Arc<StoredSyncPlan> {
    let one = Arc::new(StoredSyncPlan {
        plan_id: uuid::Uuid::new_v4().to_string(),
        profile_id: plan.profile_id.clone(),
        local_root: plan.local_root.clone(),
        remote_root: plan.remote_root.clone(),
        mode: plan.mode,
        delete_extraneous: plan.delete_extraneous,
        entries: plan.entries.iter().filter(|e| e.relative_path == path).cloned().collect(),
        totals: plan.totals.clone(),
        created_at: plan.created_at,
        expires_at: plan.expires_at,
        is_complete: plan.is_complete,
    });
    store_sync_plan(one.clone());
    one
}

fn item(path: &str, is_dir: bool) -> SyncItemStat {
    SyncItemStat { relative_path: path.into(), size: 1, mtime: 1000, is_dir, is_symlink: false, unreadable: None }
}

/// "Data.txt" here and "data.txt" there are one file on Windows, two on Linux: Windows must not pick a winner, and
/// never delete one as extraneous. The same for a folder, with all that is in it.
#[test]
fn names_that_are_one_file_on_windows_are_conflicts_there() {
    let local = [item("Data.txt", false), item("Docs", true), item("Docs/a", false)];
    let remote = [item("data.txt", false), item("docs", true), item("docs/b", false), item("end.", false), item("end_", false)];
    for mode in [SyncPlanMode::LocalToRemote, SyncPlanMode::RemoteToLocal, SyncPlanMode::TwoWay] {
        let plan = plan_sync_entries(&local, &remote, mode, true);
        let kind = |path: &str| plan.iter().find(|e| e.relative_path == path).unwrap().action_kind.clone();
        if cfg!(windows) {
            for path in ["Data.txt", "data.txt", "Docs", "Docs/a", "docs", "docs/b"] {
                assert_eq!(kind(path), "Conflict", "{mode:?} {path}");
            }
            let reason = plan.iter().find(|e| e.relative_path == "data.txt").unwrap().conflict_reason.clone().unwrap();
            assert!(reason.ends_with("Data.txt, data.txt"), "{reason}");
        } else if cfg!(target_os = "linux") {
            assert!(plan.iter().all(|e| e.action_kind != "Conflict"), "{mode:?}: Linux keeps both names");
        }
    }
}

#[test]
fn nothing_below_a_file_and_folder_clash_or_a_backslash_name_is_touched() {
    let mut link = item("link", true);
    link.is_symlink = true;
    let local = [item("clash", false), link];
    let remote = [item("clash", true), item("clash/x", false), item("link", true), item("link/y", false), item("a\\b", false), item("../up", false)];
    for mode in [SyncPlanMode::LocalToRemote, SyncPlanMode::RemoteToLocal, SyncPlanMode::TwoWay] {
        for entry in plan_sync_entries(&local, &remote, mode, true) {
            if cfg!(not(windows)) && entry.relative_path == "a\\b" {
                assert!(!["Skipped", "Conflict"].contains(&entry.action_kind.as_str()), "{mode:?}: a normal name on Linux");
                continue;
            }
            let expected = if entry.relative_path.starts_with("clash") { "Conflict" } else { "Skipped" };
            assert_eq!(entry.action_kind, expected, "{mode:?} {}", entry.relative_path);
        }
    }
}

/// The watched folder goes by what is on disk now, not by the order of the events.
#[test]
fn a_watched_folder_sends_what_is_there_now() {
    let _pin = pinned("russh");
    let l = server(&[]);
    let root = l.local.canonicalize().unwrap();
    let remote = |name: &str| l.server_root.join("site").join(name);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let send = |mirror: bool, changes: &[(&str, bool)]| {
        let folder = WatchedFolder { profile_id: &l.profile_id, local_root: &root, remote_root: "/site", mirror_deletions: mirror, stop: &stop };
        let changed = changes.iter().map(|(name, removed)| (root.join(name), *removed)).collect();
        send_changes(&l.state, &folder, changed, &l.observer())
    };
    for name in ["saved", "gone", "kept"] {
        write(&l.server_root, &format!("site/{name}"), b"old");
    }
    fs::create_dir_all(remote("folder")).unwrap();

    // An editor that deletes and writes again; a file really gone; a folder's delete event.
    write(&root, "saved", b"new content");
    let left = send(true, &[("saved", true), ("gone", true), ("folder", true), ("never", false)]);
    assert!(left.is_empty());
    assert_eq!(fs::read(remote("saved")).unwrap(), b"new content", "saved again: uploaded, not deleted");
    assert!(!remote("gone").exists() && remote("folder").exists());
    send(false, &[("kept", true)]);
    assert!(remote("kept").exists(), "deletes are only mirrored when asked");

    // The same file while its upload runs: it waits. While one is queued: that one sends the newest file.
    write(&root, "saved", b"newest");
    let mut row = l.other("up", "saved", Some(root.join("saved")), "/site/saved".into(), None, 6);
    row.status = "running".into();
    app_db::upsert_transfer(&l.state.db_path, &l.profile_id, &row, None, None).unwrap();
    assert_eq!(send(true, &[("saved", false)]).len(), 1);
    assert_eq!(fs::read(remote("saved")).unwrap(), b"new content", "never two writers on one file");
    row.status = "paused".into();
    app_db::upsert_transfer(&l.state.db_path, &l.profile_id, &row, None, None).unwrap();
    assert!(send(true, &[("saved", false)]).is_empty());
    assert_eq!(app_db::list_transfers(&l.state.db_path).unwrap().iter().filter(|r| r.status != "completed").count(), 1);

    // The drive is unplugged: every file "is gone".
    let away = root.with_file_name("unplugged");
    fs::rename(&root, &away).unwrap();
    send(true, &[("kept", true)]);
    assert!(remote("kept").exists(), "a missing root is not a deletion");
    fs::rename(&away, &root).unwrap();

    // No connection: the deletion waits, or the file would stay on the server for ever.
    let offline = WatchedFolder { profile_id: "not reachable", local_root: &root, remote_root: "/site", mirror_deletions: true, stop: &stop };
    let gone = std::collections::HashMap::from([(root.join("kept"), true)]);
    assert_eq!(send_changes(&l.state, &offline, gone.clone(), &l.observer()), gone);

    // "Stop" was pressed after the change was noticed.
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    write(&root, "late", b"late");
    assert!(send(true, &[("late", false), ("kept", true)]).is_empty());
    assert!(!remote("late").exists() && remote("kept").exists(), "nothing is sent or deleted after Stop");
}

/// After the first break of the connection only the top of the folder was looked at, until the app was started again.
#[test]
fn a_server_that_tells_its_changes_is_asked_to_again_after_a_break() {
    let _pin = pinned("russh");
    for (flags, tells) in [(&["--fake-inotify"][..], true), (&[][..], false)] {
        let l = live(flags, true, std::time::Duration::from_secs(30));
        let stop = std::sync::atomic::AtomicBool::new(false);
        let seen = std::sync::Mutex::new(Vec::new());
        let changed = |events: Vec<String>| seen.lock().unwrap().extend(events);
        let again = tauri::async_runtime::block_on(async {
            tokio::join!(crate::auto_sync::watch_remote(&l.state, &l.profile_id, "/", &stop, &changed), async {
                tokio::time::sleep(std::time::Duration::from_secs(6)).await;
                stop.store(true, std::sync::atomic::Ordering::SeqCst);
            })
        }).0;
        assert_eq!(again, tells);
        assert_eq!(seen.into_inner().unwrap(), if tells { vec!["MODIFY|/sub/f".to_string()] } else { vec![] });
    }
}

/// A refused delete in a batch left the other answers on the channel, for its next user to read.
#[test]
fn a_refused_delete_leaves_the_channel_clean() {
    let _pin = pinned("russh");
    let l = server(&[]);
    fs::create_dir(l.server_root.join("folder")).unwrap();
    write(&l.server_root, "x", b"x");
    write(&l.server_root, "size7", b"1234567");
    let size = crate::russh_client::with_russh_transfer_sftp_sync(&l.state, &l.profile_id, |mut stream| async move {
        let paths = ["/folder", "/x", "/none"].map(String::from);
        let refused = crate::russh_client::russh_remote_remove_files_pipelined(&mut stream, &paths).await;
        assert!(refused.is_err(), "a folder is not removed as a file");
        crate::russh_client::russh_remote_stat(&mut stream, "/size7").await.map(|entry| entry.size)
    });
    assert_eq!(size.unwrap(), 7);
    assert!(!l.server_root.join("x").exists());
}
