//! "Download as ZIP" reads several files at once and goes on past one it may not read; a server name that is no UTF-8
//! is listed, downloaded, renamed and deleted like any other, and the older engine says so instead of panicking.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::{app_db, delete_engine, models::*, ssh, sync_plan};
use std::{collections::BTreeMap, fs, io::Read, path::Path, sync::{atomic::AtomicBool, Arc}, time::{Duration, Instant}};

const TIMEOUT: Duration = Duration::from_secs(30);

fn zip(l: &Live, remote: &str) -> TransferListItem {
    let request = DownloadArchiveRequest {
        remote_paths: vec![remote.into()],
        local_dir: l.local.to_string_lossy().into_owned(),
        archive_name: "all".into(),
    };
    let queued = super::enqueue_download_zip(l.observer(), Arc::clone(&l.state), request);
    l.settle(&queued.data.unwrap_or_else(|| panic!("{:?}", queued.error)).id)
}

/// The files of an archive; a folder has no content.
fn unpacked(path: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut archive = zip2::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    (0..archive.len())
        .map(|i| {
            let mut entry = archive.by_index(i).unwrap();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();
            (entry.name().unwrap().into_owned(), (!entry.is_dir()).then_some(data))
        })
        .collect()
}

/// One file or folder that may not be read failed the whole archive, after every retry.
#[test]
fn a_zip_goes_on_past_what_it_may_not_read() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--fail-open-matching", "secret", "--fail-list-matching", "locked"], false, TIMEOUT);
        let mut expected = BTreeMap::from([("tree/".to_string(), None), ("tree/sub/".into(), None)]);
        fs::create_dir_all(l.server_root.join("tree/sub")).unwrap();
        fs::create_dir_all(l.server_root.join("tree/locked")).unwrap();
        fs::write(l.server_root.join("tree/locked/x"), "x").unwrap();
        fs::write(l.server_root.join("tree/3-secret.txt"), "not for you").unwrap();
        for (n, size) in [0, 1, 70_000, 3 * 1024 * 1024 + 7, 262_144, 5, 6, 40_000].into_iter().enumerate() {
            let name = format!("tree/{}{n}.bin", ["", "sub/"][n % 2]);
            let data: Vec<u8> = (0..size).map(|i: usize| (i * 31 + n + i / 4096) as u8).collect();
            fs::write(l.server_root.join(&name), &data).unwrap();
            expected.insert(name, Some(data));
        }
        let row = zip(&l, "/tree");
        assert_eq!(row.status, "completed", "{engine}: {:?}", row.error);
        let warning = row.error.unwrap_or_default();
        assert!(warning.contains("Folders that could not be read: /tree/locked."), "{engine}: {warning}");
        assert!(warning.contains("Files that could not be read are not in the archive: /tree/3-secret.txt."), "{engine}: {warning}");
        let found = unpacked(&l.local.join("all.zip"));
        assert_eq!(found.keys().collect::<Vec<_>>(), expected.keys().collect::<Vec<_>>(), "{engine}");
        assert!(found == expected, "{engine}: the content differs");
        let bytes: usize = expected.values().flatten().map(Vec::len).sum();
        assert_eq!(l.events(&row.id).iter().rev().find(|(_, item)| item.status == "running").unwrap().1.size, bytes as u64, "{engine}");
        fs::remove_file(l.local.join("all.zip")).unwrap();

        let row = zip(&l, "/tree/3-secret.txt");
        assert_eq!(row.status, "permanently_failed", "{engine}: an archive with nothing in it is no success");
        assert!(!l.local.join("all.zip").exists(), "{engine}");
    }
}

/// Every file took about five round trips, one file after the other.
#[test]
fn a_zip_reads_several_files_at_once() {
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "20"], false, Duration::from_secs(60));
    fs::create_dir(l.server_root.join("tree")).unwrap();
    for n in 0..150 {
        fs::write(l.server_root.join(format!("tree/{n}.txt")), format!("text {n}")).unwrap();
    }
    let start = Instant::now();
    let row = zip(&l, "/tree");
    let took = start.elapsed();
    eprintln!("MEASURE 150 files: {took:?}");
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert_eq!(unpacked(&l.local.join("all.zip")).len(), 151);
    assert!(took < Duration::from_secs(10), "{took:?}");
}

/// Measures one large file with and without a delay.
#[test]
#[ignore = "measurement"]
fn measure_zip_of_a_large_file() {
    let _pin = pinned("russh");
    for latency in ["0", "20"] {
        let l = live(&["--latency-ms", latency], false, Duration::from_secs(60));
        fs::write(l.server_root.join("big.bin"), vec![7_u8; 64 * 1024 * 1024]).unwrap();
        let start = Instant::now();
        let row = zip(&l, "/big.bin");
        eprintln!("MEASURE 64 MiB at {latency} ms: {:?} {}", start.elapsed(), row.status);
    }
}

/// A name in an old encoding (here three bytes that are no UTF-8): "b", ED B2 80, "x".
fn old_name() -> std::ffi::OsString {
    #[cfg(windows)]
    {
        std::os::windows::ffi::OsStringExt::from_wide(&[u16::from(b'b'), 0xDC80, u16::from(b'x')])
    }
    #[cfg(unix)]
    {
        std::os::unix::ffi::OsStringExt::from_vec(b"b\xED\xB2\x80x".to_vec())
    }
}

/// One such name made the folder unreadable, on Windows with a panic that left the connection unusable or the
/// transfer "running" for ever.
#[test]
fn a_name_that_is_no_utf8_does_not_cost_the_folder() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    super::round52_live_tests::connect(&l);
    let tree = l.server_root.join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("a.txt"), "a").unwrap();
    fs::write(tree.join("sub").join(old_name()), "old").unwrap();

    let listed = ssh::remote_list(&l.state, "/tree/sub");
    let entry = listed.data.unwrap_or_else(|| panic!("{:?}", listed.error)).list.remove(0);
    assert_eq!(l.state.russh_fallback_count.load(std::sync::atomic::Ordering::SeqCst), 0);

    let request = DownloadBatchRequest {
        remote_paths: vec!["/tree".into()],
        local_dir: l.local.to_string_lossy().into_owned(),
        conflict_policy: None,
        files_only: None,
        relative_paths: None,
    };
    let queued = super::enqueue_download_batch_for_profile(l.observer(), Arc::clone(&l.state), &l.profile_id, request);
    l.settle(&queued.data.unwrap()[0].id);
    for row in app_db::list_transfers(&l.state.db_path).unwrap() {
        let row = l.settle(&row.id);
        assert_eq!(row.status, "completed", "{}: {:?}", row.name, row.error);
    }
    assert_eq!(fs::read_to_string(l.local.join("tree/a.txt")).unwrap(), "a");
    assert_eq!(fs::read_to_string(l.local.join("tree/sub/b\u{ED}\u{B2}_x")).unwrap(), "old", "read as Latin-1");

    let scanned = sync_plan::walk_remote_sync(&l.state, &l.profile_id, "/tree", &AtomicBool::new(false), None).unwrap();
    let blocked: Vec<_> = scanned.iter().filter(|item| item.unreadable.is_some()).collect();
    assert_eq!((scanned.len(), blocked.len()), (3, 1), "sync leaves it alone on both sides: {scanned:?}");

    let renamed = ssh::remote_rename(&l.state, "/tree/sub", &entry.name, "new.txt");
    assert!(renamed.ok, "{:?}", renamed.error);
    assert_eq!(fs::read_to_string(tree.join("sub/new.txt")).unwrap(), "old");
    fs::write(tree.join("sub").join(old_name()), "old").unwrap();
    let deleted = delete_engine::run_delete_job_sync(Arc::clone(&l.state), &l.profile_id, vec!["/tree".into()]).unwrap();
    assert_eq!(deleted.status, "completed", "{:?}", deleted.errors);
    assert!(!tree.exists());
}

/// The same on the older engine, which cannot read such a folder on Windows.
#[test]
fn the_older_engine_survives_a_name_that_is_no_utf8() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, TIMEOUT);
    super::round52_live_tests::connect(&l);
    let tree = l.server_root.join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("a.txt"), "a").unwrap();
    fs::write(tree.join("sub").join(old_name()), "old").unwrap();
    let listed = ssh::remote_list(&l.state, "/tree/sub");
    assert_eq!(listed.ok, cfg!(unix), "{:?}", listed.error);
    let next = ssh::remote_list(&l.state, "/tree");
    assert!(next.ok, "the connection still works: {:?}", next.error);
    let deleted = delete_engine::run_delete_job_sync(Arc::clone(&l.state), &l.profile_id, vec!["/tree/sub".into()]).unwrap();
    assert_eq!(deleted.failed_items > 0, tree.join("sub").exists(), "{:?}", deleted.errors);

    let request = DownloadBatchRequest {
        remote_paths: vec!["/tree".into()],
        local_dir: l.local.to_string_lossy().into_owned(),
        conflict_policy: None,
        files_only: None,
        relative_paths: None,
    };
    let queued = super::enqueue_download_batch_for_profile(l.observer(), Arc::clone(&l.state), &l.profile_id, request);
    let scan = l.settle(&queued.data.unwrap()[0].id);
    assert_eq!(scan.status, "completed", "{:?}", scan.error);
    for row in app_db::list_transfers(&l.state.db_path).unwrap() {
        l.settle(&row.id);
    }
    assert_eq!(fs::read_to_string(l.local.join("tree/a.txt")).unwrap(), "a", "the rest of the folder is there");
}

use super::round33_live_tests::{http_source, start_url, Source};

/// curl refused one of its own options, and what it said about that hid its end: every fetch on the server waited
/// for the data timeout (two minutes) and then came through this PC.
#[test]
fn the_server_fetches_an_address_with_its_curl() {
    if std::process::Command::new("curl").arg("--version").output().is_err() {
        return eprintln!("skipped: no curl here");
    }
    let _pin = pinned("russh");
    let l = live(&["--fake-url-tool", "real"], true, TIMEOUT);
    let data = Arc::new(vec![5_u8; 300_000]);
    let (url, _) = http_source(Arc::clone(&data), Source::OnlyCurl);
    let start = Instant::now();
    let row = l.settle(&start_url(&l, &l.profile_id, "/u.bin", &url));
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    assert!(fs::read(l.server_root.join("u.bin")).unwrap() == *data);
    assert_eq!(fs::read_dir(&l.server_root).unwrap().count(), 1, "no temp left");

    // The page of an error is not the file, and the file that is there stays.
    let (url, _) = http_source(data, Source::NotFound);
    fs::write(l.server_root.join("u.bin"), "mine").unwrap();
    let row = l.settle(&start_url(&l, &l.profile_id, "/u.bin", &url));
    assert_eq!(row.status, "permanently_failed");
    assert!(row.error.as_deref().is_some_and(|e| e.contains("404")), "{:?}", row.error);
    assert_eq!(fs::read_to_string(l.server_root.join("u.bin")).unwrap(), "mine");
}

/// Through this PC it went in pieces of 64 KiB, each waiting for its answer, and without any speed limit.
#[test]
fn an_address_streamed_through_this_pc_is_quick_and_keeps_the_limit() {
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "20"], false, TIMEOUT);
    let data: Arc<Vec<u8>> = Arc::new((0..16 * 1024 * 1024 + 5).map(|i: usize| (i * 7 + i / 4096) as u8).collect());
    let (url, _) = http_source(Arc::clone(&data), Source::Full);
    let start = Instant::now();
    let row = l.settle(&start_url(&l, &l.profile_id, "/u.bin", &url));
    let took = start.elapsed();
    eprintln!("MEASURE address, 16 MiB at 20 ms: {took:?}");
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert!(fs::read(l.server_root.join("u.bin")).unwrap() == *data);
    assert!(took < Duration::from_secs(4), "{took:?}: 257 pieces one by one take over 5 s");

    app_db::open(&l.state.db_path).unwrap()
        .execute("UPDATE profiles SET transfer_settings_json = json_set(transfer_settings_json, '$.uploadBandwidthLimitKbps', 2000)", [])
        .unwrap();
    let (url, _) = http_source(Arc::new(data[..6_000_000].to_vec()), Source::Full);
    let start = Instant::now();
    let row = l.settle(&start_url(&l, &l.profile_id, "/u.bin", &url));
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert!(start.elapsed() > Duration::from_millis(1500), "6 MB at 2 MB/s took {:?}", start.elapsed());
}

/// The window asks for a sign-in and for the way the file takes; neither reached the engine.
#[test]
fn an_address_gets_its_sign_in_and_takes_the_chosen_way() {
    let _pin = pinned("russh");
    let l = live(&["--fake-url-tool", "real"], true, TIMEOUT);
    let queue = |url: &str, password: Option<&str>, on_server: bool| {
        let request = RemoteUrlUploadRequest {
            http_auth_username: password.map(|_| "me".to_string()),
            http_auth_password: password.map(str::to_string),
            prefer_server_exec: Some(on_server),
            ..serde_json::from_value(serde_json::json!({ "url": url, "remoteDir": "" })).unwrap()
        };
        let queued = super::queue::enqueue_remote_url_for_profile(l.observer(), Arc::clone(&l.state), &l.profile_id, request, None);
        l.settle(&queued.data.unwrap_or_else(|| panic!("{:?}", queued.error)).id)
    };
    let data = Arc::new(vec![6_u8; 100_000]);
    let (url, _) = http_source(Arc::clone(&data), Source::SignIn);
    let row = queue(&url, Some("p@ss w"), true);
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert!(fs::read(l.server_root.join("u.bin")).unwrap() == *data);
    let stored: String = app_db::open(&l.state.db_path).unwrap()
        .query_row("SELECT group_concat(quote(remote_source_path)) FROM transfer_queue", [], |row| row.get(0)).unwrap();
    assert!(stored.contains("me@") && !stored.contains("p%40ss"), "{stored}");

    let (url, _) = http_source(Arc::clone(&data), Source::SignIn);
    let row = queue(&url, None, true);
    assert_eq!(row.status, "permanently_failed");
    assert!(row.error.as_deref().is_some_and(|e| e.contains("sign-in")), "{:?}", row.error);

    // This source answers only curl: through this PC it is a 404.
    let (url, _) = http_source(data, Source::OnlyCurl);
    assert_eq!(queue(&url, None, false).status, "permanently_failed", "not fetched on the server");
}

/// A call that ends before it has read its answers must not hand its channel to the next one: from then on every
/// request got the answer of an earlier one ("/work does not exist"), until the app was restarted.
#[test]
fn a_channel_with_an_open_answer_is_not_used_again() {
    use crate::russh_client::{russh_pool_checkout_sftp, russh_remote_stat};
    use tokio::io::AsyncWriteExt;
    let _pin = pinned("russh");
    let l = live(&["--fail-list-matching", "locked"], false, TIMEOUT);
    super::round52_live_tests::connect(&l);
    fs::create_dir_all(l.server_root.join("locked")).unwrap();
    fs::write(l.server_root.join("locked/x"), "x").unwrap();
    fs::write(l.server_root.join("a.txt"), "12345").unwrap();
    assert!(!ssh::remote_list(&l.state, "/locked").ok);
    let pool = ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    tauri::async_runtime::block_on(async {
        let mut stream = russh_pool_checkout_sftp(&pool).await.unwrap();
        assert_eq!(russh_remote_stat(&mut stream, "/a.txt").await.unwrap().size, 5, "after a refused listing");
        // STAT "/", never read.
        stream.write_all(&[0, 0, 0, 10, 17, 0, 0, 0, 1, 0, 0, 0, 1, b'/']).await.unwrap();
        stream.flush().await.unwrap();
        drop(stream);
        let mut stream = russh_pool_checkout_sftp(&pool).await.unwrap();
        assert_eq!(russh_remote_stat(&mut stream, "/a.txt").await.unwrap().size, 5, "after a call that was cut off");
    });
}
