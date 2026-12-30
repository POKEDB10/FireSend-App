//! The same steps against every kind of server that is not SFTP. Without servers there is nothing to test:
//! FIRESEND_REMOTE_TEST = "dav|http://127.0.0.1:2280/|user|password" and more, separated by ";".
//! Kinds: dav, s3 (address|key|secret), ftp, ftps, ftpsi (host:port|user|password).

use firesend_desktop::remote::{ftp, s3, tls::Tls, webdav, RemoteError, RemoteStore};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

const STALL: Duration = Duration::from_secs(15);

fn open(kind: &str, place: &str, user: &str, password: &str, db: &Path) -> Box<dyn RemoteStore> {
    let secret = || password.to_owned().into();
    let (host, port) = match url::Url::parse(place) {
        Ok(url) if url.has_host() => (url.host_str().unwrap().to_owned(), url.port_or_known_default().unwrap()),
        _ => place.rsplit_once(':').map(|(h, p)| (h.to_owned(), p.parse().unwrap())).unwrap(),
    };
    let tls = || Some(Tls::new(db, &host, port).unwrap());
    match kind {
        "dav" => Box::new(webdav::WebDav::new(place, user, secret(), tls(), STALL).unwrap()),
        "s3" => Box::new(s3::S3::new(place, "", user, secret(), tls(), STALL).unwrap()),
        "ftp" => Box::new(ftp::Ftp::new(&host, port, user, secret(), ftp::Security::None, None, STALL).unwrap()),
        "ftps" => Box::new(ftp::Ftp::new(&host, port, user, secret(), ftp::Security::Explicit, tls(), STALL).unwrap()),
        "ftpsi" => Box::new(ftp::Ftp::new(&host, port, user, secret(), ftp::Security::Implicit, tls(), STALL).unwrap()),
        _ => panic!("unknown kind {kind}"),
    }
}

fn content(size: usize, seed: u8) -> Vec<u8> {
    (0..size).map(|i| (i.wrapping_mul(31) >> 3) as u8 ^ seed).collect()
}

fn get(store: &dyn RemoteStore, path: &str, from: u64, len: Option<u64>) -> Result<Vec<u8>, RemoteError> {
    let mut all = Vec::new();
    store.read(path, from, len, &mut |part| {
        all.extend_from_slice(part);
        Ok(())
    })?;
    Ok(all)
}

fn names(store: &dyn RemoteStore, dir: &str) -> Vec<String> {
    let mut names: Vec<_> = store.list(dir).unwrap().into_iter().map(|e| format!("{}{}", e.name, if e.is_dir { "/" } else { "" })).collect();
    names.sort();
    names
}

fn contract(label: &str, store: &dyn RemoteStore) {
    let top = if label.starts_with("s3") { "/firesend-test" } else { "" };
    // The FTP servers share one home folder: what a failed one leaves must not fail the next.
    let root = format!("{top}/fs-contract-{}-{}", std::process::id(), label.rsplit(':').next().unwrap_or("").trim_matches('/'));
    let at = |name: &str| format!("{root}/{name}");
    let put = |name: &str, data: &[u8]| store.write(&at(name), data.len() as u64, &mut &data[..]).map(drop);

    store.make_dir(&root).unwrap();
    // Some servers (rclone) say "made" for a folder that is there; what is in it must stay.
    let again = store.make_dir(&root);
    assert!(matches!(again, Ok(()) | Err(RemoteError::Exists)), "{label}: {again:?}");
    assert_eq!(names(store, &root), [""; 0], "{label}: an empty folder is empty, not an error");
    assert_eq!(store.stat(&at("missing")), Err(RemoteError::NotFound), "{label}");
    assert!(store.list(&at("missing")).is_err(), "{label}: a missing folder is not an empty one");
    assert_eq!(get(store, &at("missing"), 0, None), Err(RemoteError::NotFound), "{label}");

    let odd = "ä b+c%20 #&=;'(1).txt";
    let big = content(20 << 20, 7);
    put(odd, b"hello").unwrap();
    put("empty", b"").unwrap();
    put("big.bin", &big).unwrap();
    store.make_dir(&at("sub dir")).unwrap();
    put("sub dir/inside", b"1").unwrap();
    assert_eq!(names(store, &root), ["big.bin", "empty", "sub dir/", odd], "{label}");

    let entry = store.stat(&at("big.bin")).unwrap();
    assert_eq!((entry.size, entry.is_dir), (big.len() as u64, false), "{label}");
    let age = chrono::Utc::now().timestamp() - entry.modified.expect("a time");
    assert!(age.abs() < 120, "{label}: the time is off by {age} s");
    assert!(store.stat(&at("sub dir")).unwrap().is_dir && store.stat("/").unwrap().is_dir, "{label}");

    let mut whole = Vec::new();
    if let Some(entry) = store.read_whole(&at("big.bin"), &mut |part| { whole.extend_from_slice(part); Ok(()) }) {
        assert_eq!((entry.unwrap(), whole), (store.stat(&at("big.bin")).unwrap(), big.clone()), "{label}");
        assert_eq!(store.read_whole(&at("missing"), &mut |_| Ok(())), Some(Err(RemoteError::NotFound)), "{label}");
    }
    let asked: Vec<String> = ["big.bin", "sub dir", "missing", odd, "empty", "sub dir/inside", "sub dir/missing"].map(at).to_vec();
    let one_by_one: Vec<_> = asked.iter().map(|path| store.stat(path)).collect();
    assert_eq!(store.stat_many(&asked), one_by_one, "{label}: together the same as one by one");

    assert_eq!(get(store, &at(odd), 0, None).unwrap(), b"hello", "{label}");
    assert_eq!(get(store, &at("empty"), 0, None).unwrap(), b"", "{label}");
    assert!(get(store, &at("big.bin"), 0, None).unwrap() == big, "{label}: the big file differs");
    assert!(get(store, &at("big.bin"), 9_000_001, None).unwrap() == big[9_000_001..], "{label}: going on in the middle");
    assert!(get(store, &at("big.bin"), 5, Some(300_000)).unwrap() == big[5..300_005], "{label}: a piece");
    // After a piece the same store still works (an FTP connection that was cut must not be used again).
    assert_eq!(get(store, &at(odd), 0, None).unwrap(), b"hello", "{label}");

    // A reader that stops, and one that ends early: the name must not hold a short file that looks whole.
    let stop = store.read(&at("big.bin"), 0, None, &mut |_| Err("paused".into()));
    assert_eq!(stop, Err(RemoteError::Stopped("paused".into())), "{label}");
    let short = store.write(&at("short"), 20 << 20, &mut content(10 << 20, 1).as_slice().take(10 << 20));
    assert!(matches!(short, Err(RemoteError::Stopped(_))), "{label}: {short:?}");
    if store.abilities().whole_files_only {
        assert_eq!(store.stat(&at("short")), Err(RemoteError::NotFound), "{label}");
    }
    let _ = store.delete_file(&at("short"));

    put("other", b"other").unwrap();
    assert_eq!(store.rename(&at("other"), &at(odd), false), Err(RemoteError::Exists), "{label}");
    assert_eq!(get(store, &at(odd), 0, None).unwrap(), b"hello", "{label}: nothing changed");
    store.rename(&at("other"), &at(odd), true).unwrap();
    assert_eq!(get(store, &at(odd), 0, None).unwrap(), b"other", "{label}");
    assert_eq!(store.stat(&at("other")), Err(RemoteError::NotFound), "{label}");
    store.rename(&at("sub dir"), &at("moved"), false).unwrap();
    assert_eq!(names(store, &at("moved")), ["inside"], "{label}");

    // On S3 a file and a folder can share one name. The folder is what the page shows, so it is what moves or goes.
    if label.starts_with("s3") && put("same", b"object").is_ok() && put("same/inside", b"1").is_ok() && store.stat(&at("same")).is_ok_and(|e| !e.is_dir) {
        store.make_dir(&at("same/none")).unwrap();
        assert!(store.shown(&at("same")).unwrap().is_dir, "{label}");
        store.rename(&at("same"), &at("same2"), false).unwrap();
        assert_eq!(names(store, &at("same2")), ["inside", "none/"], "{label}: an empty folder in it moves, too");
        assert_eq!(get(store, &at("same"), 0, None).unwrap(), b"object", "{label}: the file under the same name stays");
        println!("{label}: a file and a folder with one name");
    }

    // Many at once, also on servers with few connections.
    std::thread::scope(|scope| {
        for i in 0..24 {
            let put = &put;
            let at = &at;
            scope.spawn(move || {
                let data = content(10_000 + i, i as u8);
                put(&format!("moved/f{i}"), &data).unwrap();
                assert!(get(store, &at(&format!("moved/f{i}")), 0, None).unwrap() == data);
            });
        }
    });
    assert_eq!(names(store, &at("moved")).len(), 25, "{label}");

    store.delete_file(&at("empty")).unwrap();
    store.delete_dir(&root).unwrap();
    assert_eq!(store.stat(&root), Err(RemoteError::NotFound), "{label}");
    assert!(store.delete_dir("/").is_err() && store.rename("/", "/x", true).is_err(), "{label}");
}

/// A test for each server: the app has one database per process, and nextest gives every test its own process.
macro_rules! server_tests {
    ($($name:ident $n:literal)*) => {
        $(#[test]
        fn $name() {
            nth_server($n);
        })*
        const TESTS: usize = [$($n),*].len();
    };
}

server_tests! { server_1 0 server_2 1 server_3 2 server_4 3 server_5 4 server_6 5 server_7 6 server_8 7 server_9 8 server_10 9 server_11 10 server_12 11 }

fn nth_server(n: usize) {
    let servers = std::env::var("FIRESEND_REMOTE_TEST").unwrap_or_default();
    let servers: Vec<_> = servers.split(';').filter(|s| !s.is_empty()).collect();
    assert!(servers.len() <= TESTS, "more servers than tests");
    let Some(server) = servers.get(n) else {
        eprintln!("[SKIP] FIRESEND_REMOTE_TEST names no such server");
        return;
    };
    let dir = firesend_desktop::test_dir::tempdir().unwrap();
    let db = dir.path().join("remote.sqlite");
    firesend_desktop::app_db::init(&db).unwrap();
    one_server(server, &db);
}

fn one_server(server: &str, db: &Path) {
    let [kind, place, user, password] = server.split('|').collect::<Vec<_>>()[..] else { panic!("four parts: {server}") };
    let label = format!("{kind} {place}");
    let mut store = open(kind, place, user, password, db);
    if let Err(RemoteError::Certificate(why)) = store.list("/") {
        // The test server signed its own certificate: say yes once, as the user would.
        let asked: serde_json::Value = serde_json::from_str(&why).unwrap();
        let (host, print) = (asked["host"].as_str().unwrap(), asked["receivedFingerprint"].as_str().unwrap());
        firesend_desktop::host_key_policy::trust(db, host, print).unwrap();
        store = open(kind, place, user, password, db);
    }
    let started = std::time::Instant::now();
    contract(&label, store.as_ref());
    drop(store); // its idle connections count against the server's limit
    let wrong = open(kind, place, user, "wrong password", db).list("/");
    assert!(matches!(wrong, Err(RemoteError::SignIn(_))), "{label}: {wrong:?}");
    println!("{label}: all steps passed in {:.1} s", started.elapsed().as_secs_f32());
    let started = std::time::Instant::now();
    app_steps(&label, kind, place, user, password);
    println!("{label}: the app's steps passed in {:.1} s", started.elapsed().as_secs_f32());
}

/// Takes the test's password out of the PC's password store again, also after a failure.
struct Forget(std::path::PathBuf, String);

impl Drop for Forget {
    fn drop(&mut self) {
        let _ = firesend_desktop::ssh::delete_profile(&self.0, &self.1);
    }
}

fn ok<T>(label: &str, answer: firesend_desktop::models::ApiResponse<T>) -> T {
    assert!(answer.ok, "{label}: {:?}", answer.error);
    answer.data.unwrap()
}

/// The real `firesend` program, with a connection made for each command.
#[allow(clippy::too_many_arguments)]
fn command_line(kind: &str, protocol: &str, host: &str, port: u16, user: &str, password: &str, db: &Path, root: &str, base: &Path) {
    let run = |db: &Path, args: &[&str]| {
        let port = port.to_string();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_firesend"))
            .args(["--db", db.to_str().unwrap(), "--protocol", protocol, "--host", host, "--port", &port, "--user", user, "--password", password])
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (out.status.success(), text(&out.stdout), text(&out.stderr))
    };
    let good = |args: &[&str]| {
        let (fine, out, err) = run(db, args);
        assert!(fine, "{kind} {args:?}: {out}{err}");
        out
    };
    let here = base.join("cli");
    std::fs::create_dir_all(here.join("in")).unwrap();
    let data = content(3_000_000, 9);
    std::fs::write(here.join("one ä.bin"), &data).unwrap();
    std::fs::write(here.join("in").join("two.txt"), b"two").unwrap();
    let (one, there) = (here.join("one ä.bin"), format!("{root}/cli"));
    good(&["put", one.to_str().unwrap(), &format!("{there}/x/one ä.bin")]);
    assert!(good(&["ls", &format!("{there}/x")]).contains("one ä.bin"), "{kind}");
    let back = base.join("back.bin");
    good(&["get", &format!("{there}/x/one ä.bin"), back.to_str().unwrap()]);
    assert!(std::fs::read(&back).unwrap() == data, "{kind}: differs");
    // Whole folders, a folder as the target, a path without a slash, and what is not there.
    good(&["put", here.join("in").to_str().unwrap(), &format!("{there}/")]);
    let folder = base.join("folder");
    good(&["get", &format!("{there}/in"), folder.to_str().unwrap()]);
    assert_eq!(std::fs::read(folder.join("two.txt")).unwrap(), b"two", "{kind}");
    good(&["put", here.join("in").join("two.txt").to_str().unwrap(), &format!("{there}/x")]);
    assert!(good(&["ls", format!("{there}/x").trim_start_matches('/')]).contains("two.txt"), "{kind}");
    assert!(!run(db, &["get", &format!("{there}/nothing.txt"), base.join("n").to_str().unwrap()]).0, "{kind}");
    assert!(!run(db, &["rm", &format!("{there}/nothing.txt")]).0, "{kind}");
    // A saved server of this kind, by its name. Encrypted ones need a person for the certificate.
    if matches!(protocol, "ftp" | "webdav-http" | "s3-http") {
        let short = |args: &[&str]| {
            let out = std::process::Command::new(env!("CARGO_BIN_EXE_firesend")).args(["--db", db.to_str().unwrap()]).args(args).stdin(std::process::Stdio::null()).output().unwrap();
            (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr))
        };
        let port = port.to_string();
        let wrong = short(&["add", "round86", host, "--user", user, "--port", &port, "--password", "wrong", "--protocol", protocol]);
        assert!(!wrong.0, "{kind}: {}", wrong.1);
        let added = short(&["add", "round86", host, "--user", user, "--port", &port, "--password", password, "--protocol", protocol]);
        let listed = short(&["ls", &format!("round86:{there}/x")]);
        let refused = short(&["ls", &format!("round86:{there}/x"), "--protocol", "sftp"]);
        let removed = short(&["remove", "round86"]);
        assert!(added.0 && listed.0 && listed.1.contains("two.txt") && removed.0, "{kind}: {added:?} {listed:?} {removed:?}");
        assert!(!refused.0 && refused.1.contains("--protocol goes with"), "{kind}: {refused:?}");
    }
    let synced = format!("{there}/s");
    good(&["sync", here.to_str().unwrap(), &synced]);
    assert!(good(&["ls", &format!("{synced}/in")]).contains("two.txt"), "{kind}");
    let again: serde_json::Value = serde_json::from_str(&good(&["sync", here.to_str().unwrap(), &synced, "--dry-run", "--json"])).unwrap();
    assert!(!again.to_string().contains("\"UploadNew") && !again.to_string().contains("\"Conflict\""), "{kind}: a second sync has nothing to do: {again}");
    good(&["rm", &there]);
    let (fine, _, err) = run(db, &["rm", &there]);
    assert!(!fine && err.contains("does not exist on the server"), "{kind}: {err}");
    // On S3 a folder goes with its last file.
    if !protocol.starts_with("s3") {
        good(&["rm", root]);
    }
    let (fine, _, err) = run(db, &["mount", root, base.to_str().unwrap()]);
    assert!(!fine && err.contains("needs an SFTP connection"), "{kind}: {err}");
    if protocol.starts_with("ftps") || protocol == "webdav" {
        let empty = base.join("nobody.sqlite");
        let (fine, _, err) = run(&empty, &["ls", "/"]);
        assert!(!fine && err.contains("no authority vouches") && !err.contains('{'), "{kind}: {err}");
        let (fine, _, err) = run(&empty, &["ls", "/", "--accept-new"]);
        assert!(!fine && err.contains("batch mode"), "{kind}: {err}");
    }
}

/// Folder sync, as the page, the command line and the assistant do it.
fn sync_steps(kind: &str, state: &std::sync::Arc<firesend_desktop::state::AppState>, id: &str, there: &str, here: &Path, settle: &dyn Fn(&str)) {
    use firesend_desktop::{ssh, sync_plan::*, transfer};
    use std::sync::{atomic::AtomicBool, Arc};
    use std::time::{Instant, SystemTime};
    let write = |name: &str, data: &[u8], age: u64| {
        let path = here.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, data).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
    };
    // What a sync would do now ("action path"), and doing it.
    let run = |mode: SyncPlanMode, delete: bool| -> Vec<String> {
        let no = AtomicBool::new(false);
        let local = walk_local_sync(here, &no, None).unwrap();
        let (remote_root, remote) = scan_remote(state, id, there, mode, delete, &no, None).unwrap();
        let entries = plan_sync_entries(&local, &remote, mode, delete);
        let todo: Vec<_> = entries.iter().filter(|e| !matches!(e.action, SyncPlanAction::Identical | SyncPlanAction::Skipped { .. })).collect();
        let said = todo.iter().map(|e| format!("{} {}", e.action_kind, e.relative_path)).collect();
        let selected: Vec<String> = todo.iter().map(|e| e.id.clone()).collect();
        if !selected.is_empty() {
            let plan_id = uuid::Uuid::new_v4().to_string();
            store_sync_plan(Arc::new(StoredSyncPlan {
                plan_id: plan_id.clone(), profile_id: id.into(), local_root: here.into(), remote_root, mode, delete_extraneous: delete,
                totals: compute_totals(&entries), entries, created_at: Instant::now(), expires_at: Instant::now() + Duration::from_secs(60), is_complete: true,
            }));
            let options = SyncApplyOptions { delete_extraneous: None, confirm_deletes: Some(delete) };
            let input = SyncApplyInput { plan_id, selected_entry_ids: selected, options: Some(options) };
            let done = ok(kind, tauri::async_runtime::block_on(sync_apply_core(Arc::clone(state), Arc::new(transfer::MockTransferObserver::new()), input)).unwrap());
            let odd: Vec<_> = done.results.iter().filter(|r| !["queued", "deleted"].contains(&r.status.as_str())).collect();
            assert!(odd.is_empty(), "{kind}: {odd:?}");
            settle("sync");
        }
        said
    };
    let nothing: Vec<String> = Vec::new();
    write("a.txt", b"one", 90_000);
    write("deep ä/er/b.txt", b"two", 40_000_000);
    write("deep ä/c.txt", b"three", 500);
    let (push, pull, both) = (SyncPlanMode::LocalToRemote, SyncPlanMode::RemoteToLocal, SyncPlanMode::TwoWay);
    assert_eq!(run(push, false), ["UploadNew a.txt", "UploadNew deep ä/c.txt", "UploadNew deep ä/er/b.txt"], "{kind}");
    for mode in [push, pull, both] {
        assert_eq!(run(mode, true && mode != both), nothing, "{kind}: a second sync has nothing to do");
    }
    write("a.txt", b"ONE", 100);
    assert_eq!(run(push, false), ["UploadNewer a.txt"], "{kind}: same size, changed here");
    assert_eq!(run(both, false), nothing, "{kind}");
    // Changed on the server, same size: the time is all that tells. It counts seconds.
    std::thread::sleep(Duration::from_secs(4));
    ok(kind, ssh::remote_write_text(state, &format!("{there}/a.txt"), "uno"));
    assert_eq!(run(pull, false), ["DownloadNewer a.txt"], "{kind}: same size, changed there");
    assert_eq!(std::fs::read(here.join("a.txt")).unwrap(), b"uno", "{kind}");
    assert_eq!(run(both, false), nothing, "{kind}: a download keeps the server's time");
    // What went here goes there, and only that.
    std::fs::remove_dir_all(here.join("deep ä").join("er")).unwrap();
    assert_eq!(run(push, true), ["DeleteExtraneous deep ä/er", "DeleteExtraneous deep ä/er/b.txt"], "{kind}");
    assert_eq!(run(push, true), nothing, "{kind}");
    let left = ok(kind, ssh::remote_list(state, &format!("{there}/deep ä"))).list;
    assert_eq!(left.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["c.txt"], "{kind}");
}

/// The way of the app: connect, look around, send a folder, fetch it, edit a file, rename, delete, disconnect.
fn app_steps(label: &str, kind: &str, place: &str, user: &str, password: &str) {
    use firesend_desktop::{app_db, delete_engine, mcp, models::*, ssh, transfer, viewer};
    use std::sync::Arc;
    let (protocol, host, port, folder) = match (kind, url::Url::parse(place)) {
        ("dav" | "s3", Ok(url)) => {
            let name = if kind == "dav" { "webdav" } else { "s3" };
            let name = if url.scheme() == "http" { format!("{name}-http") } else { name.into() };
            (name, url.host_str().unwrap().to_owned(), url.port_or_known_default().unwrap(), url.path().trim_end_matches('/').to_owned())
        }
        _ => {
            let (host, port) = place.rsplit_once(':').unwrap();
            let name = match kind { "ftpsi" => "ftps-implicit", kind => kind };
            (name.into(), host.to_owned(), port.parse().unwrap(), String::new())
        }
    };
    let is_s3 = kind == "s3";
    let kind = label;
    let base = firesend_desktop::test_dir::tempdir().unwrap();
    let state = mcp::create_headless_app_state(base.path().join("app.sqlite"));
    let id = format!("prof_remote_{}", uuid::Uuid::new_v4().simple());
    let _forget = Forget(state.db_path.clone(), id.clone());
    let top = if is_s3 { "/firesend-test".to_string() } else { folder };
    let input = |password: &str| -> ConnectionOpenInput {
        serde_json::from_value(serde_json::json!({
            "profile": {"id": id, "name": id, "host": host, "port": port, "username": user, "authKind": "password", "defaultRemotePath": top, "protocol": protocol, "allowRemoteExec": true},
            "secret": {"password": password}, "fingerprint": null,
        })).unwrap()
    };
    let refused = ssh::connection_open(&state, input("wrong password"));
    assert!(!refused.ok, "{kind}: a wrong password connects");
    let mut opened = ssh::connection_open(&state, input(password));
    if let Some(asked) = opened.error.as_deref().and_then(|e| serde_json::from_str::<serde_json::Value>(e).ok()) {
        let answer = HostKeyTrustInput { host: asked["host"].as_str().unwrap().into(), fingerprint: asked["receivedFingerprint"].as_str().unwrap().into() };
        ok(kind, ssh::trust_host_key(&state.db_path, &answer));
        opened = ssh::connection_open(&state, input(password));
    }
    let info = ok(kind, opened);
    assert_eq!(info.profile_id, id);
    assert!(ssh::connection_alive(&state).ok);

    // Another address saved for the connected server counts from the next connect on: the page still shows this one.
    let mut elsewhere = input(password).profile;
    (elsewhere.host, elsewhere.port) = ("127.0.0.1".into(), 9);
    app_db::save_profile(&state.db_path, &elsewhere).unwrap();
    ok(kind, ssh::remote_list(&state, if top.is_empty() { "/" } else { &top }));
    assert_eq!(ok(kind, ssh::active_connection(&state)).port, i64::from(port), "{kind}");
    app_db::save_profile(&state.db_path, &input(password).profile).unwrap();

    // A link in a folder that may not be changed: what it leads to must stay.
    if protocol.starts_with("ftp") && ssh::remote_stat(&state, "/fs-link-ro/link").ok {
        let job = delete_engine::run_delete_job_sync(Arc::clone(&state), &id, vec!["/fs-link-ro/link".into()]).unwrap();
        assert_eq!(job.failed_items, 1, "{kind}: said a link was deleted");
        assert!(ssh::remote_stat(&state, "/fs-link-target/keep.txt").ok, "{kind}: went through a link");
        println!("{kind}: a link that may not be deleted");
    }
    // One link for each server, made before the run: it goes, what it leads to stays.
    let link = format!("/fs-link-rw/{port}");
    if protocol.starts_with("ftp") && ssh::remote_stat(&state, &link).ok {
        let job = delete_engine::run_delete_job_sync(Arc::clone(&state), &id, vec![link.clone()]).unwrap();
        assert_eq!(job.failed_items, 0, "{kind}: a link was not deleted");
        assert!(!ssh::remote_stat(&state, &link).ok, "{kind}: the link is still there");
        assert!(ssh::remote_stat(&state, "/fs-link-target/keep.txt").ok, "{kind}: went through a link");
        println!("{kind}: a link that may be deleted");
    }

    let root = format!("{}/fs-app-{}", top.trim_end_matches('/'), &id[id.len() - 12..]);
    let name = root.rsplit('/').next().unwrap();
    ok(kind, ssh::remote_mkdir(&state, if top.is_empty() { "/" } else { &top }, name));
    let tree = base.path().join("tree");
    std::fs::create_dir_all(tree.join("sub ä")).unwrap();
    let files: Vec<(String, Vec<u8>)> = (0..30).map(|i| (if i % 3 == 0 { format!("sub ä/f{i}.bin") } else { format!("f{i}.bin") }, content(i * 40_000, i as u8))).collect();
    for (name, data) in &files {
        std::fs::write(tree.join(name), data).unwrap();
    }
    let observer = Arc::new(transfer::MockTransferObserver::new());
    let settle = |what: &str| {
        let until = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let rows = app_db::list_transfers(&state.db_path).unwrap();
            if let Some(bad) = rows.iter().find(|row| row.status.contains("failed")) {
                panic!("{kind}, {what}: {} {:?}", bad.remote_path, bad.error);
            }
            if rows.iter().all(|row| ["completed", "skipped"].contains(&row.status.as_str())) {
                return;
            }
            assert!(std::time::Instant::now() < until, "{kind}, {what}: {:?}", rows.iter().find(|row| row.status != "completed"));
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let up = UploadRequest { local_paths: vec![tree.to_string_lossy().into()], remote_dir: root.clone(), conflict_policy: None, relative_paths: None };
    ok(kind, transfer::enqueue_uploads(observer.clone(), Arc::clone(&state), up));
    settle("upload");
    let listed = ok(kind, ssh::remote_list(&state, &format!("{root}/tree")));
    assert_eq!(listed.list.len(), 21, "{kind}: 20 files and a folder");
    let to = base.path().join("back");
    let down = DownloadBatchRequest { remote_paths: vec![format!("{root}/tree")], local_dir: to.to_string_lossy().into(), conflict_policy: None, files_only: None, relative_paths: None };
    ok(kind, transfer::enqueue_download_batch(observer, Arc::clone(&state), down));
    settle("download");
    for (name, data) in &files {
        assert!(std::fs::read(to.join("tree").join(name)).unwrap() == *data, "{kind}: {name} differs");
    }

    sync_steps(kind, &state, &id, &format!("{root}/synced"), &base.path().join("sync"), &settle);

    // The editor: open, save, and a refusal when the file changed meanwhile.
    let note = format!("{root}/note.txt");
    ok(kind, ssh::remote_write_text(&state, &note, "first"));
    let seen = ok(kind, viewer::open(&state, serde_json::from_value(serde_json::json!({"source": "remote", "path": note, "profileId": id})).unwrap()));
    assert_eq!(seen.size, 5, "{kind}");
    let save = |content: &str, size: u64| {
        let request = serde_json::json!({"source": "remote", "path": note, "content": content, "profileId": id, "expectedMtime": null, "expectedSize": size});
        viewer::save(&state, serde_json::from_value(request).unwrap())
    };
    ok(kind, save("second text", 5));
    assert!(save("third", 5).error.is_some_and(|e| e.starts_with("REMOTE_CHANGED")), "{kind}: overwrote a change");
    let part = viewer::read_range_bin(&state, serde_json::from_value(serde_json::json!({"source": "remote", "path": note, "offset": 7, "length": 100, "profileId": id})).unwrap());
    assert_eq!(&part.unwrap()[8..], b"text", "{kind}");

    ok(kind, ssh::remote_rename(&state, &root, "note.txt", "renamed.txt"));
    assert!(!ssh::remote_exec(&state, "/", "id").ok, "{kind}: runs commands");
    let job = delete_engine::run_delete_job_sync(Arc::clone(&state), &id, vec![root.clone()]).unwrap();
    assert_eq!((job.failed_items, job.status.as_str()), (0, "completed"), "{kind}");
    assert!(!ssh::remote_stat(&state, &root).ok, "{kind}: still there");
    ok(kind, ssh::connection_close(&state));
    assert!(!ssh::remote_list(&state, "/").ok, "{kind}: lists after the disconnect");
    command_line(kind, protocol.as_str(), &host, port, user, password, &state.db_path, &root, base.path());
}
