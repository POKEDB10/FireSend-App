use super::stall_watchdog::tests::live::{live, pinned, Live};
use super::{MockTransferObserver, TransferObserver};
use crate::app_db;
use crate::models::{DownloadBatchRequest, TransferCommandRequest, TransferListItem, UploadRequest};
use std::fs;
use std::sync::{atomic::AtomicBool, Arc};
use std::time::{Duration, Instant};

// Run controls at a known point in the scan or claim, before the starter can proceed.
struct OnState<F>(F);

impl<F: Fn(&TransferListItem) + Send + Sync> TransferObserver for OnState<F> {
    fn on_state_changed(&self, item: &TransferListItem) { (self.0)(item); }
    fn on_progress(&self, _: &TransferListItem) {}
    fn on_completed(&self, _: &TransferListItem) {}
    fn on_error(&self, _: &TransferListItem) {}
}

fn download(l: &Live, remote_paths: Vec<String>) -> DownloadBatchRequest {
    DownloadBatchRequest {
        remote_paths,
        local_dir: l.local.to_string_lossy().into_owned(),
        conflict_policy: Some("rename".into()),
        files_only: None,
        relative_paths: None,
    }
}

#[test]
fn folder_scans_stop_and_resume_without_repeating_finished_children() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        for direction in ["up", "down"] {
            let l = live(&[], false, Duration::from_secs(30));
            let (src, dst) = if direction == "up" { (&l.local, &l.server_root) } else { (&l.server_root, &l.local) };
            let root = src.join("tree");
            fs::create_dir(&root).unwrap();
            fs::write(root.join("a"), b"first").unwrap();
            fs::write(root.join("b"), b"second").unwrap();
            let state = l.state.clone();
            let pause = Arc::new(OnState(move |row: &TransferListItem| {
                if row.status == "connecting" && row.name == "a" {
                    let marker = app_db::list_transfers(&state.db_path).unwrap().into_iter().find(super::is_lazy_marker).unwrap();
                    super::pause(&MockTransferObserver::new(), &state, &TransferCommandRequest { transfer_id: marker.id });
                }
            }));
            let queued = if direction == "up" {
                super::enqueue_uploads_for_profile(pause, l.state.clone(), &l.profile_id, UploadRequest {
                    local_paths: vec![root.to_string_lossy().into_owned()],
                    remote_dir: "/".into(),
                    conflict_policy: Some("rename".into()),
                    relative_paths: None,
                })
            } else {
                super::enqueue_download_batch_for_profile(pause, l.state.clone(), &l.profile_id, download(&l, vec!["/tree".into()]))
            };
            let marker = queued.data.unwrap().remove(0);
            assert_eq!(l.settle(&marker.id).status, "paused");
            assert_eq!(app_db::list_transfers(&l.state.db_path).unwrap().len(), 2);
            assert_eq!(fs::read(dst.join("tree/a")).unwrap(), b"first");
            super::resume(l.observer(), l.state.clone(), &TransferCommandRequest { transfer_id: marker.id.clone() });
            assert_eq!(l.settle(&marker.id).status, "completed");
            assert_eq!(fs::read(dst.join("tree/b")).unwrap(), b"second");
            assert_eq!(app_db::list_transfers(&l.state.db_path).unwrap().len(), 3);
        }
    }
}

#[test]
fn cancelling_a_scan_stops_before_listing_and_keeps_the_marker_cancelled() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    for action in ["one", "batch", "all"] {
        let folder = l.local.join(action);
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("child"), b"never queued").unwrap();
        let state = l.state.clone();
        let cancel = Arc::new(OnState(move |row: &TransferListItem| {
            if row.status == "running" && super::is_lazy_marker(row) {
                let observer = Arc::new(MockTransferObserver::new());
                if action == "one" {
                    super::cancel(observer.as_ref(), &state, &TransferCommandRequest { transfer_id: row.id.clone() });
                } else {
                    let ids = (action == "batch").then(|| vec![row.id.clone()]);
                    super::bulk_action(observer, state.clone(), if action == "all" { "cancelAll" } else { "cancel" }, ids);
                }
            }
        }));
        let result = super::enqueue_uploads_for_profile(cancel, l.state.clone(), &l.profile_id, UploadRequest {
            local_paths: vec![folder.to_string_lossy().into_owned()],
            remote_dir: "/".into(),
            conflict_policy: None,
            relative_paths: None,
        });
        let marker = result.data.unwrap().remove(0);
        assert_eq!(l.settle(&marker.id).status, "cancelled", "{action}");
        assert!(!l.server_root.join(action).exists());
        assert!(app_db::list_transfers(&l.state.db_path).unwrap().iter().all(super::is_lazy_marker));
    }
}

fn row(id: &str, status: &str) -> TransferListItem {
    super::queue_item(id.into(), "p".into(), id.into(), "down", None, format!("/{id}"),
        None, None, None, None, None, None, 100, 0, status)
}

#[test]
fn opening_the_database_leaves_recovery_to_gui_startup() {
    let dir = crate::test_dir::tempdir().unwrap();
    let db = dir.path().join("recovery.sqlite");
    app_db::init(&db).unwrap();
    let statuses = ["running", "connecting", "finalizing", "retry_wait", "queued"];
    for status in statuses {
        let mut item = row(status, status);
        item.done = 37;
        app_db::upsert_transfer(&db, "p", &item, Some("part"), None).unwrap();
        app_db::upsert_transfer(&db, "adhoc_test", &row(&format!("temp-{status}"), status), None, None).unwrap();
    }
    app_db::init(&db).unwrap();
    let get = |id: &str| app_db::get_transfer(&db, id).unwrap().unwrap();
    for status in statuses {
        assert_eq!(get(status).status, status);
        assert_eq!(get(&format!("temp-{status}")).status, status);
    }
    app_db::recover_interrupted_transfers(&db).unwrap();
    for status in statuses {
        let item = get(status);
        if status == "queued" {
            assert_eq!(item.status, "queued");
        } else {
            assert_eq!(item.status, "paused");
            assert!(item.error.unwrap().contains("Resume"));
            assert_eq!((item.done, item.local_temp_path.as_deref()), (37, Some("part")));
        }
        assert_eq!(get(&format!("temp-{status}")).status, "cancelled");
    }
}

#[test]
fn active_list_includes_only_the_newest_2500_failures_without_evicting_work() {
    let dir = crate::test_dir::tempdir().unwrap();
    let db = dir.path().join("failed.sqlite");
    app_db::init(&db).unwrap();
    let mut rows = vec![row("work", "queued")];
    rows[0].updated_at = 0;
    for n in 1..=2501 {
        let mut item = row(&format!("failure-{n}"), "permanently_failed");
        item.updated_at = n;
        rows.push(item);
    }
    app_db::upsert_transfers_batch(&db, "p", &rows).unwrap();
    let listed = app_db::list_active_transfers(&db).unwrap();
    assert_eq!(listed.len(), 2501);
    assert_eq!(listed[0].id, "failure-2501");
    assert_eq!(listed[2499].id, "failure-2");
    assert_eq!(listed[2500].id, "work");
    assert_eq!(app_db::list_unfinished_transfers(&db).unwrap().len(), 1);
}

#[test]
fn a_folder_without_a_trailing_slash_in_a_large_selection_is_scanned() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        let mut paths = Vec::new();
        for n in 0..100 {
            let name = format!("file{n}");
            fs::write(l.server_root.join(&name), b"remote").unwrap();
            fs::write(l.local.join(&name), b"keep").unwrap();
            paths.push(format!("/{name}"));
        }
        fs::create_dir(l.server_root.join("tree")).unwrap();
        fs::write(l.server_root.join("tree/child"), b"inside").unwrap();
        paths.push("/tree".into());
        let mut request = download(&l, paths);
        request.conflict_policy = Some("skip".into());
        let result = super::enqueue_download_batch_for_profile(l.observer(), l.state.clone(), &l.profile_id, request);
        assert!(result.ok, "{:?}", result.error);
        let marker = result.data.unwrap().remove(0);
        assert_eq!(marker.batch_kind.as_deref(), Some("folder_download_lazy"));
        assert_eq!(l.settle(&marker.id).status, "completed");
        assert_eq!(fs::read(l.local.join("tree/child")).unwrap(), b"inside");
    }
}

#[test]
fn a_missing_file_in_a_selection_fails_alone() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        fs::write(l.server_root.join("there"), b"data").unwrap();
        let request = download(&l, vec!["/gone".into(), "/there".into()]);
        let result = super::enqueue_download_batch_for_profile(l.observer(), l.state.clone(), &l.profile_id, request);
        assert!(result.ok, "{engine}: {:?}", result.error);
        for item in result.data.unwrap() {
            let done = l.settle(&item.id);
            assert_eq!(done.status == "completed", item.name == "there", "{engine}: {} {:?}", item.name, done.error);
        }
        assert_eq!(fs::read(l.local.join("there")).unwrap(), b"data");
    }
}

#[test]
fn a_second_starter_cannot_claim_the_last_slot_twice() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    l.state.default_transfer_settings.lock().unwrap().max_parallel_files = Some(1);
    let mut items = Vec::new();
    for name in ["one", "two"] {
        fs::write(l.server_root.join(name), b"data").unwrap();
        items.push(l.other("down", name, Some(l.local.join(name)), format!("/{name}"), None, 4));
    }
    app_db::upsert_transfers_batch(&l.state.db_path, &l.profile_id, &items).unwrap();
    let state = l.state.clone();
    let second = items[1].id.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let starter = Arc::new(OnState(move |item: &TransferListItem| {
        if item.name == "one" && item.status == "connecting" {
            super::maybe_start_next(Arc::new(MockTransferObserver::new()), state.clone());
            tx.send(app_db::get_transfer(&state.db_path, &second).unwrap().unwrap().status).unwrap();
        }
    }));
    super::maybe_start_next(starter, l.state.clone());
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "queued");
    for item in items {
        assert_eq!(l.settle(&item.id).status, "completed");
    }
}

#[test]
fn sync_reports_each_queue_failure_and_leaves_delete_targets_alone() {
    use crate::sync_plan::*;
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        l.put("up", b"new");
        fs::write(l.local.join("g.bin"), b"new too").unwrap();
        fs::write(l.server_root.join("old.bin"), b"keep").unwrap();
        let cancel = AtomicBool::new(false);
        let local = walk_local_sync(&l.local, &cancel, None).unwrap();
        let remote = walk_remote_sync(&l.state, &l.profile_id, "/", &cancel, None).unwrap();
        let mode = SyncPlanMode::LocalToRemote;
        let entries = plan_sync_entries(&local, &remote, mode, true);
        let plan_id = uuid::Uuid::new_v4().to_string();
        let selected_entry_ids = entries.iter().map(|e| e.id.clone()).collect();
        store_sync_plan(Arc::new(StoredSyncPlan {
            plan_id: plan_id.clone(),
            profile_id: l.profile_id.clone(),
            local_root: l.local.clone(),
            remote_root: "/".into(),
            mode,
            delete_extraneous: true,
            totals: compute_totals(&entries),
            entries,
            created_at: Instant::now(),
            expires_at: Instant::now() + PLAN_EXPIRY_DURATION,
            is_complete: true,
        }));
        app_db::open_conn(&l.state.db_path).unwrap().execute_batch(
            "CREATE TRIGGER refuse_queue BEFORE INSERT ON transfer_queue WHEN NEW.name = 'g.bin'
             BEGIN SELECT RAISE(ABORT, 'queue write refused'); END;",
        ).unwrap();
        let input = SyncApplyInput {
            plan_id,
            selected_entry_ids,
            options: Some(SyncApplyOptions { delete_extraneous: Some(true), confirm_deletes: Some(true) }),
        };
        let apply = || tauri::async_runtime::block_on(sync_apply_core(l.state.clone(), l.observer(), input.clone())).unwrap().data.unwrap();
        let result = apply();
        assert_eq!((result.queued_transfers, result.deleted_entries, result.skipped_entries), (0, 0, 1));
        assert_eq!(result.results.len(), 3);
        for name in ["f.bin", "g.bin"] {
            let failure = result.results.iter().find(|r| r.relative_path == name).unwrap();
            assert_eq!(failure.status, "error");
            assert!(failure.message.as_deref().unwrap().contains("queue write refused"));
        }
        assert!(app_db::list_transfers(&l.state.db_path).unwrap().is_empty());
        assert_eq!(fs::read(l.server_root.join("old.bin")).unwrap(), b"keep");

        app_db::open_conn(&l.state.db_path).unwrap().execute_batch("DROP TRIGGER refuse_queue").unwrap();
        let result = apply();
        assert_eq!((result.queued_transfers, result.deleted_entries), (2, 1));
        assert_eq!(result.results.iter().filter(|r| r.status == "queued").count(), 2);
        for item in app_db::list_transfers(&l.state.db_path).unwrap() {
            assert_eq!(l.settle(&item.id).status, "completed");
        }
        assert_eq!(fs::read(l.server_root.join("g.bin")).unwrap(), b"new too");
    }
}
