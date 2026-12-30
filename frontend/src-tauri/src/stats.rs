use std::{
    collections::HashMap,
    sync::{atomic::Ordering, Arc},
    thread,
    time::{Duration, Instant},
};

use tauri::{AppHandle, Emitter, Runtime};

use crate::{
    app_db,
    models::{
        DesktopSettings, StatsConnectionDetails, StatsProfileTotal, StatsQueueComposition,
        StatsSamplePayload, StatsSessionPoolHealth, StatsSummaryPayload, StatsWorkerHealth,
        SystemStatsPayload,
    },
    state::AppState,
};

/// What one server got or gave in one direction: the finished files, and of those under way the bytes so far.
struct Moved {
    profile_id: Option<String>,
    direction: String,
    files: u64,
    bytes: u64,
    last: i64,
    /// Those since the app started.
    now_files: u64,
    now_bytes: u64,
}

#[derive(Default)]
struct ProfileAccumulator {
    profile_id: Option<String>,
    profile_name: String,
    host: Option<String>,
    upload_bytes: u64,
    download_bytes: u64,
    relay_bytes: u64,
    files_transferred: u64,
    failed_transfers: u64,
    last_activity: Option<i64>,
}

#[derive(Default)]
struct SystemStatsCache {
    last_refresh: Option<Instant>,
    payload: Option<SystemStatsPayload>,
    /// When there was nothing to transfer last (ms); 0: not since the app started.
    idle_at: i64,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn is_active_delete_status(status: &str) -> bool {
    !matches!(status, "completed" | "completed_with_errors" | "failed" | "cancelled")
}

/// One `System` for the whole run: CPU use is then measured since the last call. A new one per call (`new_all`) listed
/// every process of the PC each time and measured only the moment it took to do that.
static SYSTEM: std::sync::LazyLock<std::sync::Mutex<(sysinfo::System, Option<Instant>)>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new((sysinfo::System::new(), None)));

pub fn system_snapshot() -> SystemStatsPayload {
    use sysinfo::{Cpu, MINIMUM_CPU_UPDATE_INTERVAL};

    let mut guard = SYSTEM.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (system, last) = &mut *guard;
    if last.is_none() {
        system.refresh_cpu_usage();
        std::thread::sleep(MINIMUM_CPU_UPDATE_INTERVAL);
    }
    if last.is_none_or(|at| at.elapsed() >= MINIMUM_CPU_UPDATE_INTERVAL) {
        system.refresh_cpu_usage();
        *last = Some(Instant::now());
    }
    system.refresh_memory();

    let cpu = {
        let cpus = system.cpus();
        if cpus.is_empty() {
            None
        } else {
            let sum: f32 = cpus.iter().map(|cpu: &Cpu| cpu.cpu_usage()).sum();
            Some(sum / cpus.len() as f32)
        }
    };

    SystemStatsPayload {
        cpu_percent: cpu,
        used_memory_bytes: Some(system.used_memory()),
        total_memory_bytes: Some(system.total_memory()),
    }
}

fn maybe_system_snapshot(enabled: bool, cache: &mut SystemStatsCache) -> Option<SystemStatsPayload> {
    if !enabled {
        cache.payload = None;
        cache.last_refresh = None;
        return None;
    }

    let should_refresh = cache
        .last_refresh
        .map(|stamp| stamp.elapsed() >= Duration::from_secs(5))
        .unwrap_or(true);
    if should_refresh {
        cache.payload = Some(system_snapshot());
        cache.last_refresh = Some(Instant::now());
    }
    cache.payload.clone()
}

/// "Prevent system sleep while transfers are active": on only while the setting is on and work is queued or running.
fn keep_awake_wanted(desktop: &DesktopSettings, has_active: bool) -> bool {
    desktop.prevent_system_sleep_during_transfer && has_active
}

/// Jobs of this run only: one the app was closed or crashed in never gets a last status.
pub(crate) fn count_active_delete_jobs(db_path: &std::path::Path, since: i64) -> u64 {
    let Ok(conn) = app_db::open(db_path) else {
        return 0;
    };
    conn.query_row(
        "SELECT COUNT(*) FROM delete_jobs
         WHERE status NOT IN ('completed', 'completed_with_errors', 'failed', 'cancelled') AND started_at >= ?1",
        [since],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value.max(0) as u64)
    .unwrap_or(0)
}

/// Bytes that finished since the work began. The rows still in the queue alone gave a long batch 0 % until its last files.
fn finished_in_this_batch(state: &AppState, cache: &mut SystemStatsCache, has_work: bool) -> u64 {
    if !has_work {
        cache.idle_at = now_ms();
        return 0;
    }
    app_db::finished_bytes_since(&state.db_path, cache.idle_at.max(state.started_at))
}

fn sample_from_state<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    cache: &mut SystemStatsCache,
) -> StatsSamplePayload {
    let mut upload_speed = 0u64;
    let mut download_speed = 0u64;
    let mut relay_speed = 0u64;
    let mut active_transfers = 0u64;
    let mut queued_transfers = 0u64;
    let mut failed_transfers = 0u64;
    let mut paused_transfers = 0u64;
    let mut total_active_bytes = 0u64;
    let mut done_active_bytes = 0u64;
    let mut servers = std::collections::BTreeMap::<String, (u64, u64)>::new();

    for group in app_db::unfinished_transfer_totals(&state.db_path).unwrap_or_default() {
        match group.status.as_str() {
            "permanently_failed" => {
                failed_transfers += group.count;
                continue;
            }
            "queued" => queued_transfers += group.count,
            "paused" => paused_transfers += group.count,
            _ => {
                active_transfers += group.count;
                match group.direction.as_str() {
                    "up" => {
                        upload_speed += group.speed;
                        servers.entry(group.profile_id).or_default().0 += group.speed;
                    }
                    "remote_relay" => relay_speed += group.speed,
                    _ => {
                        download_speed += group.speed;
                        servers.entry(group.profile_id).or_default().1 += group.speed;
                    }
                }
            }
        }
        total_active_bytes += group.size;
        done_active_bytes += group.done;
    }

    let has_active = active_transfers > 0 || queued_transfers > 0;
    let has_error = failed_transfers > 0 && !has_active;
    let has_paused = paused_transfers > 0 && !has_active;
    let desktop = app_db::get_desktop_settings(&state.db_path).unwrap_or_else(|_| DesktopSettings::app_defaults());
    let finished_bytes = finished_in_this_batch(state, cache, has_active || has_paused);
    crate::desktop_shell::update_taskbar_progress(
        app,
        desktop.taskbar_progress_enabled,
        done_active_bytes + finished_bytes,
        total_active_bytes + finished_bytes,
        has_active || has_paused || has_error,
        has_error,
        has_paused,
    );
    // Runs on the sampler thread every 1-2.5 s, which owns the keep-awake request.
    crate::desktop_shell::set_keep_awake(keep_awake_wanted(&desktop, has_active));

    let system = maybe_system_snapshot(desktop.system_stats_enabled, cache);
    StatsSamplePayload {
        timestamp: now_ms(),
        upload_speed,
        download_speed,
        relay_speed,
        active_transfers,
        queued_transfers,
        failed_transfers,
        active_delete_jobs: count_active_delete_jobs(&state.db_path, state.started_at),
        cpu_percent: system.as_ref().and_then(|payload| payload.cpu_percent),
        used_memory_bytes: system.as_ref().and_then(|payload| payload.used_memory_bytes),
        total_memory_bytes: system.as_ref().and_then(|payload| payload.total_memory_bytes),
        servers,
    }
}

pub fn start_sampler<R: Runtime + 'static>(app: &AppHandle<R>, state: Arc<AppState>) {
    let app = app.clone();
    thread::spawn(move || {
        let mut system_cache = SystemStatsCache::default();
        while !state.is_quitting.load(Ordering::SeqCst) {
            let active_count = state.active_transfer_count.load(Ordering::Relaxed);
            let sample = sample_from_state(&app, &state, &mut system_cache);
            let _ = app.emit("stats:sample", sample);

            // Adaptive sampling: 1s during active transfers/ops, 2.5s when completely idle
            let sleep_dur = if active_count > 0 {
                Duration::from_secs(1)
            } else {
                Duration::from_millis(2500)
            };
            thread::sleep(sleep_dur);
        }
    });
}


fn queue_composition(db_path: &std::path::Path, since: i64) -> StatsQueueComposition {
    let mut queue = StatsQueueComposition::default();
    for (status, count) in app_db::transfer_status_counts(db_path).unwrap_or_default() {
        match status.as_str() {
            "queued" => queue.queued += count,
            "connecting" => queue.connecting += count,
            "running" => queue.running += count,
            "retry_wait" => queue.retry_wait += count,
            "finalizing" => queue.finalizing += count,
            "paused" => queue.paused += count,
            "permanently_failed" => queue.failed += count,
            "completed" | "skipped" => queue.completed += count,
            "cancelled" => queue.cancelled += count,
            _ => {}
        }
    }

    if let Ok(conn) = app_db::open(db_path) {
        if let Ok(mut stmt) = conn.prepare("SELECT status, COUNT(*) FROM delete_jobs WHERE completed_at IS NOT NULL OR started_at >= ?1 GROUP BY status") {
            if let Ok(rows) = stmt.query_map([since], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))) {
                for row in rows.flatten() {
                    let (status, count) = row;
                    if is_active_delete_status(&status) {
                        queue.delete_active = queue.delete_active.saturating_add(count.max(0) as u64);
                    } else if matches!(status.as_str(), "failed" | "completed_with_errors") {
                        queue.delete_failed = queue.delete_failed.saturating_add(count.max(0) as u64);
                    }
                }
            }
        }
    }

    queue
}

/// The row of a folder being read: its files have rows of their own and are what counts.
const LAZY_KINDS: [&str; 2] = ["folder_upload_lazy", "folder_download_lazy"];

fn profile_key(profile_id: &Option<String>) -> String {
    profile_id.clone().unwrap_or_else(|| "unknown".to_string())
}

/// Failed transfers by server. The rows of the queue count, and what the history knows of rows the queue no longer
/// holds; one that completed on a later try is not a failure.
fn failures(db_path: &std::path::Path) -> HashMap<Option<String>, u64> {
    let mut failed = HashMap::new();
    for sql in [
        "SELECT profile_id, COUNT(*) FROM transfer_queue WHERE status = 'permanently_failed' GROUP BY profile_id",
        "SELECT profile_id, COUNT(*) FROM (SELECT profile_id, substr(id, instr(id, ':') + 1) AS transfer_id FROM history WHERE action = 'transfer_failed')
         WHERE NOT EXISTS (SELECT 1 FROM transfer_queue row WHERE row.id = transfer_id)
           AND NOT EXISTS (SELECT 1 FROM history done WHERE done.id = 'transfer_completed:' || transfer_id)
         GROUP BY profile_id",
    ] {
        for (profile_id, count) in app_db::query_rows(db_path, sql, |row| Ok((row.get(0)?, row.get::<_, i64>(1)?.max(0) as u64))).unwrap_or_default() {
            *failed.entry(profile_id).or_insert(0) += count;
        }
    }
    failed
}

/// Adds the queue up inside the database: it can hold hundreds of thousands of rows, and this runs while files move.
/// The queue wins over the history, whose entries keep the size of the first time only.
fn moved(db_path: &std::path::Path, since: i64) -> Vec<Moved> {
    let lazy = LAZY_KINDS.map(|kind| format!("'{kind}'")).join(", ");
    let group = |row: &rusqlite::Row<'_>| {
        let number = |i: usize| row.get::<_, f64>(i).map(|n| n.max(0.0) as u64);
        Ok(Moved { profile_id: row.get(0)?, direction: row.get(1)?, files: number(2)?, bytes: number(3)?, last: row.get(4)?, now_files: number(5)?, now_bytes: number(6)? })
    };
    let sums = format!("TOTAL(whole), TOTAL(MAX(size, 0)), MAX(at), TOTAL(whole * (at >= {since})), TOTAL(MAX(size, 0) * (at >= {since}))");
    // In one statement, or a file that ends between two of them counts twice or not at all.
    let queue = format!(
        "SELECT profile_id, direction, {sums}
         FROM (SELECT profile_id, direction, 1 AS whole, size, COALESCE(completed_at, MAX(updated_at, started_at)) AS at, batch_kind FROM transfer_queue
               WHERE status = 'completed'
               UNION ALL
               SELECT profile_id, direction, 0, done, CASE WHEN status IN ('queued', 'paused') THEN started_at ELSE updated_at END, batch_kind FROM transfer_queue
               WHERE status IN ('queued', 'connecting', 'running', 'retry_wait', 'finalizing', 'paused') AND done > 0)
         WHERE COALESCE(batch_kind, '') NOT IN ({lazy})
         GROUP BY profile_id, direction"
    );
    // One transfer can have two entries: "transfer_completed:<id>" and, from old versions, "transfer:<id>".
    let history = format!(
        "SELECT profile_id, direction, {sums}
         FROM (SELECT profile_id, 1 AS whole, COALESCE(subject ->> '$.direction', 'down') AS direction, COALESCE(subject ->> '$.size', 0) AS size, MAX(created_at) AS at,
                      substr(id, instr(id, ':') + 1) AS transfer_id
               FROM history WHERE action = 'transfer_completed' AND json_valid(subject) AND COALESCE(subject ->> '$.batch_kind', '') NOT IN ({lazy})
               GROUP BY transfer_id)
         WHERE NOT EXISTS (SELECT 1 FROM transfer_queue row WHERE row.id = transfer_id AND row.status = 'completed')
         GROUP BY profile_id, direction"
    );
    [queue, history].iter().flat_map(|sql| app_db::query_rows(db_path, sql, group).unwrap_or_default()).collect()
}

fn profile_totals(
    db_path: &std::path::Path,
    session_started_at: i64,
) -> (Vec<StatsProfileTotal>, u64, u64, u64, u64) {
    let mut profile_names: HashMap<String, (String, Option<String>)> = HashMap::new();
    for profile in app_db::list_profiles(db_path).unwrap_or_default() {
        profile_names.insert(profile.id, (profile.name, Some(profile.host)));
    }

    let mut totals: HashMap<String, ProfileAccumulator> = HashMap::new();
    let of = |profile_id: &Option<String>| {
        let key = profile_key(profile_id);
        let (name, host) = profile_names.get(&key).cloned().unwrap_or_else(|| (profile_id.clone().unwrap_or_else(|| "Unknown profile".into()), None));
        (key, ProfileAccumulator { profile_id: profile_id.clone(), profile_name: name, host, ..Default::default() })
    };
    let (mut session_upload, mut session_download, mut session_relay, mut session_files) = (0u64, 0u64, 0u64, 0u64);

    for group in moved(db_path, session_started_at) {
        let (key, new) = of(&group.profile_id);
        let acc = totals.entry(key).or_insert(new);
        let (all, session) = match group.direction.as_str() {
            "up" => (&mut acc.upload_bytes, &mut session_upload),
            "remote_relay" => (&mut acc.relay_bytes, &mut session_relay),
            _ => (&mut acc.download_bytes, &mut session_download),
        };
        *all += group.bytes;
        *session += group.now_bytes;
        session_files += group.now_files;
        acc.files_transferred += group.files;
        acc.last_activity = acc.last_activity.max(Some(group.last));
    }
    for (profile_id, count) in failures(db_path) {
        let (key, new) = of(&profile_id);
        totals.entry(key).or_insert(new).failed_transfers += count;
    }

    let mut rows = totals
        .into_values()
        .map(|acc| StatsProfileTotal {
            profile_id: acc.profile_id,
            profile_name: acc.profile_name,
            host: acc.host,
            upload_bytes: acc.upload_bytes,
            download_bytes: acc.download_bytes,
            relay_bytes: acc.relay_bytes,
            files_transferred: acc.files_transferred,
            failed_transfers: acc.failed_transfers,
            last_activity: acc.last_activity,
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        right
            .last_activity
            .unwrap_or(0)
            .cmp(&left.last_activity.unwrap_or(0))
            .then_with(|| left.profile_name.cmp(&right.profile_name))
    });

    (rows, session_upload, session_download, session_relay, session_files)
}

fn connection_details(state: &AppState) -> StatsConnectionDetails {
    let Some(active_id) = state
        .active_session_id
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
    else {
        return StatsConnectionDetails::default();
    };

    let Some(session) = state
        .sessions
        .lock()
        .ok()
        .and_then(|sessions| sessions.get(&active_id).cloned())
    else {
        return StatsConnectionDetails::default();
    };

    let Ok(managed) = session.lock() else {
        return StatsConnectionDetails::default();
    };

    StatsConnectionDetails {
        connected: true,
        profile_id: Some(managed.profile.id.clone()),
        host: Some(managed.profile.host.clone()),
        port: Some(managed.profile.port),
        username: Some(managed.profile.username.clone()),
        auth_method: Some(managed.profile.auth_kind.clone()),
        cipher: None,
        allow_remote_exec: Some(managed.profile.allow_remote_exec),
        session_id: Some(managed.session_id.clone()),
    }
}

fn worker_health(state: &AppState) -> StatsWorkerHealth {
    let mut pools = Vec::new();
    let mut total_sessions = 0u64;
    let mut idle_sessions = 0u64;
    let mut target_sessions = 0u64;

    if let Ok(pool_map) = state.session_pools.lock() {
        for pool in pool_map.values() {
            if let Ok(pool_state) = pool.state.lock() {
                total_sessions = total_sessions.saturating_add(pool_state.total as u64);
                idle_sessions = idle_sessions.saturating_add(pool_state.idle.len() as u64);
                target_sessions = target_sessions.saturating_add(pool.target_size as u64);
                pools.push(StatsSessionPoolHealth {
                    profile_id: pool.profile.id.clone(),
                    profile_name: pool.profile.name.clone(),
                    target_sessions: pool.target_size as u64,
                    total_sessions: pool_state.total as u64,
                    idle_sessions: pool_state.idle.len() as u64,
                    russh_handles: pool_state.russh_handles.len() as u64,
                });
            }
        }
    }

    let (autotune_parallel_limit, autotune_session_pool_size) = state
        .transfer_autotune
        .lock()
        .map(|value| (value.current_parallel_limit as u64, value.current_session_pool_size as u64))
        .unwrap_or((0, 0));

    StatsWorkerHealth {
        active_transfer_count: state.active_transfer_count.load(Ordering::SeqCst) as u64,
        pool_count: pools.len() as u64,
        total_sessions,
        idle_sessions,
        target_sessions,
        autotune_parallel_limit,
        autotune_session_pool_size,
        pools,
        russh_success_count: state.russh_success_count.load(Ordering::SeqCst) as u64,
        russh_fallback_count: state.russh_fallback_count.load(Ordering::SeqCst) as u64,
    }
}

pub fn summary(state: &AppState) -> Result<StatsSummaryPayload, String> {
    let generated_at = now_ms();
    let settings = app_db::get_desktop_settings(&state.db_path).unwrap_or_default();
    let queue = queue_composition(&state.db_path, state.started_at);
    let (profiles, session_upload, session_download, session_relay, session_files) =
        profile_totals(&state.db_path, state.started_at);
    let system = if settings.system_stats_enabled {
        Some(system_snapshot())
    } else {
        None
    };

    Ok(StatsSummaryPayload {
        generated_at,
        session_started_at: state.started_at,
        session_duration_ms: generated_at.saturating_sub(state.started_at),
        session_upload_bytes: session_upload,
        session_download_bytes: session_download,
        session_relay_bytes: session_relay,
        session_files_transferred: session_files,
        queue,
        profiles,
        connection: connection_details(state),
        worker_health: worker_health(state),
        system_stats_enabled: settings.system_stats_enabled,
        system,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_snapshot_does_not_list_every_process() {
        for _ in 0..2 {
            let cpu = system_snapshot().cpu_percent.unwrap();
            assert!((0.0..=100.0).contains(&cpu), "{cpu}");
        }
        assert!(SYSTEM.lock().unwrap().0.processes().is_empty());
    }

    /// Lead 6: the numbers came from the 200 newest rows.
    #[test]
    fn statistics_count_every_row_of_a_long_queue() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("stats.sqlite"));
        let rows: Vec<_> = [("queued", 300), ("permanently_failed", 250), ("completed", 260), ("running", 3)]
            .into_iter()
            .flat_map(|(status, n)| (0..n).map(move |i| (status, i)))
            .map(|(status, i)| {
                let mut item = crate::transfer::queue::queue_item(
                    format!("{status}-{i}"), "p1".into(), "a.bin".into(), "up", None, "/a.bin".into(),
                    None, None, None, None, None, None, 10, 4, status,
                );
                item.speed = if status == "running" { 7 } else { 0 };
                item.done = if status == "completed" { 10 } else { 4 };
                item
            })
            .collect();
        app_db::upsert_transfers_batch(&state.db_path, "p1", &rows).unwrap();
        let mut other = rows.last().unwrap().clone();
        (other.id, other.direction, other.speed) = ("other".into(), "down".into(), 5);
        app_db::upsert_transfer(&state.db_path, "p2", &other, None, None).unwrap();

        let app = tauri::test::mock_app();
        let sample = sample_from_state(app.handle(), &state, &mut SystemStatsCache::default());
        assert_eq!((sample.queued_transfers, sample.failed_transfers, sample.active_transfers), (300, 250, 4));
        assert_eq!((sample.upload_speed, sample.download_speed), (21, 5));
        assert_eq!(sample.servers, [("p1".to_string(), (21, 0)), ("p2".to_string(), (0, 5))].into());

        let summary = summary(&state).unwrap();
        assert_eq!((summary.queue.queued, summary.queue.failed, summary.queue.completed, summary.queue.running), (300, 250, 260, 4));
        // What has moved of the files under way counts at once: a film of 4 GB showed 0 bytes for its twenty minutes.
        assert_eq!((summary.session_files_transferred, summary.session_upload_bytes, summary.session_download_bytes), (260, 2_600 + 303 * 4, 4));
        let first = summary.profiles.iter().find(|row| row.profile_id.as_deref() == Some("p1")).unwrap();
        assert_eq!((first.files_transferred, first.upload_bytes, first.failed_transfers), (260, 2_600 + 303 * 4, 250));
    }

    #[test]
    fn a_folder_and_its_files_count_once() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("stats.sqlite"));
        for (id, kind, size) in [("folder", "folder_upload_lazy", 30), ("a", "folder_upload", 10), ("b", "folder_upload", 20)] {
            let item = crate::transfer::queue::queue_item(
                id.into(), "p1".into(), id.into(), "up", None, "/x".into(),
                None, None, Some("batch".into()), None, Some(kind.into()), None, size, 0, "completed",
            );
            app_db::upsert_transfer(&state.db_path, "p1", &item, None, None).unwrap();
        }
        let count = || {
            let summary = summary(&state).unwrap();
            (summary.session_files_transferred, summary.session_upload_bytes, summary.profiles[0].files_transferred)
        };
        assert_eq!(count(), (2, 30, 2));
        assert_eq!(finished_in_this_batch(&state, &mut SystemStatsCache::default(), true), 30);
        app_db::open(&state.db_path).unwrap().execute("DELETE FROM transfer_queue", []).unwrap();
        assert_eq!(count(), (2, 30, 2), "from the history");
    }

    #[test]
    fn the_progress_of_a_batch_includes_its_finished_files() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("stats.sqlite"));
        let save = |id: &str, status: &str| {
            let item = crate::transfer::queue::queue_item(
                id.into(), "p1".into(), "a.bin".into(), "up", None, "/a.bin".into(),
                None, None, None, None, None, None, 10, 4, status,
            );
            app_db::upsert_transfer(&state.db_path, "p1", &item, None, None).unwrap();
        };
        let mut cache = SystemStatsCache::default();
        save("before", "completed");
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(finished_in_this_batch(&state, &mut cache, false), 0);
        save("one", "completed");
        save("same", "skipped");
        save("three", "running");
        assert_eq!(finished_in_this_batch(&state, &mut cache, true), 20);
        std::thread::sleep(Duration::from_millis(20));
        finished_in_this_batch(&state, &mut cache, false);
        assert_eq!(finished_in_this_batch(&state, &mut cache, true), 0, "the next batch starts at 0");
    }

    #[test]
    fn a_failed_transfer_is_counted_once() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("stats.sqlite"));
        let save = |id: &str, status: &str| {
            let item = crate::transfer::queue::queue_item(
                id.into(), "p1".into(), "a.bin".into(), "up", None, "/a.bin".into(),
                None, None, None, None, None, None, 10, 4, status,
            );
            app_db::upsert_transfer(&state.db_path, "p1", &item, None, None).unwrap();
        };
        save("failed", "permanently_failed");
        save("later-fine", "permanently_failed");
        save("later-fine", "completed");
        save("cleared", "permanently_failed");
        save("cleared-fine", "completed");
        app_db::open(&state.db_path).unwrap().execute("DELETE FROM transfer_queue WHERE id LIKE 'cleared%'", []).unwrap();

        let summary = summary(&state).unwrap();
        assert_eq!((summary.profiles[0].files_transferred, summary.profiles[0].failed_transfers), (2, 2));
    }

    #[test]
    fn keep_awake_is_wanted_only_with_the_setting_on_and_work_active() {
        let on = DesktopSettings { prevent_system_sleep_during_transfer: true, ..Default::default() };
        let off = DesktopSettings { prevent_system_sleep_during_transfer: false, ..Default::default() };
        assert!(keep_awake_wanted(&on, true));
        assert!(!keep_awake_wanted(&on, false));
        assert!(!keep_awake_wanted(&off, true));
        assert!(!keep_awake_wanted(&off, false));
    }

    #[test]
    fn system_stats_off_takes_no_snapshot_and_on_takes_one() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("stats.sqlite"));
        let mut cache = SystemStatsCache::default();
        let set = |enabled: bool| {
            let settings = DesktopSettings { system_stats_enabled: enabled, ..DesktopSettings::app_defaults() };
            app_db::set_desktop_settings(&state.db_path, &settings).unwrap();
        };
        let wanted = || app_db::get_desktop_settings(&state.db_path).unwrap().system_stats_enabled;

        set(true);
        assert!(maybe_system_snapshot(wanted(), &mut cache).is_some(), "on: a snapshot is taken");
        assert!(cache.last_refresh.is_some());

        set(false);
        assert!(maybe_system_snapshot(wanted(), &mut cache).is_none(), "off: no snapshot");
        assert!(cache.payload.is_none() && cache.last_refresh.is_none(), "off: the cached snapshot is dropped");
    }
}
