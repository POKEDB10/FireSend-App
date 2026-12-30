//! Several selected items: "Download as ZIP" goes on past a folder it may not read and reads the folders ahead; a copy
//! on the server asks about all selected files at once.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::models::*;
use std::{fs, sync::Arc, time::{Duration, Instant}};

const TIMEOUT: Duration = Duration::from_secs(60);

fn queue_zip(l: &Live, remote: &[&str]) -> ApiResponse<TransferListItem> {
    let request = DownloadArchiveRequest {
        remote_paths: remote.iter().map(|path| path.to_string()).collect(),
        local_dir: l.local.to_string_lossy().into_owned(),
        archive_name: "all".into(),
    };
    super::enqueue_download_zip(l.observer(), Arc::clone(&l.state), request)
}

fn copy(l: &Live, remote_paths: Vec<String>, dest: &str) -> ApiResponse<Vec<TransferListItem>> {
    *l.state.active_profile_id.lock().unwrap() = Some(l.profile_id.clone());
    let request = RemoteCopyRequest { remote_paths, remote_dest_dir: dest.into() };
    super::enqueue_remote_copy(l.observer(), Arc::clone(&l.state), request)
}

#[test]
fn a_zip_of_several_items_goes_on_past_a_folder_it_may_not_read() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--fail-list-matching", "locked"], false, TIMEOUT);
        fs::create_dir(l.server_root.join("open")).unwrap();
        fs::create_dir(l.server_root.join("locked")).unwrap();
        fs::write(l.server_root.join("open/a.txt"), "a").unwrap();
        let queued = queue_zip(&l, &["/locked", "/open"]);
        let row = l.settle(&queued.data.unwrap_or_else(|| panic!("{engine}: {:?}", queued.error)).id);
        assert_eq!(row.status, "completed", "{engine}: {:?}", row.error);
        assert!(row.error.unwrap_or_default().contains("Folders that could not be read: /locked."), "{engine}");
        assert!(l.local.join("all.zip").exists(), "{engine}");

        let refused = queue_zip(&l, &["/locked"]).error.unwrap();
        assert!(refused.contains("could not be read: /locked"), "{engine}: {refused}");
        let refused = queue_zip(&l, &["/open", "/gone"]).error.unwrap();
        assert!(refused.starts_with("/gone: "), "{engine}: {refused}");
    }
}

/// The scan listed one folder after the other.
#[test]
fn a_zip_reads_the_folders_ahead() {
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "40"], false, TIMEOUT);
    for n in 0..100 {
        fs::create_dir_all(l.server_root.join(format!("tree/{}/{n}", n % 5))).unwrap();
    }
    let start = Instant::now();
    let queued = queue_zip(&l, &["/tree"]);
    let took = start.elapsed();
    eprintln!("MEASURE zip scan of 100 folders at 40 ms: {took:?}");
    let row = l.settle(&queued.data.unwrap_or_else(|| panic!("{:?}", queued.error)).id);
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert!(took < Duration::from_secs(5), "{took:?}");
}

/// Five questions, one after the other, and a folder-reading thread for each file.
#[test]
fn a_copy_of_many_selected_files_asks_about_them_at_once() {
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "40"], false, TIMEOUT);
    l.state.default_transfer_settings.lock().unwrap().max_parallel_files = Some(1);
    fs::create_dir(l.server_root.join("many")).unwrap();
    let files: Vec<String> = (0..200).map(|n| format!("/many/{n}")).collect();
    for file in &files {
        fs::write(l.server_root.join(&file[1..]), b"x").unwrap();
    }
    let start = Instant::now();
    let copied = copy(&l, files, "/copy");
    let took = start.elapsed();
    super::bulk_action(l.observer(), Arc::clone(&l.state), "cancel", None);
    eprintln!("MEASURE copy of 200 selected files queued at 40 ms: {took:?}");
    let copied = copied.data.unwrap();
    assert_eq!(copied.len(), 200);
    assert!(copied.iter().all(|item| item.size == 1 && item.batch_id.is_none()));
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[test]
fn a_copy_never_goes_onto_or_into_what_is_copied() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        fs::create_dir_all(l.server_root.join("dir/sub")).unwrap();
        fs::write(l.server_root.join("dir/a.txt"), "a").unwrap();
        crate::mcp::security::tests::make_dir_link(&l.server_root.join("alias"), &l.server_root.join("dir"));
        for (sources, dest) in [
            (vec!["/dir/a.txt"], "/dir"),
            (vec!["/dir/a.txt"], "/alias"),
            (vec!["/alias/a.txt"], "/dir"),
            (vec!["/dir/a.txt", "/dir/sub"], "/dir/sub"),
            (vec!["/alias"], "/dir/sub"),
        ] {
            let refused = copy(&l, sources.iter().map(|path| path.to_string()).collect(), dest);
            assert!(refused.error.unwrap_or_default().contains("outside"), "{engine}: {sources:?} to {dest}");
        }
        assert!(copy(&l, vec!["/dir/a.txt".into()], "/dir/sub").ok, "{engine}");
    }
}
