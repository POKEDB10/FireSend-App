//! A folder's scan: one entry that cannot be sent costs only itself and is named, and the server is asked about all
//! entries of a folder at once, not one by one.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::models::*;
use std::{collections::BTreeMap, fs, path::Path, sync::Arc, time::Duration};

fn upload(l: &Live, folder: &Path, policy: Option<&str>) -> TransferListItem {
    let request = UploadRequest {
        local_paths: vec![folder.to_string_lossy().into_owned()],
        remote_dir: "/".into(),
        conflict_policy: policy.map(str::to_string),
        relative_paths: None,
    };
    let queued = super::enqueue_uploads_for_profile(l.observer(), Arc::clone(&l.state), &l.profile_id, request);
    l.settle(&queued.data.unwrap()[0].id)
}

fn rows(l: &Live) -> BTreeMap<String, (String, Option<String>)> {
    let rows = crate::app_db::list_transfers(&l.state.db_path).unwrap();
    rows.into_iter().filter(|row| !super::is_lazy_marker(row)).map(|row| l.settle(&row.id)).map(|row| (row.name, (row.status, row.error))).collect()
}

use crate::mcp::security::tests::make_dir_link as link;

#[test]
fn a_folder_upload_goes_on_past_what_it_cannot_send_and_names_it() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        let tree = l.local.join("tree");
        for (file, text) in [("a.txt", "new a"), ("blocked/x.txt", "x"), ("sub/b.txt", "new b"), ("sub/deep/c.txt", "c"), ("z.txt", "z")] {
            let path = tree.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fs::create_dir(tree.join("empty")).unwrap();
        link(&tree.join("sub").join("loop"), &tree);
        // On the server: a file where a folder should go, and two files that are to stay.
        fs::create_dir_all(l.server_root.join("tree/sub")).unwrap();
        for (file, text) in [("blocked", "a file"), ("a.txt", "old a"), ("sub/b.txt", "old b")] {
            fs::write(l.server_root.join("tree").join(file), text).unwrap();
        }

        let scan = upload(&l, &tree, Some("skip"));
        assert_eq!(scan.status, "completed", "{engine}: {:?}", scan.error);
        assert_eq!(scan.error.as_deref(), Some("1 entry was not uploaded: tree/sub/loop (link)"), "{engine}");
        let mut found = rows(&l);
        let (status, error) = found.remove("blocked").expect("a row for the folder that could not be made");
        assert_eq!(status, "permanently_failed", "{engine}");
        assert!(error.as_deref().is_some_and(|e| e.starts_with("Could not create the folder on the server")), "{engine}: {error:?}");
        assert_eq!(found.into_iter().map(|(name, (status, _))| (name, status)).collect::<Vec<_>>(),
            ["empty", "sub/deep/c.txt", "z.txt"].map(|name| (name.to_string(), "completed".to_string())), "{engine}");
        let on_server = |file: &str| fs::read_to_string(l.server_root.join("tree").join(file)).unwrap();
        assert_eq!(["blocked", "a.txt", "sub/b.txt", "sub/deep/c.txt", "z.txt"].map(on_server), ["a file", "old a", "old b", "c", "z"], "{engine}");
        assert!(l.server_root.join("tree/empty").is_dir(), "{engine}");
    }
}

/// Every folder and, with "skip" or "rename", every file cost its own round trip: a folder already on the server took
/// (files + folders) x the delay before the last file was even queued.
#[test]
fn a_folder_upload_asks_about_a_whole_folder_at_once() {
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "40"], false, Duration::from_secs(60));
    let tree = l.local.join("tree");
    for n in 0..60 {
        fs::create_dir_all(tree.join(format!("d{n}"))).unwrap();
        fs::write(tree.join(format!("{n}.txt")), "new").unwrap();
        fs::create_dir_all(l.server_root.join(format!("tree/d{n}"))).unwrap();
        fs::write(l.server_root.join(format!("tree/{n}.txt")), "old").unwrap();
    }
    let start = std::time::Instant::now();
    let scan = upload(&l, &tree, Some("skip"));
    let took = start.elapsed();
    eprintln!("scanned in {took:?}");
    assert_eq!(scan.status, "completed", "{:?}", scan.error);
    assert!(rows(&l).keys().all(|name| name.starts_with('d')), "only the empty folders have rows");
    assert!(took < Duration::from_secs(5), "{took:?}: 120 entries one by one take about 7 s");
}

/// One folder that may not be read ended the whole download or copy.
#[test]
fn a_folder_download_and_a_copy_go_on_past_a_folder_they_may_not_read() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--fail-list-matching", "locked"], false, Duration::from_secs(30));
        *l.state.active_profile_id.lock().unwrap() = Some(l.profile_id.clone());
        for file in ["a.txt", "locked/secret.txt", "sub/b.txt", "sub/deep/c.txt", "z.txt"] {
            let path = l.server_root.join("tree").join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, file).unwrap();
        }
        let check = |what: &str, root: &Path| {
            let mut found = rows(&l);
            let (status, error) = found.remove("locked").unwrap_or_else(|| panic!("{engine} {what}: no row for the folder"));
            assert_eq!(status, "permanently_failed", "{engine} {what}");
            assert!(error.as_deref().is_some_and(|e| e.starts_with("Cannot list this folder: ")), "{engine} {what}: {error:?}");
            for file in ["a.txt", "sub/b.txt", "sub/deep/c.txt", "z.txt"] {
                assert_eq!(found.remove(file).map(|row| row.0).as_deref(), Some("completed"), "{engine} {what} {file}");
                assert_eq!(fs::read_to_string(root.join(file)).unwrap(), file, "{engine} {what}");
            }
            assert!(found.is_empty(), "{engine} {what}: {found:?}");
        };
        let scan = download(&l, "/tree");
        assert_eq!(scan.status, "completed", "{engine}: {:?}", scan.error);
        check("download", &l.local.join("tree"));

        crate::app_db::open(&l.state.db_path).unwrap().execute("DELETE FROM transfer_queue", []).unwrap();
        let request = RemoteCopyRequest { remote_paths: vec!["/tree".into()], remote_dest_dir: "/copy".into() };
        let copied = super::enqueue_remote_copy(l.observer(), Arc::clone(&l.state), request);
        assert!(copied.ok, "{engine}: {:?}", copied.error);
        check("copy", &l.server_root.join("copy/tree"));
    }
}

fn download(l: &Live, remote: &str) -> TransferListItem {
    let request = DownloadBatchRequest {
        remote_paths: vec![remote.into()],
        local_dir: l.local.to_string_lossy().into_owned(),
        conflict_policy: None,
        files_only: None,
        relative_paths: None,
    };
    let queued = super::enqueue_download_batch_for_profile(l.observer(), Arc::clone(&l.state), &l.profile_id, request);
    l.settle(&queued.data.unwrap()[0].id)
}

/// Each folder costs about four round trips; one after the other, 100 folders at 40 ms took 16 s before the last file was queued.
#[test]
fn a_folder_download_reads_the_folders_ahead() {
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "40"], false, Duration::from_secs(60));
    for n in 0..100 {
        fs::create_dir_all(l.server_root.join(format!("tree/{}/{n}", n % 5))).unwrap();
    }
    let scan = download(&l, "/tree");
    assert_eq!(scan.status, "completed", "{:?}", scan.error);
    eprintln!("scanned in {:?} ms", scan.duration_ms);
    assert_eq!(rows(&l).len(), 100, "one row for each empty folder");
    assert!(l.local.join("tree/4/99").is_dir());
    assert!(scan.duration_ms.unwrap() < 5_000, "{:?} ms", scan.duration_ms);
}

/// Measures the scan of a folder download: many folders with few files.
#[test]
#[ignore = "measurement"]
fn measure_folder_download_scan() {
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "20"], false, Duration::from_secs(60));
    for n in 0..150 {
        let dir = l.server_root.join(format!("tree/{}/{n}", n % 10));
        fs::create_dir_all(&dir).unwrap();
        for file in 0..3 {
            fs::write(dir.join(format!("{file}.txt")), "text").unwrap();
        }
    }
    let start = std::time::Instant::now();
    let scan = download(&l, "/tree");
    let all = start.elapsed();
    let done = rows(&l).values().filter(|(status, _)| status == "completed").count();
    eprintln!("MEASURE scan {:?} ms, all settled {all:?} then {:?}, {done} files", scan.duration_ms, start.elapsed());
}
