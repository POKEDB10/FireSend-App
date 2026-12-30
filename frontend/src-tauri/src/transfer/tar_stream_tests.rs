//! Live: SSH tar-stream folder transfers (`folder_upload_tar`, `folder_download_tar`) against
//! tests/fixtures/tar_exec_server.py (tools/sftp_test_server.py plus the tar exec commands emulated in Python).
//! Round 16 F2: both engines stopped on the first loop pass because `should_pause_or_cancel` returns
//! `Some((false, false))` for every running transfer.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::app_db;
use crate::models::TransferListItem;
use crate::state::{AppState, RuntimeTransfer};
use crate::transfer::mcp_guard::tests::live::{Engine, LIVE};
use crate::transfer::{maybe_start_next, queue_item, MockTransferObserver, TransferObserver};

const FILES: usize = 40; // over TAR_FAST_PATH_FILE_THRESHOLD (32)

struct Server(Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server(root: &Path, auth_delay_secs: &str) -> Server {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tar_exec_server.py");
    let mut child = Command::new("python")
        .arg(&script)
        .args(["--host", "127.0.0.1", "--port", "0", "--username", "user", "--password", "pass", "--root"])
        .arg(root)
        .env("TAR_EXEC_AUTH_DELAY_SECS", auth_delay_secs)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start tar_exec_server.py");
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).expect("server startup line");
    let port = line
        .split("127.0.0.1:")
        .nth(1)
        .and_then(|rest| rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok())
        .unwrap_or_else(|| panic!("no port in: {line}"));
    std::thread::spawn(move || {
        let mut sink = String::new();
        while reader.read_line(&mut sink).map(|n| n > 0).unwrap_or(false) {
            sink.clear();
        }
    });
    Server(child, port)
}

struct Live {
    state: Arc<AppState>,
    profile_id: String,
    observer: MockTransferObserver,
    server_root: PathBuf,
    local: PathBuf,
    _server: Server,
    _base: crate::test_dir::TestDir,
}

fn live() -> Live {
    live_with_auth_delay("0")
}

/// A trusted password profile with remote exec on and no retries, and a primed pool. Each login of the server
/// waits `auth_delay_secs` before auth.
fn live_with_auth_delay(auth_delay_secs: &str) -> Live {
    live_server(auth_delay_secs, true)
}

fn live_server(auth_delay_secs: &str, commands: bool) -> Live {
    let base = crate::test_dir::tempdir().unwrap();
    let server_root = base.path().join("server");
    let local = base.path().join("local");
    std::fs::create_dir_all(&server_root).unwrap();
    std::fs::create_dir_all(&local).unwrap();
    let server = start_server(&server_root, auth_delay_secs);
    let state = crate::mcp::create_headless_app_state(base.path().join("t.sqlite"));
    let profile_id = format!("p-tar-{}", uuid::Uuid::new_v4().simple());
    let refused = crate::ssh::open_session_raw_verified("127.0.0.1", server.1 as i64, "probe", None, None, None, None)
        .err()
        .expect("an untrusted host must be refused");
    let details: serde_json::Value = serde_json::from_str(&refused).expect("HOST_KEY_UNKNOWN json");
    let trust = crate::models::HostKeyTrustInput {
        host: details["host"].as_str().unwrap().to_string(),
        fingerprint: details["receivedFingerprint"].as_str().unwrap().to_string(),
    };
    assert!(crate::ssh::trust_host_key(&state.db_path, &trust).ok);
    let profile = crate::models::ProfileInput {
        id: Some(profile_id.clone()),
        name: profile_id.clone(),
        host: "127.0.0.1".into(),
        port: server.1 as i64,
        username: "user".into(),
        auth_kind: "password".into(),
        default_remote_path: "/".into(),
        allow_remote_exec: commands,
        transfer_settings: crate::models::TransferSettings { retry_cap: Some(0), integrity_verify_sha256: Some(true), ..Default::default() },
        protocol: Some(Some("sftp".to_string())),
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).unwrap();
    let record = app_db::list_profiles(&state.db_path).unwrap().into_iter().find(|p| p.id == profile_id).unwrap();
    let password = Arc::new(secrecy::SecretString::from("pass".to_string()));
    crate::ssh::prime_session_pool(&state, &record, Some(password), None, None);
    Live { state, profile_id, observer: MockTransferObserver::new(), server_root, local, _server: server, _base: base }
}

/// `root/tree` with FILES files (some in `tree/sub`), each with its own content.
fn make_tree(root: &Path) -> PathBuf {
    let tree = root.join("tree");
    std::fs::create_dir_all(tree.join("sub")).unwrap();
    for n in 0..FILES {
        let dir = if n % 3 == 0 { tree.join("sub") } else { tree.clone() };
        std::fs::write(dir.join(format!("f{n:02}.bin")), format!("file {n} ").repeat(n + 1)).unwrap();
    }
    tree
}

/// Relative path -> content of every file under `root`.
fn files(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.push((rel, std::fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

fn stage_dirs(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("firesend-tar-stage"))
        .collect()
}

impl Live {
    fn item(&self, direction: &str, kind: &str, local: &Path, remote: &str) -> TransferListItem {
        queue_item(
            uuid::Uuid::new_v4().to_string(),
            self.profile_id.clone(),
            "tree".into(),
            direction,
            Some(local.to_string_lossy().into_owned()),
            remote.into(),
            None,
            None,
            None,
            None,
            Some(kind.into()),
            None,
            0,
            0,
            "queued",
        )
    }

    /// Downloads every file of `/tree` as a row of its own; the final rows.
    fn run_files(&self, tree: &Path, to: &Path) -> Vec<TransferListItem> {
        self.run_each("down", tree, to, "/tree")
    }

    /// Every file of `tree` as a row of its own between `local` and `remote`; the final rows.
    fn run_each(&self, direction: &str, tree: &Path, local: &Path, remote: &str) -> Vec<TransferListItem> {
        let rows: Vec<TransferListItem> = files(tree)
            .into_iter()
            .map(|(name, content)| {
                let mut row = self.item(direction, "x", &local.join(&name), &format!("{remote}/{name}"));
                (row.batch_kind, row.size) = (None, content.len() as u64);
                row
            })
            .collect();
        for row in &rows {
            app_db::upsert_transfer(&self.state.db_path, &self.profile_id, row, None, None).unwrap();
        }
        maybe_start_next(Arc::new(self.observer.clone()), Arc::clone(&self.state));
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let now: Vec<_> = rows.iter().map(|row| app_db::get_transfer(&self.state.db_path, &row.id).unwrap().unwrap()).collect();
            if now.iter().all(|row| matches!(row.status.as_str(), "completed" | "permanently_failed")) && self.state.active_transfer_count.load(Ordering::SeqCst) == 0 {
                return now;
            }
            assert!(Instant::now() < deadline, "{:?}", now.iter().find(|row| row.status != "completed"));
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn bundled(&self, rows: &[TransferListItem]) -> usize {
        rows.iter().filter(|row| self.modes(&row.id).iter().any(|mode| mode == "russh_bundle")).count()
    }

    /// Queues the item, starts the queue and waits until it ended and its thread is gone.
    fn run(&self, item: &TransferListItem) -> TransferListItem {
        app_db::upsert_transfer(&self.state.db_path, &self.profile_id, item, None, None).unwrap();
        maybe_start_next(Arc::new(self.observer.clone()), Arc::clone(&self.state));
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            let row = app_db::get_transfer(&self.state.db_path, &item.id).unwrap().unwrap();
            let ended = matches!(row.status.as_str(), "completed" | "permanently_failed" | "paused" | "cancelled");
            if ended && self.state.active_transfer_count.load(Ordering::SeqCst) == 0 {
                return row;
            }
            assert!(Instant::now() < deadline, "transfer did not end: {} {:?}", row.status, row.error);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The transport modes the engine reported for the item.
    fn modes(&self, id: &str) -> Vec<String> {
        use crate::transfer::TransferEvent as E;
        let mut seen: Vec<String> = Vec::new();
        for event in self.observer.events() {
            let item = match event {
                E::StateChanged(i) | E::Progress(i) | E::Completed(i) | E::Error(i) => i,
                E::ListChanged(_) => continue,
            };
            if let Some(mode) = item.transport_mode.filter(|_| item.id == id) {
                if !seen.contains(&mode) {
                    seen.push(mode);
                }
            }
        }
        seen
    }

    /// Registers the item as a running transfer that was cancelled, the way `cancel` flags it.
    fn cancelled(&self, item: &TransferListItem) {
        let runtime = RuntimeTransfer { profile_id: self.profile_id.clone(), paused: false, cancelled: true, small: false };
        self.state.active_transfers.lock().unwrap().insert(item.id.clone(), Arc::new(Mutex::new(runtime)));
    }
}

fn observer(l: &Live) -> Arc<dyn TransferObserver> {
    Arc::new(l.observer.clone())
}

#[test]
fn tar_stream_folder_upload_completes_and_a_cancel_removes_the_stage() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = Engine::pin("russh");
    let l = live();
    let tree = make_tree(&l.local);
    std::fs::create_dir_all(l.server_root.join("dest")).unwrap();

    let row = l.run(&l.item("up", "folder_upload_tar", &tree, "/dest/tree"));
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert_eq!(l.modes(&row.id), vec!["ssh_tar_stream".to_string()]);
    assert_eq!(files(&l.server_root.join("dest/tree")), files(&tree), "every file arrived byte-identical");
    assert_eq!(files(&tree).len(), FILES);
    assert!(stage_dirs(&l.server_root.join("dest")).is_empty(), "the stage is removed after success");

    // Again into the now existing folder: merged like the per-file upload, nothing of the target is deleted.
    std::fs::write(l.server_root.join("dest/tree/keep.txt"), b"theirs").unwrap();
    std::fs::write(tree.join("f01.bin"), b"changed").unwrap();
    let row = l.run(&l.item("up", "folder_upload_tar", &tree, "/dest/tree"));
    assert_eq!(row.status, "completed", "{:?}", row.error);
    let mut expected = files(&tree);
    expected.push(("keep.txt".into(), b"theirs".to_vec()));
    expected.sort();
    assert_eq!(files(&l.server_root.join("dest/tree")), expected, "same names replaced, the rest kept");
    assert!(stage_dirs(&l.server_root.join("dest")).is_empty());

    // A file where the folder should go is refused, not deleted.
    std::fs::write(l.server_root.join("dest/plain"), b"a file").unwrap();
    let row = l.run(&l.item("up", "folder_upload_tar", &tree, "/dest/plain"));
    assert_eq!(row.status, "permanently_failed");
    assert_eq!(row.error.as_deref(), Some("The upload target /dest/plain exists and is not a folder."));
    assert_eq!(std::fs::read(l.server_root.join("dest/plain")).unwrap(), b"a file");
    assert!(stage_dirs(&l.server_root.join("dest")).is_empty());

    // A real cancel: the stage the extract created is removed and the target is not touched.
    let mut item = l.item("up", "folder_upload_tar", &tree, "/dest/again");
    item.status = "running".into();
    l.cancelled(&item);
    let settings = crate::models::TransferSettings::default();
    let local = tree.to_string_lossy().into_owned();
    let done = super::upload::run_tar_stream_upload_transfer(&observer(&l), &l.state, &mut item, &l.profile_id, &settings, &local);
    assert_eq!(done, Ok(true));
    assert_eq!(app_db::get_transfer(&l.state.db_path, &item.id).unwrap().unwrap().status, "cancelled");
    assert!(stage_dirs(&l.server_root.join("dest")).is_empty(), "the stage is removed after a cancel");
    assert!(!l.server_root.join("dest/again").exists());
}

/// The last step on the server was cut off after 15 s and run again on the other engine, over what the first had moved.
#[test]
fn a_slow_last_step_of_a_tar_upload_runs_once() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = Engine::pin("russh");
    let l = live();
    let tree = make_tree(&l.local);
    std::fs::write(tree.join("slow.bin"), b"slow").unwrap();
    std::fs::create_dir_all(l.server_root.join("dest/tree")).unwrap();
    let row = l.run(&l.item("up", "folder_upload_tar", &tree, "/dest/tree"));
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert_eq!(files(&l.server_root.join("dest/tree")), files(&tree));
    let runs = std::fs::read_to_string(format!("{}.finalized", l.server_root.display())).unwrap();
    assert_eq!(runs.lines().count(), 1);
}

/// Round 48: "Check every file with SHA-256" did nothing for a folder sent as one archive.
#[test]
fn a_damaged_file_in_a_tar_upload_fails_and_replaces_nothing() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    for engine in ["russh", "ssh2"] {
        let _engine = Engine::pin(engine);
        let l = live();
        let tree = make_tree(&l.local);
        std::fs::write(tree.join("sub/damaged.bin"), b"right bytes").unwrap();
        std::fs::create_dir_all(l.server_root.join("dest/tree")).unwrap();
        std::fs::write(l.server_root.join("dest/tree/f01.bin"), b"theirs").unwrap();

        let row = l.run(&l.item("up", "folder_upload_tar", &tree, "/dest/tree"));
        assert_eq!(row.status, "permanently_failed", "{engine}: {:?}", row.error);
        let error = row.error.unwrap_or_default();
        assert!(error.contains("SHA-256 integrity mismatch after upload of sub/damaged.bin"), "{engine}: {error}");
        assert_eq!(files(&l.server_root.join("dest/tree")), vec![("f01.bin".to_string(), b"theirs".to_vec())]);
        assert!(stage_dirs(&l.server_root.join("dest")).is_empty(), "the stage is removed");
    }
}

/// One link, or one file another program holds open, failed the whole folder.
#[test]
fn a_tar_upload_goes_on_past_a_link_and_a_file_it_cannot_read() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    for (what, engine) in [("link", "russh"), ("locked file", "russh"), ("locked empty file", "russh"), ("link", "ssh2")] {
        if what != "link" && cfg!(unix) {
            continue; // root reads every file
        }
        let _engine = Engine::pin(engine);
        let l = live();
        let tree = make_tree(&l.local);
        let expected = files(&tree);
        #[cfg(windows)]
        let _held = (what != "link").then(|| {
            use std::os::windows::fs::OpenOptionsExt;
            if what == "locked file" {
                std::fs::write(tree.join("sub/held.txt"), "text").unwrap();
            }
            std::fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(tree.join("sub/held.txt")).unwrap()
        });
        if what == "link" {
            crate::mcp::security::tests::make_dir_link(&tree.join("sub").join("loop"), &tree);
        }
        std::fs::create_dir_all(l.server_root.join("dest")).unwrap();

        let row = l.run(&l.item("up", "folder_upload_tar", &tree, "/dest/tree"));
        assert_eq!(row.status, "completed", "{engine} {what}: {:?}", row.error);
        let deadline = Instant::now() + Duration::from_secs(25);
        let mut found = loop {
            let rows: Vec<_> = app_db::list_transfers(&l.state.db_path).unwrap().into_iter().filter(|r| r.id != row.id).collect();
            if rows.iter().all(|r| matches!(r.status.as_str(), "completed" | "permanently_failed")) {
                break rows;
            }
            assert!(Instant::now() < deadline, "{engine} {what}: the files did not end");
            std::thread::sleep(Duration::from_millis(50));
        };
        if what == "link" {
            assert_eq!(row.error.as_deref(), Some("1 entry was not uploaded: tree/sub/loop (link)"), "{engine}");
        } else {
            let held = found.iter().position(|r| r.name == "sub/held.txt").expect("a row for the locked file");
            assert_eq!(found.remove(held).status, "permanently_failed", "{engine}");
        }
        assert_eq!(found.iter().filter(|r| r.status == "completed").count(), FILES, "{engine} {what}: one row for each file");
        assert!(files(&l.server_root.join("dest/tree")) == expected, "{engine} {what}: every other file arrived");
        assert!(stage_dirs(&l.server_root.join("dest")).is_empty(), "{engine} {what}");
    }
}

#[test]
fn tar_stream_folder_download_completes_and_a_cancel_removes_the_stage() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = Engine::pin("ssh2"); // the tar download runs only off russh
    let l = live();
    let tree = make_tree(&l.server_root.join("srv"));
    let dl = l.local.join("dl");
    std::fs::create_dir_all(&dl).unwrap();

    let row = l.run(&l.item("down", "folder_download_tar", &dl.join("tree"), "/srv/tree"));
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert_eq!(l.modes(&row.id), vec!["ssh_tar_stream".to_string()]);
    assert_eq!(files(&dl.join("tree")), files(&tree), "every file arrived byte-identical");
    assert!(stage_dirs(&dl).is_empty(), "the stage is removed after success");

    let mut item = l.item("down", "folder_download_tar", &dl.join("again"), "/srv/tree");
    item.status = "running".into();
    l.cancelled(&item);
    let settings = crate::models::TransferSettings::default();
    let local = dl.join("again").to_string_lossy().into_owned();
    let done = super::download::run_tar_stream_download_transfer(&observer(&l), &l.state, &mut item, &l.profile_id, &settings, &local);
    assert_eq!(done, Ok(true));
    assert_eq!(app_db::get_transfer(&l.state.db_path, &item.id).unwrap().unwrap().status, "cancelled");
    assert!(stage_dirs(&dl).is_empty(), "the stage is removed after a cancel");
    assert!(!dl.join("again").exists());
}

/// Round 43: russh has no tar download, so a folder must be queued file by file. Off Windows the enqueue queued one
/// `folder_download_tar` item instead, which failed for good ("Directory downloads must be expanded ...").
#[test]
fn a_folder_download_on_russh_is_queued_file_by_file() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = Engine::pin("russh");
    let l = live();
    assert!(super::upload::remote_tar_available(&l.state, &l.profile_id), "the server must offer tar, else the enqueue never considers it");
    let tree = make_tree(&l.server_root.join("srv"));
    let dl = l.local.join("dl");
    let request = crate::models::DownloadBatchRequest {
        remote_paths: vec!["/srv/tree".into()],
        local_dir: dl.to_string_lossy().into_owned(),
        conflict_policy: None,
        files_only: None,
        relative_paths: None,
    };
    let queued = crate::transfer::enqueue_download_batch_for_profile(observer(&l), Arc::clone(&l.state), &l.profile_id, request);
    assert!(queued.ok, "{:?}", queued.error);

    let deadline = Instant::now() + Duration::from_secs(25);
    while app_db::has_active_transfers(&l.state.db_path).unwrap() || l.state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        assert!(Instant::now() < deadline, "the folder download did not end");
        std::thread::sleep(Duration::from_millis(50));
    }
    let rows = app_db::list_transfers(&l.state.db_path).unwrap();
    let failed: Vec<_> = rows.iter().filter(|r| r.status != "completed").map(|r| (&r.name, &r.status, &r.error)).collect();
    assert!(failed.is_empty(), "{failed:?}");
    let in_folder = rows.iter().filter(|r| r.remote_path.ends_with(".bin")).count();
    assert_eq!(in_folder, FILES, "one item per file");
    assert_eq!(files(&dl.join("tree")), files(&tree), "every file arrived byte-identical");
}

/// Round 16 F4: twelve transfers starting at once on an empty ssh2 pool open at most `MAX_POOL_HANDSHAKES` logins
/// at a time (OpenSSH drops the 10th unauthenticated connection by default), and every one gets a session.
#[test]
fn ssh2_pool_opens_at_most_four_logins_at_once() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = Engine::pin("ssh2");
    let l = live_with_auth_delay("0.4");
    let workers: Vec<_> = (0..12)
        .map(|_| {
            let (state, profile_id) = (Arc::clone(&l.state), l.profile_id.clone());
            std::thread::spawn(move || {
                crate::ssh::with_transfer_sftp(&state, &profile_id, |sftp| {
                    sftp.stat(Path::new("/")).map_err(|e| e.to_string())?;
                    std::thread::sleep(Duration::from_millis(300));
                    Ok(())
                })
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap().unwrap();
    }
    let pool = crate::ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let guard = pool.state.lock().unwrap();
    assert!(guard.peak_creating <= 4, "{} logins at once", guard.peak_creating);
    assert!(guard.total >= 2, "the pool still grew: {} sessions", guard.total);
}

/// A sync queued one upload for each of 2,000 small files: 87 s at 100 ms delay, where the folder as one stream takes 7 s.
#[test]
fn a_sync_sends_a_folder_of_new_files_as_one_stream() {
    use crate::sync_plan::*;
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = Engine::pin("russh");
    let l = live();
    let tree = make_tree(&l.local);
    for root in [&l.local, &l.server_root] {
        std::fs::write(root.join("both.txt"), b"same").unwrap();
    }
    std::fs::write(l.local.join("alone.txt"), b"new, next to a file that is not").unwrap();
    let scan = || {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mode = SyncPlanMode::LocalToRemote;
        let local = walk_local_sync(&l.local, &cancel, None).unwrap();
        let (remote_root, items) = scan_remote(&l.state, &l.profile_id, "/", mode, false, &cancel, None).unwrap();
        let entries = plan_sync_entries(&local, &items, mode, false);
        let plan = Arc::new(StoredSyncPlan {
            plan_id: uuid::Uuid::new_v4().to_string(),
            profile_id: l.profile_id.clone(),
            local_root: l.local.clone(),
            remote_root,
            mode,
            delete_extraneous: false,
            totals: compute_totals(&entries),
            entries,
            created_at: Instant::now(),
            expires_at: Instant::now() + PLAN_EXPIRY_DURATION,
            is_complete: true,
        });
        store_sync_plan(plan.clone());
        plan
    };
    let plan = scan();
    let input = SyncApplyInput {
        plan_id: plan.plan_id.clone(),
        selected_entry_ids: plan.entries.iter().filter(|e| e.action == SyncPlanAction::UploadNew).map(|e| e.id.clone()).collect(),
        options: None,
    };
    let applied = tauri::async_runtime::block_on(sync_apply_core(Arc::clone(&l.state), observer(&l), input)).unwrap().data.unwrap();
    assert_eq!((applied.queued_transfers as usize, applied.results.len()), (FILES + 1, FILES + 1), "each file is reported");
    let deadline = Instant::now() + Duration::from_secs(25);
    while app_db::has_active_transfers(&l.state.db_path).unwrap() || l.state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        assert!(Instant::now() < deadline, "the sync did not end");
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut rows: Vec<_> = app_db::list_transfers(&l.state.db_path).unwrap().into_iter().map(|r| (r.name, r.status, r.error)).collect();
    rows.sort();
    assert_eq!(rows, [("alone.txt".to_string(), "completed".to_string(), None), ("tree".to_string(), "completed".to_string(), None)]);
    assert_eq!(files(&l.server_root.join("tree")), files(&tree));
    assert!(scan().entries.iter().all(|e| e.action != SyncPlanAction::UploadNew && e.action != SyncPlanAction::UploadNewer), "nothing is left to do");

    // The folder waits in the queue already, paused: "40 files copied" would be wrong.
    std::fs::rename(l.server_root.join("tree"), l.server_root.join("tree.away")).unwrap();
    let mut paused = l.item("up", "folder_upload_tar", &tree, "/tree");
    paused.status = "paused".into();
    app_db::upsert_transfer(&l.state.db_path, &l.profile_id, &paused, None, None).unwrap();
    let plan = scan();
    let input = SyncApplyInput {
        plan_id: plan.plan_id.clone(),
        selected_entry_ids: plan.entries.iter().filter(|e| e.relative_path.starts_with("tree/")).map(|e| e.id.clone()).collect(),
        options: None,
    };
    let applied = tauri::async_runtime::block_on(sync_apply_core(Arc::clone(&l.state), observer(&l), input)).unwrap().data.unwrap();
    let waiting = applied.results.iter().filter(|r| r.status == "skipped" && r.message.as_deref() == Some("Its folder is in the queue already"));
    assert_eq!((applied.queued_transfers, waiting.count()), (0, FILES), "{:?}", applied.results.first());
}

/// A file that came into the folder after the comparison went along without anybody having seen it.
#[test]
fn a_folder_that_changed_after_the_comparison_is_not_sent() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = Engine::pin("russh");
    let l = live();
    let tree = make_tree(&l.local);
    let mut item = l.item("up", "folder_upload_tar", &tree, "/dest/tree");
    item.size = files(&tree).iter().map(|(_, data)| data.len() as u64).sum();
    item.session_label = Some(format!("sync-folder:{}", super::upload::plain_tree_stats(&tree).unwrap().label()));
    let mut late = item.clone();
    let row = l.run(&item);
    assert_eq!(row.status, "completed", "{:?}", row.error);
    std::fs::write(tree.join("late.txt"), b"").unwrap();
    (late.id, late.remote_path) = (uuid::Uuid::new_v4().to_string(), "/late/tree".into());
    let row = l.run(&late);
    assert_eq!(row.status, "permanently_failed");
    assert!(row.error.as_deref().is_some_and(|e| e.contains("changed after the comparison")), "{:?}", row.error);
    assert!(!l.server_root.join("late/tree").exists());
    // As many files and bytes as before, but another file.
    std::fs::remove_file(tree.join("late.txt")).unwrap();
    std::fs::rename(tree.join("f01.bin"), tree.join("private.bin")).unwrap();
    late.id = uuid::Uuid::new_v4().to_string();
    let row = l.run(&late);
    assert!(row.error.as_deref().is_some_and(|e| e.contains("changed after the comparison")), "{:?}", row.error);
    assert!(!l.server_root.join("late/tree").exists());
    // A file has the folder's name now: it went as a single file.
    let file = l.local.join("no-folder");
    std::fs::write(&file, b"x").unwrap();
    (late.id, late.local_path) = (uuid::Uuid::new_v4().to_string(), Some(file.to_string_lossy().into_owned()));
    let row = l.run(&late);
    assert!(row.error.as_deref().is_some_and(|e| e.contains("changed after the comparison")), "{:?}", row.error);
    assert!(!l.server_root.join("late/tree").exists());
}

/// The stop came while the checksums ran, and the files on the server were replaced all the same.
/// The channel for the last command can take a while; whoever stopped meanwhile found the folder replaced.
#[test]
fn a_stop_while_the_last_command_waits_for_its_channel_counts() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    for engine in ["russh", "ssh2"] {
        let _engine = Engine::pin(engine);
        let l = live();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wanted = move || if asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { Ok(()) } else { Err("stopped".to_string()) };
        assert!(super::upload::remote_exec_if(&l.state, &l.profile_id, "VERIFY_MISMATCH", wanted).is_err());
        let ran = std::path::PathBuf::from(format!("{}.finalized", l.server_root.display()));
        assert!(!ran.exists(), "{engine}");
        let _ = super::upload::remote_exec_if(&l.state, &l.profile_id, "VERIFY_MISMATCH", || Ok(()));
        assert!(ran.exists(), "{engine}");
    }
}

#[test]
fn a_folder_stopped_during_its_check_replaces_nothing() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = Engine::pin("russh");
    let l = live();
    let tree = make_tree(&l.local);
    std::fs::write(tree.join("slow-check.bin"), b"x").unwrap();
    std::fs::create_dir_all(l.server_root.join("dest/tree")).unwrap();
    std::fs::write(l.server_root.join("dest/tree/f01.bin"), b"theirs").unwrap();
    let mut item = l.item("up", "folder_upload_tar", &tree, "/dest/tree");
    let runtime = RuntimeTransfer { profile_id: l.profile_id.clone(), paused: false, cancelled: false, small: false };
    let flags = Arc::new(Mutex::new(runtime));
    l.state.active_transfers.lock().unwrap().insert(item.id.clone(), Arc::clone(&flags));
    let stage = l.server_root.join("dest").join(format!("tree.firesend-tar-stage-{}/tree/slow-check.bin", item.id));
    let stopper = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !stage.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(500));
        flags.lock().unwrap().cancelled = true;
    });
    let settings = crate::models::TransferSettings { integrity_verify_sha256: Some(true), ..Default::default() };
    let local = tree.to_string_lossy().into_owned();
    let done = super::upload::run_tar_stream_upload_transfer(&observer(&l), &l.state, &mut item, &l.profile_id, &settings, &local);
    stopper.join().unwrap();
    assert_eq!(done, Err("The transfer was stopped".into()));
    assert_eq!(files(&l.server_root.join("dest/tree")), [("f01.bin".to_string(), b"theirs".to_vec())]);
    assert!(stage_dirs(&l.server_root.join("dest")).is_empty());
}

/// What a sync promises for a new file: one that is on the server by then stays.
#[test]
fn a_stream_with_the_skip_rule_keeps_what_is_there() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = Engine::pin("russh");
    let l = live();
    let tree = make_tree(&l.local);
    std::fs::create_dir_all(l.server_root.join("dest/tree")).unwrap();
    std::fs::write(l.server_root.join("dest/tree/f01.bin"), b"theirs").unwrap();
    let item = l.item("up", "folder_upload_tar", &tree, "/dest/tree");
    app_db::upsert_queued_transfers(&l.state.db_path, &l.profile_id, std::slice::from_ref(&item), None, Some("skip"), false).unwrap();
    let row = l.run(&item);
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert!(row.error.as_deref().is_some_and(|note| note.starts_with("1 file(s)")), "{:?}", row.error);
    let mut expected = files(&tree);
    expected.iter_mut().find(|(name, _)| name == "f01.bin").unwrap().1 = b"theirs".to_vec();
    assert_eq!(files(&l.server_root.join("dest/tree")), expected);
}

/// Unpacked in a folder that SFTP does not show: the files go one by one over SFTP instead of to the wrong place.
#[test]
fn a_stream_that_lands_where_sftp_cannot_see_it_goes_file_by_file() {
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let _engine = Engine::pin("russh");
    let l = live();
    let tree = make_tree(&l.local);
    std::fs::write(tree.join("elsewhere.bin"), b"x").unwrap();
    std::fs::create_dir_all(l.server_root.join("dest")).unwrap();
    let row = l.run(&l.item("up", "folder_upload_tar", &tree, "/dest/tree"));
    assert_eq!(row.status, "completed", "{:?}", row.error);
    let deadline = Instant::now() + Duration::from_secs(25);
    while app_db::has_active_transfers(&l.state.db_path).unwrap() || l.state.active_transfer_count.load(Ordering::SeqCst) > 0 {
        assert!(Instant::now() < deadline, "the files did not end");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(files(&l.server_root.join("dest/tree")), files(&tree));
}

/// Many small files come in a few commands, each still a row of its own with its own check, also with names a shell
/// would take apart.
#[test]
fn small_files_come_together_and_stay_files_of_their_own() {
    let _pin = super::stall_watchdog::tests::live::pinned("russh");
    let l = live();
    let tree = make_tree(&l.server_root);
    for name in ["it's $HOME", "-rf", "a  b", "\u{fc}ml\u{e4}ut"] {
        std::fs::write(tree.join(name), format!("special {name}")).unwrap();
    }
    std::fs::write(tree.join("large.bin"), vec![5; 300 * 1024]).unwrap();
    let to = l.local.join("tree");
    let rows = l.run_files(&tree, &to);
    assert!(rows.iter().all(|row| row.status == "completed" && row.error.is_none()), "{rows:?}");
    assert_eq!(files(&to), files(&tree));
    assert_eq!(l.bundled(&rows), rows.len() - 1, "all but the large one");
    let commands = std::fs::read_to_string(format!("{}.bundles", l.server_root.display())).unwrap().lines().count();
    assert!(commands <= 2, "{commands} commands");
}

/// Game panels and most web hosts run no commands: there every small file is many round trips, so many run at a time over
/// few channels, each through the same steps as always.
#[test]
fn small_files_share_channels_on_a_server_without_commands() {
    let _pin = super::stall_watchdog::tests::live::pinned("russh");
    let l = live_server("0", false);
    let tree = make_tree(&l.server_root);
    for n in 0..150 {
        std::fs::write(tree.join(format!("more{n:03}.bin")), (0..n * 41 + 1).map(|b| (b * 7 % 251) as u8).collect::<Vec<_>>()).unwrap();
    }
    for (name, size) in [("piece.bin", 32 * 1024), ("most.bin", 256 * 1024), ("large.bin", 256 * 1024 + 1), ("empty.bin", 0)] {
        std::fs::write(tree.join(name), (0..size).map(|b| (b * 7 % 251) as u8).collect::<Vec<_>>()).unwrap();
    }
    let to = l.local.join("tree");
    let shared = || std::mem::take(&mut crate::ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap().state.lock().unwrap().russh_shared).len();
    for (direction, remote, result) in [("down", "/tree", to.clone()), ("up", "/again", l.server_root.join("again")), ("up", "/again", l.server_root.join("again"))] {
        let rows = l.run_each(direction, &tree, &to, remote);
        assert!(rows.iter().all(|row| row.status == "completed"), "{direction}: {:?}", rows.iter().find(|row| row.status != "completed"));
        assert_eq!(files(&result), files(&tree), "{direction}");
        assert!(shared() > 0, "{direction}: no channel was shared");
    }
}

/// Files picked in the list and the files of a sync are queued by name only. They used to come one by one, because nobody
/// asked for their sizes: 2,000 small files took six times as long as the folder they are in.
#[test]
fn picked_files_and_a_sync_come_together_too() {
    let _pin = super::stall_watchdog::tests::live::pinned("russh");
    let l = live();
    let tree = make_tree(&l.server_root);
    let names: Vec<String> = files(&tree).into_iter().map(|(name, _)| name).collect();
    let observer = observer(&l);
    for sync in [false, true] {
        let to = l.local.join(format!("to-{sync}"));
        let request = crate::models::DownloadBatchRequest {
            remote_paths: names.iter().map(|name| format!("/tree/{name}")).collect(),
            local_dir: to.to_string_lossy().into_owned(),
            conflict_policy: None,
            files_only: Some(true),
            relative_paths: Some(names.clone()),
        };
        let queued = if sync {
            super::enqueue_sync_downloads(observer.clone(), Arc::clone(&l.state), &l.profile_id, request, None, files(&tree).iter().map(|(name, _)| std::fs::metadata(tree.join(name)).ok().map(|meta| meta.len())).collect())
        } else {
            super::enqueue_download_batch_for_profile(observer.clone(), Arc::clone(&l.state), &l.profile_id, request)
        };
        let deadline = Instant::now() + Duration::from_secs(25);
        while app_db::has_active_transfers(&l.state.db_path).unwrap() || l.state.active_transfer_count.load(Ordering::SeqCst) > 0 {
            assert!(Instant::now() < deadline, "the files did not end");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(files(&to), files(&tree), "sync: {sync}");
        assert_eq!(l.bundled(&queued.data.unwrap()), names.len(), "sync: {sync}");
    }
}

/// Content that is not the file SFTP shows never reaches the disk: a shell with another root, a damaged answer, no tar.
#[test]
fn files_that_come_together_are_checked_and_else_come_alone() {
    let _pin = super::stall_watchdog::tests::live::pinned("russh");
    for mode in ["other-files", "damaged", "refuse"] {
        let l = live();
        std::fs::write(format!("{}.bundle-mode", l.server_root.display()), mode).unwrap();
        let tree = make_tree(&l.server_root);
        let to = l.local.join("tree");
        let rows = l.run_files(&tree, &to);
        assert!(rows.iter().all(|row| row.status == "completed" && row.error.is_none()), "{mode}: {rows:?}");
        assert_eq!(files(&to), files(&tree), "{mode}");
        assert_eq!(l.bundled(&rows), 0, "{mode}");
    }
}
