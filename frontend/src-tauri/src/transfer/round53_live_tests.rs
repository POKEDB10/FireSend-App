//! A backslash in a server name is part of the name: never another path.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::app_db;
use crate::models::{DownloadBatchRequest, UploadRequest};
use std::fs;
use std::time::Duration;

fn download(l: &Live, paths: &[&str]) -> Vec<crate::models::TransferListItem> {
    let request = DownloadBatchRequest {
        remote_paths: paths.iter().map(|p| p.to_string()).collect(),
        local_dir: l.local.to_string_lossy().into_owned(),
        conflict_policy: Some("overwrite".into()),
        files_only: None,
        relative_paths: None,
    };
    let result = super::enqueue_download_batch_for_profile(l.observer(), l.state.clone(), &l.profile_id, request);
    assert!(result.ok, "{:?}", result.error);
    result.data.unwrap().iter().map(|item| l.settle(&item.id)).collect()
}

fn upload(l: &Live, name: &str, remote_dir: &str) -> crate::models::ApiResponse<Vec<crate::models::TransferListItem>> {
    let request = UploadRequest {
        local_paths: vec![l.local.join(name).to_string_lossy().into_owned()],
        remote_dir: remote_dir.into(),
        conflict_policy: Some("overwrite".into()),
        relative_paths: None,
    };
    super::enqueue_uploads_for_profile(l.observer(), l.state.clone(), &l.profile_id, request)
}

#[cfg(windows)]
#[test]
fn a_backslash_name_never_transfers_another_file() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        fs::create_dir(l.server_root.join("a")).unwrap();
        fs::write(l.server_root.join("a/b.txt"), b"another file").unwrap();
        fs::write(l.server_root.join("fine.txt"), b"fine").unwrap();

        let done = download(&l, &["/a\\b.txt", "/fine.txt"]);
        let refused = done.iter().find(|i| i.remote_path == "/a\\b.txt").expect("the refused item keeps its name");
        assert_eq!(refused.status, "permanently_failed", "{engine}");
        assert!(refused.error.as_deref().unwrap().contains("backslash"), "{engine}: {:?}", refused.error);
        assert_eq!(fs::read(l.local.join("fine.txt")).unwrap(), b"fine", "{engine}: the rest goes on");

        // The same row started again.
        let id = l.start_item(refused.clone());
        assert_eq!(l.settle(&id).status, "permanently_failed", "{engine}");
        assert!(!l.local.join("b.txt").exists(), "{engine}: the other file was fetched");

        fs::write(l.local.join("up.txt"), b"up").unwrap();
        let result = upload(&l, "up.txt", "/a\\sub");
        assert!(!result.ok && result.error.unwrap().contains("backslash"), "{engine}");
        assert!(!l.server_root.join("a/sub").exists(), "{engine}");
        assert_eq!(app_db::list_transfers(&l.state.db_path).unwrap().len(), 2, "{engine}: no upload was queued");
    }
}

#[cfg(not(windows))]
#[test]
fn a_backslash_name_goes_both_ways_as_itself() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        fs::create_dir(l.server_root.join("a")).unwrap();
        fs::write(l.server_root.join("a/b.txt"), b"another file").unwrap();
        fs::write(l.server_root.join("a\\b.txt"), b"with a backslash").unwrap();
        fs::create_dir(l.server_root.join("d\\ir")).unwrap();
        fs::write(l.server_root.join("d\\ir/in\\side"), b"inside").unwrap();

        for item in download(&l, &["/a\\b.txt", "/d\\ir"]) {
            assert_eq!(item.status, "completed", "{engine}: {} {:?}", item.name, item.error);
        }
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !l.local.join("d\\ir/in\\side").exists() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(fs::read(l.local.join("a\\b.txt")).unwrap(), b"with a backslash", "{engine}");
        assert_eq!(fs::read(l.local.join("d\\ir/in\\side")).unwrap(), b"inside", "{engine}");

        fs::write(l.local.join("a\\b.txt"), b"sent back").unwrap();
        for item in upload(&l, "a\\b.txt", "/").data.unwrap() {
            let done = l.settle(&item.id);
            assert_eq!(done.status, "completed", "{engine}: {:?}", done.error);
        }
        assert_eq!(fs::read(l.server_root.join("a\\b.txt")).unwrap(), b"sent back", "{engine}");
        assert_eq!(fs::read(l.server_root.join("a/b.txt")).unwrap(), b"another file", "{engine}");
    }
}

/// Folder scans up to round 52 stored the path as the ssh2 library joins it on Windows; those rows must still run.
#[cfg(windows)]
#[test]
fn unfinished_downloads_of_the_old_version_get_the_servers_path_back() {
    let dir = crate::test_dir::tempdir().unwrap();
    let db = dir.path().join("old.sqlite");
    app_db::init(&db).unwrap();
    for status in ["queued", "paused", "running", "permanently_failed"] {
        let item = super::queue_item(status.into(), "p".into(), "file".into(), "down", None, "/folder\\sub\\file".into(),
            None, None, None, None, None, None, 1, 0, status);
        app_db::upsert_transfer(&db, "p", &item, None, None).unwrap();
    }
    app_db::recover_interrupted_transfers(&db).unwrap();
    let path = |id: &str| app_db::get_transfer(&db, id).unwrap().unwrap().remote_path;
    for status in ["queued", "paused", "running"] {
        assert_eq!(path(status), "/folder/sub/file", "{status}");
    }
    assert_eq!(path("permanently_failed"), "/folder\\sub\\file", "refused for its real name: it keeps it");
}
