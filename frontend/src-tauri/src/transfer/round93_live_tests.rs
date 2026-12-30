//! What the review of rounds 86 to 92 found: each of these failed before round 93.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::{app_db, archive, models::*, ssh, sync_plan::*};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(30);

fn write(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

/// The archive went to whichever server was active when it was ready to be sent.
#[test]
fn an_archive_belongs_to_the_server_of_its_list() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        write(&l.server_root.join("d/a.txt"), b"a");
        let create = |profile_id: Option<&str>| {
            let request = ArchiveCreateRequest {
                source: "remote".into(),
                source_paths: vec!["/d".into()],
                destination_source: "remote".into(),
                archive_path: "/d.zip".into(),
                overwrite: None,
                profile_id: profile_id.map(Into::into),
            };
            archive::create_archive(&l.state, request)
        };
        *l.state.active_profile_id.lock().unwrap() = Some("another".into());
        assert!(!create(None).ok, "{engine}: the active server is another one");
        let made = create(Some(&l.profile_id));
        assert!(made.ok && l.server_root.join("d.zip").is_file(), "{engine}: {:?}", made.error);
    }
}

fn plan(l: &Live, mode: SyncPlanMode) -> Arc<StoredSyncPlan> {
    let cancel = AtomicBool::new(false);
    let local = walk_local_sync(&l.local, &cancel, None).unwrap();
    let (remote_root, items) = scan_remote(&l.state, &l.profile_id, "/site", mode, false, &cancel, None).unwrap();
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

/// A folder on the server that became a link after the comparison: uploads and deletes went where it leads.
#[test]
fn a_sync_sends_and_deletes_nothing_through_a_folder_that_became_a_link() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    write(&l.server_root.join("site/sub/old"), b"theirs");
    write(&l.server_root.join("other/old"), b"theirs");
    let time = fs::metadata(l.server_root.join("site/sub/old")).unwrap().modified().unwrap();
    fs::File::options().write(true).open(l.server_root.join("other/old")).unwrap().set_modified(time).unwrap();
    write(&l.local.join("sub/new"), b"mine");
    let plan = plan(&l, SyncPlanMode::LocalToRemote);
    fs::rename(l.server_root.join("site/sub"), l.server_root.join("moved")).unwrap();
    crate::mcp::security::tests::make_dir_link(&l.server_root.join("site").join("sub"), &l.server_root.join("other"));
    let input = SyncApplyInput {
        plan_id: plan.plan_id.clone(),
        selected_entry_ids: plan.entries.iter().map(|e| e.id.clone()).collect(),
        options: Some(SyncApplyOptions { delete_extraneous: Some(true), confirm_deletes: Some(true) }),
    };
    let answer = tauri::async_runtime::block_on(sync_apply_core(l.state.clone(), l.observer(), input)).unwrap();
    for item in app_db::list_transfers(&l.state.db_path).unwrap() {
        l.settle(&item.id);
    }
    let names: Vec<_> = fs::read_dir(l.server_root.join("other")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, ["old"], "{:?}", answer.data);
}

/// Stop was looked at after the whole tree had been read, and the other engine then read it once more.
#[test]
fn stopping_a_comparison_ends_the_reading_of_the_server() {
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "150"], false, TIMEOUT);
    for n in 0..20 {
        write(&l.server_root.join("site").join("d/".repeat(n + 1)).join("f"), b"x");
    }
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let walked = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(1200));
            cancel.store(true, Ordering::SeqCst);
        });
        walk_remote_sync(&l.state, &l.profile_id, "/site", &cancel, None)
    });
    assert_eq!(walked.err().as_deref(), Some("__CANCELLED__"));
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}

/// A waiting upload to the same place counted as "sends the newest file by itself" although it sends another file.
#[test]
fn a_watched_file_is_not_dropped_for_an_upload_of_another_file() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    let root = l.local.canonicalize().unwrap();
    write(&root.join("f"), b"watched");
    write(&l.local.with_file_name("elsewhere").join("f"), b"other");
    let mut row = l.other("up", "f", Some(l.local.with_file_name("elsewhere").join("f")), "/site/f".into(), None, 5);
    row.status = "paused".into();
    app_db::upsert_transfer(&l.state.db_path, &l.profile_id, &row, None, None).unwrap();
    let stop = AtomicBool::new(false);
    let folder = crate::auto_sync::WatchedFolder { profile_id: &l.profile_id, local_root: &root, remote_root: "/site", mirror_deletions: false, stop: &stop };
    let changed = std::collections::HashMap::from([(root.join("f"), false)]);
    assert_eq!(crate::auto_sync::send_changes(&l.state, &folder, changed.clone(), &l.observer()), changed, "it waits for the other one");
}

/// The server's copy had the time of the upload, so the next comparison called it newer.
#[test]
fn a_small_file_of_a_watched_folder_keeps_its_time() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    let file = l.local.join("f");
    write(&file, b"content");
    let time = std::time::UNIX_EPOCH + Duration::from_secs(1_589_718_896);
    fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
    crate::auto_sync::fast_put_small(&l.state, &l.profile_id, &file.to_string_lossy(), "/new/f").unwrap();
    let there = l.server_root.join("new/f");
    assert_eq!(fs::read(&there).unwrap(), b"content");
    assert_eq!(fs::metadata(&there).unwrap().modified().unwrap(), time);
}

/// The form was stored before the sign-in: a mistyped address replaced the good one.
#[test]
fn a_connect_that_fails_leaves_the_saved_server_as_it_was() {
    let l = live(&[], false, TIMEOUT);
    let saved = || {
        let row = app_db::get_profile(&l.state.db_path, &l.profile_id).unwrap().unwrap();
        (row.name, row.username, row.default_remote_path)
    };
    let before = saved();
    let input = serde_json::from_value(serde_json::json!({
        "profile": {"id": l.profile_id, "name": "typo", "host": "127.0.0.1", "port": l.server_port(), "username": "usr",
                    "authKind": "password", "defaultRemotePath": "/elsewhere", "protocol": "sftp"},
        "secret": {"password": "wrong"}, "fingerprint": null
    }))
    .unwrap();
    assert!(!ssh::connection_open(&l.state, input).ok);
    assert_eq!(saved(), before);
}

/// A copy on the server of a file whose size it does not tell made an empty file out of the good one.
#[test]
fn a_server_copy_of_unknown_size_is_refused() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--no-stat-size"], false, TIMEOUT);
        write(&l.server_root.join("src.bin"), b"source");
        write(&l.server_root.join("f.bin"), b"good");
        let row = l.settle(&l.start_item(l.other("remote_copy", "f.bin", None, "/f.bin".into(), Some("/src.bin".into()), 6)));
        assert_eq!(row.status, "permanently_failed", "{engine}");
        assert!(row.error.as_deref().is_some_and(|e| e.contains("does not say how big")), "{engine}: {:?}", row.error);
        assert_eq!(fs::read(l.server_root.join("f.bin")).unwrap(), b"good", "{engine}");
    }
}

/// "Retry" of a folder that could not be read the first time tried to download it as a file, for ever.
#[test]
fn a_folder_that_failed_is_read_as_a_folder_when_tried_again() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    write(&l.server_root.join("all/sub/a.txt"), b"a");
    write(&l.server_root.join("all/sub/deep/b.txt"), b"b");
    let mut row = l.other("down", "sub", Some(l.local.join("all").join("sub")), "/all/sub".into(), None, 0);
    row.batch_kind = Some("folder_download".into());
    row.batch_id = Some("batch".into());
    row.batch_name = Some("all".into());
    row.relative_path = Some("sub".into());
    l.start_item(row);
    let deadline = Instant::now() + TIMEOUT;
    while !(l.local.join("all/sub/a.txt").is_file() && l.local.join("all/sub/deep/b.txt").is_file()) {
        let rows: Vec<_> = app_db::list_transfers(&l.state.db_path).unwrap().into_iter().map(|r| (r.name, r.status, r.error)).collect();
        assert!(Instant::now() < deadline, "{rows:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let failed = app_db::list_transfers(&l.state.db_path).unwrap().into_iter().find(|r| r.error.is_some());
    assert!(failed.is_none(), "{failed:?}");
}

/// A small text comes with the answer that opens it, and the page learns which server it is, jump host included.
#[test]
fn a_small_text_comes_with_the_answer_that_opens_it() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        write(&l.server_root.join("small.txt"), b"hello");
        write(&l.server_root.join("large.txt"), &b"0123456789abcde\n".repeat(1024));
        write(&l.server_root.join("binary.bin"), &[0, 1, 2, 3]);
        let open = |path: &str| {
            let request = ViewerOpenRequest { source: "remote".into(), path: path.into(), profile_id: Some(l.profile_id.clone()) };
            crate::viewer::open(&l.state, request).data.unwrap()
        };
        assert_eq!(open("/small.txt").content.as_deref(), Some(&b"hello"[..]), "{engine}");
        assert_eq!((open("/large.txt").content, open("/binary.bin").content), (None, None), "{engine}");
    }
    let l = live(&[], false, TIMEOUT);
    let mut row = app_db::get_profile(&l.state.db_path, &l.profile_id).unwrap().unwrap();
    (row.host, row.port, row.proxy_jump) = ("files.example".into(), 2222, Some("ops@gate".into()));
    assert_eq!(crate::viewer::server_name(&row), "user@files.example:2222 via ops@gate");
}
