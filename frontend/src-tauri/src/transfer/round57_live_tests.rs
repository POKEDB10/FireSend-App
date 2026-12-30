//! A link back to a parent folder, a link to nothing or a pipe costs nothing but itself: the rest of the folder is
//! still downloaded, copied, synced and archived. Reading a pipe never ends, and neither does following such a link.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::{app_db, archive, models::*, sync_plan::{self, SyncPlanMode}};
use std::{collections::BTreeMap, fs, path::Path, sync::Arc, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(30);
const LEFT_OUT: [(&str, &str); 4] = [
    ("back.fake-loop", "link loops back to a parent folder"),
    ("sub/deep/up.fake-loop", "link loops back to a parent folder"),
    ("gone.fake-dead", "link to nothing"),
    ("sub/pipe.fake-fifo", "not a file (pipe, socket or device)"),
];

/// `tree` on the server: files of all sizes (one takes several reads), an empty folder, and what is left out.
fn tree(l: &Live) -> BTreeMap<String, Vec<u8>> {
    let root = l.server_root.join("tree");
    fs::create_dir_all(root.join("sub/deep")).unwrap();
    fs::create_dir_all(root.join("empty")).unwrap();
    let mut files = BTreeMap::new();
    for (n, size) in [0_usize, 1, 70_000, 9 * 1024 * 1024, 5, 6, 7, 8, 40_000, 10].into_iter().enumerate() {
        let name = format!("{}{n}.bin", ["", "sub/", "sub/deep/"][n % 3]);
        let data: Vec<u8> = (0..size).map(|i| (i * 31 + n + i / 4096) as u8).collect();
        fs::write(root.join(&name), &data).unwrap();
        files.insert(name, data);
    }
    for (name, _) in LEFT_OUT {
        fs::write(root.join(name), b"never read").unwrap();
    }
    files
}

fn files_in(root: &Path) -> BTreeMap<String, Vec<u8>> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| (entry.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), fs::read(entry.path()).unwrap()))
        .collect()
}

fn assert_same(found: &BTreeMap<String, Vec<u8>>, expected: &BTreeMap<String, Vec<u8>>, what: &str) {
    assert_eq!(found.keys().collect::<Vec<_>>(), expected.keys().collect::<Vec<_>>(), "{what}");
    assert!(found == expected, "{what}: the content differs");
}

/// Waits for every row; the errors of the failed ones by name.
fn settle_all(l: &Live) -> BTreeMap<String, String> {
    let mut failed = BTreeMap::new();
    for row in app_db::list_transfers(&l.state.db_path).unwrap() {
        let row = l.settle(&row.id);
        if row.status != "completed" {
            failed.insert(row.name, row.error.unwrap_or_default());
        }
    }
    failed
}

fn left_out() -> BTreeMap<String, String> {
    LEFT_OUT.map(|(name, why)| (name.to_string(), why.to_string())).into()
}

#[test]
fn an_archive_of_a_server_folder_holds_all_its_files_and_says_what_is_left_out() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        *l.state.active_profile_id.lock().unwrap() = Some(l.profile_id.clone());
        let files = tree(&l);
        for kind in ["zip", "tar.gz", "7z"] {
            let name = format!("/{kind}.{kind}");
            let created = archive::create_archive(&l.state, ArchiveCreateRequest {
                source: "remote".into(),
                source_paths: vec!["/tree".into()],
                destination_source: "remote".into(),
                archive_path: name.clone(),
                overwrite: None,
                profile_id: None,
            });
            let mut skipped = created.data.unwrap_or_else(|| panic!("{engine} {kind}: {:?}", created.error)).skipped;
            skipped.sort();
            let mut expected: Vec<_> = LEFT_OUT.iter().map(|(name, why)| format!("/tree/{name}: {why}")).collect();
            expected.sort();
            assert_eq!(skipped, expected, "{engine} {kind}");
            let extracted = archive::extract_archive(&l.state, ArchiveExtractRequest { profile_id: None,
                source: "remote".into(),
                path: name,
                entries: vec![],
                destination_source: "remote".into(),
                destination: format!("/out-{kind}"),
                overwrite: None,
            });
            assert!(extracted.ok, "{engine} {kind}: {:?}", extracted.error);
            let out = l.server_root.join(format!("out-{kind}/tree"));
            assert_same(&files_in(&out), &files, &format!("{engine} {kind}"));
            // 7z keeps no empty folders.
            assert_eq!(out.join("empty").is_dir(), kind != "7z", "{engine} {kind}");
        }
        let fallbacks = l.state.russh_fallback_count.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(fallbacks, 0, "{engine}");
    }
}

#[test]
fn a_folder_download_goes_on_past_loops_dead_links_and_pipes() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        let files = tree(&l);
        let request = DownloadBatchRequest {
            remote_paths: vec!["/tree".into()],
            local_dir: l.local.to_string_lossy().into_owned(),
            conflict_policy: None,
            files_only: None,
            relative_paths: None,
        };
        let queued = super::enqueue_download_batch_for_profile(l.observer(), Arc::clone(&l.state), &l.profile_id, request);
        let scan = l.settle(&queued.data.unwrap()[0].id);
        assert_eq!(scan.status, "completed", "{engine}: {:?}", scan.error);
        assert_eq!(settle_all(&l), left_out(), "{engine}");
        assert_same(&files_in(&l.local.join("tree")), &files, engine);
    }
}

#[test]
fn a_folder_copy_goes_on_past_loops_dead_links_and_pipes() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    *l.state.active_profile_id.lock().unwrap() = Some(l.profile_id.clone());
    let files = tree(&l);
    let request = RemoteCopyRequest { remote_paths: vec!["/tree".into()], remote_dest_dir: "/copy".into() };
    let copied = super::enqueue_remote_copy(l.observer(), Arc::clone(&l.state), request);
    assert!(copied.ok, "{:?}", copied.error);
    assert_eq!(settle_all(&l), left_out());
    assert_same(&files_in(&l.server_root.join("copy/tree")), &files, "on one server");
    assert!(l.server_root.join("copy/tree/empty").is_dir());

    let other = super::round33_live_tests::second(&l, &[]);
    let request = RemoteRelayRequest { remote_paths: vec!["/tree".into()], remote_dest_dir: "/copy".into(), dest_profile_id: other.profile_id.clone() };
    let copied = super::queue::enqueue_remote_relay_for_profiles(l.observer(), Arc::clone(&l.state), &l.profile_id, request, None);
    assert!(copied.ok, "{:?}", copied.error);
    assert_eq!(settle_all(&l), left_out());
    assert_same(&files_in(&other.root.join("copy/tree")), &files, "to another server");
    assert!(other.root.join("copy/tree/empty").is_dir());
}

/// Each file loaded the whole queue again to look for itself: the time grew with the square of the number of files.
#[test]
fn a_copy_of_many_files_is_queued_at_once() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    *l.state.active_profile_id.lock().unwrap() = Some(l.profile_id.clone());
    l.state.default_transfer_settings.lock().unwrap().max_parallel_files = Some(1);
    fs::create_dir(l.server_root.join("many")).unwrap();
    for n in 0..2_000 {
        fs::write(l.server_root.join(format!("many/{n}")), b"x").unwrap();
    }
    let request = RemoteCopyRequest { remote_paths: vec!["/many".into()], remote_dest_dir: "/copy".into() };
    let start = std::time::Instant::now();
    let copied = super::enqueue_remote_copy(l.observer(), Arc::clone(&l.state), request);
    let took = start.elapsed();
    eprintln!("queued in {took:?}");
    super::bulk_action(l.observer(), Arc::clone(&l.state), "cancel", None);
    assert_eq!(copied.data.unwrap().len(), 2_000);
    assert!(took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn sync_leaves_pipes_alone() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        fs::write(l.server_root.join("a.fake-fifo"), b"").unwrap();
        fs::write(l.local.join("a.fake-fifo"), b"mine").unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let local = sync_plan::walk_local_sync(&l.local, &cancel, None).unwrap();
        for mode in [SyncPlanMode::LocalToRemote, SyncPlanMode::RemoteToLocal] {
            let (_, remote) = sync_plan::scan_remote(&l.state, &l.profile_id, "/", mode, false, &cancel, None).unwrap();
            let entries = sync_plan::plan_sync_entries(&local, &remote, mode, true);
            assert_eq!(entries.iter().map(|e| e.action_kind.as_str()).collect::<Vec<_>>(), ["Skipped"], "{engine} {mode:?}");
        }
    }
}
