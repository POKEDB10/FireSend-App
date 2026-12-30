use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::app_db;
use crate::models::{ApiResponse, TransferCommandRequest, TransferListItem};
use crate::ssh;
use crate::state::{AppState, RuntimeTransfer};
use crate::transfer_observer::TransferObserver;

use super::*;

pub(crate) use crate::ssh::active_profile_id;

/// Keyed lookup: `list_transfers` holds only the newest 200 rows, so older rows of a big batch were "not found".
pub(crate) fn get_transfer(state: &AppState, transfer_id: &str) -> Result<TransferListItem, String> {
    app_db::get_transfer(&state.db_path, transfer_id)?.ok_or_else(|| "Transfer not found".to_string())
}


pub fn emit_transfer<O: TransferObserver + ?Sized>(observer: &O, event: &str, transfer: &TransferListItem) {
    super::stall_watchdog::observe(event, transfer);
    match event {
        "transfer:progress" => observer.on_progress(transfer),
        "transfer:completed" | "transfer:complete" => observer.on_completed(transfer),
        "transfer:error" => observer.on_error(transfer),
        _ => observer.on_state_changed(transfer),
    }
}

pub(crate) fn is_terminal_status(status: &str) -> bool {
    matches!(status, "completed" | "skipped" | "cancelled" | "permanently_failed")
}

pub(crate) fn control_flags(
    state: &AppState,
    transfer_id: &str,
) -> Option<Arc<Mutex<RuntimeTransfer>>> {
    state
        .active_transfers
        .lock()
        .ok()
        .and_then(|map| map.get(transfer_id).cloned())
}

/// Registers the worker of a started transfer: from here on pause and cancel reach it.
pub(crate) fn register_worker(state: &AppState, transfer_id: &str, profile_id: &str) -> Arc<Mutex<RuntimeTransfer>> {
    let mut workers = state.active_transfers.lock().expect("active_transfers mutex poisoned");
    let worker = workers.entry(transfer_id.to_string()).or_insert_with(|| {
        state.active_transfer_count.fetch_add(1, Ordering::SeqCst);
        Arc::new(Mutex::new(RuntimeTransfer { profile_id: profile_id.to_string(), paused: false, cancelled: false, small: false }))
    });
    Arc::clone(worker)
}

pub(crate) fn forget_worker(state: &AppState, transfer_id: &str) {
    if let Ok(mut workers) = state.active_transfers.lock() {
        if workers.remove(transfer_id).is_some() {
            state.active_transfer_count.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// The transfers whose partial files are being removed: a new try writes files of the same names.
static CLEANING: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Cleaning(String);

impl Cleaning {
    fn begin(id: &str) -> Self {
        CLEANING.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_owned());
        Self(id.to_owned())
    }
}

impl Drop for Cleaning {
    fn drop(&mut self) {
        let mut all = CLEANING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = all.iter().position(|id| *id == self.0) {
            all.swap_remove(at);
        }
    }
}

/// Every transfer that cannot start again yet: its worker has not ended, or its partial files are being removed.
fn busy(state: &AppState) -> HashSet<String> {
    let mut ids: HashSet<String> = CLEANING.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect();
    if let Ok(workers) = state.active_transfers.lock() {
        ids.extend(workers.keys().cloned());
    }
    ids
}

fn is_busy(state: &AppState, id: &str) -> bool {
    control_flags(state, id).is_some() || CLEANING.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|other| other == id)
}

/// Runs `start` now, or once the transfer's worker has stopped: two workers must never write the same temp file.
fn when_worker_stopped(state: &Arc<AppState>, transfer_id: &str, start: impl FnOnce() + Send + 'static) {
    if !is_busy(state, transfer_id) {
        return start();
    }
    let (state, transfer_id) = (Arc::clone(state), transfer_id.to_string());
    thread::spawn(move || {
        while is_busy(&state, &transfer_id) {
            thread::sleep(Duration::from_millis(20));
        }
        start();
    });
}

/// Removes the rows of these transfers once their workers have written them for the last time.
fn remove_when_stopped(observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, ids: Vec<String>, statuses: &'static [&'static str]) {
    for id in ids {
        let (observer, late) = (Arc::clone(observer), Arc::clone(state));
        when_worker_stopped(state, &id.clone(), move || {
            let count = app_db::bulk_remove_transfers(&late.db_path, Some(&[id]), statuses).unwrap_or(0);
            if count > 0 {
                observer.on_list_changed(&serde_json::json!({ "action": "remove", "count": count }));
            }
        });
    }
}

/// Waits up to a second for the workers told to pause or cancel (of `ids`, or all); returns those still stopping.
fn wait_for_stopping_workers(state: &AppState, ids: Option<&[String]>) -> Vec<String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    loop {
        let stopping: Vec<String> = state.active_transfers.lock().map_or(Vec::new(), |workers| {
            let told = |flags: &Mutex<RuntimeTransfer>| flags.lock().is_ok_and(|f| f.paused || f.cancelled);
            let wanted = workers.iter().filter(|(id, flags)| ids.is_none_or(|ids| ids.contains(id)) && told(flags));
            wanted.map(|(id, _)| id.clone()).collect()
        });
        if stopping.is_empty() || std::time::Instant::now() >= deadline {
            return stopping;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Sets a control flag on the workers of `ids`, or on all.
fn flag_workers(state: &AppState, ids: Option<&[String]>, set: impl Fn(&mut RuntimeTransfer)) {
    let Ok(workers) = state.active_transfers.lock() else {
        return;
    };
    for (_, flags) in workers.iter().filter(|(id, _)| ids.is_none_or(|ids| ids.contains(id))) {
        if let Ok(mut flags) = flags.lock() {
            set(&mut flags);
        }
    }
}

/// Right before a file takes its name: the check can take minutes, and a transfer stopped meanwhile replaces nothing.
/// `retry_or_fail` turns the error into the pause or cancel.
pub(crate) fn still_wanted(state: &AppState, transfer_id: &str) -> Result<(), String> {
    match should_pause_or_cancel(state, transfer_id) {
        Some((false, false)) | None => Ok(()),
        _ => Err("The transfer was stopped".into()),
    }
}

pub(crate) fn should_pause_or_cancel(state: &AppState, transfer_id: &str) -> Option<(bool, bool)> {
    let runtime = control_flags(state, transfer_id)?;
    let flags = runtime.lock().ok()?;
    Some((flags.paused, flags.cancelled))
}

pub(crate) fn retry_delay_ms(state: &AppState, item: &TransferListItem) -> u64 {
    let settings = transfer_settings_for_profile(state, &item.profile_id);
    let base_ms = settings
        .retry_backoff_ms
        .unwrap_or(500)
        .max(100);
    // maxRetryDelaySecs (1-600 s when saved); 30 s when unset, as before.
    let cap_ms = settings.max_retry_delay_secs.map_or(30_000, |secs| secs.max(1) * 1000);
    // A server that restarts needs a minute; with the short waits all tries were used up in 15 s.
    let base_ms = if item.attempts > 1 && item.error.as_deref().is_some_and(is_unreachable) { base_ms.saturating_mul(4) } else { base_ms };
    let exponential = (base_ms as i128)
        .saturating_mul(2_i128.saturating_pow(item.attempts.saturating_sub(1) as u32))
        .min(cap_ms as i128) as i64;

    let mut hash = item.attempts as u64 ^ (now_ms() as u64);
    for byte in item.id.as_bytes() {
        hash = hash.wrapping_mul(1_099_511_628_211).wrapping_add(*byte as u64 + 97);
    }
    let jitter_percent = (hash % 41) as i64 - 20;
    let jittered = exponential + (exponential * jitter_percent / 100);
    jittered.min(cap_ms).max(100) as u64
}

fn is_unreachable(error: &str) -> bool {
    ["SSH connection failed", "failed on all resolved addresses", "DNS resolution failed", "Connection problem", "Server not found"].iter().any(|text| error.contains(text))
}

/// Whether the attempt that just failed brought the transfer further than any before.
fn came_further(item: &TransferListItem) -> bool {
    static FURTHEST: std::sync::Mutex<std::collections::BTreeMap<String, u64>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let mut furthest = FURTHEST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let best = furthest.entry(item.id.clone()).or_insert(0);
    let further = item.done > *best;
    *best = item.done.max(*best);
    further
}

/// An untrusted or changed host key fails the same way on every attempt, so it is not retried. Matched anywhere
/// in the text, so a context prefix added by an engine cannot hide it; a HOST_KEY_UNKNOWN error is stored unchanged
/// (the UI parses its JSON to offer "Trust key and retry"), a HOST_KEY_MISMATCH payload as its plain text.
fn is_host_key_error(error: &str) -> bool {
    error.contains("HOST_KEY_UNKNOWN") || error.contains("HOST_KEY_MISMATCH")
}

/// Ends a transfer for good with `message` (no retry).
pub(crate) fn fail_permanently(
    observer: &dyn TransferObserver,
    state: &AppState,
    item: &mut TransferListItem,
    profile_id: &str,
    message: &str,
) {
    item.status = "permanently_failed".into();
    item.error = Some(message.to_string());
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
    emit_transfer(observer, "transfer:error", item);
}

/// A check run when a transfer starts failed: `__PERMANENT__:` ends it for good with the reason; anything else (the
/// check could not run) goes through `retry_or_fail`.
pub(crate) fn fail_at_start(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    profile_id: &str,
    error: String,
) {
    match error.strip_prefix("__PERMANENT__:") {
        Some(message) => fail_permanently(observer.as_ref(), state, item, profile_id, message),
        None => retry_or_fail(Arc::clone(observer), Arc::clone(state), item.clone(), profile_id, None, None, error),
    }
}

/// Run when a relay or remote URL upload starts, not only when it was queued (round 33): the host-key pins of each
/// server it uses (`source`: the relay's source profile and path), then, for an item an AI assistant queued, its
/// remote paths against each connection's MCP root. Before every engine (direct exec, russh relay, range-parallel,
/// single stream; server-side fetch, client stream).
pub(crate) fn remote_start_checks(state: &AppState, item: &TransferListItem, source: Option<(&str, &str)>) -> Result<(), String> {
    if let Some((source_profile, _)) = source {
        ssh::recheck_host_key_at_start(state, source_profile)?;
    }
    ssh::recheck_host_key_at_start(state, &item.profile_id)?;
    super::mcp_guard::preflight_remote(state, &item.id, source, (&item.profile_id, &item.remote_path))
}

pub fn retry_or_fail(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    mut item: TransferListItem,
    profile_id: &str,
    local_temp_path: Option<String>,
    remote_temp_path: Option<String>,
    error: String,
) {
    let profile_id = profile_id.to_string();
    // A pause or cancel given while the attempt was failing (connecting, say) wins over the retry.
    if let Some((_, cancelled)) = should_pause_or_cancel(&state, &item.id)
        .filter(|(paused, cancelled)| *cancelled || (*paused && !is_host_key_error(&error)))
    {
        super::stall_watchdog::take_stall(&item.id);
        item.status = if cancelled { "cancelled" } else { "paused" }.into();
        item.speed = 0;
        item.updated_at = now_ms();
        let (local, remote) = (local_temp_path.as_deref(), remote_temp_path.as_deref());
        let kept = if cancelled { (None, None) } else { (local, remote) };
        let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, kept.0, kept.1);
        emit_transfer(observer.as_ref(), "transfer:state", &item);
        if cancelled {
            remove_transfer_temps(&state, &item.id, &profile_id, local, remote);
        }
        return;
    }
    let settings = transfer_settings_for_profile(state.as_ref(), &profile_id);
    let retry_cap = settings
        .retry_cap
        .unwrap_or(5)
        .max(1);
    // A big file over a line that breaks now and then: only tries that bring nothing count together.
    item.attempts = if came_further(&item) { 1 } else { item.attempts + 1 };
    let gives_up = item.attempts > retry_cap || is_host_key_error(&error);
    // The stall watchdog reset this transfer's connection: say so instead of the engine's I/O error.
    let error = match super::stall_watchdog::take_stall(&item.id) {
        Some(secs) if !is_host_key_error(&error) => super::stall_watchdog::stall_error(secs, !gives_up),
        _ => error,
    };
    // A HOST_KEY_MISMATCH payload is stored as its plain text, so the transfer list reads as before (D1).
    let error = crate::host_key_policy::plain_error(error);
    item.error = Some(error.clone());
    // Nothing moves until the next try: the last speed would stay in the list and count in the total speed.
    item.speed = 0;
    item.updated_at = now_ms();
    if gives_up {
        item.status = "permanently_failed".into();
        let _ = app_db::upsert_transfer(
            &state.db_path,
            &profile_id,
            &item,
            local_temp_path.as_deref(),
            remote_temp_path.as_deref(),
        );
        emit_transfer(observer.as_ref(), "transfer:error", &item);
        return;
    }

    item.status = "retry_wait".into();
    let _ = app_db::upsert_transfer(
        &state.db_path,
        &profile_id,
        &item,
        local_temp_path.as_deref(),
        remote_temp_path.as_deref(),
    );
    emit_transfer(observer.as_ref(), "transfer:state", &item);
    emit_transfer(observer.as_ref(), "transfer:error", &item);

    let sleep_ms = retry_delay_ms(state.as_ref(), &item).max(ssh::sign_in_pause(state.as_ref(), &profile_id).as_millis() as u64);
    // The wait holds no strong reference: an app state that is gone (a finished test) has nothing to retry.
    let state = Arc::downgrade(&state);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(sleep_ms));
        let Some(state) = state.upgrade() else {
            return;
        };
        let Ok(current) = get_transfer(state.as_ref(), &item.id) else {
            return;
        };
        let requeue = |id: &str| app_db::bulk_set_transfer_status(&state.db_path, Some(&[id.to_string()]), &["retry_wait"], "queued");
        // In one step: a pause or cancel given meanwhile stays.
        if current.status != "retry_wait" || requeue(&item.id) != Ok(1) {
            return;
        }
        let mut retry_item = item.clone();
        retry_item.status = "queued".into();
        retry_item.error = None;
        retry_item.updated_at = now_ms();
        emit_transfer(observer.as_ref(), "transfer:state", &retry_item);
        maybe_start_next(observer, state);
    });
}

/// A small file is mostly waiting for answers, and it shares its channel (`sftp_lines`): so many count as one transfer.
const SMALL_PER_SLOT: usize = 8;
/// Each transfer is a thread of its own.
const MOST_AT_ONCE: usize = 192;

fn is_small(state: &AppState, item: &TransferListItem) -> bool {
    (1..=crate::sftp_lines::SMALL_FILE).contains(&item.size)
        && matches!(item.direction.as_str(), "up" | "down")
        && !item.batch_kind.as_deref().is_some_and(|kind| kind.ends_with("_tar") || kind.ends_with("_lazy"))
        && match crate::remote::for_profile(state, &item.profile_id) {
            Ok(None) => ssh::should_use_russh(state, &item.profile_id),
            // Other servers take a connection of their own for each file; only S3 is made for many.
            Ok(Some(remote)) => remote.store.abilities().whole_files_only,
            Err(_) => false,
        }
}

/// Whether so many transfers run, or will as soon as they are started: the first of many files is not alone.
pub(crate) fn that_many_at_once(state: &AppState, wanted: usize) -> bool {
    let running = state.active_transfer_count.load(Ordering::SeqCst);
    running >= wanted
        || default_settings_snapshot(state).max_parallel_files.unwrap_or(24) >= wanted as i64
            && app_db::queued_transfers(&state.db_path, wanted).is_ok_and(|waiting| running + waiting >= wanted)
}

/// `all` transfers, `small` of them small ones.
fn slots(all: usize, small: usize, max_parallel: usize) -> usize {
    // Whoever allows only a few transfers at a time means it.
    if max_parallel < SMALL_PER_SLOT || all >= MOST_AT_ONCE {
        return all;
    }
    all.saturating_sub(small) + small.div_ceil(SMALL_PER_SLOT)
}

/// The transfers that run now, and how many of them are small.
fn running(state: &AppState) -> (usize, usize) {
    let all = state.active_transfer_count.load(Ordering::SeqCst);
    (all, state.active_transfers.lock().map_or(0, |workers| workers.values().filter(|worker| worker.lock().is_ok_and(|worker| worker.small)).count()))
}

/// Claims as many waiting transfers as there is room for, in one step: with one step for each file, thousands of small
/// ones waited for the database most of the time.
fn claim_next(state: &AppState, max_parallel: usize, max_downloads: usize, max_uploads: usize) -> Vec<TransferListItem> {
    let Ok(_guard) = acquire_enqueue_lock(state) else { return Vec::new() };
    let (mut all, mut small) = running(state);
    let free = max_parallel.saturating_sub(slots(all, small, max_parallel));
    if free == 0 {
        return Vec::new();
    }
    let claimed = if max_downloads > 0 || max_uploads > 0 {
        app_db::claim_next_queued_transfer(&state.db_path, max_downloads, max_uploads).map(|one| one.into_iter().collect())
    } else {
        app_db::waiting_transfers(&state.db_path, (free * SMALL_PER_SLOT).min(MOST_AT_ONCE)).and_then(|mut waiting| {
            let fits = |item: &&TransferListItem| {
                let room = slots(all, small, max_parallel) < max_parallel;
                all += 1;
                small += usize::from(is_small(state, item));
                room
            };
            waiting.truncate(waiting.iter().take_while(fits).count());
            app_db::claim_transfers(&state.db_path, waiting)
        })
    };
    let claimed = claimed.unwrap_or_default();
    // Their places are taken before another starter counts, including while start checks run.
    for next in &claimed {
        if let Ok(mut worker) = register_worker(state, &next.id, &next.profile_id).lock() {
            worker.small = is_small(state, next);
        }
    }
    claimed
}

/// A claimed transfer as its row is now, or `None` when it was stopped while it waited for its turn to start.
fn still_to_start(observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, claimed: TransferListItem) -> Option<TransferListItem> {
    let told = should_pause_or_cancel(state, &claimed.id).is_some_and(|(paused, cancelled)| paused || cancelled);
    let row = app_db::get_transfer(&state.db_path, &claimed.id);
    match row {
        // Not the one read before the claim: another process may have had it in between.
        Ok(Some(row)) if row.status == "connecting" && !told => return Some(row),
        Ok(Some(row)) if row.status == "connecting" => {
            let (observer, state) = (Arc::clone(observer), Arc::clone(state));
            // It may talk to the server, and the others wait.
            thread::spawn(move || {
                let (id, profile_id) = (row.id.clone(), row.profile_id.clone());
                let (local, remote) = (row.local_temp_path.clone(), row.remote_temp_path.clone());
                retry_or_fail(Arc::clone(&observer), Arc::clone(&state), row, &profile_id, local, remote, "Stopped".into());
                forget_worker(&state, &id);
                maybe_start_next(observer, state);
            });
            return None;
        }
        // Cancelled or removed: nobody else takes away what an earlier try left.
        Ok(row) if row.as_ref().is_none_or(|row| row.status == "cancelled") => {
            let id = claimed.id.clone();
            remove_temps_later(state, vec![claimed]);
            forget_worker(state, &id);
        }
        _ => forget_worker(state, &claimed.id),
    }
    None
}

pub fn maybe_start_next(observer: Arc<dyn TransferObserver>, state: Arc<AppState>) {
    let defaults = default_settings_snapshot(state.as_ref());
    let (max_parallel, _) = autotuned_limits(&state);
    let cap = |value: Option<i64>| value.unwrap_or(0).max(0) as usize;
    let mut claimed = VecDeque::new();
    loop {
        if claimed.is_empty() {
            claimed.extend(claim_next(&state, max_parallel, cap(defaults.max_parallel_downloads), cap(defaults.max_parallel_uploads)));
        }
        let Some(next) = claimed.pop_front() else { return };
        let Some(mut next) = still_to_start(&observer, &state, next) else { continue };

        if matches!(next.direction.as_str(), "down" | "down_zip") {
            let checked = [next.local_path.as_deref(), next.local_temp_path.as_deref()]
                .into_iter()
                .flatten()
                .try_for_each(check_persisted_local_path);
            if let Err(err) = checked {
                next.status = "permanently_failed".into();
                next.error = Some(err);
                next.updated_at = now_ms();
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    &next.profile_id,
                    &next,
                    next.local_temp_path.as_deref(),
                    next.remote_temp_path.as_deref(),
                );
                emit_transfer(observer.as_ref(), "transfer:error", &next);
                forget_worker(&state, &next.id);
                continue;
            }
        }

        emit_transfer(observer.as_ref(), "transfer:state", &next);

        let profile_id = next.profile_id.clone();

        // Everything below is SFTP.
        if let Some(remote) = crate::remote::for_profile(&state, &profile_id).transpose() {
            super::other::run(Arc::clone(&observer), Arc::clone(&state), next, remote);
            continue;
        }

        if is_lazy_marker(&next) {
            run_lazy_folder(Arc::clone(&observer), Arc::clone(&state), next);
        } else if next.direction == "up" {
            run_upload(Arc::clone(&observer), Arc::clone(&state), next, profile_id);
        } else if next.direction == "remote_url" {
            run_remote_url_upload(Arc::clone(&observer), Arc::clone(&state), next, profile_id);
        } else if next.direction == "down_zip" {
            let local_dir = next
                .local_path
                .clone()
                .and_then(|value| Path::new(&value).parent().map(|p| p.to_string_lossy().to_string()))
                .or_else(|| defaults.default_download_dir.clone())
                .unwrap_or_else(|| ".".into());
            run_download_zip(Arc::clone(&observer), Arc::clone(&state), next, profile_id, local_dir);
        } else if next.direction == "remote_copy" {
            run_remote_copy(Arc::clone(&observer), Arc::clone(&state), next, profile_id);
        } else if next.direction == "remote_relay" {
            let Some(src) = next.source_profile_id.clone() else {
                next.status = "permanently_failed".into();
                next.error = Some("Missing source profile for relay transfer.".into());
                next.updated_at = now_ms();
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    &profile_id,
                    &next,
                    next.local_temp_path.as_deref(),
                    next.remote_temp_path.as_deref(),
                );
                emit_transfer(observer.as_ref(), "transfer:error", &next);
                forget_worker(&state, &next.id);
                continue;
            };
            run_remote_relay(Arc::clone(&observer), Arc::clone(&state), next, src, profile_id);
        } else {
            let local_dir = next
                .local_path
                .clone()
                .and_then(|value| Path::new(&value).parent().map(|p| p.to_string_lossy().to_string()))
                .or_else(|| defaults.default_download_dir.clone())
                .unwrap_or_else(|| ".".into());
            run_download(Arc::clone(&observer), Arc::clone(&state), next, profile_id, local_dir);
        }
    }
}

pub fn has_background_work(state: &AppState) -> bool {
    if state.active_transfer_count.load(std::sync::atomic::Ordering::SeqCst) > 0 {
        return true;
    }
    // Closing the window would stop a server delete halfway.
    app_db::has_active_transfers(&state.db_path).unwrap_or(false)
        || crate::stats::count_active_delete_jobs(&state.db_path, state.started_at) > 0
}

const PAUSABLE: &[&str] = &["queued", "connecting", "running", "retry_wait"];

/// The temp files of the transfers in `ids` (or of all) that stand still in one of `statuses`: a bulk cancel, clear or
/// remove has no worker to remove them.
fn temps_without_worker(state: &AppState, ids: Option<&[String]>, statuses: &[&str]) -> Vec<TransferListItem> {
    let wanted = ids.map(|ids| ids.iter().collect::<HashSet<_>>());
    let mut rows = app_db::list_transfers_with_temps(&state.db_path).unwrap_or_default();
    rows.retain(|row| {
        wanted.as_ref().is_none_or(|ids| ids.contains(&row.id))
            && statuses.contains(&row.status.as_str())
            && control_flags(state, &row.id).is_none()
    });
    rows
}

/// In the background: a server that does not answer must not hold up the queue.
fn remove_temps_later(state: &Arc<AppState>, rows: Vec<TransferListItem>) {
    if rows.is_empty() {
        return;
    }
    let state = Arc::clone(state);
    let rows: Vec<_> = rows.into_iter().map(|row| (Cleaning::begin(&row.id), row)).collect();
    thread::spawn(move || {
        for (_cleaning, row) in rows {
            let (local, remote) = (row.local_temp_path.as_deref(), row.remote_temp_path.as_deref());
            remove_transfer_temps(&state, &row.id, &row.profile_id, local, remote);
        }
    });
}

/// Which of `ids` (or of all) can be queued again at once (`None`: all), and which only when their worker has ended: those
/// told to stop, and those that stand in one of `stands` already. The caller holds the enqueue lock, so none is claimed.
fn ready_and_busy(state: &AppState, ids: Option<&[String]>, stopping: &[String], stands: &[&str]) -> (Option<Vec<String>>, Vec<String>) {
    let mut busy = busy(state);
    let ready = match ids {
        Some(ids) => {
            let ready = ids.iter().filter(|id| !busy.contains(*id)).cloned().collect();
            busy.retain(|id| ids.contains(id));
            Some(ready)
        }
        None if busy.is_empty() => None,
        None => Some(app_db::transfer_ids_in_status(&state.db_path, stands).unwrap_or_default().into_iter().filter(|id| !busy.contains(id)).collect()),
    };
    let later = |id: &String| stopping.contains(id) || get_transfer(state, id).is_ok_and(|row| stands.contains(&row.status.as_str()));
    (ready, busy.into_iter().filter(later).collect())
}

pub fn bulk_action(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    action: &str,
    item_ids: Option<Vec<String>>,
) -> ApiResponse<serde_json::Value> {
    bulk_action_in_folders(observer, state, action, item_ids, &[])
}

/// `bulk_action` on `item_ids` and on every file of `folders`: the page lists only the first rows of a long queue.
pub fn bulk_action_in_folders(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    action: &str,
    mut item_ids: Option<Vec<String>>,
    folders: &[crate::models::TransferFolderRef],
) -> ApiResponse<serde_json::Value> {
    // Before the folders are looked up: a scan must not add files in between that then escape.
    let _guard = if ["cancel", "cancelAll", "pause", "pauseAll", "clear", "clearAll", "purgeAll"].contains(&action) {
        match acquire_enqueue_lock(&state) {
            Ok(guard) => Some(guard),
            Err(err) => return ApiResponse::err(err),
        }
    } else {
        None
    };
    if !folders.is_empty() {
        let inside = match app_db::transfer_ids_in_folders(&state.db_path, folders) {
            Ok(ids) => ids,
            Err(err) => return ApiResponse::err(err),
        };
        let ids = item_ids.get_or_insert_with(Vec::new);
        ids.extend(inside);
        ids.sort_unstable();
        ids.dedup();
    }
    let ids_ref = item_ids.as_deref();

    let affected = match action {
        "cancel" | "cancelAll" => {
            let temps = temps_without_worker(&state, ids_ref, &["queued", "retry_wait", "paused"]);
            // The rows first: a transfer claimed but not yet registered reads its row again.
            let count = app_db::bulk_set_transfer_status(
                &state.db_path,
                ids_ref,
                &["queued", "connecting", "running", "retry_wait", "paused"],
                "cancelled",
            ).unwrap_or(0);
            flag_workers(&state, ids_ref, |flags| flags.cancelled = true);
            remove_temps_later(&state, temps);
            count
        }
        "pause" | "pauseAll" => {
            // The rows first: a transfer claimed but not yet registered reads its row again.
            let count = app_db::bulk_set_transfer_status(
                &state.db_path,
                ids_ref,
                PAUSABLE,
                "paused",
            ).unwrap_or(0);
            flag_workers(&state, ids_ref, |flags| flags.paused = true);
            count
        }
        "resume" | "resumeAll" | "startQueue" => {
            const STANDS: &[&str] = &["paused", "retry_wait"];
            let stopping = wait_for_stopping_workers(&state, ids_ref);
            let (count, later) = match acquire_enqueue_lock(&state) {
                Ok(_guard) => {
                    let (ready, later) = ready_and_busy(&state, ids_ref, &stopping, STANDS);
                    (app_db::bulk_set_transfer_status(&state.db_path, ready.as_deref(), STANDS, "queued").unwrap_or(0), later)
                }
                Err(err) => return ApiResponse::err(err),
            };
            for transfer_id in later {
                resume_stopped(Arc::clone(&observer), Arc::clone(&state), transfer_id, |status| matches!(status, "paused" | "retry_wait"));
            }
            maybe_start_next(Arc::clone(&observer), Arc::clone(&state));
            count
        }
        "retry" | "retryAllFailed" => {
            let stopping = if ids_ref.is_some() { wait_for_stopping_workers(&state, ids_ref) } else { Vec::new() };
            let stands: &[&str] = if ids_ref.is_some() { &["permanently_failed", "cancelled", "paused", "retry_wait"] } else { &["permanently_failed"] };
            let (count, later) = match acquire_enqueue_lock(&state) {
                Ok(_guard) => {
                    let (ready, later) = ready_and_busy(&state, ids_ref, &stopping, stands);
                    (app_db::bulk_retry_transfers(&state.db_path, ready.as_deref()).unwrap_or(0), later)
                }
                Err(err) => return ApiResponse::err(err),
            };
            for transfer_id in later {
                retry(Arc::clone(&observer), Arc::clone(&state), &TransferCommandRequest { transfer_id });
            }
            maybe_start_next(Arc::clone(&observer), Arc::clone(&state));
            count
        }
        "remove" | "removeAllFailed" => {
            // A worker that is still stopping writes its row once more: the removed one came back.
            let stopping = wait_for_stopping_workers(&state, ids_ref);
            let temps = temps_without_worker(&state, ids_ref, &["permanently_failed"]);
            // "Remove all failed" leaves the completed ones, the history, alone.
            let statuses: &'static [&'static str] = match action {
                "removeAllFailed" => &["permanently_failed", "cancelled"],
                _ => &["permanently_failed", "cancelled", "completed", "skipped"],
            };
            let count = app_db::bulk_remove_transfers(&state.db_path, ids_ref, statuses).unwrap_or(0);
            super::queue::forget_removed_addresses(&state);
            remove_temps_later(&state, temps);
            remove_when_stopped(&observer, &state, stopping, statuses);
            count
        }
        "clear" | "clearAll" | "purgeAll" => {
            const GOES: &[&str] = &["permanently_failed", "cancelled", "completed", "skipped", "paused", "queued", "retry_wait"];
            let temps = temps_without_worker(&state, ids_ref, &["queued", "retry_wait", "paused", "permanently_failed"]);
            // A paused one whose worker is still stopping writes its row once more: it came back without its rules.
            let stopping: Vec<String> = state.active_transfers.lock().map(|workers| workers.keys().cloned().collect()).unwrap_or_default();
            let stopping: Vec<String> = stopping
                .into_iter()
                .filter(|id| ids_ref.is_none_or(|ids| ids.contains(id)))
                .filter(|id| get_transfer(&state, id).is_ok_and(|row| GOES.contains(&row.status.as_str())))
                .collect();
            // The rows first: a transfer claimed but not yet registered reads its row again.
            let count = app_db::bulk_remove_transfers(&state.db_path, ids_ref, GOES).unwrap_or(0);
            super::queue::forget_removed_addresses(&state);
            flag_workers(&state, ids_ref, |flags| flags.cancelled = true);
            remove_temps_later(&state, temps);
            remove_when_stopped(&observer, &state, stopping, GOES);
            count
        }
        _ => {
            return ApiResponse::err(format!("Unknown bulk action: {}", action));
        }
    };

    drop(_guard);
    observer.on_list_changed(&serde_json::json!({ "action": action, "count": affected }));
    ApiResponse::ok(serde_json::json!({ "success": true, "action": action, "count": affected }))
}

pub fn pause_all(observer: &dyn TransferObserver, state: &AppState) -> ApiResponse<serde_json::Value> {
    let guard = match acquire_enqueue_lock(state) {
        Ok(guard) => guard,
        Err(err) => return ApiResponse::err(err),
    };
    let count = match app_db::bulk_set_transfer_status(&state.db_path, None, PAUSABLE, "paused") {
        Ok(count) => count,
        Err(err) => return ApiResponse::err(err),
    };
    flag_workers(state, None, |flags| flags.paused = true);
    drop(guard);
    observer.on_list_changed(&serde_json::json!({ "action": "pauseAll", "count": count }));
    ApiResponse::ok(serde_json::json!({ "paused": true, "count": count }))
}

fn stop_one(observer: &dyn TransferObserver, state: &AppState, id: &str, cancel: bool) -> Result<(), String> {
    let guard = acquire_enqueue_lock(state)?;
    let mut item = get_transfer(state, id)?;
    let store = matches!(item.status.as_str(), "queued" | "retry_wait")
        || (cancel && item.status == "paused")
        || (is_lazy_marker(&item) && matches!(item.status.as_str(), "connecting" | "running"));
    if store {
        item.status = if cancel { "cancelled" } else { "paused" }.into();
        item.updated_at = now_ms();
        let (local, remote) = if cancel { (None, None) } else { (item.local_temp_path.as_deref(), item.remote_temp_path.as_deref()) };
        app_db::upsert_transfer(&state.db_path, &item.profile_id, &item, local, remote)?;
    }
    let _cleaning = (store && cancel).then(|| Cleaning::begin(id));
    let runtime = control_flags(state, id);
    // The app and a command line can share one queue: only the program that sends a file can stop it. Its own are
    // registered from the claim on (`claim_next`, with the same lock).
    if !store && runtime.is_none() && matches!(get_transfer(state, id)?.status.as_str(), "running" | "connecting" | "finalizing") {
        return Err("Another FireSend program is working on this transfer. Stop it there. If no other one is open, start FireSend again.".into());
    }
    if let Some(runtime) = runtime {
        if let Ok(mut flags) = runtime.lock() {
            if cancel {
                flags.cancelled = true;
            } else {
                flags.paused = true;
            }
        }
    }
    drop(guard);
    if store {
        emit_transfer(observer, "transfer:state", &item);
        if cancel {
            remove_transfer_temps(state, id, &item.profile_id, item.local_temp_path.as_deref(), item.remote_temp_path.as_deref());
        }
    }
    Ok(())
}

pub fn pause(observer: &dyn TransferObserver, state: &AppState, request: &TransferCommandRequest) -> ApiResponse<serde_json::Value> {
    match stop_one(observer, state, &request.transfer_id, false) {
        Ok(()) => ApiResponse::ok(serde_json::json!({ "paused": true })),
        Err(err) => ApiResponse::err(err),
    }
}

/// Removes what a cancelled transfer left behind, here and on the server.
fn remove_transfer_temps(state: &AppState, transfer_id: &str, profile_id: &str, local: Option<&str>, remote: Option<&str>) {
    if let Some(local) = local {
        cleanup_download_temp(local);
    }
    let other = crate::remote::for_profile(state, profile_id);
    if let (Some(remote), Ok(None)) = (remote, other) {
        cleanup_upload_temp(remote, profile_id, state);
    }
    cleanup_range_state(state, transfer_id);
}

pub fn cancel(observer: &dyn TransferObserver, state: &AppState, request: &TransferCommandRequest) -> ApiResponse<serde_json::Value> {
    match stop_one(observer, state, &request.transfer_id, true) {
        Ok(()) => ApiResponse::ok(serde_json::json!({ "cancelled": true })),
        Err(err) => ApiResponse::err(err),
    }
}

pub fn resume(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, request: &TransferCommandRequest) -> ApiResponse<serde_json::Value> {
    let cancelled = match get_transfer(state.as_ref(), &request.transfer_id) {
        Ok(row) => row.status == "cancelled" || should_pause_or_cancel(&state, &request.transfer_id).is_some_and(|(_, cancelled)| cancelled),
        Err(err) => return ApiResponse::err(err),
    };
    // Cancelled after this click, while its worker was still stopping: it stays cancelled.
    resume_stopped(observer, state, request.transfer_id.clone(), move |status| cancelled || status != "cancelled");
    ApiResponse::ok(serde_json::json!({ "queued": true }))
}

/// Queues a transfer again once its worker has stopped, if it is in one of the `wanted` states then.
fn resume_stopped(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, id: String, wanted: impl Fn(&str) -> bool + Send + 'static) {
    let worker_state = Arc::clone(&state);
    when_worker_stopped(&worker_state, &id.clone(), move || {
        let Some((guard, item)) = without_worker(&state, &id) else {
            return;
        };
        // The worker may have finished the file before it saw the pause.
        if !wanted(&item.status) || matches!(item.status.as_str(), "completed" | "skipped") || (is_lazy_marker(&item) && item.status == "cancelled") {
            return;
        }
        queue_again(observer, state.clone(), guard, &item, false);
    });
}

/// Writes "queued" over the state the row had under `guard`, and only over that: another program may have taken it.
fn queue_again(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, guard: std::sync::MutexGuard<'_, ()>, item: &TransferListItem, retry: bool) {
    let from = item.status.as_str();
    if matches!(from, "queued" | "connecting" | "running" | "finalizing") {
        return;
    }
    let queued = if retry {
        app_db::retry_transfer_from(&state.db_path, &item.id, from)
    } else {
        app_db::bulk_set_transfer_status(&state.db_path, Some(std::slice::from_ref(&item.id)), &[from], "queued").map(|rows| rows == 1)
    };
    drop(guard);
    if queued == Ok(true) {
        if let Ok(item) = get_transfer(&state, &item.id) {
            emit_transfer(observer.as_ref(), "transfer:state", &item);
        }
        maybe_start_next(observer, state);
    }
}

/// The row of a transfer nobody runs or has just claimed. While the lock is held nobody claims it: a row written back as
/// "queued" after that would start a second worker on the same partial file.
fn without_worker<'a>(state: &'a AppState, id: &str) -> Option<(std::sync::MutexGuard<'a, ()>, TransferListItem)> {
    let guard = acquire_enqueue_lock(state).ok()?;
    if is_busy(state, id) {
        return None;
    }
    let item = get_transfer(state, id).ok()?;
    Some((guard, item))
}

pub fn retry(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, request: &TransferCommandRequest) -> ApiResponse<serde_json::Value> {
    let told = should_pause_or_cancel(&state, &request.transfer_id).is_some_and(|(_, cancelled)| cancelled);
    let then = match get_transfer(state.as_ref(), &request.transfer_id) {
        Ok(row) => if told { "cancelled".into() } else { row.status },
        Err(err) => return ApiResponse::err(err),
    };
    let (worker_state, id) = (Arc::clone(&state), request.transfer_id.clone());
    when_worker_stopped(&worker_state, &request.transfer_id, move || {
        let Some((guard, item)) = without_worker(&state, &id) else {
            return;
        };
        // Cancelled or finished after this click, while its worker was still running: that stays.
        if item.status != then && matches!(item.status.as_str(), "cancelled" | "completed" | "skipped") {
            return;
        }
        queue_again(observer, state.clone(), guard, &item, true);
    });
    ApiResponse::ok(serde_json::json!({ "queued": true }))
}

pub fn resume_all(observer: Arc<dyn TransferObserver>, state: Arc<AppState>) -> ApiResponse<serde_json::Value> {
    let resumed = bulk_action(observer, state, "resumeAll", None);
    let count = resumed.data.map(|data| data["count"].clone());
    ApiResponse::ok(serde_json::json!({ "queued": true, "count": count }))
}

pub fn remove_transfer(observer: Arc<dyn TransferObserver>, state: &Arc<AppState>, request: &TransferCommandRequest) -> ApiResponse<serde_json::Value> {
    if wait_for_stopping_workers(state, Some(std::slice::from_ref(&request.transfer_id))).is_empty() {
        return remove_stopped(observer.as_ref(), state, request);
    }
    // It writes its row once more when it stops: the removed one would come back.
    let (late, id) = (Arc::clone(state), request.transfer_id.clone());
    when_worker_stopped(state, &request.transfer_id, move || {
        remove_stopped(observer.as_ref(), &late, &TransferCommandRequest { transfer_id: id });
    });
    ApiResponse::ok(serde_json::json!({ "deleted": true }))
}

fn remove_stopped(observer: &dyn TransferObserver, state: &AppState, request: &TransferCommandRequest) -> ApiResponse<serde_json::Value> {
    if let Ok(item) = get_transfer(state, &request.transfer_id) {
        if let Some(local_temp) = item.local_temp_path.as_deref() {
            cleanup_download_temp(local_temp);
        }
        if let Some(remote_temp) = item.remote_temp_path.as_deref() {
            cleanup_upload_temp(remote_temp, &item.profile_id, state);
        }
        cleanup_range_state(state, &item.id);
    }
    match app_db::delete_transfer(&state.db_path, &request.transfer_id) {
        Ok(_) => {
            super::queue::forget_removed_addresses(state);
            observer.on_list_changed(&serde_json::json!({
                "transferId": request.transfer_id,
                "removed": true,
            }));
            ApiResponse::ok(serde_json::json!({ "deleted": true }))
        }
        Err(err) => ApiResponse::err(err),
    }
}

#[cfg(test)]
mod persisted_row_tests {
    use super::*;
    use crate::transfer_observer::MockTransferObserver;

    #[test]
    fn retry_delay_never_exceeds_max_retry_delay_secs() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("retry.sqlite"));
        let mut item = queue_item(
            "t-retry".into(), "p-missing".into(), "a.bin".into(), "down", None, "/a.bin".into(),
            None, None, None, None, None, None, 0, 0, "queued",
        );
        item.attempts = 12; // 250 ms * 2^11 = 512 s uncapped
        let set = |base: Option<i64>, cap: Option<i64>| {
            let mut settings = state.default_transfer_settings.lock().unwrap();
            settings.retry_backoff_ms = base;
            settings.max_retry_delay_secs = cap;
        };

        set(Some(250), Some(2));
        for _ in 0..20 {
            let delay = retry_delay_ms(&state, &item);
            assert!(delay <= 2_000, "delay {delay} ms over the 2 s cap (jitter included)");
        }
        set(Some(250), None);
        assert!(retry_delay_ms(&state, &item) <= 30_000, "unset keeps the old 30 s cap");
        set(Some(250), Some(120));
        assert!(retry_delay_ms(&state, &item) > 30_000, "a larger cap lifts the old 30 s ceiling");
    }

    /// Settings proof (registry `retryCap`): an item is retried `retryCap` times; the next error fails it for good.
    #[test]
    fn retry_or_fail_stops_at_retry_cap() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("cap.sqlite"));
        {
            // The retry timer must not fire during the test.
            let mut settings = state.default_transfer_settings.lock().unwrap();
            settings.retry_backoff_ms = Some(600_000);
            settings.max_retry_delay_secs = Some(600);
        }
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
        for cap in [1_i64, 3, 7] {
            state.default_transfer_settings.lock().unwrap().retry_cap = Some(cap);
            let id = format!("t-cap-{cap}");
            let mut item = queue_item(
                id.clone(), "p-missing".into(), "a.bin".into(), "down", None, "/a.bin".into(),
                None, None, None, None, None, None, 0, 0, "running",
            );
            app_db::upsert_transfer(&state.db_path, "p-missing", &item, None, None).unwrap();
            let mut statuses = Vec::new();
            for _ in 0..=cap {
                retry_or_fail(Arc::clone(&observer), Arc::clone(&state), item.clone(), "p-missing", None, None, "Connection reset by peer".into());
                item = app_db::get_transfer(&state.db_path, &id).unwrap().unwrap();
                statuses.push(item.status.clone());
                item.status = "running".into(); // the next attempt
            }
            let mut want = vec!["retry_wait".to_string(); cap as usize];
            want.push("permanently_failed".into());
            assert_eq!(statuses, want, "retryCap {cap}");
            assert_eq!(item.attempts, cap + 1, "retryCap {cap}");
        }
        // Each try brings the file further: it goes on, however often the line breaks. Then nothing more comes.
        state.default_transfer_settings.lock().unwrap().retry_cap = Some(3);
        let mut item = queue_item(
            "t-further".into(), "p-missing".into(), "a.bin".into(), "down", None, "/a.bin".into(),
            None, None, None, None, None, None, 1000, 0, "running",
        );
        let mut tries = |item: &mut TransferListItem, done: u64| {
            (item.status, item.done) = ("running".into(), done);
            retry_or_fail(Arc::clone(&observer), Arc::clone(&state), item.clone(), "p-missing", None, None, "Connection reset by peer".into());
            *item = app_db::get_transfer(&state.db_path, "t-further").unwrap().unwrap();
            item.status == "retry_wait"
        };
        assert!((1..=20).all(|n| tries(&mut item, n * 10)));
        assert_eq!([200, 0, 200].map(|done| tries(&mut item, done)), [true, true, false]);
    }

    /// Settings proof (registry `retryBackoffMs`): the first retry waits `retryBackoffMs` (jitter +-20 %), the second
    /// twice that.
    #[test]
    fn retry_delay_starts_at_retry_backoff_ms() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("backoff.sqlite"));
        let mut item = queue_item(
            "t-backoff".into(), "p-missing".into(), "a.bin".into(), "down", None, "/a.bin".into(),
            None, None, None, None, None, None, 0, 0, "queued",
        );
        state.default_transfer_settings.lock().unwrap().max_retry_delay_secs = Some(600);
        state.default_transfer_settings.lock().unwrap().retry_backoff_ms = Some(1000);
        for away in ["SSH connection failed: Connection refused", "Connection problem: refused"] {
            item.error = Some(away.into());
            for (attempts, want) in [(1, 1000), (2, 8000)] {
                item.attempts = attempts;
                assert!((want * 8 / 10..=want * 12 / 10).contains(&retry_delay_ms(&state, &item)), "a server that is away gets more time");
            }
        }
        item.error = None;
        for base in [250_u64, 1_000, 5_000, 20_000] {
            state.default_transfer_settings.lock().unwrap().retry_backoff_ms = Some(base as i64);
            for (attempts, factor) in [(1, 1), (2, 2)] {
                item.attempts = attempts;
                for _ in 0..20 {
                    let delay = retry_delay_ms(&state, &item);
                    let want = base * factor;
                    assert!(delay >= want * 8 / 10 && delay <= want * 12 / 10, "retryBackoffMs {base}, attempt {attempts}: {delay} ms");
                }
            }
        }
    }

    /// Settings proof (registry `sftpFsyncBeforeClose`): false skips the download's fsync, true and unset do it, on
    /// the russh and ssh2 download engines (live fixture).
    #[test]
    fn sftp_fsync_before_close_controls_download_flush() {
        use crate::sftp_pipeline::FSYNCED_LENGTHS;
        use crate::transfer::stall_watchdog::tests::live::{live, pinned};
        const LEN: usize = 1_234_567; // no other download in this process has this length
        let body: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();
        for engine in ["russh", "ssh2"] {
            for (setting, synced) in [(Some(false), false), (Some(true), true), (None, true)] {
                let _pin = pinned(engine);
                let l = live(&[], false, Duration::from_secs(30));
                l.state.default_transfer_settings.lock().unwrap().sftp_fsync_before_close = setting;
                std::fs::write(l.server_root.join("fsync.bin"), &body).unwrap();
                FSYNCED_LENGTHS.lock().unwrap().clear();
                let local = l.local.join("fsync.bin");
                let id = l.start_item(l.other("down", "fsync.bin", Some(local.clone()), "/fsync.bin".into(), None, LEN as u64));
                let row = l.settle(&id);
                let what = format!("{engine} ({:?}) sftpFsyncBeforeClose {setting:?}", row.transport_mode);
                assert_eq!(row.status, "completed", "{what}: {:?}", row.error);
                assert!(std::fs::read(&local).unwrap() == body, "{what}: bytes differ");
                assert_eq!(FSYNCED_LENGTHS.lock().unwrap().contains(&(LEN as u64)), synced, "{what}");
            }
        }
    }

    #[test]
    fn host_key_errors_fail_at_once_and_keep_the_error() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("hostkey.sqlite"));
        {
            // The ordinary error below must stay in retry_wait for the whole test.
            let mut settings = state.default_transfer_settings.lock().unwrap();
            settings.retry_backoff_ms = Some(600_000);
            settings.max_retry_delay_secs = Some(600);
        }
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
        let run = |id: &str, error: String| {
            let mut item = queue_item(
                id.into(), "p-missing".into(), "a.bin".into(), "down", None, "/a.bin".into(),
                None, None, None, None, None, None, 0, 0, "running",
            );
            item.speed = 5_000_000;
            app_db::upsert_transfer(&state.db_path, "p-missing", &item, None, None).unwrap();
            retry_or_fail(Arc::clone(&observer), Arc::clone(&state), item, "p-missing", None, None, error);
            app_db::get_transfer(&state.db_path, id).unwrap().unwrap()
        };

        let unknown = crate::ssh::host_key_unknown_error("example.com:22", "SHA256:abc");
        let after = run("t-unknown", unknown.clone());
        assert_eq!(after.status, "permanently_failed");
        assert_eq!(after.attempts, 1, "no retry before failing");
        assert_eq!(after.error.as_deref(), Some(unknown.as_str()), "JSON kept for the trust dialog");

        let mismatch = "Failed to connect: HOST_KEY_MISMATCH: Host key changed before authentication. Expected A, got B".to_string();
        let after = run("t-mismatch", mismatch.clone());
        assert_eq!(after.status, "permanently_failed");
        assert_eq!(after.error.as_deref(), Some(mismatch.as_str()));

        // D1: a mismatch payload (also after an engine's prefix) is stored as its plain text.
        let text = "HOST_KEY_MISMATCH: Host key changed before authentication. Expected aa, got bb (ssh-ed25519)";
        let received = crate::host_key_policy::ReceivedKey { key_type: "ssh-ed25519", sha256: "bb", md5: None };
        let rows = vec![(Some("ssh-ed25519".to_string()), "aa".to_string(), None, None)];
        let payload = crate::host_key_policy::mismatch_error("example.com", &rows, &received, text.into());
        let after = run("t-payload", format!("Failed to open pooled SFTP session: {payload}"));
        assert_eq!(after.status, "permanently_failed");
        assert_eq!(after.attempts, 1, "no retry before failing");
        assert_eq!(after.error.as_deref(), Some(format!("Failed to open pooled SFTP session: {text}").as_str()));

        let after = run("t-drop", "Connection reset by peer".into());
        assert_eq!(after.status, "retry_wait", "ordinary errors still retry");
        assert_eq!(after.speed, 0, "a transfer that waits has no speed");
    }

    /// Round 16 F3: control commands and the retry timer must find a row older than the newest 200.
    #[test]
    fn control_commands_reach_rows_outside_the_newest_200() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("many.sqlite"));
        let observer = MockTransferObserver::new();
        let row = |id: String, status: &str, updated_at: i64| {
            let mut item = queue_item(
                id, "p-missing".into(), "a.bin".into(), "down", None, "/a.bin".into(),
                None, None, None, None, None, None, 0, 0, status,
            );
            item.updated_at = updated_at;
            app_db::upsert_transfer(&state.db_path, "p-missing", &item, None, None).unwrap();
        };
        row("t-old-wait".into(), "retry_wait", 1);
        row("t-old-queued".into(), "queued", 2);
        for n in 0..250 {
            row(format!("t-new-{n}"), "completed", 1_000 + n);
        }
        assert!(app_db::list_transfers(&state.db_path).unwrap().iter().all(|t| !t.id.starts_with("t-old")));

        assert_eq!(get_transfer(&state, "t-old-wait").unwrap().status, "retry_wait", "the retry timer finds it");
        let request = |id: &str| TransferCommandRequest { transfer_id: id.into() };
        pause(&observer, &state, &request("t-old-wait"));
        assert_eq!(app_db::get_transfer(&state.db_path, "t-old-wait").unwrap().unwrap().status, "paused");
        cancel(&observer, &state, &request("t-old-queued"));
        assert_eq!(app_db::get_transfer(&state.db_path, "t-old-queued").unwrap().unwrap().status, "cancelled");
        assert_eq!(get_transfer(&state, "t-none").unwrap_err(), "Transfer not found");
    }

    fn stopped_queue(name: &str) -> (crate::test_dir::TestDir, Arc<AppState>) {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join(name));
        state.active_transfer_count.store(1_000, Ordering::SeqCst); // every slot is taken: nothing starts
        (dir, state)
    }

    fn put_row(state: &AppState, id: &str, status: &str, local_temp: Option<&str>) -> TransferListItem {
        let item = queue_item(
            id.into(), "p-missing".into(), "a.bin".into(), "down", None, "/a.bin".into(),
            None, None, None, None, None, None, 0, 0, status,
        );
        app_db::upsert_transfer(&state.db_path, "p-missing", &item, local_temp, None).unwrap();
        item
    }

    /// The first of many small files took the only open channel for itself, and all others waited for a second one.
    #[test]
    fn the_first_of_many_files_is_not_alone() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("many.sqlite"));
        state.active_transfer_count.store(1, Ordering::SeqCst);
        for id in ["a", "b"] {
            put_row(&state, id, "queued", None);
        }
        put_row(&state, "done", "completed", None);
        assert!(!that_many_at_once(&state, 4));
        put_row(&state, "c", "queued", None);
        assert!(that_many_at_once(&state, 4));
        state.default_transfer_settings.lock().unwrap().max_parallel_files = Some(3);
        assert!(!that_many_at_once(&state, 4), "only three may run at a time");
        // Eight small files count as one transfer.
        state.active_transfer_count.store(0, Ordering::SeqCst);
        for n in 0..17 {
            register_worker(&state, &format!("w{n}"), "p-missing").lock().unwrap().small = n > 0;
        }
        let (all, small) = running(&state);
        assert_eq!((slots(all, small, 8), slots(all, small, 4), slots(MOST_AT_ONCE, MOST_AT_ONCE, 24)), (3, 17, MOST_AT_ONCE));
        // All free places are filled in one step, and no more than those.
        for n in 0..9 {
            put_row(&state, &format!("d{n}"), "queued", None);
        }
        let ids = |claimed: Vec<TransferListItem>| claimed.into_iter().map(|item| item.id).collect::<Vec<_>>();
        assert_eq!(ids(claim_next(&state, 8, 0, 0)).len(), 5);
        assert_eq!((status_of(&state, "a"), running(&state)), ("connecting".into(), (22, 16)));
        assert_eq!(ids(claim_next(&state, 8, 0, 0)), [""; 0]);
    }

    fn status_of(state: &AppState, id: &str) -> String {
        app_db::get_transfer(&state.db_path, id).unwrap().unwrap().status
    }

    fn becomes(state: &AppState, id: &str, status: &str) -> bool {
        (0..100).any(|_| status_of(state, id) == status || { thread::sleep(Duration::from_millis(20)); false })
    }

    /// An assistant's program has the app's queue, but not its workers: it said "ok" and the file was sent all the same.
    #[test]
    fn a_transfer_of_another_program_is_not_said_to_be_stopped() {
        let (_dir, state) = stopped_queue("other.sqlite");
        let observer = MockTransferObserver::new();
        let request = TransferCommandRequest { transfer_id: "a".into() };
        for status in ["running", "connecting"] {
            put_row(&state, "a", status, None);
            for answer in [cancel(&observer, &state, &request), pause(&observer, &state, &request)] {
                assert!(!answer.ok && answer.error.unwrap().contains("Another FireSend program"), "{status}");
            }
        }
        register_worker(&state, "a", "p-missing");
        assert!(cancel(&observer, &state, &request).ok);
    }

    /// Round 47: a cancel or pause given while the connection was failing was forgotten and the transfer retried.
    #[test]
    fn a_cancel_or_pause_during_a_failing_connect_is_not_overwritten_by_the_retry() {
        let (dir, state) = stopped_queue("connect.sqlite");
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
        let temp = dir.path().join("a.part");
        std::fs::write(&temp, "half").unwrap();
        let temp = temp.to_string_lossy().to_string();
        let run = |id: &str, set: fn(&mut RuntimeTransfer), error: &str| {
            let item = put_row(&state, id, "connecting", Some(&temp));
            register_worker(&state, id, "p-missing");
            flag_workers(&state, Some(&[id.to_string()]), set);
            retry_or_fail(Arc::clone(&observer), Arc::clone(&state), item, "p-missing", Some(temp.clone()), None, error.into());
            status_of(&state, id)
        };
        assert_eq!(run("t-pause", |f| f.paused = true, "timed out"), "paused");
        assert!(std::path::Path::new(&temp).exists(), "a paused transfer keeps its data");
        let unknown = crate::ssh::host_key_unknown_error("example.com:22", "SHA256:abc");
        assert_eq!(run("t-key", |f| f.paused = true, &unknown), "permanently_failed", "a refused key is still shown");
        assert_eq!(run("t-cancel", |f| f.cancelled = true, "timed out"), "cancelled");
        assert!(!std::path::Path::new(&temp).exists(), "a cancelled transfer leaves nothing behind");
        assert_eq!(run("t-none", |_| (), "timed out"), "retry_wait");
    }

    /// Round 47: claimed but not yet registered, a transfer could not be told to stop.
    #[test]
    fn a_transfer_that_is_just_starting_can_be_stopped() {
        let (_dir, state) = stopped_queue("claimed.sqlite");
        let observer = MockTransferObserver::new();
        put_row(&state, "t-cancel", "queued", None);
        put_row(&state, "t-pause", "queued", None);
        assert_eq!(claim_next(&state, 2_000, 0, 0).len(), 2);
        cancel(&observer, &state, &TransferCommandRequest { transfer_id: "t-cancel".into() });
        pause(&observer, &state, &TransferCommandRequest { transfer_id: "t-pause".into() });
        assert_eq!(["t-cancel", "t-pause"].map(|id| should_pause_or_cancel(&state, id)), [Some((false, true)), Some((true, false))]);
    }

    /// Many are claimed at once, and one may be stopped before it is its turn.
    #[test]
    fn a_claimed_transfer_that_is_stopped_before_its_turn_does_not_start() {
        let (dir, state) = stopped_queue("turn.sqlite");
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
        let temp = |id: &str| dir.path().join(format!("{id}.part"));
        let claimed = |id: &str| {
            std::fs::write(temp(id), "half").unwrap();
            put_row(&state, id, "connecting", Some(&temp(id).to_string_lossy()));
            register_worker(&state, id, "p-missing");
            get_transfer(&state, id).unwrap()
        };
        let request = |id: &str| TransferCommandRequest { transfer_id: id.into() };
        let cases: [(&str, &dyn Fn(&str), &str); 5] = [
            ("one", &|id| drop(cancel(observer.as_ref(), &state, &request(id))), "cancelled"),
            ("pause", &|id| drop(pause(observer.as_ref(), &state, &request(id))), "paused"),
            ("bulk", &|id| drop(bulk_action(Arc::clone(&observer), Arc::clone(&state), "cancel", Some(vec![id.into()]))), "cancelled"),
            ("bulk-pause", &|id| drop(bulk_action(Arc::clone(&observer), Arc::clone(&state), "pause", Some(vec![id.into()]))), "paused"),
            ("retry", &|id| drop(retry(Arc::clone(&observer), Arc::clone(&state), &request(id))), "connecting"),
        ];
        for (id, stop, status) in cases {
            let item = claimed(id);
            stop(id);
            assert_eq!(still_to_start(&observer, &state, item).is_some(), id == "retry", "{id}");
            assert!(becomes(&state, id, status), "{id}: {}", status_of(&state, id));
            let gone = (0..25).any(|_| !temp(id).exists() || { thread::sleep(Duration::from_millis(20)); false });
            assert_eq!(gone, status == "cancelled", "{id}");
            assert!(id == "retry" || (0..50).any(|_| control_flags(&state, id).is_none() || { thread::sleep(Duration::from_millis(20)); false }), "{id}");
        }
        // Another process had it between the look and the claim.
        let old = claimed("again");
        let mut row = old.clone();
        (row.attempts, row.done) = (3, 7);
        app_db::upsert_transfer(&state.db_path, "p-missing", &row, None, None).unwrap();
        assert_eq!(still_to_start(&observer, &state, old).map(|row| (row.attempts, row.done)), Some((3, 7)));
    }

    /// "Retry" read the row, the queue claimed it, and then "queued" was written over that: two workers, one partial file.
    #[test]
    fn a_transfer_that_was_just_claimed_is_not_queued_again() {
        let (_dir, state) = stopped_queue("twice.sqlite");
        put_row(&state, "t", "queued", None);
        assert!(without_worker(&state, "t").is_some());
        register_worker(&state, "t", "p-missing");
        assert!(without_worker(&state, "t").is_none());
        forget_worker(&state, "t");
        let held = without_worker(&state, "t").unwrap();
        let other = Arc::clone(&state);
        let claim = thread::spawn(move || claim_next(&other, 2_000, 0, 0).len());
        thread::sleep(Duration::from_millis(100));
        assert_eq!(status_of(&state, "t"), "queued", "nobody claims it while its row is being changed");
        drop(held);
        assert_eq!(claim.join().unwrap(), 1);
    }

    /// Round 47: resume (or retry) right after pause started a second worker beside the one still stopping.
    #[test]
    fn resume_and_retry_wait_for_the_worker_that_is_still_stopping() {
        let (_dir, state) = stopped_queue("resume.sqlite");
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
        for (id, bulk) in [("t-one", None), ("t-retry", None), ("t-ids", Some(true)), ("t-all", Some(false))] {
            put_row(&state, id, "running", None);
            register_worker(&state, id, "p-missing");
            flag_workers(&state, Some(&[id.to_string()]), |f| f.paused = true);
            let request = TransferCommandRequest { transfer_id: id.into() };
            let (o, s) = (Arc::clone(&observer), Arc::clone(&state));
            match bulk {
                None if id == "t-retry" => retry(o, s, &request),
                None => resume(o, s, &request),
                Some(ids) => bulk_action(o, s, "resume", ids.then(|| vec![id.to_string()])),
            };
            assert_eq!(status_of(&state, id), "running", "{id}: not queued while its worker runs");
            put_row(&state, id, "paused", None);
            thread::sleep(Duration::from_millis(100));
            assert_eq!(status_of(&state, id), "paused", "{id}: the worker has not ended yet");
            forget_worker(&state, id);
            assert!(becomes(&state, id, "queued"), "{id}: queued once the worker ended");
        }
        // It finished the file before it saw the pause: nothing to resume.
        put_row(&state, "t-done", "running", None);
        register_worker(&state, "t-done", "p-missing");
        resume(Arc::clone(&observer), Arc::clone(&state), &TransferCommandRequest { transfer_id: "t-done".into() });
        put_row(&state, "t-done", "completed", None);
        forget_worker(&state, "t-done");
        thread::sleep(Duration::from_millis(200));
        assert_eq!(status_of(&state, "t-done"), "completed");
    }

    /// What happens between a click on "Retry" and the end of the old worker decides.
    #[test]
    fn a_retry_that_waits_does_not_undo_what_came_after_it() {
        let (_dir, state) = stopped_queue("later.sqlite");
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
        let again = |id: &str| retry(Arc::clone(&observer), Arc::clone(&state), &TransferCommandRequest { transfer_id: id.into() });
        for (id, end, status) in [("t-cancel", "cancelled", "cancelled"), ("t-done", "completed", "completed"), ("t-fail", "permanently_failed", "queued")] {
            put_row(&state, id, "running", None);
            register_worker(&state, id, "p-missing");
            again(id);
            put_row(&state, id, end, None);
            forget_worker(&state, id);
            thread::sleep(Duration::from_millis(200));
            assert_eq!(status_of(&state, id), status, "{id}");
        }
        // The partial file of the cancelled one is still being removed.
        let cleaning = Cleaning::begin("t-cancel");
        again("t-cancel");
        thread::sleep(Duration::from_millis(100));
        assert_eq!(status_of(&state, "t-cancel"), "cancelled");
        drop(cleaning);
        assert!(becomes(&state, "t-cancel", "queued"));
    }

    /// The pause came right after "Resume all" had looked which workers are stopping.
    #[test]
    fn a_bulk_resume_or_retry_never_queues_a_transfer_that_has_a_worker() {
        let (_dir, state) = stopped_queue("bulk.sqlite");
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
        for (action, ids, status) in [("resume", true, "paused"), ("resumeAll", false, "paused"), ("retry", true, "permanently_failed"), ("retryAllFailed", false, "permanently_failed")] {
            let (with, without) = (format!("{action}-with"), format!("{action}-without"));
            for id in [&with, &without] {
                put_row(&state, id, status, None);
            }
            register_worker(&state, &with, "p-missing");
            bulk_action(Arc::clone(&observer), Arc::clone(&state), action, ids.then(|| vec![with.clone(), without.clone()]));
            assert_eq!((status_of(&state, &with).as_str(), status_of(&state, &without).as_str()), (status, "queued"), "{action}");
            forget_worker(&state, &with);
            assert!(becomes(&state, &with, "queued"), "{action}");
        }
    }

    /// The app and the command line share the queue, but not the lock.
    #[test]
    fn a_transfer_another_program_took_meanwhile_is_not_queued_again() {
        let (_dir, state) = stopped_queue("other.sqlite");
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
        for again in [false, true] {
            put_row(&state, "t", "paused", None);
            let (guard, item) = without_worker(&state, "t").unwrap();
            put_row(&state, "t", "running", None);
            queue_again(Arc::clone(&observer), Arc::clone(&state), guard, &item, again);
            assert_eq!(status_of(&state, "t"), "running");
        }
    }

    /// Round 47: "Cancel all" and "Clear all" left the temp files of paused transfers on disk for ever.
    #[test]
    fn bulk_cancel_and_clear_remove_the_temp_files_of_stopped_transfers() {
        let (dir, state) = stopped_queue("temps.sqlite");
        for (action, id) in [("cancelAll", "t-cancel"), ("clearAll", "t-clear")] {
            let temp = dir.path().join(format!("{id}.part"));
            std::fs::write(&temp, "half").unwrap();
            put_row(&state, id, "paused", Some(&temp.to_string_lossy()));
            assert!(bulk_action(Arc::new(MockTransferObserver::new()), Arc::clone(&state), action, None).ok);
            let gone = (0..100).any(|_| !temp.exists() || { thread::sleep(Duration::from_millis(20)); false });
            assert!(gone, "{action} left {}", temp.display());
        }
    }

    /// Round 54: "Remove All Failed" also deleted every completed transfer, and the partial files stayed on disk.
    #[test]
    fn remove_all_failed_takes_the_failed_ones_with_their_partial_files_and_nothing_else() {
        let (dir, state) = stopped_queue("failed.sqlite");
        let temp = |id: &str| dir.path().join(format!("{id}.part"));
        for (id, status) in [("t-failed", "permanently_failed"), ("t-paused", "paused")] {
            std::fs::write(temp(id), "half").unwrap();
            put_row(&state, id, status, Some(&temp(id).to_string_lossy()));
        }
        put_row(&state, "t-done", "completed", None);
        assert!(bulk_action(Arc::new(MockTransferObserver::new()), Arc::clone(&state), "removeAllFailed", None).ok);
        assert!(app_db::get_transfer(&state.db_path, "t-failed").unwrap().is_none());
        assert_eq!((status_of(&state, "t-done"), status_of(&state, "t-paused")), ("completed".into(), "paused".into()));
        let gone = (0..100).any(|_| !temp("t-failed").exists() || { thread::sleep(Duration::from_millis(20)); false });
        assert!(gone && temp("t-paused").exists());
    }

    /// Round 61: "Cancel All", then Remove while the workers were still stopping: each wrote its row back.
    #[test]
    fn a_removed_transfer_does_not_come_back_from_its_stopping_worker() {
        let (_dir, state) = stopped_queue("ghost.sqlite");
        for (id, bulk) in [("t-one", false), ("t-all", true)] {
            put_row(&state, id, "cancelled", None);
            register_worker(&state, id, "p-missing").lock().unwrap().cancelled = true;
            let worker_state = Arc::clone(&state);
            let worker = thread::spawn(move || {
                thread::sleep(Duration::from_millis(200));
                put_row(&worker_state, id, "cancelled", None);
                forget_worker(&worker_state, id);
            });
            if bulk {
                assert!(bulk_action(Arc::new(MockTransferObserver::new()), Arc::clone(&state), "removeAllFailed", None).ok);
            } else {
                assert!(remove_transfer(Arc::new(MockTransferObserver::new()), &state, &TransferCommandRequest { transfer_id: id.into() }).ok);
            }
            worker.join().unwrap();
            assert!(app_db::get_transfer(&state.db_path, id).unwrap().is_none(), "{id} came back");
        }
    }

    /// Round 90: a worker that needs longer than a second to stop.
    #[test]
    fn a_slow_worker_brings_nothing_back_and_a_cancel_stays_a_cancel() {
        let (_dir, state) = stopped_queue("slow.sqlite");
        let slow = |id: &'static str| {
            put_row(&state, id, "cancelled", None);
            register_worker(&state, id, "p-missing").lock().unwrap().cancelled = true;
            let worker_state = Arc::clone(&state);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(1_600));
                put_row(&worker_state, id, "cancelled", None);
                forget_worker(&worker_state, id);
            })
        };
        let observer = || Arc::new(MockTransferObserver::new());
        for (id, bulk) in [("t-one", false), ("t-all", true)] {
            let worker = slow(id);
            if bulk {
                assert!(bulk_action(observer(), Arc::clone(&state), "removeAllFailed", None).ok);
            } else {
                assert!(remove_transfer(observer(), &state, &TransferCommandRequest { transfer_id: id.into() }).ok);
            }
            worker.join().unwrap();
            let gone = (0..100).any(|_| app_db::get_transfer(&state.db_path, id).unwrap().is_none() || { thread::sleep(Duration::from_millis(20)); false });
            assert!(gone, "{id} came back");
        }
        let worker = slow("t-cancelled");
        assert!(bulk_action(observer(), Arc::clone(&state), "resumeAll", None).ok);
        worker.join().unwrap();
        thread::sleep(Duration::from_millis(200));
        assert_eq!(status_of(&state, "t-cancelled"), "cancelled", "Resume all started a cancelled transfer");
    }

    /// Round 57: "Cancel All" on a folder row reached only the files the page had listed; the others went on.
    #[test]
    fn a_folder_action_reaches_the_files_that_are_not_listed() {
        let (_dir, state) = stopped_queue("folder.sqlite");
        for (id, batch) in [("t-listed", Some("b1")), ("t-unlisted", Some("b1")), ("t-other", Some("b2")), ("t-single", None)] {
            put_row(&state, id, "queued", None);
            let mut item = app_db::get_transfer(&state.db_path, id).unwrap().unwrap();
            item.batch_id = batch.map(str::to_string);
            app_db::upsert_transfer(&state.db_path, "p-missing", &item, None, None).unwrap();
        }
        let act = |ids: Option<Vec<String>>, batch: &str| {
            let folder = crate::models::TransferFolderRef { batch_id: batch.into(), path: String::new() };
            bulk_action_in_folders(Arc::new(MockTransferObserver::new()), Arc::clone(&state), "cancel", ids, &[folder]).ok
        };
        assert!(act(None, "b-unknown"));
        assert_eq!(status_of(&state, "t-single"), "queued", "an empty folder is not the whole queue");
        assert!(act(Some(vec!["t-listed".into()]), "b1"));
        let now = ["t-listed", "t-unlisted", "t-other", "t-single"].map(|id| status_of(&state, id));
        assert_eq!(now, ["cancelled", "cancelled", "queued", "queued"]);
    }

    /// Round 44: the tray's "Pause all" / "Resume all" and the pause at quit saw only the 200 newest rows, so in a
    /// longer queue the rest kept running, or stayed paused for ever.
    #[test]
    fn pause_all_and_resume_all_reach_every_row_of_a_long_queue() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("long.sqlite"));
        let observer = MockTransferObserver::new();
        for n in 0..250 {
            let mut item = queue_item(
                format!("t-{n}"), "p-missing".into(), "a.bin".into(), "down", None, "/a.bin".into(),
                None, None, None, None, None, None, 0, 0, "queued",
            );
            item.updated_at = 1_000 + n;
            app_db::upsert_transfer(&state.db_path, "p-missing", &item, None, None).unwrap();
        }
        let count = |status: &str| {
            let rows = app_db::list_unfinished_transfers(&state.db_path).unwrap();
            rows.iter().filter(|r| r.status == status).count()
        };

        let paused = pause_all(&observer, &state);
        assert_eq!(count("paused"), 250);
        assert_eq!(paused.data.unwrap()["count"], 250);

        // No transfer may start here: the queue slots are taken.
        state.active_transfer_count.store(1_000, Ordering::SeqCst);
        let resumed = resume_all(Arc::new(observer), Arc::clone(&state));
        assert_eq!(count("queued"), 250);
        assert_eq!(resumed.data.unwrap()["count"], 250);
    }

    /// Small files count less over SFTP, where they share channels, and on S3: elsewhere each takes a connection.
    #[test]
    fn a_small_file_for_ftp_and_webdav_counts_whole() {
        // On Linux another test in this process may have chosen the old engine, where nothing counts as small.
        let _pin = crate::transfer::stall_watchdog::tests::live::pinned("russh");
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("queue.sqlite"));
        for protocol in ["sftp", "ftp", "ftps", "webdav", "s3"] {
            let input = crate::models::ProfileInput {
                id: Some(protocol.into()), name: protocol.into(), host: "127.0.0.1".into(), port: 9, username: "u".into(), auth_kind: "password".into(),
                default_remote_path: "/".into(), protocol: Some(Some(protocol.into())), ..Default::default()
            };
            app_db::save_profile(&state.db_path, &input).unwrap();
            ssh::set_ephemeral_secret(protocol, Some(Arc::new("x".to_owned().into())), None, None);
            let row = queue_item("t".into(), protocol.into(), "a".into(), "up", None, "/a".into(), None, None, None, None, None, None, 9, 0, "queued");
            assert_eq!(is_small(&state, &row), matches!(protocol, "sftp" | "s3"), "{protocol}");
        }
    }

    #[test]
    fn test_queued_row_with_unsafe_local_path_is_rejected_before_start() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("queue.sqlite"));
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
        // Hand-inserted row as an older build (or a tampered DB) could have persisted it.
        let unsafe_path = dir.path().join("dl").join("..").join("..").join("escaped.bin");
        let row = queue_item(
            "t-unsafe".into(),
            "p-missing".into(),
            "escaped.bin".into(),
            "down",
            Some(unsafe_path.to_string_lossy().to_string()),
            "/srv/escaped.bin".into(),
            None, None, None, None, None, None,
            0,
            0,
            "queued",
        );
        app_db::upsert_transfer(&state.db_path, "p-missing", &row, None, None).unwrap();

        maybe_start_next(Arc::clone(&observer), Arc::clone(&state));

        let after = app_db::get_transfer(&state.db_path, "t-unsafe").unwrap().unwrap();
        assert_eq!(after.status, "permanently_failed", "unsafe persisted path must not start");
        assert_eq!(state.active_transfer_count.load(Ordering::SeqCst), 0, "no worker may be spawned");
    }
}
