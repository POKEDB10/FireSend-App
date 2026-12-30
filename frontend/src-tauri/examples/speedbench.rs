//! Speed bench driver for `tools/speedbench` (round 16, measure only).
//!
//! Drives the same code the GUI's IPC commands call, in-process and without a window:
//! - downloads: `transfer::enqueue_download_batch` (IPC `transfer_enqueue_download_batch`, used by FileBrowser)
//! - uploads: `transfer::enqueue_uploads` (IPC `transfer_enqueue_upload`)
//!   Both write the queue row, then `maybe_start_next` -> `app_db::claim_next_queued_transfer` -> engine -> finalize.
//! - remote delete: `delete_engine::run_delete_job_sync` (the `delete_enqueue` job body, `run_delete_job`, same
//!   worker count; only the progress emitter is absent)
//! - local delete: `local_fs::delete_path` (IPC `local_delete`, permanent delete)
//! - list / rename: `ssh::remote_list` / `ssh::remote_rename` (IPC `remote_list` / `remote_rename`)
//!
//! The connection is opened like `ssh::connection_open` (ssh2 primary session + `prime_session_pool`), except that
//! the password goes only to the in-process secret cache: the OS keyring is never written.
//! The progress observer mirrors `TauriTransferObserver` (every progress frame is serialized and pushed to the
//! state's `ProgressBatcher`) and the batcher's own emit loop (`ProgressBatcher::run`, what `start_ticker` runs)
//! records when a transfer first appears in a `desktop:transfer-progress-batch`.
//!
//! An example, not a `[[bin]]`, so it never ships in the packages. Output: one JSON object per line on stdout,
//! times in Unix epoch nanoseconds (the harness polls files with the same clock).
//!
//! Usage: speedbench --host H --port P --user U --data-dir DIR [--no-exec] [--prewarm-ms N]
//!                   [--settings-json '{"pipelineDepth":128}'] <op> [args]   (password in SPEEDBENCH_PASSWORD)
//!   download <local_dir> <remote_path>...   upload <remote_dir> <local_path>...
//!   delete-remote <remote_path>   delete-local <local_path>   list <remote_path>
//!   rename <remote_dir> <count> <from_prefix> <to_prefix>   (names are <prefix><i:03>)
//!   soak <local_dir> <remote_dir> <minutes> [event_secs]   (round 16b: folder up + previous folder down per cycle, SHA-256
//!     of every file; a pause/resume and a cancel every event_secs, default 600; both folders must be empty scratch folders)
//!   db-bench [rows]   (no server: cost of app_db::upsert_transfer, 1 and 16 threads)

use firesend_desktop::{
    app_db, delete_engine, local_fs,
    models::{
        DownloadBatchRequest, HostKeyTrustInput, ProfileInput, TransferCommandRequest, TransferListItem, TransferSettings,
        UploadRequest,
    },
    progress_batcher::ProgressBatcher,
    ssh,
    state::{AppState, ManagedSession},
    transfer::{self, TransferObserver},
};
use secrecy::SecretString;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn now_ns() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

#[derive(Clone)]
struct Out(mpsc::Sender<String>);

impl Out {
    fn emit(&self, mut value: Value) {
        value["t"] = json!(now_ns().to_string());
        let _ = self.0.send(value.to_string());
    }
}

fn start_writer() -> (Out, thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<String>();
    let handle = thread::spawn(move || {
        // Never hold stdout's lock: the engine prints a line when a download resumes and would wait for it forever.
        let mut out = std::io::BufWriter::new(std::io::stdout());
        // Flush whenever the queue is drained, so a hung run still leaves its events behind.
        while let Ok(line) = rx.recv() {
            let _ = writeln!(out, "{line}");
            while let Ok(line) = rx.try_recv() {
                let _ = writeln!(out, "{line}");
            }
            let _ = out.flush();
        }
    });
    (Out(tx), handle)
}

struct BenchObserver {
    out: Out,
    batcher: Arc<ProgressBatcher>,
    batched: Mutex<HashSet<String>>,
    /// Log every item and progress frame; the soak logs errors only, so the harness itself does not grow.
    per_item: bool,
    terminal: AtomicUsize,
}

impl BenchObserver {
    fn line(&self, ev: &str, t: &TransferListItem) {
        if !self.per_item && ev != "error" {
            return;
        }
        self.out.emit(json!({
            "ev": ev, "id": t.id, "status": t.status, "done": t.done, "size": t.size,
            "mode": t.transport_mode, "error": t.error, "attempts": t.attempts, "name": t.name,
        }));
    }

    /// One `desktop:transfer-progress-batch` the batcher emits.
    fn batch(&self, batch: Vec<Value>) {
        if !self.per_item {
            return;
        }
        let mut batched = self.batched.lock().unwrap();
        for item in batch {
            let id = item["id"].as_str().unwrap_or_default().to_string();
            if batched.insert(id.clone()) {
                self.out.emit(json!({ "ev": "first_batch", "id": id }));
            }
        }
    }
}

impl TransferObserver for BenchObserver {
    fn on_state_changed(&self, t: &TransferListItem) {
        self.line("state", t);
    }

    fn on_progress(&self, t: &TransferListItem) {
        // Same work as TauriTransferObserver::on_progress.
        if let Ok(payload) = serde_json::to_value(t) {
            self.batcher.push(t.id.clone(), payload);
        }
        if self.per_item {
            self.out.emit(json!({ "ev": "progress", "id": t.id, "done": t.done, "size": t.size, "speed": t.speed }));
        }
    }

    fn on_completed(&self, t: &TransferListItem) {
        self.batcher.flush_item(&t.id);
        self.terminal.fetch_add(1, Ordering::SeqCst);
        self.line("completed", t);
    }

    fn on_error(&self, t: &TransferListItem) {
        self.batcher.flush_item(&t.id);
        if t.status == "permanently_failed" {
            self.terminal.fetch_add(1, Ordering::SeqCst);
        }
        self.line("error", t);
    }

    fn on_phase(&self, phase: &str, _elapsed: Duration) {
        if self.per_item {
            self.out.emit(json!({ "ev": "phase", "name": phase }));
        }
    }
}

struct Args {
    host: String,
    port: u16,
    user: String,
    data_dir: PathBuf,
    op: String,
    rest: Vec<String>,
    prewarm_ms: u64,
    /// Profile with "Allow remote exec" off (no exec-stream / tar-stream engines).
    no_exec: bool,
    /// Profile transfer settings as camelCase JSON (default: the new-profile settings), to measure a knob.
    settings_json: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut host = "127.0.0.1".to_string();
    let mut port = 2299u16;
    let mut user = "bench".to_string();
    let mut data_dir = None;
    let mut prewarm_ms = 3000u64;
    let mut no_exec = false;
    let mut settings_json = None;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let value = |i: usize| raw.get(i + 1).cloned().ok_or_else(|| format!("{} needs a value", raw[i]));
        match raw[i].as_str() {
            "--host" => host = value(i)?,
            "--port" => port = value(i)?.parse().map_err(|e| format!("--port: {e}"))?,
            "--user" => user = value(i)?,
            "--data-dir" => data_dir = Some(PathBuf::from(value(i)?)),
            "--settings-json" => settings_json = Some(value(i)?),
            "--prewarm-ms" => prewarm_ms = value(i)?.parse().map_err(|e| format!("--prewarm-ms: {e}"))?,
            "--no-exec" => {
                no_exec = true;
                i += 1;
                continue;
            }
            other => {
                positional.push(other.to_string());
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    if positional.is_empty() {
        return Err("missing operation".into());
    }
    let op = positional.remove(0);
    Ok(Args {
        host,
        port,
        user,
        data_dir: data_dir.ok_or("--data-dir is required (scratch folder, never the real app data)")?,
        op,
        rest: positional,
        prewarm_ms,
        no_exec,
        settings_json,
    })
}

fn build_state(data_dir: &std::path::Path) -> Result<Arc<AppState>, String> {
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let db_path = data_dir.join("speedbench.sqlite");
    app_db::init(&db_path)?;
    // As main.rs build_state: saved app settings, else the app defaults.
    let defaults = app_db::get_transfer_settings(&db_path).ok().flatten().unwrap_or_else(TransferSettings::app_defaults);
    ssh::apply_connect_settings(&defaults);
    Ok(Arc::new(AppState {
        db_path,
        started_at: chrono::Utc::now().timestamp_millis(),
        sessions: Mutex::new(HashMap::new()),
        session_pools: Mutex::new(HashMap::new()),
        active_session_id: Mutex::new(None),
        active_profile_id: Mutex::new(None),
        secondary_session_id: Mutex::new(None),
        active_transfers: Mutex::new(HashMap::new()),
        queue_enqueue_lock: Mutex::new(()),
        auto_sync_jobs: Mutex::new(HashMap::new()),
        active_terminals: Mutex::new(HashMap::new()),
        active_transfer_count: AtomicUsize::new(0),
        is_quitting: AtomicBool::new(false),
        close_to_tray_when_idle: AtomicBool::new(false),
        default_transfer_settings: Mutex::new(defaults),
        transfer_autotune: Mutex::new(Default::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    }))
}

/// Trust the server the way the UI does (HOST_KEY_UNKNOWN -> trust_host_key), then connect like connection_open.
fn connect(state: &Arc<AppState>, args: &Args, password: &str, out: &Out) -> Result<String, String> {
    let t = Instant::now();
    let refused = ssh::open_session_raw_verified(&args.host, args.port as i64, "probe", None, None, None, None)
        .err()
        .ok_or("connect to an untrusted host was not refused")?;
    let details: Value = serde_json::from_str(&refused).map_err(|_| format!("not HOST_KEY_UNKNOWN: {refused}"))?;
    let trusted = ssh::trust_host_key(
        &state.db_path,
        &HostKeyTrustInput {
            host: details["host"].as_str().unwrap_or_default().to_string(),
            fingerprint: details["receivedFingerprint"].as_str().unwrap_or_default().to_string(),
        },
    );
    if !trusted.ok {
        return Err(format!("trust_host_key: {:?}", trusted.error));
    }

    // A new profile as ConnectionSidebar saves it: remote exec on (unless --no-exec), SHA-256 verify off, no conflict policy.
    let profile = app_db::save_profile(
        &state.db_path,
        &ProfileInput {
            id: Some("speedbench".into()),
            name: "speedbench".into(),
            host: args.host.clone(),
            port: args.port as i64,
            username: args.user.clone(),
            auth_kind: "password".into(),
            default_remote_path: "/".into(),
            allow_remote_exec: !args.no_exec,
            transfer_settings: match &args.settings_json {
                Some(raw) => serde_json::from_str(raw).map_err(|e| format!("--settings-json: {e}"))?,
                None => TransferSettings { integrity_verify_sha256: Some(false), ..Default::default() },
            },
            protocol: Some(Some("sftp".into())),
            ..Default::default()
        },
    )?;
    let secret = Arc::new(SecretString::from(password.to_string()));
    ssh::set_ephemeral_secret(&profile.id, Some(Arc::clone(&secret)), None, None);
    let host_id = app_db::canonical_host_key_id(&profile.host, profile.port as u16);
    let fingerprint = app_db::get_host_key(&state.db_path, &host_id).unwrap_or_default();
    let session = ssh::open_session_raw_verified(
        &profile.host,
        profile.port,
        &profile.username,
        Some(password),
        None,
        None,
        fingerprint.as_deref(),
    )?;
    let sftp = session.sftp().map_err(|e| e.to_string())?;
    let session_id = "speedbench-session".to_string();
    let managed = ManagedSession {
        session_id: session_id.clone(),
        profile: profile.clone(),
        password: Some(Arc::clone(&secret)),
        private_key: None,
        passphrase: None,
        fingerprint: fingerprint.unwrap_or_default(),
        db_path: state.db_path.clone(),
        session,
        sftp,
        last_used: Instant::now(),
    };
    state.sessions.lock().unwrap().insert(session_id.clone(), Arc::new(Mutex::new(managed)));
    *state.active_session_id.lock().unwrap() = Some(session_id);
    ssh::prime_session_pool(state, &profile, Some(secret), None, None);
    out.emit(json!({ "ev": "connected", "ms": t.elapsed().as_millis() as u64 }));
    Ok(profile.id)
}

fn db_item(id: &str) -> TransferListItem {
    let now = chrono::Utc::now().timestamp_millis();
    TransferListItem {
        id: id.into(),
        profile_id: "speedbench".into(),
        name: id.into(),
        direction: "down".into(),
        status: "queued".into(),
        local_path: Some(format!("C:/x/{id}")),
        remote_path: format!("/data/{id}"),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: None,
        transport_mode: None,
        stream_count: None,
        folder_files: None,
        block_size: None,
        scheduler_lane: None,
        size: 16384,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: false,
        session_label: None,
        resume_capable: true,
        error: None,
        attempts: 0,
        started_at: now,
        updated_at: now,
    }
}

fn summary(state: &AppState) -> Value {
    let rows = app_db::list_transfers(&state.db_path).unwrap_or_default();
    let mut by_status: HashMap<String, usize> = HashMap::new();
    let mut by_mode: HashMap<String, usize> = HashMap::new();
    let mut errors = Vec::new();
    for row in &rows {
        *by_status.entry(row.status.clone()).or_default() += 1;
        *by_mode.entry(row.transport_mode.clone().unwrap_or_else(|| "-".into())).or_default() += 1;
        if row.status != "completed" && errors.len() < 5 {
            errors.push(json!({ "name": row.name, "status": row.status, "error": row.error }));
        }
    }
    json!({ "rows": rows.len(), "by_status": by_status, "by_mode": by_mode, "errors": errors,
            "russh_success": state.russh_success_count.load(Ordering::SeqCst),
            "russh_fallback": state.russh_fallback_count.load(Ordering::SeqCst) })
}

fn wait_transfers_idle(state: &AppState, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let mut idle_since: Option<Instant> = None;
    while Instant::now() < deadline {
        let busy = state.active_transfer_count.load(Ordering::SeqCst) > 0
            || app_db::has_active_transfers(&state.db_path).unwrap_or(true);
        if busy {
            idle_since = None;
        } else if idle_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(300) {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

/// Own process: resident and anonymous memory (KiB), threads, open descriptors. Linux only (null elsewhere).
fn own_resources() -> Value {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |key: &str| {
        status.lines().find_map(|l| l.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok())
    };
    json!({ "rss_kb": field("VmRSS:"), "anon_kb": field("RssAnon:"), "threads": field("Threads:"),
            "fds": std::fs::read_dir("/proc/self/fd").ok().map(|d| d.count()) })
}

/// SHA-256 of every file below `root`, by relative path.
fn hash_tree(root: &Path) -> Result<BTreeMap<PathBuf, String>, String> {
    let mut hashes = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let mut hasher = Sha256::new();
            let mut file = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            std::io::copy(&mut file, &mut hasher).map_err(|e| format!("{}: {e}", path.display()))?;
            let name = path.strip_prefix(root).map_err(|e| e.to_string())?.to_path_buf();
            hashes.insert(name, hex::encode(hasher.finalize()));
        }
    }
    Ok(hashes)
}

/// The soak's folder: 1 x 64 MiB, 4 x 8 MiB, 200 x 16 KiB. Later calls stamp the cycle into every file, so a file
/// left over from another cycle never passes the hash check.
fn write_source(dir: &Path, cycle: u64) -> Result<(), String> {
    let sizes = std::iter::once(64usize << 20).chain(std::iter::repeat_n(8 << 20, 4)).chain(std::iter::repeat_n(16 << 10, 200));
    for (i, size) in sizes.enumerate() {
        let path = dir.join(format!("f{i:03}.bin"));
        let write = || -> std::io::Result<()> {
            if !path.exists() {
                let mut x = 0x9E37_79B9_7F4A_7C15_u64 ^ (i as u64 + 1);
                let mut data = Vec::with_capacity(size);
                while data.len() < size {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    data.extend_from_slice(&x.to_le_bytes());
                }
                std::fs::write(&path, data)?;
            }
            let mut file = std::fs::OpenOptions::new().write(true).open(&path)?;
            for at in [0, size / 2, size - 8] {
                file.seek(SeekFrom::Start(at as u64))?;
                file.write_all(&cycle.to_le_bytes())?;
            }
            Ok(())
        };
        write().map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

fn is_empty_dir(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none())
}

/// Mixed queue in one process until `total` is over. One JSON line per cycle (the heartbeat). A wrong hash, a missing
/// or extra file or a hung queue ends the soak with an error; a failed item is counted and reported.
fn soak(
    state: &Arc<AppState>,
    observer: &Arc<dyn TransferObserver>,
    out: &Out,
    local: &Path,
    remote: &str,
    total: Duration,
    event_every: Duration,
) -> Result<(), String> {
    let source = local.join("src");
    let down = local.join("down");
    for dir in [&source, &down] {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        if !is_empty_dir(dir) {
            return Err(format!("{} is not empty", dir.display()));
        }
    }
    let download = |remote_path: String, dir: &Path| {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let res = transfer::enqueue_download_batch(
            Arc::clone(observer),
            Arc::clone(state),
            DownloadBatchRequest {
                remote_paths: vec![remote_path],
                local_dir: dir.to_string_lossy().into_owned(),
                conflict_policy: None,
                files_only: None,
                relative_paths: None,
            },
        );
        res.data.filter(|_| res.ok).ok_or_else(|| format!("enqueue download: {:?}", res.error))
    };
    let idle = |what: &str| match wait_transfers_idle(state, Duration::from_secs(900)) {
        true => Ok(()),
        false => Err(format!("{what}: queue not idle after 15 min: {}", summary(state))),
    };

    let start = Instant::now();
    let mut next_event = event_every;
    let mut previous: Option<BTreeMap<PathBuf, String>> = None;
    let (mut verified, mut failed, mut retried, mut cycle) = (0usize, 0usize, 0usize, 0u64);
    while start.elapsed() < total {
        let t = Instant::now();
        write_source(&source, cycle)?;
        let expected = hash_tree(&source)?;
        let name = format!("c{cycle}");
        let made = ssh::remote_mkdir(state, remote, &name);
        if !made.ok {
            return Err(format!("mkdir {name}: {:?}", made.error));
        }
        let queued = Instant::now();
        let up = transfer::enqueue_uploads(
            Arc::clone(observer),
            Arc::clone(state),
            UploadRequest {
                local_paths: vec![source.to_string_lossy().into_owned()],
                remote_dir: format!("{remote}/{name}"),
                conflict_policy: None,
                relative_paths: None,
            },
        );
        if !up.ok {
            return Err(format!("enqueue upload: {:?}", up.error));
        }
        let previous_name = format!("c{}", cycle.wrapping_sub(1));
        let down_dir = down.join(&previous_name);
        if previous.is_some() {
            download(format!("{remote}/{previous_name}/src"), &down_dir)?;
        }

        let event = start.elapsed() >= next_event && previous.is_some();
        if event {
            next_event += event_every;
            thread::sleep(Duration::from_millis(500));
            let res = transfer::pause_all(observer.as_ref(), state);
            let stopping = Instant::now();
            while state.active_transfer_count.load(Ordering::SeqCst) > 0 && stopping.elapsed() < Duration::from_secs(60) {
                thread::sleep(Duration::from_millis(20));
            }
            let stop_ms = stopping.elapsed().as_millis() as u64;
            let active = state.active_transfer_count.load(Ordering::SeqCst);
            let paused = summary(state)["by_status"]["paused"].clone();
            thread::sleep(Duration::from_secs(5));
            let resumed = transfer::resume_all(Arc::clone(observer), Arc::clone(state));
            out.emit(json!({ "ev": "soak_pause", "cycle": cycle, "pause": res.data, "still_active": active,
                             "stop_ms": stop_ms, "paused_rows": paused, "resume": resumed.data }));
            // Everything that was paused must be running again without a second "Resume all".
            thread::sleep(Duration::from_secs(2));
            let (rows, _) = app_db::list_transfers_paginated(&state.db_path, Some(1000), None)?;
            let left: Vec<_> = rows.into_iter().filter(|r| r.status == "paused").collect();
            if !left.is_empty() {
                let shown: Vec<_> = left.iter().take(5).map(|r| json!({ "name": r.name, "direction": r.direction,
                    "started_at": r.started_at, "updated_at": r.updated_at, "done": r.done })).collect();
                out.emit(json!({ "ev": "soak_still_paused", "cycle": cycle, "count": left.len(), "first": shown }));
                transfer::resume_all(Arc::clone(observer), Arc::clone(state));
            }
        }
        idle("cycle")?;
        let transfer_s = queued.elapsed().as_secs_f64();

        let (rows, _) = app_db::list_transfers_paginated(&state.db_path, Some(1000), None)?; // a cycle queues about 210
        retried += rows.iter().filter(|r| r.attempts > 1).count();
        let bad: Vec<_> = rows.iter().filter(|r| r.status != "completed").collect();
        if !bad.is_empty() {
            failed += bad.len();
            let shown: Vec<_> = bad.iter().take(5).map(|r| json!({ "name": r.name, "status": r.status, "error": r.error })).collect();
            out.emit(json!({ "ev": "soak_failed_items", "cycle": cycle, "count": bad.len(), "first": shown }));
        }
        let bytes: u64 = rows.iter().filter(|r| r.status == "completed").map(|r| r.size).sum();
        if let Some(want) = &previous {
            let got = hash_tree(&down_dir.join("src"))?;
            if &got != want {
                let wrong: Vec<_> = want.iter().filter(|(k, v)| got.get(*k) != Some(*v)).map(|(k, _)| k).take(5).collect();
                let extra: Vec<_> = got.keys().filter(|k| !want.contains_key(*k)).take(5).collect();
                return Err(format!("cycle {cycle}: SHA-256 check failed; wrong or missing {wrong:?}, extra {extra:?}"));
            }
            verified += got.len();

            if event {
                // Cancel a running 64 MiB download: it must end cancelled and leave nothing behind.
                let dir = down.join("cancelled");
                let id = download(format!("{remote}/{previous_name}/src/f000.bin"), &dir)?.first().ok_or("nothing queued")?.id.clone();
                let waiting = Instant::now();
                while !state.active_transfers.lock().unwrap().contains_key(&id) && waiting.elapsed() < Duration::from_secs(30) {
                    thread::sleep(Duration::from_millis(5));
                }
                thread::sleep(Duration::from_millis(200));
                let request = TransferCommandRequest { transfer_id: id.clone() };
                let _ = transfer::cancel(observer.as_ref(), state, &request);
                idle("cancel")?;
                let status = app_db::list_transfers(&state.db_path)?.into_iter().find(|r| r.id == id).map(|r| r.status);
                let left: Vec<_> = hash_tree(&dir)?.into_keys().collect();
                out.emit(json!({ "ev": "soak_cancel", "cycle": cycle, "status": status, "left_behind": left }));
                if status.as_deref() == Some("cancelled") && !left.is_empty() {
                    return Err(format!("cancelled download left {left:?}"));
                }
                app_db::delete_transfer(&state.db_path, &id)?;
                std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
            }
            std::fs::remove_dir_all(&down_dir).map_err(|e| e.to_string())?;
            let gone = delete_engine::run_delete_job_sync(Arc::clone(state), "speedbench", vec![format!("{remote}/{previous_name}")])?;
            if gone.failed_items > 0 {
                return Err(format!("remote delete: {:?}", gone.error));
            }
        }
        app_db::clear_completed_transfers(&state.db_path)?;
        out.emit(json!({ "ev": "soak_cycle", "cycle": cycle, "elapsed_s": start.elapsed().as_secs(),
            "cycle_s": t.elapsed().as_secs_f64(), "transfer_s": transfer_s, "mb": bytes as f64 / 1e6, "event": event,
            "files_verified": verified, "failed_items": failed, "retried_items": retried, "own": own_resources(),
            "russh_fallback": state.russh_fallback_count.load(Ordering::SeqCst) }));
        previous = Some(expected);
        cycle += 1;
    }
    out.emit(json!({ "ev": "soak_end", "ok": failed == 0, "cycles": cycle, "files_verified": verified,
                     "failed_items": failed, "retried_items": retried, "elapsed_s": start.elapsed().as_secs() }));
    match failed {
        0 => Ok(()),
        n => Err(format!("{n} items did not complete")),
    }
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let password = std::env::var("SPEEDBENCH_PASSWORD").map_err(|_| "set SPEEDBENCH_PASSWORD")?;
    let (out, writer) = start_writer();
    let result = run_op(&args, &password, &out);
    if let Err(err) = &result {
        out.emit(json!({ "ev": "fatal", "error": err }));
    }
    drop(out);
    let _ = writer.join();
    result
}

fn run_op(args: &Args, password: &str, out: &Out) -> Result<(), String> {
    let state = build_state(&args.data_dir)?;
    out.emit(json!({ "ev": "start", "op": args.op, "engine": std::env::var("FIRESEND_SSH_ENGINE").unwrap_or_else(|_| "russh".into()) }));
    if args.op == "db-bench" {
        // Cost of the per-item queue writes a transfer makes (state upserts), alone and from 16 threads at once.
        let rows: usize = args.rest.first().and_then(|v| v.parse().ok()).unwrap_or(2000);
        for threads in [1usize, 16] {
            let t = Instant::now();
            let per = rows / threads;
            let handles: Vec<_> = (0..threads)
                .map(|th| {
                    let state = Arc::clone(&state);
                    thread::spawn(move || {
                        let mut lat = Vec::with_capacity(per);
                        for i in 0..per {
                            let mut item = db_item(&format!("db{threads}-{th}-{i}"));
                            for status in ["queued", "connecting", "running", "completed"] {
                                item.status = status.into();
                                let s = Instant::now();
                                let _ = app_db::upsert_transfer(&state.db_path, "speedbench", &item, None, None);
                                lat.push(s.elapsed().as_micros() as u64);
                            }
                        }
                        lat
                    })
                })
                .collect();
            let mut lat: Vec<u64> = handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect();
            lat.sort_unstable();
            out.emit(json!({ "ev": "db_bench", "threads": threads, "upserts": lat.len(),
                "wall_ms": t.elapsed().as_millis() as u64, "p50_us": lat[lat.len() / 2],
                "p99_us": lat[lat.len() * 99 / 100], "max_us": lat[lat.len() - 1] }));
        }
        return Ok(());
    }
    if args.op == "delete-local" {
        let path = args.rest.first().ok_or("delete-local <local_path>")?;
        out.emit(json!({ "ev": "op_start" }));
        let res = local_fs::delete_path(path);
        out.emit(json!({ "ev": "op_end", "ok": res.ok, "error": res.error }));
        return Ok(());
    }

    connect(&state, args, password, out)?;
    // The GUI lists the default folder after connecting; the user then picks files. Same here, then give the pool
    // prewarm (one russh SFTP channel, spawned by prime_session_pool) time to finish, as a user would.
    let listed = ssh::remote_list(&state, "/data");
    out.emit(json!({ "ev": "browsed", "ok": listed.ok, "error": listed.error }));
    thread::sleep(Duration::from_millis(args.prewarm_ms));

    let batcher_obs = Arc::new(BenchObserver {
        out: out.clone(),
        batcher: Arc::clone(&state.progress_batcher),
        batched: Mutex::new(HashSet::new()),
        per_item: args.op != "soak",
        terminal: AtomicUsize::new(0),
    });
    let ticker = {
        let obs = Arc::clone(&batcher_obs);
        tauri::async_runtime::spawn(Arc::clone(&state.progress_batcher).run(move |batch| obs.batch(batch)))
    };
    let observer: Arc<dyn TransferObserver> = batcher_obs.clone();

    let res = match args.op.as_str() {
        "download" => {
            let (local_dir, remote) = args.rest.split_first().ok_or("download <local_dir> <remote_path>...")?;
            out.emit(json!({ "ev": "enqueue_call" }));
            let res = transfer::enqueue_download_batch(
                Arc::clone(&observer),
                Arc::clone(&state),
                DownloadBatchRequest {
                    remote_paths: remote.to_vec(),
                    local_dir: local_dir.clone(),
                    conflict_policy: None,
                    files_only: None,
                    relative_paths: None,
                },
            );
            out.emit(json!({ "ev": "enqueue_returned", "ok": res.ok, "error": res.error,
                             "items": res.data.as_ref().map(|v| v.len()) }));
            if !res.ok {
                return Err(res.error.unwrap_or_default());
            }
            let idle = wait_transfers_idle(&state, Duration::from_secs(3600));
            out.emit(json!({ "ev": "op_end", "ok": idle, "summary": summary(&state) }));
            Ok(())
        }
        "upload" => {
            let (remote_dir, local) = args.rest.split_first().ok_or("upload <remote_dir> <local_path>...")?;
            out.emit(json!({ "ev": "enqueue_call" }));
            let res = transfer::enqueue_uploads(
                Arc::clone(&observer),
                Arc::clone(&state),
                UploadRequest {
                    local_paths: local.to_vec(),
                    remote_dir: remote_dir.clone(),
                    conflict_policy: None,
                    relative_paths: None,
                },
            );
            out.emit(json!({ "ev": "enqueue_returned", "ok": res.ok, "error": res.error,
                             "items": res.data.as_ref().map(|v| v.len()) }));
            if !res.ok {
                return Err(res.error.unwrap_or_default());
            }
            let idle = wait_transfers_idle(&state, Duration::from_secs(3600));
            out.emit(json!({ "ev": "op_end", "ok": idle, "summary": summary(&state) }));
            Ok(())
        }
        "delete-remote" => {
            let path = args.rest.first().ok_or("delete-remote <remote_path>")?;
            out.emit(json!({ "ev": "op_start" }));
            let res = delete_engine::run_delete_job_sync(Arc::clone(&state), "speedbench", vec![path.clone()]);
            match res {
                Ok(job) => out.emit(json!({ "ev": "op_end", "ok": job.failed_items == 0, "status": job.status,
                    "deleted_files": job.deleted_files, "deleted_dirs": job.deleted_dirs, "failed": job.failed_items,
                    "error": job.error })),
                Err(err) => out.emit(json!({ "ev": "op_end", "ok": false, "error": err })),
            }
            Ok(())
        }
        "list" => {
            let path = args.rest.first().ok_or("list <remote_path>")?;
            out.emit(json!({ "ev": "op_start" }));
            let res = ssh::remote_list(&state, path);
            out.emit(json!({ "ev": "op_end", "ok": res.ok, "error": res.error,
                             "entries": res.data.as_ref().map(|p| p.list.len()) }));
            // What crosses IPC: the command's JSON answer (Tauri serializes the ApiResponse the same way).
            let t = Instant::now();
            let bytes = serde_json::to_vec(&res).map(|v| v.len()).unwrap_or_default();
            out.emit(json!({ "ev": "ipc_payload", "json_bytes": bytes, "serialize_us": t.elapsed().as_micros() as u64 }));
            Ok(())
        }
        "rename" => {
            let [dir, count, from, to] = args.rest.as_slice() else {
                return Err("rename <remote_dir> <count> <from_prefix> <to_prefix>".into());
            };
            let count: usize = count.parse().map_err(|e| format!("count: {e}"))?;
            out.emit(json!({ "ev": "op_start" }));
            let mut failed = 0usize;
            let mut first_error = None;
            for i in 0..count {
                let res = ssh::remote_rename(&state, dir, &format!("{from}{i:03}"), &format!("{to}{i:03}"));
                if !res.ok {
                    failed += 1;
                    first_error.get_or_insert(res.error);
                }
            }
            out.emit(json!({ "ev": "op_end", "ok": failed == 0, "failed": failed, "error": first_error }));
            Ok(())
        }
        "soak" => {
            let [local, remote, minutes, rest @ ..] = args.rest.as_slice() else {
                return Err("soak <local_dir> <remote_dir> <minutes> [event_secs]".into());
            };
            let minutes: f64 = minutes.parse().map_err(|e| format!("minutes: {e}"))?;
            let event_secs: u64 = rest.first().map_or(Ok(600), |v| v.parse()).map_err(|e| format!("event_secs: {e}"))?;
            soak(&state, &observer, out, Path::new(local), remote, Duration::from_secs_f64(minutes * 60.0), Duration::from_secs(event_secs))
        }
        other => Err(format!("unknown operation: {other}")),
    };
    ticker.abort();
    out.emit(json!({ "ev": "end", "russh_success": state.russh_success_count.load(Ordering::SeqCst),
                     "russh_fallback": state.russh_fallback_count.load(Ordering::SeqCst) }));
    res
}

fn main() {
    firesend_desktop::share_memory_pools();
    if let Err(err) = run() {
        eprintln!("speedbench: {err}");
        std::process::exit(1);
    }
}
