//! The re-check never calls a good file damaged. Archives: nothing is replaced without being asked, what is left out is said, and files keep their times.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::{app_db, archive, ssh};
use crate::models::{ApiResponse, ArchiveCreatePayload, ArchiveCreateRequest, ArchiveExtractPayload, ArchiveExtractRequest, ArchiveOpenRequest, ArchiveReadEntryRequest};
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TIMEOUT: Duration = Duration::from_secs(30);
/// 2020-05-17 12:34:56 UTC: an even second, as ZIP stores them.
const TIME: u64 = 1_589_718_896;

fn connect(l: &Live) {
    *l.state.active_profile_id.lock().unwrap() = Some(l.profile_id.clone());
}

fn dated(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    fs::File::options().write(true).open(path).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(TIME)).unwrap();
}

fn time_of(path: &Path) -> u64 {
    fs::metadata(path).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn create(l: &Live, source: &str, path: &str, to: &str, target: &str, overwrite: Option<bool>) -> ApiResponse<ArchiveCreatePayload> {
    archive::create_archive(
        &l.state,
        ArchiveCreateRequest { source: source.into(), source_paths: vec![path.into()], destination_source: to.into(), archive_path: target.into(), overwrite, profile_id: None },
    )
}

fn extract(l: &Live, source: &str, path: &str, to: &str, target: &str, overwrite: Option<bool>) -> ApiResponse<ArchiveExtractPayload> {
    archive::extract_archive(
        &l.state,
        ArchiveExtractRequest { profile_id: None, source: source.into(), path: path.into(), entries: vec![], destination_source: to.into(), destination: target.into(), overwrite },
    )
}

#[test]
fn an_archive_never_replaces_files_without_being_asked() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        connect(&l);
        for name in ["one.txt", "two.txt"] {
            dated(&l.server_root.join("d").join(name), b"from the archive");
        }
        assert!(create(&l, "remote", "/d", "remote", "/a.zip", None).ok, "{engine}");
        fs::write(l.server_root.join("d/one.txt"), b"newer work").unwrap();
        fs::remove_file(l.server_root.join("d/two.txt")).unwrap();

        let refused = extract(&l, "remote", "/a.zip", "remote", "/", None);
        assert_eq!(refused.code.as_deref(), Some(archive::TARGET_EXISTS), "{engine}: {:?}", refused.error);
        let error = refused.error.unwrap();
        assert!(error.contains("d/one.txt") && !error.contains("two.txt"), "{engine}: {error}");
        assert_eq!(fs::read(l.server_root.join("d/one.txt")).unwrap(), b"newer work", "{engine}");
        assert!(!l.server_root.join("d/two.txt").exists(), "{engine}: nothing at all is written");

        let again = create(&l, "remote", "/d", "remote", "/a.zip", None);
        assert_eq!(again.code.as_deref(), Some(archive::TARGET_EXISTS), "{engine}: {:?}", again.error);
        let done = extract(&l, "remote", "/a.zip", "remote", "/", Some(true));
        assert_eq!(done.data.expect("replaced on request").extracted, 2, "{engine}");
        assert_eq!(fs::read(l.server_root.join("d/one.txt")).unwrap(), b"from the archive", "{engine}");

        // The same rules on this computer.
        let (mine, local) = (l.local.join("d/one.txt"), l.local.to_string_lossy().into_owned());
        dated(&mine, b"mine");
        let refused = extract(&l, "remote", "/a.zip", "local", &local, None);
        assert_eq!(refused.code.as_deref(), Some(archive::TARGET_EXISTS), "{engine}: {:?}", refused.error);
        assert_eq!(fs::read(&mine).unwrap(), b"mine", "{engine}");
        assert!(extract(&l, "remote", "/a.zip", "local", &local, Some(true)).ok, "{engine}");
        assert_eq!(fs::read(&mine).unwrap(), b"from the archive", "{engine}");
        let zip = l.local.join("b.zip").to_string_lossy().into_owned();
        assert!(create(&l, "local", &mine.to_string_lossy(), "local", &zip, None).ok, "{engine}");
        assert_eq!(create(&l, "local", &mine.to_string_lossy(), "local", &zip, None).code.as_deref(), Some(archive::TARGET_EXISTS), "{engine}");
    }
}

#[test]
fn files_keep_their_times_through_every_archive() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        connect(&l);
        dated(&l.server_root.join("d/f.txt"), b"dated");
        dated(&l.local.join("d/f.txt"), b"dated");
        for ext in ["zip", "7z", "tar", "tar.gz"] {
            let from_server = format!("/server.{ext}");
            assert!(create(&l, "remote", "/d", "remote", &from_server, None).ok, "{engine} {ext}");
            let from_here = l.local.join(format!("here.{ext}")).to_string_lossy().into_owned();
            assert!(create(&l, "local", &l.local.join("d").to_string_lossy(), "local", &from_here, None).ok, "{engine} {ext}");
            for (source, path) in [("remote", from_server.as_str()), ("local", from_here.as_str())] {
                let to = format!("{source}-{ext}");
                let done = extract(&l, source, path, "remote", &format!("/{to}"), None);
                assert!(done.ok, "{engine} {to}: {:?}", done.error);
                assert_eq!(time_of(&l.server_root.join(&to).join("d/f.txt")), TIME, "{engine} {to} on the server");
                let done = extract(&l, source, path, "local", &l.local.join(&to).to_string_lossy(), None);
                assert!(done.ok, "{engine} {to}: {:?}", done.error);
                assert_eq!(time_of(&l.local.join(&to).join("d/f.txt")), TIME, "{engine} {to} here");
                let listed = archive::open_archive(&l.state, ArchiveOpenRequest { profile_id: None, source: source.into(), path: path.into() }).data.unwrap();
                let file = listed.entries.iter().find(|e| e.name == "f.txt").unwrap();
                assert_eq!(file.modified, Some(TIME as i64), "{engine} {to} in the list");
            }
        }
    }
}

#[test]
fn an_archive_is_fetched_again_only_when_it_changed() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    connect(&l);
    dated(&l.server_root.join("d/f.txt"), b"first");
    assert!(create(&l, "remote", "/d", "remote", "/a.tar", None).ok);
    let tar = l.server_root.join("a.tar");
    let set_time = |at: SystemTime| fs::File::options().write(true).open(&tar).unwrap().set_modified(at).unwrap();
    set_time(UNIX_EPOCH + Duration::from_secs(TIME));
    let read = || {
        let request = ArchiveReadEntryRequest { profile_id: None, source: "remote".into(), path: "/a.tar".into(), entry_path: "d/f.txt".into(), max_bytes: None };
        archive::read_archive_entry(&l.state, request).data.unwrap().bytes
    };
    assert_eq!(read(), b"first");
    let mut bytes = fs::read(&tar).unwrap();
    let at = bytes.windows(5).position(|w| w == b"first").unwrap();
    bytes[at..at + 5].copy_from_slice(b"other");
    fs::write(&tar, &bytes).unwrap();
    set_time(UNIX_EPOCH + Duration::from_secs(TIME));
    assert_eq!(read(), b"first", "same size and time: the kept copy is used");
    set_time(UNIX_EPOCH + Duration::from_secs(TIME + 60));
    assert_eq!(read(), b"other", "a changed archive is fetched again");
}

#[test]
fn a_recheck_calls_only_damaged_files_damaged() {
    use crate::recheck::{recheck_directory_integrity, RecheckStatus as S};
    for engine in ["russh", "ssh2"] {
        for (exec, tool) in [(true, "ok"), (true, "missing"), (false, "ok")] {
            let _pin = pinned(engine);
            let extra: &[&str] = if tool == "missing" { &["--hash-mode", "missing"] } else { &[] };
            let l = live(extra, exec, TIMEOUT);
            let (here, there) = (l.local.join("t"), l.server_root.join("t"));
            for name in ["same.txt", "sub/it's.txt", "later.txt", "changed.txt", "short.txt", "gone.txt"] {
                dated(&here.join(name), b"content");
                dated(&there.join(name), b"content");
            }
            // Downloaded: the same content, saved at another time.
            fs::write(here.join("later.txt"), b"content").unwrap();
            fs::write(there.join("changed.txt"), b"CONTENT").unwrap();
            fs::write(there.join("short.txt"), b"con").unwrap();
            fs::remove_file(there.join("gone.txt")).unwrap();

            let found = recheck_directory_integrity(&l.state, &l.profile_id, &here.to_string_lossy(), "/t", false, &Default::default()).unwrap();
            let status = |name: &str| found.items.iter().find(|item| item.relative_path == name).unwrap().status.clone();
            let hashed = exec && tool == "ok";
            let case = format!("{engine} exec={exec} tool={tool}: {found:?}");
            assert_eq!(found.verification_mode == "sha256_cryptographic", hashed, "{case}");
            // Without a checksum the russh engine reads the files back; the old one cannot say.
            let compared = hashed || engine == "russh";
            let same = if compared { S::Matched } else { S::Unverified };
            assert_eq!([status("same.txt"), status("sub/it's.txt")], [same.clone(), same.clone()], "{case}");
            assert_eq!([status("short.txt"), status("gone.txt")], [S::Mismatch, S::MissingRemote], "{case}");
            assert_eq!(status("later.txt"), same, "{case}");
            assert_eq!(status("changed.txt"), if compared { S::Mismatch } else { S::Unverified }, "{case}");
            assert_eq!(found.total_files, 6, "{case}");
        }
    }
}

#[test]
fn a_failed_first_login_saves_nothing_and_a_wrong_password_never_replaces_the_good_one() {
    let l = live(&[], false, TIMEOUT);
    let open = |id: Option<&str>, password: &str| {
        let input = serde_json::from_value(serde_json::json!({
            "profile": {"id": id, "name": "new one", "host": "127.0.0.1", "port": l.server_port(), "username": "user",
                        "authKind": "password", "defaultRemotePath": "/", "protocol": "sftp"},
            "secret": {"password": password}, "fingerprint": null
        }))
        .unwrap();
        ssh::connection_open(&l.state, input)
    };
    let saved = || app_db::list_profiles(&l.state.db_path).unwrap().into_iter().filter(|p| p.name == "new one").count();
    for _ in 0..2 {
        assert!(!open(None, "typo").ok);
    }
    assert_eq!(saved(), 0, "each failed try left a connection behind");
    let id = open(None, "pass").data.expect("the right password works").profile_id;
    assert_eq!(saved(), 1);
    assert!(!open(Some(&id), "typo").ok);
    let kept = ssh::load_profile_secret(&id).unwrap().0;
    let deleted = ssh::delete_profile(&l.state.db_path, &id).ok; // also removes the test's keyring entry
    assert_eq!(secrecy::ExposeSecret::expose_secret(kept.unwrap().as_ref()), "pass");
    assert!(deleted && ssh::connection_close(&l.state).ok);
}

#[test]
fn deleting_a_connection_deletes_its_watched_folders() {
    let dir = crate::test_dir::tempdir().unwrap();
    let db = dir.path().join("delete.sqlite");
    app_db::init(&db).unwrap();
    let watcher = |id: &str| crate::models::SyncWatcherState {
        id: id.into(), profile_id: id.into(), local_path: "C:/x".into(), remote_path: "/x".into(), mirror_deletions: true, debounce_ms: None, active: true, created_at: 1,
    };
    app_db::save_auto_sync(&db, &watcher("gone")).unwrap();
    app_db::save_auto_sync(&db, &watcher("stays")).unwrap();
    app_db::delete_profile(&db, "gone").unwrap();
    let left: Vec<_> = app_db::list_auto_sync(&db).unwrap().into_iter().map(|w| w.id).collect();
    assert_eq!(left, ["stays"]);
}

/// Passes connections on to `target` and counts them.
fn counting_proxy(target: u16) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::net::{Shutdown, TcpListener, TcpStream};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&count);
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else { continue };
            for (mut from, mut to) in [(client.try_clone().unwrap(), server.try_clone().unwrap()), (server, client)] {
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut from, &mut to);
                    let _ = to.shutdown(Shutdown::Both);
                });
            }
        }
    });
    (port, count)
}

/// Every file logged in up to four times per try, and tried again: 10,000 files, tens of thousands of failed logins.
#[test]
fn a_refused_password_is_not_sent_again_for_every_file() {
    const FILES: usize = 12;
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        fs::write(l.server_root.join("f.bin"), b"x").unwrap();
        let (port, logins) = counting_proxy(l.server_port());
        let profile_id = super::stall_watchdog::tests::live::add_profile(&l.state, port, false, TIMEOUT);
        let record = app_db::get_profile(&l.state.db_path, &profile_id).unwrap().unwrap();
        let wrong = std::sync::Arc::new(secrecy::SecretString::from("changed on the server".to_string()));
        ssh::prime_session_pool(&l.state, &record, Some(wrong), None, None);
        std::thread::sleep(Duration::from_millis(1500));
        let before = logins.load(std::sync::atomic::Ordering::SeqCst);
        let items: Vec<_> = (0..FILES)
            .map(|i| {
                let target = l.local.join(format!("{i}.bin")).to_string_lossy().into_owned();
                let mut item = l.other("down", &format!("{i}.bin"), Some(target.into()), "/f.bin".into(), None, 1);
                item.profile_id = profile_id.clone();
                item
            })
            .collect();
        app_db::upsert_transfers_batch(&l.state.db_path, &profile_id, &items).unwrap();
        super::maybe_start_next(l.observer(), std::sync::Arc::clone(&l.state));
        for item in &items {
            let end = l.settle(&item.id);
            assert_eq!(end.status, "permanently_failed", "{engine}");
            assert!(end.error.unwrap_or_default().to_lowercase().contains("authentication"), "{engine}");
        }
        let used = logins.load(std::sync::atomic::Ordering::SeqCst) - before;
        assert!(used <= 8, "{engine}: {used} logins for {FILES} files");
    }
}

/// Every copy had the whole speed limit for itself: two copies ran at twice the limit.
#[test]
fn copies_on_the_server_share_the_speed_limit() {
    const SIZE: usize = 768 * 1024;
    let l = live(&[], false, TIMEOUT);
    {
        let mut settings = l.state.default_transfer_settings.lock().unwrap();
        settings.upload_bandwidth_limit_kbps = Some(512);
        settings.max_parallel_files = Some(4);
    }
    let items: Vec<_> = ["a", "b"]
        .iter()
        .map(|name| {
            fs::write(l.server_root.join(name), vec![7u8; SIZE]).unwrap();
            l.other("remote_copy", name, None, format!("/{name}.copy"), Some(format!("/{name}")), SIZE as u64)
        })
        .collect();
    app_db::upsert_transfers_batch(&l.state.db_path, &l.profile_id, &items).unwrap();
    let started = std::time::Instant::now();
    super::maybe_start_next(l.observer(), std::sync::Arc::clone(&l.state));
    for item in &items {
        assert_eq!(l.settle(&item.id).status, "completed");
    }
    // Together 1,536 KiB at 512 KiB/s after a burst of 128 KiB: 2.75 s; each with its own limit: 1.25 s.
    assert!(started.elapsed() >= Duration::from_millis(2300), "two copies took {:?}", started.elapsed());
}

/// A server whose rsync writes straight into `l`'s server, which already has an older out/f.bin.
struct DirectSource {
    _server: super::stall_watchdog::tests::live::Server,
    root: std::path::PathBuf,
    profile_id: String,
}

impl DirectSource {
    fn new(l: &Live, dest: bool, mode: &str) -> Self {
        let root = l.server_root.parent().unwrap().join("source");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(l.server_root.join("out")).unwrap();
        fs::write(l.server_root.join("out/f.bin"), b"the old file").unwrap();
        fs::write(root.join("f.bin"), super::stall_watchdog::tests::live::content()).unwrap();
        let dest_root = l.server_root.to_str().unwrap().to_owned();
        let mut flags = vec!["--relay-exec", mode];
        if dest {
            flags.extend(["--relay-dest-root", &dest_root]);
        }
        let server = super::stall_watchdog::tests::live::start_server(&root, &flags);
        let profile_id = super::stall_watchdog::tests::live::add_profile(&l.state, server.1, true, TIMEOUT);
        Self { _server: server, root, profile_id }
    }

    fn queue(&self, l: &Live) -> String {
        let request = crate::models::RemoteRelayRequest {
            remote_paths: vec!["/f.bin".into()],
            remote_dest_dir: "/out".into(),
            dest_profile_id: l.profile_id.clone(),
        };
        let queued = super::queue::enqueue_remote_relay_for_profiles(l.observer(), std::sync::Arc::clone(&l.state), &self.profile_id, request, None);
        assert!(queued.ok, "{:?}", queued.error);
        queued.data.unwrap().remove(0).id
    }

    /// What the server's rsync was asked to do ("run", "ended").
    fn log(&self) -> Vec<String> {
        let log = fs::read_to_string(self.root.with_file_name("source.relay.log")).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }
}

/// The copy one server makes to the other counted as done when the command ended with 0, whatever had arrived, and
/// went straight onto the old file.
#[test]
fn a_copy_made_by_the_source_server_is_checked_before_it_is_used() {
    for engine in ["russh", "ssh2"] {
        for (arrives, mode, direct) in [(true, "ok", true), (false, "ok", false), (true, "corrupt", false), (true, "refuse", false)] {
            let _pin = pinned(engine);
            let l = live(&[], true, TIMEOUT);
            let source = DirectSource::new(&l, arrives, mode);
            let row = l.settle(&source.queue(&l));
            let what = format!("{engine} {mode} arrives={arrives}");
            assert_eq!(row.status, "completed", "{what}: {:?} {:?}", row.error, l.errors(&row.id));
            assert_eq!(source.log(), ["run"], "{what}: one attempt");
            let shown = l.events(&row.id).pop().unwrap().1.transport_mode;
            assert_eq!(shown.as_deref() == Some("relay_direct_rsync"), direct, "{what}: {shown:?}");
            assert!(fs::read(l.server_root.join("out/f.bin")).unwrap() == fs::read(source.root.join("f.bin")).unwrap(), "{what}");
            assert_eq!(fs::read_dir(l.server_root.join("out")).unwrap().count(), 1, "{what}: no temp left");
        }
    }
}

/// Every file of a folder tried the route that cannot work, twice, waiting up to 5 s each time.
#[test]
fn a_direct_route_that_does_not_work_is_not_tried_for_every_file() {
    let _pin = pinned("russh");
    let l = live(&[], true, TIMEOUT);
    let source = DirectSource::new(&l, true, "refuse");
    for _ in 0..3 {
        assert_eq!(l.settle(&source.queue(&l)).status, "completed");
    }
    assert_eq!(source.log(), ["run"]);
}

/// Cancelling only marked the row: the servers went on copying, and after 15 s a second copy started beside the first.
#[test]
fn cancelling_a_direct_copy_stops_it_on_the_server() {
    let _pin = pinned("russh");
    let l = live(&[], true, TIMEOUT);
    let source = DirectSource::new(&l, true, "hang");
    let id = source.queue(&l);
    let wait = |what: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !source.log().iter().any(|line| line == what) {
            assert!(std::time::Instant::now() < deadline, "no {what:?}: {:?}", source.log());
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    wait("run");
    let request = crate::models::TransferCommandRequest { transfer_id: id.clone() };
    assert!(super::cancel(&l.observer, &l.state, &request).ok);
    wait("ended");
    assert_eq!(l.settle(&id).status, "cancelled");
    assert_eq!(source.log(), ["run", "ended"]);
    assert_eq!(fs::read(l.server_root.join("out/f.bin")).unwrap(), b"the old file");
}

/// The fast copy between two servers through this PC ignored the speed limit.
#[test]
fn a_copy_between_servers_keeps_the_speed_limit() {
    let _pin = pinned("russh");
    let l = live(&[], false, TIMEOUT);
    l.state.default_transfer_settings.lock().unwrap().upload_bandwidth_limit_kbps = Some(1024);
    let b = super::round33_live_tests::second(&l, &[]);
    let data = super::stall_watchdog::tests::live::content();
    l.put("down", &data);
    let started = std::time::Instant::now();
    let row = super::round33_live_tests::relay(&l, &b.profile_id, "/out", None);
    assert_eq!(row.status, "completed", "{:?}", row.error);
    // The limit's burst is 256 KiB.
    let least = Duration::from_secs_f64((data.len() as f64 - 256.0 * 1024.0) / (1024.0 * 1024.0) * 0.9);
    assert!(started.elapsed() >= least, "{} bytes took {:?}, at least {least:?}", data.len(), started.elapsed());
}

/// Some servers replace a file when another one gets its name: a rename (or two of a batch with one name) lost it.
#[test]
fn a_rename_never_replaces_a_file_on_a_server_that_would_allow_it() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--rename-replaces"], false, TIMEOUT);
        super::round52_live_tests::connect(&l);
        fs::write(l.server_root.join("a.txt"), b"a").unwrap();
        fs::write(l.server_root.join("b.txt"), b"b").unwrap();
        let refused = ssh::remote_rename(&l.state, "/", "a.txt", "b.txt");
        assert!(refused.error.unwrap_or_default().contains("already exists"), "{engine}");
        assert_eq!(fs::read(l.server_root.join("a.txt")).unwrap(), b"a", "{engine}");
        assert_eq!(fs::read(l.server_root.join("b.txt")).unwrap(), b"b", "{engine}");
        assert!(ssh::remote_rename(&l.state, "/", "a.txt", "c.txt").ok, "{engine}");
        assert!(ssh::remote_rename(&l.state, "/", "c.txt", "C.txt").ok, "{engine}: only the letter case");
    }
}

/// The first pinned folder, "Home (~)", could not be opened on any server.
#[test]
fn a_remote_path_from_home_opens() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        super::round52_live_tests::connect(&l);
        fs::create_dir_all(l.server_root.join("sub")).unwrap();
        fs::write(l.server_root.join("sub/f.txt"), b"x").unwrap();
        let names = |path: &str| {
            let answer = ssh::remote_list(&l.state, path);
            answer.data.map(|data| data.list.into_iter().map(|entry| entry.path).collect::<Vec<_>>()).ok_or(answer.error)
        };
        assert_eq!(names("~").unwrap(), ["/sub"], "{engine}");
        assert_eq!(names("~/sub").unwrap(), ["/sub/f.txt"], "{engine}");
    }
}

/// On Windows the older engine's search gave paths such as "/sub\\f.txt", which every later action refused.
#[test]
fn a_search_gives_the_servers_own_paths() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        super::round52_live_tests::connect(&l);
        fs::create_dir_all(l.server_root.join("sub/deep")).unwrap();
        fs::write(l.server_root.join("sub/deep/f.txt"), b"x").unwrap();
        let found = ssh::remote_search(&l.state, "/", "f.txt").data.expect("the search works");
        assert_eq!(found.list.iter().map(|entry| entry.path.as_str()).collect::<Vec<_>>(), ["/sub/deep/f.txt"], "{engine}");
    }
}
