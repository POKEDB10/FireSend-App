use super::stall_watchdog::tests::live::{live, pinned};
use crate::{delete_engine, models::*, viewer};
use std::{
    fs,
    sync::Arc,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(30);

/// Each selected file cost two round trips on one of three workers: 3,000 files at 20 ms were 40 s.
#[test]
fn many_selected_files_are_deleted_together() {
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "20"], false, TIMEOUT);
    const FILES: usize = 1500;
    let mut roots = Vec::new();
    for n in 0..FILES {
        fs::write(l.server_root.join(format!("f{n}")), b"x").unwrap();
        roots.push(format!("/f{n}"));
    }
    fs::create_dir_all(l.server_root.join("folder/deep")).unwrap();
    fs::write(l.server_root.join("folder/deep/g"), b"x").unwrap();
    fs::write(l.server_root.join("kept"), b"x").unwrap();
    roots.push("/folder".into());
    roots.push("/not-there".into());
    let started = Instant::now();
    let status = delete_engine::run_delete_job_sync(Arc::clone(&l.state), &l.profile_id, roots).unwrap();
    let took = started.elapsed();
    assert_eq!((status.status.as_str(), status.deleted_files, status.deleted_dirs), ("completed", FILES as u64 + 1, 2));
    assert_eq!(status.root_count, FILES as u64 + 2);
    let left: Vec<_> = fs::read_dir(&l.server_root).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(left, ["kept"]);
    assert!(took < Duration::from_secs(8), "{FILES} files took {took:?}");
}

/// Saving a linked file (nginx "sites-enabled") put a normal file in the link's place and left the real file as it was.
#[cfg(unix)]
#[test]
fn a_saved_link_stays_a_link() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    super::round52_live_tests::connect(&l);
    fs::create_dir(l.server_root.join("available")).unwrap();
    fs::create_dir(l.server_root.join("enabled")).unwrap();
    fs::write(l.server_root.join("available/site"), b"old").unwrap();
    std::os::unix::fs::symlink("../available/site", l.server_root.join("enabled/site")).unwrap();
    std::os::unix::fs::symlink("nowhere", l.server_root.join("enabled/broken")).unwrap();
    let save = |path: &str| {
        let request: ViewerSaveRequest =
            serde_json::from_value(serde_json::json!({ "source": "remote", "path": path, "content": "new", "profileId": l.profile_id })).unwrap();
        viewer::save(&l.state, request)
    };
    let saved = save("/enabled/site");
    assert!(saved.ok, "{:?}", saved.error);
    assert_eq!(saved.data.unwrap()["path"], "/enabled/site");
    assert!(l.server_root.join("enabled/site").symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(fs::read(l.server_root.join("available/site")).unwrap(), b"new");
    assert!(!save("/enabled/broken").ok);
    assert!(l.server_root.join("enabled/broken").symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(fs::read_dir(l.server_root.join("available")).unwrap().count(), 1, "no temp file is left");
}

/// Same for a file on this PC.
#[cfg(unix)]
#[test]
fn a_saved_local_link_stays_a_link() {
    let l = live(&[], false, TIMEOUT);
    fs::write(l.local.join("real"), b"old").unwrap();
    let link = l.local.join("link");
    std::os::unix::fs::symlink("real", &link).unwrap();
    let request: ViewerSaveRequest =
        serde_json::from_value(serde_json::json!({ "source": "local", "path": link.to_str().unwrap(), "content": "new" })).unwrap();
    let saved = viewer::save(&l.state, request);
    assert!(saved.ok, "{:?}", saved.error);
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(fs::read(l.local.join("real")).unwrap(), b"new");
}

/// Closing the window ended the app in the middle of a server delete; one left over from a crash counted for ever.
#[test]
fn a_running_delete_is_background_work_and_an_old_one_is_not() {
    let dir = crate::test_dir::tempdir().unwrap();
    let mut state = crate::mcp::create_headless_app_state(dir.path().join("work.sqlite"));
    Arc::get_mut(&mut state).unwrap().started_at = 1_000;
    let mut job: DeleteJobStatus = serde_json::from_value(serde_json::json!({
        "id": "j", "profileId": "p", "status": "deleting", "rootPaths": ["/a"], "rootCount": 1, "totalItems": 0, "discoveredFiles": 0,
        "discoveredDirs": 0, "deletedFiles": 0, "deletedDirs": 0, "failedItems": 0, "startedAt": 2_000, "updatedAt": 2_000
    }))
    .unwrap();
    let mut works = |status: &str, id: &str, started_at: i64| {
        (job.status, job.id, job.started_at) = (status.into(), id.into(), started_at);
        crate::app_db::upsert_delete_job(&state.db_path, &job).unwrap();
        super::lifecycle::has_background_work(&state)
    };
    assert!(!works("deleting", "crashed", 500));
    assert!(works("deleting", "j", 2_000));
    assert!(!works("completed", "j", 2_000));
}

/// Every way to replace a server file reset its permissions to those of a new file: a private one could then be read by
/// everyone, a script could not be run any more.
#[cfg(unix)]
#[test]
fn a_replaced_server_file_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let put = |path: &std::path::Path, mode: u32| {
        fs::write(path, b"old").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let is_new = |path: &std::path::Path, mode: u32, how: &str| {
        assert_ne!(fs::read(path).unwrap(), b"old", "{how}: not replaced");
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, mode, "{how}");
    };
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        let target = l.server_root.join("f.bin");
        fs::write(l.local.join("f.bin"), vec![7u8; 300_000]).unwrap();
        for mode in [0o600, 0o755, 0o444] {
            put(&target, mode);
            let row = l.settle(&l.start("up"));
            assert_eq!(row.status, "completed", "{engine}: {:?}", row.error);
            is_new(&target, mode, &format!("{engine} upload"));
        }
        let other = super::round33_live_tests::second(&l, &[]);
        put(&other.root.join("f.bin"), 0o600);
        let row = super::round33_live_tests::relay(&l, &other.profile_id, "/", None);
        assert_eq!(row.status, "completed", "{engine}: {:?}", row.error);
        is_new(&other.root.join("f.bin"), 0o600, &format!("{engine} copy"));
    }
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    let (local, target) = (l.local.join("small"), l.server_root.join("small"));
    fs::write(&local, b"new").unwrap();
    put(&target, 0o600);
    crate::auto_sync::fast_put_small(&l.state, &l.profile_id, local.to_str().unwrap(), "/small").unwrap();
    is_new(&target, 0o600, "watched folder");
}

/// Somebody else on the server opens every new file that everyone may read, and keeps it open: what replaces a private
/// file must never be in one of those. Small files are opened before the old permissions are known.
#[cfg(unix)]
#[test]
fn nobody_can_read_along_while_a_private_file_is_replaced() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "40"], false, TIMEOUT);
    let target = l.server_root.join("f.bin");
    fs::write(l.local.join("f.bin"), b"secret").unwrap();
    for (mode, seen) in [(0o600, false), (0o644, true)] {
        fs::write(&target, b"old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(mode)).unwrap();
        let (end, root) = (Arc::new(AtomicBool::new(false)), l.server_root.clone());
        let spy = std::thread::spawn({
            let end = Arc::clone(&end);
            move || {
                let mut open = std::collections::HashMap::new();
                while !end.load(Ordering::SeqCst) {
                    for entry in fs::read_dir(&root).unwrap().flatten().filter(|entry| entry.file_name() != "f.bin") {
                        let Ok(file) = fs::File::open(entry.path()) else { continue };
                        let about = file.metadata().unwrap();
                        if about.permissions().mode() & 0o044 != 0 {
                            open.entry(std::os::unix::fs::MetadataExt::ino(&about)).or_insert(file);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                open.into_values().any(|file| file.metadata().unwrap().len() > 0)
            }
        });
        let row = l.settle(&l.start("up"));
        end.store(true, Ordering::SeqCst);
        assert_eq!(row.status, "completed", "{:?}", row.error);
        assert_eq!(fs::read(&target).unwrap(), b"secret");
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, mode);
        assert_eq!(spy.join().unwrap(), seen, "{mode:o}");
    }
}

/// Files that wait for their turn under a low speed limit were taken for stalled ones: reset, retried, at last failed.
#[test]
fn a_wait_for_the_speed_limit_is_no_stall() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(1));
        {
            let mut settings = l.state.default_transfer_settings.lock().unwrap();
            settings.upload_bandwidth_limit_kbps = Some(128);
            settings.download_bandwidth_limit_kbps = Some(128);
            settings.max_parallel_files = Some(6);
        }
        const SIZE: usize = 256 * 1024;
        let mut items = Vec::new();
        for n in 0..3 {
            fs::write(l.server_root.join(format!("d{n}")), vec![1u8; SIZE]).unwrap();
            fs::write(l.local.join(format!("u{n}")), vec![2u8; SIZE]).unwrap();
            items.push(l.other("down", &format!("d{n}"), Some(l.local.join(format!("d{n}"))), format!("/d{n}"), None, SIZE as u64));
            items.push(l.other("up", &format!("u{n}"), Some(l.local.join(format!("u{n}"))), format!("/u{n}"), None, SIZE as u64));
        }
        crate::app_db::upsert_transfers_batch(&l.state.db_path, &l.profile_id, &items).unwrap();
        super::maybe_start_next(l.observer(), Arc::clone(&l.state));
        for item in &items {
            let row = l.settle(&item.id);
            assert_eq!((row.status.as_str(), l.errors(&item.id)), ("completed", vec![]), "{engine} {}", item.name);
        }
    }
}

/// Cancel took effect only when the wait for the speed limit was over.
#[test]
fn cancel_does_not_wait_for_the_speed_limit() {
    for (engine, direction) in [("russh", "up"), ("russh", "down"), ("ssh2", "up"), ("ssh2", "down")] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        {
            let mut settings = l.state.default_transfer_settings.lock().unwrap();
            settings.upload_bandwidth_limit_kbps = Some(8);
            settings.download_bandwidth_limit_kbps = Some(8);
        }
        l.put(direction, &super::stall_watchdog::tests::live::content());
        let id = l.start(direction);
        // Past connecting and in the wait for the first block (32 KiB at 8 KB/s take 4 s).
        let started = Instant::now();
        while !l.events(&id).iter().any(|(_, item)| item.status == "running") {
            assert!(started.elapsed() < Duration::from_secs(20), "{engine} {direction}: not started");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(1500));
        let asked = Instant::now();
        assert!(super::cancel(&l.observer, &l.state, &TransferCommandRequest { transfer_id: id.clone() }).ok);
        assert_eq!(l.settle(&id).status, "cancelled", "{engine} {direction}");
        assert!(asked.elapsed() < Duration::from_secs(3), "{engine} {direction}: {:?}", asked.elapsed());
    }
}
