use std::collections::HashMap;
use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
use std::time::Duration;
use std::path::{Path, PathBuf};
use std::thread;

use notify::{RecursiveMode, Watcher};
use tauri::{AppHandle, State, Emitter};
use uuid::Uuid;

use crate::{
    app_db,
    models::{ApiResponse, SyncWatcherState, AutoSyncStartInput, TransferListItem, RemoteDirectoryChangedPayload},
    ssh,
    state::{AppState, AutoSyncRuntime},
    transfer,
    transfer_observer::{TauriTransferObserver, TransferObserver},
};

fn canonicalize_sync_local_path(raw_path: &str) -> Result<PathBuf, String> {
    if raw_path.trim().is_empty() {
        return Err("Local sync path is required.".into());
    }
    // As it is: "work" and "work " are two folders.
    let path = PathBuf::from(raw_path);
    if !path.exists() {
        return Err("Local sync path does not exist.".into());
    }
    if !path.is_dir() {
        return Err("Local sync path must be a directory.".into());
    }
    path.canonicalize().map_err(|err| err.to_string())
}

/// Drive roots and the Windows folder. `path` comes from `canonicalize`, so it starts with `\\?\`, which is why no folder
/// was ever refused here. Program Files stays allowed: people keep games and their mods there.
#[cfg(target_os = "windows")]
fn is_system_sync_path(path: &Path) -> bool {
    let plain = |path: &Path| path.to_string_lossy().trim_start_matches(r"\\?\").to_lowercase();
    let windows = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    path.parent().is_none() || Path::new(&plain(path)).starts_with(plain(&windows))
}

#[cfg(not(target_os = "windows"))]
fn is_system_sync_path(path: &Path) -> bool {
    if path == Path::new("/") {
        return true;
    }
    let blocked_roots = [
        "/bin",
        "/boot",
        "/dev",
        "/etc",
        "/lib",
        "/lib64",
        "/proc",
        "/root",
        "/run",
        "/sbin",
        "/sys",
        "/usr",
        "/var",
    ];
    blocked_roots
        .iter()
        .any(|blocked| path == Path::new(blocked) || path.starts_with(Path::new(blocked)))
}

fn sanitize_auto_sync_local_path(raw_path: &str) -> Result<PathBuf, String> {
    let canonical = canonicalize_sync_local_path(raw_path)?;
    if is_system_sync_path(&canonical) {
        // SECURITY: Prevent auto-sync from watching system directories that could leak or flood sensitive files.
        return Err("Refusing to watch system directories for auto-sync.".into());
    }
    Ok(canonical)
}

fn sanitize_auto_sync_remote_path(raw_path: &str) -> Result<String, String> {
    if raw_path.trim().is_empty() {
        return Err("Remote sync path is required.".into());
    }
    let path = ssh::listed_remote_path(raw_path)?;
    if path.contains('\0') || path.contains('\n') || path.contains('\r') {
        return Err("Remote sync path contains invalid characters.".into());
    }
    if path.split('/').any(|segment| segment == "..") {
        // SECURITY: Block traversal components so sync targets cannot escape intended remote directory scopes.
        return Err("Remote sync path must not contain '..' segments.".into());
    }
    Ok(path)
}

#[tauri::command]
pub async fn auto_sync_start(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: AutoSyncStartInput,
) -> Result<ApiResponse<String>, String> {
    let state = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || start_new_watcher(app, state, input)).await.map_err(|e| e.to_string())?
}

fn start_new_watcher(app: AppHandle, state: Arc<AppState>, input: AutoSyncStartInput) -> Result<ApiResponse<String>, String> {
    if input.profile_id.trim().is_empty() {
        // SECURITY: Validate profile id from IPC to avoid storing malformed watcher records.
        return Ok(ApiResponse::err("Profile id is required."));
    }
    let local_path = match sanitize_auto_sync_local_path(&input.local_path) {
        Ok(path) => path,
        Err(err) => return Ok(ApiResponse::err(err)),
    };
    let remote_path = match sanitize_auto_sync_remote_path(&input.remote_path) {
        Ok(path) => path,
        Err(err) => return Ok(ApiResponse::err(err)),
    };

    let id = Uuid::new_v4().to_string();
    let db_path = state.db_path.clone();

    let record = SyncWatcherState {
        id: id.clone(),
        profile_id: input.profile_id.clone(),
        local_path: local_path.to_string_lossy().to_string(),
        remote_path,
        mirror_deletions: input.mirror_deletions,
        debounce_ms: input.debounce_ms,
        active: true,
        created_at: chrono::Utc::now().timestamp_millis(),
    };
    app_db::save_auto_sync(&db_path, &record)?;

    if let Err(err) = start_watcher(app, state, record) {
        // Not running and reported as failed: it must not come back at the next start.
        app_db::delete_auto_sync(&db_path, &id)?;
        return Err(err);
    }

    Ok(ApiResponse::ok(id))
}

#[tauri::command]
pub fn auto_sync_stop(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<ApiResponse<serde_json::Value>, String> {
    if id.trim().is_empty() {
        // SECURITY: Validate sync watcher id to prevent ambiguous stop requests.
        return Ok(ApiResponse::err("Watcher id is required."));
    }
    let mut jobs = state
        .auto_sync_jobs
        .lock()
        .map_err(|_| "Auto-sync state unavailable".to_string())?;
    if let Some(handle) = jobs.remove(&id) {
        handle.stop.store(true, Ordering::SeqCst);
    }
    drop(jobs);
    app_db::delete_auto_sync(&state.db_path, &id)?;
    Ok(ApiResponse::ok(serde_json::json!({"stopped": true})))
}

#[tauri::command(async)]
pub fn auto_sync_list(
    state: State<'_, Arc<AppState>>,
) -> Result<ApiResponse<Vec<SyncWatcherState>>, String> {
    let mut records = app_db::list_auto_sync(&state.db_path)?;
    let jobs = state
        .auto_sync_jobs
        .lock()
        .map_err(|_| "Auto-sync state unavailable".to_string())?;
    mark_running(&mut records, |id| jobs.contains_key(id));
    Ok(ApiResponse::ok(records))
}

/// `active` as stored only says that the user wants the folder watched; one that could not start is not.
fn mark_running(records: &mut [SyncWatcherState], running: impl Fn(&str) -> bool) {
    for record in records {
        record.active = running(&record.id);
    }
}

/// inotify (Linux) has one watch per folder and a per-user limit; hitting it is `MaxFilesWatch` (`ENOSPC`).
fn watch_error_message(error: &notify::Error) -> String {
    let watch_limit = match &error.kind {
        notify::ErrorKind::MaxFilesWatch => true,
        #[cfg(target_os = "linux")]
        notify::ErrorKind::Io(io) => io.raw_os_error() == Some(libc::ENOSPC),
        _ => false,
    };
    if watch_limit {
        concat!(
            "Watch error: this folder has more subfolders than the system lets one user watch ",
            "(fs.inotify.max_user_watches). Raise the limit, e.g. `sudo sysctl fs.inotify.max_user_watches=524288` ",
            "(add it to /etc/sysctl.d/ to keep it), or sync a smaller folder."
        )
        .to_string()
    } else {
        format!("Watch error: {error}")
    }
}

pub fn start_watcher(
    app: AppHandle,
    state: Arc<AppState>,
    record: SyncWatcherState,
) -> Result<(), String> {
    let stop = Arc::new(AtomicBool::new(false));
    let local_path = sanitize_auto_sync_local_path(&record.local_path)?;
    let local_path_str = local_path.to_string_lossy().to_string();
    let remote_path = sanitize_auto_sync_remote_path(&record.remote_path)?;
    let profile_id = record.profile_id.clone();
    let id = record.id.clone();

    let (tx, rx) = flume::unbounded();

    let watched = local_path_str.clone();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
        Ok(event) => {
            let _ = tx.send(event);
        }
        // E.g. a new subfolder that inotify could not watch: changes inside it are missed, so say so.
        Err(e) => eprintln!("[AUTO_SYNC] watcher error for {watched}: {}", watch_error_message(&e)),
    }).map_err(|e| format!("Failed to start watcher: {}", e))?;

    // BUGFIX: NonRecursive only watches the root folder; changes inside
    // subdirectories are completely invisible to the watcher.  Recursive mode
    // is required for any real folder-sync use-case.
    watcher.watch(&local_path, RecursiveMode::Recursive)
           .map_err(|e| watch_error_message(&e))?;

    let runtime = AutoSyncRuntime {
        id: id.clone(),
        profile_id: profile_id.clone(),
        local_path: local_path_str.clone(),
        remote_path: remote_path.clone(),
        mirror_deletions: record.mirror_deletions,
        stop: Arc::clone(&stop),
    };

    state
        .auto_sync_jobs
        .lock()
        .map_err(|_| "Auto-sync state unavailable".to_string())?
        .insert(id.clone(), runtime);

    let stop_thread = Arc::clone(&stop);
    let state_clone = Arc::clone(&state);
    let id_for_cleanup = id.clone();
    // Capture mirror_deletions and debounce_ms from the record before the move closure takes ownership.
    let mirror_deletions = record.mirror_deletions;
    let debounce_ms = record.debounce_ms.unwrap_or(100).clamp(25, 5000);

    // Spawn Server -> Client watcher (Tier 1 inotifywait / Tier 2 fast SFTP fingerprint poll)
    start_remote_watcher(
        app.clone(),
        Arc::clone(&state),
        profile_id.clone(),
        remote_path.clone(),
        Arc::clone(&stop),
    );

    thread::spawn(move || {
        let _keep_watcher = watcher;
        // Pre-warm russh session + SFTP pool so sync events hit an already-warm channel
        if !other_kind(&state_clone, &profile_id) && crate::ssh::should_use_russh(&state_clone, &profile_id) {
            if let Ok(pool) = crate::ssh::ensure_session_pool(&state_clone, &profile_id) {
                tauri::async_runtime::spawn(async move {
                    crate::russh_client::russh_pool_prewarm_sftp(&pool).await;
                });
            }
        }
        let folder = WatchedFolder { profile_id: &profile_id, local_root: &local_path, remote_root: &remote_path, mirror_deletions, stop: &stop_thread };
        let observer = TauriTransferObserver::new_arc(&app, Arc::clone(&state_clone.progress_batcher));
        let mut pending: HashMap<PathBuf, bool> = HashMap::new();

        while !stop_thread.load(Ordering::SeqCst) {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(event) => {
                    note_event(&mut pending, event);
                    // Single-window deadline coalesce
                    let deadline = std::time::Instant::now() + Duration::from_millis(debounce_ms);
                    while let Ok(event) = rx.recv_deadline(deadline) {
                        note_event(&mut pending, event);
                    }
                }
                Err(flume::RecvTimeoutError::Timeout) => {}
                Err(flume::RecvTimeoutError::Disconnected) => break,
            }
            if !pending.is_empty() {
                pending = send_changes(&state_clone, &folder, pending, &observer);
            }
        }

        if let Ok(mut jobs) = state_clone.auto_sync_jobs.lock() {
            // BUG FIX: Ensure crashed/stopped watcher threads are removed from in-memory runtime state.
            jobs.remove(&id_for_cleanup);
        }
    });

    Ok(())
}

/// Remembers the changed paths; `true`: the path was removed or renamed away at some point.
fn note_event(pending: &mut HashMap<PathBuf, bool>, event: notify::Event) {
    use notify::event::{EventKind, ModifyKind, RenameMode};
    let removed = matches!(
        event.kind,
        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From | RenameMode::Both))
    );
    let arrived = matches!(event.kind, EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Both | RenameMode::Any)));
    for path in event.paths {
        // A folder moved in or renamed comes as one event, with none for the files in it.
        if arrived && path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            for file in walkdir::WalkDir::new(&path).into_iter().flatten().filter(|entry| entry.file_type().is_file()) {
                pending.entry(file.into_path()).or_default();
            }
        }
        *pending.entry(path).or_default() |= removed;
    }
}

/// How long a watched folder waits after a deletion that found no connection.
const OFFLINE_PAUSE: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(15) };

/// A local folder whose changes go to a folder on the server.
pub(crate) struct WatchedFolder<'a> {
    pub(crate) profile_id: &'a str,
    pub(crate) local_root: &'a Path,
    pub(crate) remote_root: &'a str,
    pub(crate) mirror_deletions: bool,
    /// Set by "Stop": nothing more is sent, also not what was noticed before.
    pub(crate) stop: &'a AtomicBool,
}

impl WatchedFolder<'_> {
    fn remote_path(&self, local: &Path) -> Option<String> {
        let rel = local.strip_prefix(self.local_root).ok().filter(|rel| !rel.as_os_str().is_empty())?;
        let names: Vec<&str> = rel.iter().map(std::ffi::OsStr::to_str).collect::<Option<_>>()?;
        Some(format!("{}/{}", self.remote_root.trim_end_matches('/'), names.join("/")))
    }
}

/// Without the `\\?\` that `canonicalize` puts before a path on Windows.
fn plain_path(path: &str) -> &str {
    path.strip_prefix(r"\\?\").unwrap_or(path)
}

/// Sends the changed paths by what is on disk now, not by what the events said: a file is uploaded, a removed path that
/// is really gone is deleted on the server (only with `mirror_deletions`). Returns the changes that have to wait, because
/// a transfer to the same place is running.
pub(crate) fn send_changes(
    state: &Arc<AppState>,
    folder: &WatchedFolder,
    changed: HashMap<PathBuf, bool>,
    observer: &Arc<dyn TransferObserver>,
) -> HashMap<PathBuf, bool> {
    let unfinished = match app_db::list_unfinished_transfers(&state.db_path) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!("[AUTO_SYNC] the transfer list could not be read, trying again: {err}");
            return changed;
        }
    };
    // Per target on the server the uploads to it: the file each sends, and whether it runs now.
    let mut uploads: HashMap<&str, Vec<(&str, bool)>> = HashMap::new();
    for row in unfinished.iter().filter(|row| row.direction == "up" && row.profile_id == folder.profile_id) {
        let runs = matches!(row.status.as_str(), "connecting" | "running" | "finalizing");
        uploads.entry(&row.remote_path).or_default().push((plain_path(row.local_path.as_deref().unwrap_or_default()), runs));
    }
    let runs = |remote: &str| uploads.get(remote).is_some_and(|rows| rows.iter().any(|(_, runs)| *runs));

    let (mut waiting, mut deletes, mut queued, mut sent) = (HashMap::new(), Vec::new(), false, false);
    for (path, removed) in changed {
        if folder.stop.load(Ordering::SeqCst) {
            break;
        }
        let gone = |path: &Path| matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
        if path.is_file() {
            // The real path: a link to a file outside the folder is not sent.
            let Some((local, remote)) = path.canonicalize().ok().and_then(|p| folder.remote_path(&p).map(|r| (p, r))) else { continue };
            let own = local.to_string_lossy();
            match uploads.get(remote.as_str()) {
                // One that waits sends the newest file by itself, if it is this file.
                Some(rows) if !runs(&remote) && rows.iter().any(|(file, _)| *file == plain_path(&own)) => {}
                Some(_) => drop(waiting.insert(path, removed)),
                None => {
                    queued |= send_file(state, folder.profile_id, &local, remote);
                    sent = true;
                }
            }
        } else if removed && folder.mirror_deletions && gone(&path) {
            let Some(remote) = folder.remote_path(&path) else { continue };
            if runs(&remote) {
                waiting.insert(path, removed);
            } else {
                deletes.push((path, remote));
            }
        }
    }

    // An unplugged drive or a moved root is not a deletion of what was in it.
    if !deletes.is_empty() && !folder.stop.load(Ordering::SeqCst) && folder.local_root.is_dir() {
        sent = true;
        let targets: Vec<String> = deletes.iter().map(|(_, target)| target.clone()).collect();
        // No connection: the files would stay on the server for ever. Asked again after a while.
        if !delete_files(state, folder.profile_id, targets) {
            waiting.extend(deletes.into_iter().map(|(path, _)| (path, true)));
            let again = std::time::Instant::now() + OFFLINE_PAUSE;
            while std::time::Instant::now() < again && !folder.stop.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    if sent {
        observer.on_list_changed(&serde_json::Value::Null);
    }
    if queued {
        transfer::maybe_start_next(Arc::clone(observer), Arc::clone(state));
    }
    waiting
}

/// Whether this is a server that is not SFTP.
fn other_kind(state: &AppState, profile_id: &str) -> bool {
    matches!(crate::remote::for_profile(state, profile_id), Ok(Some(_)) | Err(_))
}

/// False: the server was not reached, so nothing is decided yet.
fn delete_files(state: &AppState, profile_id: &str, deletes: Vec<String>) -> bool {
    match crate::remote::for_profile(state, profile_id) {
        Ok(Some(remote)) => {
            for target in &deletes {
                // A WebDAV server would delete a folder with everything in it.
                let gone = remote.store.stat(target).and_then(|now| if now.is_dir && !now.is_link { Err(crate::remote::RemoteError::Refused("it is a folder on the server now".into())) } else { remote.store.delete_file(target) });
                if let Err(err) = gone.or_else(|err| if err == crate::remote::RemoteError::NotFound { Ok(()) } else { Err(err) }) {
                    eprintln!("[AUTO_SYNC] {target} was not deleted: {err}");
                    if matches!(err, crate::remote::RemoteError::Temporary(_)) {
                        return false;
                    }
                }
            }
            true
        }
        Err(err) => {
            eprintln!("[AUTO_SYNC] nothing was deleted: {err}");
            true
        }
        Ok(None) => {
            let targets = deletes.clone();
            let removed = crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, |mut stream| async move {
                crate::russh_client::russh_remote_remove_files_pipelined(&mut stream, &targets).await
            });
            removed.is_ok()
                || ssh::with_transfer_sftp(state, profile_id, |sftp| {
                    for target in &deletes {
                        let _ = sftp.unlink(Path::new(target));
                    }
                    Ok::<(), String>(())
                })
                .is_ok()
        }
    }
}

/// Sends one changed file and records it in the transfer list. True: it was queued instead of sent.
fn send_file(state: &Arc<AppState>, profile_id: &str, local: &Path, remote: String) -> bool {
    let local_file = local.to_string_lossy().into_owned();
    let size = std::fs::metadata(local).map(|m| m.len()).unwrap_or(0);
    let now = chrono::Utc::now().timestamp_millis();
    let mut item = TransferListItem {
        id: Uuid::new_v4().to_string(),
        profile_id: profile_id.to_string(),
        name: local.file_name().and_then(|n| n.to_str()).unwrap_or("unknown").to_string(),
        direction: "up".to_string(),
        status: "queued".to_string(),
        local_path: Some(local_file.clone()),
        remote_path: remote.clone(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: None,
        size,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: size == 0,
        session_label: Some("auto-sync".to_string()),
        transport_mode: None,
        stream_count: None,
        folder_files: None,
        block_size: None,
        scheduler_lane: None,
        resume_capable: true,
        error: None,
        attempts: 0,
        started_at: now,
        updated_at: now,
    };
    // Fast-path: for small delta files (<= 1 MiB), write directly over the
    // pre-warmed russh SFTP pool with atomic rename, avoiding queue scheduler lag.
    let done = size <= 1024 * 1024
        && !other_kind(state, profile_id)
        && ssh::should_use_russh(state, profile_id)
        && fast_put_small(state, profile_id, &local_file, &remote).is_ok();
    if done {
        item.status = "completed".to_string();
        item.done = size;
        item.completed_at = Some(chrono::Utc::now().timestamp_millis());
    }
    if let Err(err) = app_db::upsert_transfer(&state.db_path, profile_id, &item, None, None) {
        eprintln!("[AUTO_SYNC] {local_file} could not be added to the transfer list: {err}");
    }
    !done
}

/// Spawns a background task monitoring remote server filesystem changes.
pub fn start_remote_watcher(
    app: AppHandle,
    state: Arc<AppState>,
    profile_id: String,
    remote_path: String,
    stop: Arc<AtomicBool>,
) {
    tauri::async_runtime::spawn(async move {
        let changed = |events: Vec<String>| {
            let payload = RemoteDirectoryChangedPayload { profile_id: profile_id.clone(), path: remote_path.clone(), events };
            let _ = app.emit("remote:directory-changed", payload);
        };
        while watch_remote(&state, &profile_id, &remote_path, &stop, &changed).await {
            // What changed below the folder meanwhile, nobody saw.
            changed(vec!["poll-diff".to_string()]);
        }
    });
}

/// Until `stop`, or until a server that did tell its changes answers again after its connection had ended (`true`): only
/// its own messages cover the folders below.
pub(crate) async fn watch_remote(state: &Arc<AppState>, profile_id: &str, remote_path: &str, stop: &AtomicBool, changed: &(impl Fn(Vec<String>) + Sync)) -> bool {
    // Tier 1: the server tells us (inotifywait), until it cannot or the connection ends.
    let mut told = false;
    let other = other_kind(state, profile_id);
    if !other && crate::ssh::get_profile_allows_exec(state, profile_id) {
        if let Ok(pool) = crate::ssh::ensure_session_pool(state, profile_id) {
            if let Ok((mut channel, _place)) = crate::russh_client::russh_pool_open_exec(&pool).await {
                if channel.exec(true, inotify_command(remote_path)).await.is_ok() {
                    let started = std::time::Instant::now();
                    report_changes(&mut channel, stop, changed).await;
                    // Without inotifywait, or at its limit, it ends at once.
                    told = started.elapsed() > TOLD_AFTER;
                    let _ = channel.close().await;
                }
            }
        }
    }

    // Tier 2: list the folder again and again and compare.
    let mut before: Option<HashMap<String, (u64, i64)>> = None;
    let mut pause = POLL_EVERY;
    loop {
        let wait_until = std::time::Instant::now() + pause;
        while std::time::Instant::now() < wait_until && !stop.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let path = remote_path.to_string();
        let started = std::time::Instant::now();
        let listing = if other {
            let (state, id) = (Arc::clone(state), profile_id.to_string());
            let listed = tauri::async_runtime::spawn_blocking(move || crate::remote::app::list(crate::remote::for_profile(&state, &id).and_then(|r| r.ok_or_else(|| "The connection was changed".into())), &path));
            listed.await.map_err(|e| e.to_string()).and_then(|answer| answer.data.ok_or_else(|| answer.error.unwrap_or_default()))
        } else {
            crate::russh_client::with_russh_transfer_sftp(state, profile_id, |mut stream| async move {
                crate::russh_client::russh_remote_list(&mut stream, &path).await
            })
            .await
        };
        pause = next_poll(pause, started.elapsed(), listing.is_ok());
        if other {
            // S3 providers charge for each listing, and FTP servers log every one.
            pause = pause.max(Duration::from_secs(30));
        }
        let Ok(listing) = listing else { continue };
        if told {
            return true;
        }
        let now: HashMap<_, _> = listing.list.into_iter().filter(|entry| entry.name != "..").map(|entry| (entry.name, (entry.size, entry.mtime))).collect();
        if before.as_ref().is_some_and(|before| *before != now) {
            changed(vec!["poll-diff".to_string()]);
        }
        before = Some(now);
    }
}

const TOLD_AFTER: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

const POLL_EVERY: Duration = Duration::from_secs(2);

/// Looking takes a tenth of the time at most (a big folder or a slow line), and a server that does not answer is asked
/// less and less often.
fn next_poll(pause: Duration, took: Duration, ok: bool) -> Duration {
    let next = if ok { took * 10 } else { pause * 2 };
    next.clamp(POLL_EVERY, Duration::from_secs(60))
}

fn inotify_command(remote_path: &str) -> String {
    crate::ssh::ends_with_connection(&format!(
        "inotifywait -m -r -q -e create,delete,modify,move --format '%e|%w%f' -- {}",
        crate::ssh::shell_quote_posix(remote_path)
    ))
}

/// What a server command prints, piece by piece; `None` when it has ended.
trait Output {
    fn next(&mut self) -> impl std::future::Future<Output = Option<Vec<u8>>> + Send;
}

impl Output for russh::Channel<russh::client::Msg> {
    async fn next(&mut self) -> Option<Vec<u8>> {
        loop {
            match self.wait().await {
                Some(russh::ChannelMsg::Data { data }) => return Some(data.to_vec()),
                Some(russh::ChannelMsg::Close) | None => return None,
                _ => {}
            }
        }
    }
}

/// Reports the lines `output` brings, twice a second at most, until it ends or `stop` is set.
async fn report_changes(output: &mut impl Output, stop: &AtomicBool, changed: &impl Fn(Vec<String>)) {
    const LISTED: usize = 100;
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut buffer: Vec<u8> = Vec::new();
    let mut events: Vec<String> = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        tokio::select! {
            data = output.next() => {
                let Some(data) = data else { break };
                buffer.extend(data);
                let Some(end) = buffer.iter().rposition(|byte| *byte == b'\n') else { continue };
                let rest = buffer.split_off(end + 1);
                let room = LISTED - events.len();
                events.extend(String::from_utf8_lossy(&buffer).lines().filter(|line| !line.is_empty()).take(room).map(str::to_string));
                buffer = rest;
            }
            _ = tick.tick() => {
                if !events.is_empty() {
                    changed(std::mem::take(&mut events));
                }
            }
        }
    }
    if !events.is_empty() {
        changed(events);
    }
}

/// Starts the watched folders of the last run (on a thread of its own). One that cannot start, e.g. on a drive that is not
/// plugged in yet, is tried again until it does or the user removes it.
pub fn resume_watchers(app: &AppHandle, state: Arc<AppState>) {
    let mut waiting: HashMap<String, String> = HashMap::new();
    let mut first = true;
    while first || !waiting.is_empty() {
        let records = app_db::list_auto_sync(&state.db_path).unwrap_or_default();
        let mut failed = HashMap::new();
        for record in records.into_iter().filter(|record| first || waiting.contains_key(&record.id)) {
            let (id, path) = (record.id.clone(), record.local_path.clone());
            if let Err(err) = start_watcher(app.clone(), Arc::clone(&state), record) {
                if waiting.get(&id) != Some(&err) {
                    eprintln!("[AUTO_SYNC] {path} is not watched: {err}");
                }
                failed.insert(id, err);
            }
        }
        (waiting, first) = (failed, false);
        if !waiting.is_empty() {
            thread::sleep(Duration::from_secs(15));
        }
    }
}

/// What a scan found, by path: the size of each file.
fn file_sizes(items: Vec<crate::sync_plan::SyncItemStat>) -> Result<HashMap<String, u64>, String> {
    if let Some((path, error)) = items.iter().find_map(|i| i.unreadable.as_ref().map(|e| (&i.relative_path, e))) {
        return Err(format!("Cannot read {path}: {error}"));
    }
    Ok(items.into_iter().filter(|i| !i.is_dir && !i.is_symlink).map(|i| (i.relative_path, i.size)).collect())
}

pub async fn auto_sync_dry_run_internal(
    state_arc: Arc<AppState>,
    input: crate::models::SyncDryRunInput,
) -> Result<ApiResponse<Vec<crate::models::SyncAction>>, String> {
    if input.profile_id.trim().is_empty() {
        // SECURITY: Validate profile id from IPC before attempting sync diff operations.
        return Ok(ApiResponse::err("Profile id is required."));
    }
    let local_path = match sanitize_auto_sync_local_path(&input.local_path) {
        Ok(value) => value,
        Err(err) => return Ok(ApiResponse::err(err)),
    };
    let remote_path = match sanitize_auto_sync_remote_path(&input.remote_path) {
        Ok(value) => value,
        Err(err) => return Ok(ApiResponse::err(err)),
    };

    let profile_id = input.profile_id.clone();
    tauri::async_runtime::spawn_blocking(move || {
        use crate::sync_plan::{scan_remote, walk_local_sync, SyncPlanMode};
        let cancel = AtomicBool::new(false);
        let scanned = walk_local_sync(&local_path, &cancel, None).and_then(file_sizes).and_then(|local| {
            let (_, items) = scan_remote(&state_arc, &profile_id, &remote_path, SyncPlanMode::TwoWay, false, &cancel, None)?;
            Ok((local, file_sizes(items)?))
        });
        let (local_map, remote_map) = match scanned {
            Ok(maps) => maps,
            Err(err) => return Ok(ApiResponse::err(crate::host_key_policy::plain_error(err))),
        };

        let mut actions = Vec::new();
        
        // Check for uploads and conflicts
        for (rel, local_size) in &local_map {
            if let Some(remote_size) = remote_map.get(rel) {
                if local_size != remote_size {
                    actions.push(crate::models::SyncAction {
                        action: "conflict".to_string(),
                        relative_path: rel.clone(),
                        local_size: Some(*local_size),
                        remote_size: Some(*remote_size),
                    });
                }
            } else {
                actions.push(crate::models::SyncAction {
                    action: "upload".to_string(),
                    relative_path: rel.clone(),
                    local_size: Some(*local_size),
                    remote_size: None,
                });
            }
        }

        // Check for downloads (exist remote, not local)
        for (rel, remote_size) in &remote_map {
            if !local_map.contains_key(rel) {
                actions.push(crate::models::SyncAction {
                    action: "download".to_string(),
                    relative_path: rel.clone(),
                    local_size: None,
                    remote_size: Some(*remote_size),
                });
            }
        }

        Ok(ApiResponse::ok(actions))
    })
    .await
    .unwrap_or_else(|err| Ok(ApiResponse::err(format!("Dry run failed: {}", err))))
}

#[tauri::command]
pub async fn auto_sync_dry_run(
    state: State<'_, Arc<AppState>>,
    input: crate::models::SyncDryRunInput,
) -> Result<ApiResponse<Vec<crate::models::SyncAction>>, String> {
    auto_sync_dry_run_internal(Arc::clone(state.inner()), input).await
}

/// The auto-sync fast path for a small file: written to a temp next to `remote`, then renamed onto it over the
/// pre-warmed russh pool. On any failure (a refused rename, e.g. a folder at `remote`) only this call's temp (its
/// exact name) is removed; the target is never touched.
pub(crate) fn fast_put_small(state: &AppState, profile_id: &str, local_file: &str, remote: &str) -> Result<(), String> {
    let temp_remote = format!("{remote}.firesend-sync-tmp-{}", Uuid::new_v4().simple());
    let (local_file, remote) = (local_file.to_string(), remote.to_string());
    // Read back and compared where the setting asks for a check: as good as a checksum, and needs no command.
    let check = crate::transfer::checksum::integrity_verify_enabled(&crate::transfer::types::transfer_settings_for_profile(state, profile_id));
    crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, move |mut stream| async move {
        let contents = tokio::fs::read(&local_file).await.map_err(|e| e.to_string())?;
        let modified = std::fs::metadata(&local_file).and_then(|meta| meta.modified()).ok();
        let modified = modified.and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map(|time| time.as_secs() as i64);
        if let Some((parent, _)) = remote.rsplit_once('/').filter(|(parent, _)| !parent.is_empty()) {
            let _ = crate::russh_client::russh_create_remote_parent_dirs(&mut stream, parent).await;
        }
        let mut written = match crate::russh_client::russh_remote_write_file_from_reader(&mut stream, &temp_remote, &mut &contents[..]).await {
            Ok(sent) if sent != contents.len() as u64 => Err("The server did not take the whole file.".to_string()),
            Ok(_) if check => {
                let mut there = Vec::with_capacity(contents.len());
                crate::russh_client::russh_remote_read_file_to_writer(&mut stream, &temp_remote, &mut there)
                    .await
                    .and_then(|_| if there == contents { Ok(()) } else { Err("The file on the server differs from this one.".into()) })
            }
            sent => sent.map(drop),
        };
        // Without it the next comparison takes the server's copy for the newer one.
        if written.is_ok() {
            written = crate::archive::set_remote_time(&mut stream, &temp_remote, modified).await;
        }
        if written.is_ok() {
            written = crate::russh_client::russh_remote_replace(&mut stream, &temp_remote, &remote).await;
        }
        if written.is_err() {
            let _ = crate::russh_client::russh_remote_remove_file(&mut stream, &temp_remote).await;
        }
        written
    })
}

#[cfg(test)]
mod watch_error_tests {
    use super::watch_error_message;

    #[test]
    fn the_inotify_watch_limit_names_the_sysctl() {
        let limit = watch_error_message(&notify::Error::new(notify::ErrorKind::MaxFilesWatch));
        assert!(limit.contains("fs.inotify.max_user_watches"), "{limit}");
        #[cfg(target_os = "linux")]
        {
            let enospc = notify::Error::io(std::io::Error::from_raw_os_error(libc::ENOSPC));
            assert_eq!(watch_error_message(&enospc), limit);
        }
        let other = notify::Error::path_not_found();
        assert_eq!(watch_error_message(&other), format!("Watch error: {other}"), "other errors read as before");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Steady(u32);
    impl Output for Steady {
        async fn next(&mut self) -> Option<Vec<u8>> {
            tokio::time::sleep(Duration::from_millis(10)).await;
            self.0 += 1;
            (self.0 <= 120).then(|| b"MODIFY|/var/log/a\nMODIFY|/var/log/b\nMOD".to_vec())
        }
    }

    struct Quiet;
    impl Output for Quiet {
        async fn next(&mut self) -> Option<Vec<u8>> {
            std::future::pending().await
        }
    }

    /// Changes that never paused for 50 ms (a log being written) were collected for ever and never reported.
    #[tokio::test]
    async fn steady_changes_on_the_server_are_reported_and_stop_ends_the_watch() {
        let stop = AtomicBool::new(false);
        let reports = std::sync::Mutex::new(Vec::new());
        let changed = |events: Vec<String>| reports.lock().unwrap().push(events.len());
        report_changes(&mut Steady(0), &stop, &changed).await;
        let reports = reports.into_inner().unwrap();
        assert!((2..=8).contains(&reports.len()) && reports.iter().all(|n| (1..=100).contains(n)), "{reports:?}");

        // "Stop" while nothing changes: the wait for the next line must not keep the watch alive.
        let mut quiet = Quiet;
        let watch = report_changes(&mut quiet, &stop, &|_| {});
        let ask = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            stop.store(true, Ordering::SeqCst);
        };
        let ended = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(watch, ask) }).await;
        assert!(ended.is_ok(), "still watching after stop");
    }

    #[test]
    fn a_slow_or_silent_server_is_asked_less_often() {
        let (ms, s) = (Duration::from_millis, Duration::from_secs);
        assert_eq!(next_poll(s(2), ms(20), true), s(2));
        assert_eq!(next_poll(s(2), ms(900), true), s(9), "10,000 files");
        assert_eq!(next_poll(s(2), ms(5), false), s(4));
        assert_eq!(next_poll(s(60), s(30), false), s(60));
        assert_eq!(next_poll(s(60), ms(20), true), s(2), "back again");
    }

    /// inotifywait went on running on the server after the watch or the app had ended.
    #[cfg(unix)]
    #[test]
    fn the_server_side_watch_ends_with_the_connection() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let bin = tempfile::tempdir().unwrap();
        let fake = bin.path().join("inotifywait");
        fs::write(&fake, "#!/bin/sh\necho \"$*\"\nexec sleep 60\n").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap());
        let mut child = std::process::Command::new("sh")
            .args(["-c", &inotify_command("/srv/it's here")])
            .env("PATH", path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().unwrap()), &mut line).unwrap();
        assert!(line.ends_with("%e|%w%f -- /srv/it's here\n"), "{line}");
        thread::sleep(Duration::from_millis(300));
        assert!(child.try_wait().unwrap().is_none(), "runs while the connection is open");
        drop(child.stdin.take());
        let ended = (0..50).any(|_| {
            thread::sleep(Duration::from_millis(100));
            child.try_wait().unwrap().is_some()
        });
        let _ = child.kill();
        assert!(ended, "inotifywait went on running");
    }


    #[cfg(windows)]
    #[test]
    fn the_windows_folder_is_never_watched() {
        let windows = std::env::var("WINDIR").unwrap();
        for path in [windows.clone(), windows.to_uppercase(), format!("{windows}\\System32"), "C:\\".into()] {
            assert!(sanitize_auto_sync_local_path(&path).is_err(), "{path}");
        }
        assert!(sanitize_auto_sync_local_path(&std::env::var("PROGRAMFILES").unwrap()).is_ok());
    }

    #[test]
    fn a_folder_that_did_not_start_is_not_shown_as_watched() {
        let record = |id: &str| SyncWatcherState {
            id: id.into(),
            profile_id: "p".into(),
            local_path: "E:\\photos".into(),
            remote_path: "/photos".into(),
            mirror_deletions: false,
            debounce_ms: None,
            active: true,
            created_at: 0,
        };
        let mut records = [record("runs"), record("drive not plugged in")];
        mark_running(&mut records, |id| id == "runs");
        assert_eq!(records.map(|record| record.active), [true, false]);
    }


    /// With the real watcher: a folder that is moved in, then renamed, brings its files along.
    #[test]
    fn a_folder_moved_into_a_watched_folder_brings_its_files() {
        let dir = crate::test_dir::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (watched, outside) = (root.join("watched"), root.join("outside"));
        std::fs::create_dir_all(outside.join("deep")).unwrap();
        std::fs::create_dir(&watched).unwrap();
        std::fs::write(outside.join("deep/f.txt"), b"x").unwrap();
        let (tx, rx) = flume::unbounded();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| drop(tx.send(event.unwrap()))).unwrap();
        watcher.watch(&watched, RecursiveMode::Recursive).unwrap();
        for (from, to) in [(outside, watched.join("in")), (watched.join("in"), watched.join("renamed"))] {
            std::fs::rename(from, &to).unwrap();
            let mut pending = HashMap::new();
            while let Ok(event) = rx.recv_timeout(Duration::from_secs(1)) {
                note_event(&mut pending, event);
            }
            assert_eq!(pending.get(&to.join("deep").join("f.txt")), Some(&false), "{pending:?}");
        }
    }
}
