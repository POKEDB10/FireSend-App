use std::{
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::unbounded;
use ssh2::Sftp;
use tauri::{AppHandle, Emitter, Runtime};
use uuid::Uuid;

use crate::{
    app_db,
    models::{ApiResponse, DeleteItemError, DeleteJobStatus, RemoteDeleteJobRequest},
    ssh,
    state::AppState,
};

const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(200);
const MAX_DELETE_WORKERS: usize = 32;
/// Most selected items one worker removes together over its channel.
const MAX_ROOTS_PER_BATCH: usize = 512;
/// Paths and errors a progress event carries: it goes out five times a second, and the page shows only the first ones.
const LISTED_IN_EVENTS: usize = 100;
/// Errors a job keeps; `failed_items` counts them all.
const MAX_KEPT_ERRORS: usize = 1000;

struct DeleteShared {
    id: String,
    profile_id: String,
    root_paths: Vec<String>,
    started_at: i64,
    status: Mutex<String>,
    error: Mutex<Option<String>>,
    last_emit_at: Mutex<Instant>,
    discovered_files: AtomicU64,
    discovered_dirs: AtomicU64,
    deleted_files: AtomicU64,
    deleted_dirs: AtomicU64,
    failed_items: AtomicU64,
    errors: Mutex<Vec<DeleteItemError>>,
    completed_at: Mutex<Option<i64>>,
}

impl DeleteShared {
    fn new(profile_id: String, root_paths: Vec<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            profile_id,
            root_paths,
            started_at: now_ms(),
            status: Mutex::new("queued".to_string()),
            error: Mutex::new(None),
            last_emit_at: Mutex::new(Instant::now() - PROGRESS_EMIT_INTERVAL),
            discovered_files: AtomicU64::new(0),
            discovered_dirs: AtomicU64::new(0),
            deleted_files: AtomicU64::new(0),
            deleted_dirs: AtomicU64::new(0),
            failed_items: AtomicU64::new(0),
            errors: Mutex::new(Vec::new()),
            completed_at: Mutex::new(None),
        }
    }

    fn snapshot(&self) -> DeleteJobStatus {
        self.limited(usize::MAX)
    }

    fn limited(&self, limit: usize) -> DeleteJobStatus {
        let discovered_files = self.discovered_files.load(Ordering::Relaxed);
        let discovered_dirs = self.discovered_dirs.load(Ordering::Relaxed);
        DeleteJobStatus {
            id: self.id.clone(),
            profile_id: self.profile_id.clone(),
            status: self
                .status
                .lock()
                .map(|value| value.clone())
                .unwrap_or_else(|_| "running".to_string()),
            root_paths: self.root_paths.iter().take(limit).cloned().collect(),
            root_count: self.root_paths.len() as u64,
            total_items: discovered_files.saturating_add(discovered_dirs),
            discovered_files,
            discovered_dirs,
            deleted_files: self.deleted_files.load(Ordering::Relaxed),
            deleted_dirs: self.deleted_dirs.load(Ordering::Relaxed),
            failed_items: self.failed_items.load(Ordering::Relaxed),
            started_at: self.started_at,
            updated_at: now_ms(),
            completed_at: self.completed_at.lock().ok().and_then(|value| *value),
            error: self.error.lock().ok().and_then(|value| value.clone()),
            errors: self
                .errors
                .lock()
                .map(|value| value.iter().take(limit).cloned().collect())
                .unwrap_or_default(),
        }
    }

    fn set_status(&self, status: &str) {
        if let Ok(mut value) = self.status.lock() {
            *value = status.to_string();
        }
    }

    fn finish(&self, status: &str) {
        self.set_status(status);
        if let Ok(mut completed_at) = self.completed_at.lock() {
            *completed_at = Some(now_ms());
        }
    }

    /// A chosen file or folder that the server removed as a whole.
    fn delete_item(&self) {
        self.discovered_files.fetch_add(1, Ordering::Relaxed);
        self.deleted_files.fetch_add(1, Ordering::Relaxed);
    }

    fn fail_item(&self, path: &str, error: impl std::fmt::Display) {
        let error = error.to_string();
        self.failed_items.fetch_add(1, Ordering::Relaxed);
        eprintln!("FireSend delete failed for {path}: {error}");
        if let Some(mut errors) = self.errors.lock().ok().filter(|errors| errors.len() < MAX_KEPT_ERRORS) {
            errors.push(DeleteItemError {
                path: path.to_string(),
                error: error.clone(),
            });
        }
        if let Ok(mut stored) = self.error.lock() {
            if stored.is_none() {
                *stored = Some(format!("{path}: {error}"));
            }
        }
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// The name stays exactly as listed: on a server "report " and "a\b" are other files than "report" and "a/b".
pub fn normalize_remote_path(value: &str) -> Result<String, String> {
    if value.is_empty() {
        return Err("Remote path is required.".into());
    }
    if value.contains('\0') || value.contains('\n') || value.contains('\r') {
        return Err("Remote path contains invalid characters.".into());
    }
    // Never guessed: a relative path means the login folder to a scan and would mean "/" here.
    if !value.starts_with('/') {
        return Err(format!("Remote delete path must be absolute: {value}"));
    }
    let mut parts = Vec::new();
    for part in value.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        // A Windows server also splits at "\".
        if part.split('\\').any(|p| p == "..") {
            return Err("Remote delete path must not contain '..' segments.".into());
        }
        parts.push(part);
    }
    if parts.iter().all(|part| part.chars().all(|c| c == '\\')) {
        return Err("Refusing to delete the remote root directory.".into());
    }
    Ok(format!("/{}", parts.join("/")))
}

use crate::ssh::active_profile_id;

fn delete_worker_count(state: &AppState, profile_id: &str) -> usize {
    let own = app_db::get_profile(&state.db_path, profile_id).ok().flatten().and_then(|profile| profile.transfer_settings.session_pool_size);
    let pool = own
        .or_else(|| state.default_transfer_settings.lock().ok().and_then(|defaults| defaults.session_pool_size))
        .unwrap_or(12)
        .clamp(2, MAX_DELETE_WORKERS as i64) as usize;
    // Cap delete workers to at most (pool / 3).max(1) (max 3) so that uploads, downloads, and browsing
    // ALWAYS have dedicated sessions available in the pool.
    (pool / 3).clamp(1, 3)
}

pub trait DeleteProgressEmitter: Send + Sync + 'static {
    fn emit_progress(&self, status: DeleteJobStatus);
}

impl<R: Runtime> DeleteProgressEmitter for AppHandle<R> {
    fn emit_progress(&self, status: DeleteJobStatus) {
        let _ = self.emit("delete:progress-batch", vec![status]);
    }
}

fn persist_and_emit(
    emitter: Option<&Arc<dyn DeleteProgressEmitter>>,
    state: &AppState,
    shared: &DeleteShared,
    force: bool,
) {
    if !force {
        let should_emit = shared
            .last_emit_at
            .lock()
            .map(|mut last| {
                if last.elapsed() >= PROGRESS_EMIT_INTERVAL {
                    *last = Instant::now();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if !should_emit {
            return;
        }
    } else if let Ok(mut last) = shared.last_emit_at.lock() {
        *last = Instant::now();
    }

    // Nobody reads a running job's row, so it is written at the start and at the end only.
    if force {
        let _ = app_db::upsert_delete_job(&state.db_path, &shared.snapshot());
    }
    if let Some(emitter) = emitter {
        emitter.emit_progress(shared.limited(LISTED_IN_EVENTS));
    }
}

/// The entry's name exactly as the server listed it.
fn listed_name(dir: &Path, child_path: &Path) -> Option<String> {
    let name = child_path.strip_prefix(dir).ok()?.to_string_lossy();
    let name = name.trim_end_matches('/');
    (!matches!(name, "" | "." | "..")).then(|| name.to_string())
}

fn try_unlink(sftp: &Sftp, path: &Path) -> Result<(), String> {
    match sftp.unlink(path) {
        Ok(_) => Ok(()),
        Err(e) => {
            let err_str = e.to_string();
            if err_str.contains("No such file") || err_str.contains("not found") {
                return Ok(());
            }
            sftp.unlink(path).map_err(|e| e.to_string())
        }
    }
}

fn try_rmdir(sftp: &Sftp, path: &Path) -> Result<(), String> {
    match sftp.rmdir(path) {
        Ok(_) => Ok(()),
        Err(e) => {
            let err_str = e.to_string();
            if err_str.contains("No such file") || err_str.contains("not found") {
                return Ok(());
            }
            sftp.rmdir(path).map_err(|e| e.to_string())
        }
    }
}

fn delete_path_recursive_sftp(
    emitter: Option<&Arc<dyn DeleteProgressEmitter>>,
    state: &AppState,
    sftp: &Sftp,
    path_posix: &str,
    shared: &Arc<DeleteShared>,
    known_dir: bool,
) -> Result<(), String> {
    ssh::refuse_ssh2_backslash(path_posix)?;
    let path = Path::new(path_posix);

    if known_dir {
        // A folder from READDIR: one RMDIR for an empty one, no UNLINK probes (each a round trip, failing twice).
        if sftp.rmdir(path).is_ok() {
            shared.discovered_dirs.fetch_add(1, Ordering::Relaxed);
            shared.deleted_dirs.fetch_add(1, Ordering::Relaxed);
            persist_and_emit(emitter, state, shared, false);
            return Ok(());
        }
    } else {
        // Fast path: try unlink first (most items are files)
        match try_unlink(sftp, path) {
            Ok(_) => {
                shared.discovered_files.fetch_add(1, Ordering::Relaxed);
                shared.deleted_files.fetch_add(1, Ordering::Relaxed);
                persist_and_emit(emitter, state, shared, false);
                return Ok(());
            }
            Err(err_str) => {
                if err_str.contains("No such file") || err_str.contains("not found") {
                    return Ok(());
                }
            }
        }

        // Try rmdir (empty directory)
        match try_rmdir(sftp, path) {
            Ok(_) => {
                shared.discovered_dirs.fetch_add(1, Ordering::Relaxed);
                shared.deleted_dirs.fetch_add(1, Ordering::Relaxed);
                persist_and_emit(emitter, state, shared, false);
                return Ok(());
            }
            Err(err_str) => {
                if err_str.contains("No such file") || err_str.contains("not found") {
                    return Ok(());
                }
            }
        }
    }

    // Only a real folder is entered: a link that could not be removed would lead to files that stay.
    if !known_dir && !sftp.lstat(path).is_ok_and(|stat| ssh::is_directory_stat(&stat)) {
        let refused = "It could not be deleted, and it is no folder (a link, for example).".to_string();
        shared.fail_item(path_posix, &refused);
        return Err(refused);
    }

    // It's a non-empty directory -> read children and recursively delete
    shared.discovered_dirs.fetch_add(1, Ordering::Relaxed);
    let children = match ssh::read_dir(sftp, path) {
        Ok(entries) => entries,
        Err(e) => {
            let err_str = e.to_string();
            if err_str.contains("No such file") || err_str.contains("not found") {
                return Ok(());
            }
            shared.fail_item(path_posix, &err_str);
            return Err(err_str);
        }
    };

    for (child_path, stat) in children {
        let Some(name) = listed_name(path, &child_path) else {
            continue;
        };
        let child_posix = format!("{}/{}", path_posix.trim_end_matches('/'), name);
        if let Err(err) = ssh::refuse_ssh2_backslash(&child_posix) {
            shared.fail_item(&child_posix, err);
            continue;
        }
        if ssh::is_directory_stat(&stat) {
            let _ = delete_path_recursive_sftp(emitter, state, sftp, &child_posix, shared, true);
        } else {
            let child_p = Path::new(&child_posix);
            match try_unlink(sftp, child_p) {
                Ok(_) => {
                    shared.discovered_files.fetch_add(1, Ordering::Relaxed);
                    shared.deleted_files.fetch_add(1, Ordering::Relaxed);
                    persist_and_emit(emitter, state, shared, false);
                }
                Err(e) => {
                    if try_rmdir(sftp, child_p).is_ok() {
                        shared.discovered_dirs.fetch_add(1, Ordering::Relaxed);
                        shared.deleted_dirs.fetch_add(1, Ordering::Relaxed);
                        persist_and_emit(emitter, state, shared, false);
                    } else {
                        let err_str = e.to_string();
                        if !err_str.contains("No such file") && !err_str.contains("not found") {
                            shared.fail_item(&child_posix, err_str);
                        }
                    }
                }
            }
        }
    }

    match try_rmdir(sftp, path) {
        Ok(_) => {
            shared.deleted_dirs.fetch_add(1, Ordering::Relaxed);
            persist_and_emit(emitter, state, shared, false);
            Ok(())
        }
        Err(e) => {
            let err_str = e.to_string();
            if !err_str.contains("No such file") && !err_str.contains("not found") {
                shared.fail_item(path_posix, err_str);
            }
            Err(e)
        }
    }
}

async fn delete_paths_recursive_russh<S>(
    emitter: Option<&Arc<dyn DeleteProgressEmitter>>,
    state: &AppState,
    stream: &mut S,
    paths: &[String],
    shared: &Arc<DeleteShared>,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use crate::russh_client::RemoveTreeEvent;
    crate::russh_client::russh_remove_trees(stream, paths, |event| {
        match event {
            RemoveTreeEvent::Found { files, dirs } => {
                shared.discovered_files.fetch_add(files, Ordering::Relaxed);
                shared.discovered_dirs.fetch_add(dirs, Ordering::Relaxed);
            }
            RemoveTreeEvent::Removed { dir: true } => {
                shared.deleted_dirs.fetch_add(1, Ordering::Relaxed);
            }
            RemoveTreeEvent::Removed { dir: false } => {
                shared.deleted_files.fetch_add(1, Ordering::Relaxed);
            }
            RemoveTreeEvent::Failed { path, error } => shared.fail_item(path, error),
        }
        persist_and_emit(emitter, state, shared, false);
    })
    .await
}

fn run_delete_job(
    emitter: Option<Arc<dyn DeleteProgressEmitter>>,
    state: Arc<AppState>,
    profile_id: String,
    shared: Arc<DeleteShared>,
    worker_count: usize,
) {
    shared.set_status("deleting");
    persist_and_emit(emitter.as_ref(), state.as_ref(), shared.as_ref(), true);

    // Streaming recursive deletion over SFTP (100% resilient across all server types, no shell exec dependency)
    let worker_limit = worker_count.clamp(1, 6);
    // Several batches per worker, so a few large folders do not all wait behind each other on one worker.
    let batch = (shared.root_paths.len() / (worker_limit * 4)).clamp(1, MAX_ROOTS_PER_BATCH);
    let (tx, rx) = unbounded::<Vec<String>>();
    for roots in shared.root_paths.chunks(batch) {
        let _ = tx.send(roots.to_vec());
    }
    drop(tx);

    let mut handles = Vec::new();

    for _ in 0..worker_limit {
        let emitter = emitter.clone();
        let state = Arc::clone(&state);
        let profile_id = profile_id.clone();
        let shared = Arc::clone(&shared);
        let rx = rx.clone();

        handles.push(thread::spawn(move || {
            while let Ok(roots) = rx.recv() {
                if let Some(other) = crate::remote::for_profile(&state, &profile_id).transpose() {
                    for root in &roots {
                        let gone = other.clone().and_then(|remote| crate::remote::app::delete(&remote, root).map_err(|e| e.to_string()));
                        match gone {
                            Ok(()) => shared.delete_item(),
                            Err(err) => shared.fail_item(root, err),
                        }
                        persist_and_emit(emitter.as_ref(), state.as_ref(), shared.as_ref(), false);
                    }
                    continue;
                }
                let remove_over_ssh2 = || {
                    for root_path in &roots {
                        if let Err(err) = ssh::with_transfer_sftp(state.as_ref(), &profile_id, |sftp| {
                            delete_path_recursive_sftp(emitter.as_ref(), state.as_ref(), sftp, root_path, &shared, false)
                        }) {
                            shared.fail_item(root_path, err);
                        }
                    }
                };
                if ssh::should_use_russh(state.as_ref(), &profile_id) {
                    let emitter_clone = emitter.clone();
                    let state_clone = Arc::clone(&state);
                    let shared_clone = Arc::clone(&shared);
                    let roots_clone = roots.clone();
                    let russh_res = crate::russh_client::with_russh_transfer_sftp_sync(state.as_ref(), &profile_id, move |mut stream| async move {
                        let res = delete_paths_recursive_russh(emitter_clone.as_ref(), state_clone.as_ref(), &mut stream, &roots_clone, &shared_clone).await;
                        if res.is_err() {
                            // The channel failed with answers possibly still in flight: never pool it again.
                            stream.discard();
                        }
                        res
                    });
                    match russh_res {
                        Ok(()) => {
                            state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(err) => {
                            eprintln!("[CIRCUIT_BREAKER] russh delete_path_recursive failed ({err}); falling back to legacy ssh2 engine");
                            state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                            remove_over_ssh2();
                        }
                    }
                } else {
                    remove_over_ssh2();
                }
            }
        }));
    }

    for handle in handles {
        let _ = handle.join();
    }

    let final_status = if shared.failed_items.load(Ordering::Relaxed) == 0 {
        "completed"
    } else {
        "completed_with_errors"
    };
    shared.finish(final_status);
    persist_and_emit(emitter.as_ref(), state.as_ref(), shared.as_ref(), true);
}

/// Non-recursive remote delete through delete_engine only.
/// Enforces path barriers (refuses root, drive roots, .. traversal, invalid characters)
/// and handles the russh switchover with graceful fallback to ssh2.
pub fn delete_remote_entry_non_recursive(
    state: &AppState,
    profile_id: &str,
    remote_path: &str,
    is_dir: bool,
) -> Result<(), String> {
    let normalized = normalize_remote_path(remote_path)?;
    if normalized == "/" || normalized.is_empty() {
        return Err("Refusing to delete the remote root directory.".into());
    }
    if let Some(remote) = crate::remote::for_profile(state, profile_id)? {
        let gone = if is_dir { remote.store.delete_empty_dir(&normalized) } else { remote.store.delete_file(&normalized) };
        remote.forget_dirs();
        return gone.map_err(|e| e.to_string());
    }

    if ssh::should_use_russh(state, profile_id) {
        let norm_clone = normalized.clone();
        let russh_res = crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, move |mut stream| async move {
            if is_dir {
                crate::russh_client::russh_remote_rmdir(&mut stream, &norm_clone).await
            } else {
                crate::russh_client::russh_remote_remove_file(&mut stream, &norm_clone).await
            }
        });
        match russh_res {
            Ok(()) => {
                state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                return Ok(());
            }
            Err(err) => {
                eprintln!("[CIRCUIT_BREAKER] russh non-recursive delete failed ({err}); falling back to legacy ssh2 engine");
                state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    ssh::refuse_ssh2_backslash(&normalized)?;
    ssh::with_transfer_sftp(state, profile_id, |sftp| {
        let p = Path::new(&normalized);
        if is_dir {
            sftp.rmdir(p).map_err(|e| e.to_string())
        } else {
            sftp.unlink(p).map_err(|e| e.to_string())
        }
    })
}

#[allow(dead_code)]
pub fn run_delete_job_sync(
    state: Arc<AppState>,
    profile_id: &str,
    remote_paths: Vec<String>,
) -> Result<DeleteJobStatus, String> {
    let mut root_paths = Vec::new();
    for raw in remote_paths {
        {
            let path = normalize_remote_path(&raw)?;
            root_paths.push(path)
        }
    }
    root_paths.sort();
    root_paths.dedup();
    if root_paths.is_empty() {
        return Err("Select at least one remote file or folder to delete.".to_string());
    }

    let worker_count = delete_worker_count(state.as_ref(), profile_id);
    let shared = Arc::new(DeleteShared::new(profile_id.to_string(), root_paths.clone()));
    let initial = shared.snapshot();
    app_db::upsert_delete_job(&state.db_path, &initial)?;
    run_delete_job(None, Arc::clone(&state), profile_id.to_string(), Arc::clone(&shared), worker_count);
    Ok(shared.snapshot())
}

pub fn enqueue_delete<R: Runtime + 'static>(
    app: &AppHandle<R>,
    state: Arc<AppState>,
    request: RemoteDeleteJobRequest,
) -> ApiResponse<DeleteJobStatus> {
    let profile_id = match active_profile_id(state.as_ref()) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    // The question may have been answered after another server took the place of the one it was about.
    if request.profile_id.as_ref().is_some_and(|listed_on| *listed_on != profile_id) {
        return ApiResponse::err("Nothing was deleted: another server is connected now.");
    }

    let mut root_paths = Vec::new();
    for raw in request.remote_paths {
        match normalize_remote_path(&raw) {
            Ok(path) => root_paths.push(path),
            Err(err) => return ApiResponse::err(err),
        }
    }
    root_paths.sort();
    root_paths.dedup();
    if root_paths.is_empty() {
        return ApiResponse::err("Select at least one remote file or folder to delete.");
    }

    let worker_count = delete_worker_count(state.as_ref(), &profile_id);
    let shared = Arc::new(DeleteShared::new(profile_id.clone(), root_paths));
    let initial = shared.snapshot();
    if let Err(err) = app_db::upsert_delete_job(&state.db_path, &initial) {
        return ApiResponse::err(err);
    }
    let initial = shared.limited(LISTED_IN_EVENTS);
    let _ = app.emit("delete:progress-batch", vec![initial.clone()]);

    let emitter: Arc<dyn DeleteProgressEmitter> = Arc::new(app.clone());
    thread::spawn({
        let state = Arc::clone(&state);
        let shared = Arc::clone(&shared);
        move || run_delete_job(Some(emitter), state, profile_id, shared, worker_count)
    });

    ApiResponse::ok(initial)
}

pub fn get_status(state: &AppState, job_id: &str) -> ApiResponse<DeleteJobStatus> {
    if job_id.trim().is_empty() {
        return ApiResponse::err("Delete job id is required.");
    }
    match app_db::get_delete_job(&state.db_path, job_id) {
        Ok(Some(value)) => ApiResponse::ok(value),
        Ok(None) => ApiResponse::err("Delete job not found."),
        Err(err) => ApiResponse::err(err),
    }
}

pub fn remote_delete_compat<R: Runtime + 'static>(
    app: &AppHandle<R>,
    state: Arc<AppState>,
    remote_path: &str,
    target_name: &str,
) -> ApiResponse<serde_json::Value> {
    let request = RemoteDeleteJobRequest {
        remote_paths: vec![format!("{}/{target_name}", remote_path.trim_end_matches('/'))],
        profile_id: None,
    };
    match enqueue_delete(app, state, request) {
        ApiResponse {
            ok: true,
            data: Some(job),
            ..
        } => ApiResponse::ok(serde_json::json!({
            "queued": true,
            "job_id": job.id,
            "status": job.status,
            "root_paths": job.root_paths,
        })),
        ApiResponse { error, code, .. } => ApiResponse {
            ok: false,
            data: None,
            error,
            code,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Five times a second the page got every selected path and every error so far (megabytes for a large selection).
    #[test]
    fn a_progress_event_stays_small() {
        let shared = DeleteShared::new("p".into(), (0..5000).map(|n| format!("/f{n}")).collect());
        for n in 0..1500 {
            shared.fail_item(&format!("/f{n}"), "refused");
        }
        let event = shared.limited(LISTED_IN_EVENTS);
        assert_eq!((event.root_paths.len(), event.root_count, event.errors.len(), event.failed_items), (100, 5000, 100, 1500));
        assert_eq!((shared.snapshot().root_paths.len(), shared.snapshot().errors.len()), (5000, MAX_KEPT_ERRORS));
    }

    /// The question about files of one server was answered while another took its place.
    #[test]
    fn a_delete_meant_for_another_server_does_nothing() {
        use tauri::test::{mock_builder, mock_context, noop_assets};
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("d.sqlite"));
        *state.active_profile_id.lock().unwrap() = Some("now".into());
        let app = mock_builder().build(mock_context(noop_assets())).unwrap();
        let ask = |listed_on: &str| {
            let request = RemoteDeleteJobRequest { remote_paths: vec![], profile_id: Some(listed_on.into()) };
            enqueue_delete(app.handle(), Arc::clone(&state), request).error.unwrap()
        };
        assert!(ask("before").contains("another server"));
        assert!(ask("now").contains("Select at least one"), "the server of the files is still the connected one");
    }

    #[test]
    fn a_delete_path_keeps_the_listed_name() {
        for path in ["/srv/report ", "/srv/ report", "/srv/a\\b", "/srv/\ttab"] {
            assert_eq!(normalize_remote_path(path).as_deref(), Ok(path));
        }
        assert_eq!(normalize_remote_path("/srv//x/./").as_deref(), Ok("/srv/x"));
        for path in ["", "srv/x", "/", "/.", "\\", "/\\/", "/a/../b", "/a\\..\\b", "/a\nb", "/a\0b"] {
            assert!(normalize_remote_path(path).is_err(), "{path:?}");
        }
        // ssh2 on Windows would send "a/b", another file.
        assert_eq!(ssh::refuse_ssh2_backslash("/srv/a\\b").is_err(), cfg!(windows));
        assert_eq!(listed_name(Path::new("/srv"), &Path::new("/srv").join(" a ")).as_deref(), Some(" a "));
        assert_eq!(listed_name(Path::new("/srv"), &Path::new("/srv").join("a\\b")).as_deref(), Some("a\\b"));
        assert_eq!(listed_name(Path::new("/srv"), &Path::new("/srv").join("..")), None);
    }
}
