use std::{
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use crate::{
    app_db,
    ssh,
    state::AppState,
    transfer::types::*,
};

/// The speed a transfer shows: the average since four seconds ago. Answers come in bursts, and half a second of them
/// showed 0 and 36 MB/s in turn on a line that carried 12 all the time.
pub(crate) struct Speed {
    marks: std::collections::VecDeque<(Instant, u64)>,
    moving: bool,
    shown: u64,
}

impl Speed {
    const SPAN: Duration = Duration::from_secs(4);
    const STEP: Duration = Duration::from_millis(250);

    pub(crate) fn from(done: u64) -> Self {
        Speed { marks: [(Instant::now(), done)].into(), moving: false, shown: 0 }
    }

    pub(crate) fn now(&mut self, done: u64) -> u64 {
        self.at(done, Instant::now())
    }

    fn at(&mut self, done: u64, now: Instant) -> u64 {
        // The first bytes start the clock: signing in is no part of the speed.
        if !self.moving {
            if done > self.marks[0].1 {
                (self.marks[0], self.moving) = ((now, done), true);
            }
            return 0;
        }
        if now.duration_since(self.marks[self.marks.len() - 1].0) >= Self::STEP {
            self.marks.push_back((now, done));
            while self.marks.len() > 2 && now.duration_since(self.marks[1].0) >= Self::SPAN {
                self.marks.pop_front();
            }
            let (since, before) = self.marks[0];
            self.shown = (done.saturating_sub(before) as f64 / now.duration_since(since).as_secs_f64()) as u64;
        }
        self.shown
    }
}

/// Start value for an engine's `last_emit_at`: far enough back that the first chunk emits at once.
pub(crate) fn progress_clock_start() -> Instant {
    let now = Instant::now();
    now.checked_sub(PROGRESS_FLUSH_INTERVAL).unwrap_or(now)
}

/// `last_emit_at` must be the time of the last *emit* (not the last DB persist), so a transfer emits at most
/// once per `PROGRESS_EMIT_MIN_INTERVAL` (10 Hz) plus the final frame.
pub(crate) fn should_emit_progress(
    last_emit_at: Instant,
    last_emit_done: u64,
    current_done: u64,
    total_size: u64,
) -> bool {
    if current_done >= total_size {
        return true;
    }
    let since_emit = last_emit_at.elapsed();
    if since_emit < PROGRESS_EMIT_MIN_INTERVAL {
        return false;
    }
    if since_emit >= PROGRESS_FLUSH_INTERVAL {
        return true;
    }
    let delta_bytes = current_done.saturating_sub(last_emit_done);
    if delta_bytes >= PROGRESS_EMIT_MIN_BYTES {
        return true;
    }
    if total_size > 0 {
        let delta_percent = (delta_bytes as f64) / (total_size as f64);
        if delta_percent >= PROGRESS_EMIT_MIN_PERCENT {
            return true;
        }
    }
    false
}

/// Whether to *persist* progress to SQLite. Time-throttled only and capped well
/// below the UI emit cadence, so the DB lock is touched at most ~1×/sec per
/// transfer regardless of throughput. `should_emit_progress` (above) separately
/// gates the (cheap, batched) UI stream.
pub(crate) fn should_persist_progress(last_persist_at: Instant, current_done: u64, total_size: u64) -> bool {
    if current_done >= total_size {
        return true;
    }
    last_persist_at.elapsed() >= PROGRESS_PERSIST_INTERVAL
}

pub(crate) fn transfer_limits_for_settings(
    settings: &crate::models::TransferSettings,
) -> (Option<u64>, Option<u64>) {
    let upload = settings
        .upload_bandwidth_limit_kbps
        .filter(|value| *value > 0)
        .map(|value| value as u64);
    let download = settings
        .download_bandwidth_limit_kbps
        .filter(|value| *value > 0)
        .map(|value| value as u64);
    (upload, download)
}

pub(crate) fn apply_bandwidth_limit(
    limit_kbps: Option<u64>,
    available_tokens: &mut u64,
    last_refill_at: &mut Instant,
    just_processed_bytes: usize,
) -> Option<Duration> {
    let limit_kbps = limit_kbps?;
    let limit_bps = limit_kbps.saturating_mul(1024);
    if limit_bps == 0 {
        return None;
    }

    // Burst capacity: smooth 250ms token bucket or at least 64KB, max 1MB
    let burst_capacity = (limit_bps / 4).clamp(64 * 1024, 1024 * 1024);

    // last_refill_at is a virtual clock: after a deficit it moves past the sleep the caller is about to take, so
    // that sleep is not credited back as tokens (which let transfers run at about twice the limit).
    let now = Instant::now();
    if *last_refill_at <= now {
        let elapsed_secs = (now - *last_refill_at).as_secs_f64();
        *last_refill_at = now;
        let replenished = (elapsed_secs * limit_bps as f64) as u64;
        *available_tokens = available_tokens.saturating_add(replenished).min(burst_capacity);
    }

    let needed = just_processed_bytes as u64;
    if *available_tokens >= needed {
        *available_tokens -= needed;
        None
    } else {
        let deficit = needed - *available_tokens;
        *available_tokens = 0;
        // Queue behind any sleep another caller sharing this window already owes.
        *last_refill_at += Duration::from_secs_f64((deficit as f64) / (limit_bps as f64));
        Some(*last_refill_at - now).filter(|wait| !wait.is_zero())
    }
}

/// Applies shared bandwidth rate limiting across concurrent transfer threads.
///
/// INVARIANT: The `shared_window` mutex lock is explicitly acquired ONLY to read and update
/// token bucket state and is IMMEDIATELY dropped before the wait.
/// This ensures concurrent transfers running under the limiter do not serialize on each other's sleep.
pub fn apply_shared_bandwidth_limit(
    limit_kbps: Option<u64>,
    shared_window: &Arc<Mutex<(Instant, u64)>>,
    just_processed_bytes: usize,
) {
    if let Some(dur) = shared_limit_wait(limit_kbps, shared_window, just_processed_bytes) {
        let until = Instant::now() + dur;
        while let Some(step) = throttle_step(until) {
            thread::sleep(step);
        }
    }
}

/// The wait of a speed limit for async code (on the transfer's own thread, as the engines run).
pub(crate) async fn throttle(wait: Duration) {
    let until = Instant::now() + wait;
    while let Some(step) = throttle_step(until) {
        tokio::time::sleep(step).await;
    }
}

/// Many transfers under a low limit wait a minute for their turn. In steps, so the stall watchdog does not take that for
/// a dead connection, and pause or cancel ends it.
fn throttle_step(until: Instant) -> Option<Duration> {
    let goes_on = super::stall_watchdog::throttled();
    let left = until.saturating_duration_since(Instant::now());
    (goes_on && !left.is_zero()).then(|| left.min(Duration::from_millis(250)))
}

pub(super) fn shared_limit_wait(limit_kbps: Option<u64>, shared_window: &Arc<Mutex<(Instant, u64)>>, bytes: usize) -> Option<Duration> {
    limit_kbps.filter(|kbps| *kbps > 0)?;
    let mut guard = shared_window.lock().ok()?;
    let (started_at, tokens) = &mut *guard;
    apply_bandwidth_limit(limit_kbps, tokens, started_at, bytes)
}

/// A copy between servers comes down to this PC and goes up again, so it counts against both limits, together with
/// every other transfer (each copy used to get the whole limit for itself).
pub(crate) fn apply_copy_bandwidth_limit(state: &AppState, (upload_kbps, download_kbps): (Option<u64>, Option<u64>), bytes: usize) {
    apply_shared_bandwidth_limit(download_kbps, &state.global_download_limiter, bytes);
    apply_shared_bandwidth_limit(upload_kbps, &state.global_upload_limiter, bytes);
}

/// `apply_copy_bandwidth_limit` for async code: how long to wait. Both limits run at the same time.
pub(crate) fn copy_bandwidth_wait(state: &AppState, (upload_kbps, download_kbps): (Option<u64>, Option<u64>), bytes: usize) -> Option<Duration> {
    let down = shared_limit_wait(download_kbps, &state.global_download_limiter, bytes);
    let up = shared_limit_wait(upload_kbps, &state.global_upload_limiter, bytes);
    down.max(up)
}

pub(crate) fn autotune_tiers(max_parallel: usize, max_pool: usize) -> Vec<(usize, usize)> {
    let candidates = [
        (16usize, 8usize),
        (24, 12),
        (32, 16),
        (48, 24),
        (64, 32),
        (96, 48),
        (128, 64),
    ];
    let mut tiers = candidates
        .into_iter()
        .filter(|(parallel, pool)| *parallel <= max_parallel && *pool <= max_pool)
        .collect::<Vec<_>>();
    let target = (max_parallel.max(1), max_pool.max(1));
    if tiers.last().copied() != Some(target) {
        tiers.push(target);
    }
    tiers
}

pub(crate) fn autotuned_limits(state: &Arc<AppState>) -> (usize, usize) {
    let defaults = default_settings_snapshot(state.as_ref());
    let ceiling_parallel = defaults.max_parallel_files.unwrap_or(24).clamp(1, 128) as usize;
    let ceiling_pool = defaults.session_pool_size.unwrap_or(12).clamp(1, 64) as usize;
    let tiers = autotune_tiers(ceiling_parallel, ceiling_pool);
    // This runs for every finished file; the figures count only when a sample is due.
    let due = state.transfer_autotune.lock().map_or(true, |guard| guard.last_sample_at.is_none_or(|at| at.elapsed() >= AUTOTUNE_SAMPLE_INTERVAL));
    let (current_bytes_per_sec, retry_pressure) =
        if due { app_db::active_transfer_metrics(&state.db_path).unwrap_or((0, 0)) } else { (0, 0) };
    let mut should_reset_pools = false;
    let mut guard = match state.transfer_autotune.lock() {
        Ok(guard) => guard,
        Err(_) => return (ceiling_parallel, ceiling_pool),
    };

    if guard.current_parallel_limit == 0 {
        guard.current_parallel_limit = ceiling_parallel;
    }
    if guard.current_session_pool_size == 0 {
        guard.current_session_pool_size = ceiling_pool;
    }

    let now = Instant::now();
    if let Some(last_sample_at) = guard.last_sample_at {
        if due && now.duration_since(last_sample_at) >= AUTOTUNE_SAMPLE_INTERVAL {
            let current_index = tiers
                .iter()
                .position(|tier| tier.0 == guard.current_parallel_limit && tier.1 == guard.current_session_pool_size)
                .unwrap_or(tiers.len() - 1);
            let retry_rising = retry_pressure > guard.last_retry_pressure && retry_pressure > 0;
            let improvement_ratio = if guard.last_bytes_per_sec == 0 {
                0.0
            } else {
                current_bytes_per_sec as f64 / guard.last_bytes_per_sec.max(1) as f64
            };

            let mut next_index = current_index;
            if retry_rising && current_index > 0 && guard.plateau_windows >= 1 {
                next_index = current_index.saturating_sub(1);
                guard.plateau_windows = 0;
            } else if retry_pressure == 0 && current_index + 1 < tiers.len() {
                // The trouble is over: back up one step at a time, or one bad minute would slow the app until a restart.
                next_index = current_index + 1;
                guard.plateau_windows = 0;
            } else if guard.last_bytes_per_sec > 0 && improvement_ratio < 1.05 {
                guard.plateau_windows = guard.plateau_windows.saturating_add(1);
            } else {
                guard.plateau_windows = 0;
            }

            if next_index != current_index {
                let (next_parallel, next_pool) = tiers[next_index];
                should_reset_pools = next_pool != guard.current_session_pool_size;
                guard.current_parallel_limit = next_parallel;
                guard.current_session_pool_size = next_pool;
            }

            guard.last_bytes_per_sec = current_bytes_per_sec;
            guard.last_retry_pressure = retry_pressure;
            guard.last_sample_at = Some(now);
        }
    } else {
        guard.current_parallel_limit = ceiling_parallel;
        guard.current_session_pool_size = ceiling_pool;
        guard.last_sample_at = Some(now);
        guard.last_bytes_per_sec = current_bytes_per_sec;
        guard.last_retry_pressure = retry_pressure;
    }

    let limits = (guard.current_parallel_limit.max(1), guard.current_session_pool_size.max(1));
    drop(guard);

    if should_reset_pools && state.active_transfer_count.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        ssh::clear_session_pools(state.as_ref());
    }

    limits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speed_shown_stays_calm_when_bytes_arrive_in_bursts() {
        // 12 MB a second, but answered in lumps every second and a half.
        let start = Instant::now();
        let mut speed = Speed::from(1000);
        let mut shown = Vec::new();
        for tick in 1..400u64 {
            let done = 1000 + (tick * 50 / 1500) * 18_000_000;
            shown.push(speed.at(done, start + Duration::from_millis(tick * 50)));
        }
        assert_eq!(shown[..29], [0; 29], "nothing yet");
        let (least, most) = shown[120..].iter().fold((u64::MAX, 0), |(least, most), s| (least.min(*s), most.max(*s)));
        assert!(least > 7_000_000 && most < 17_000_000, "{least} to {most}");
        // It stands: after the span the speed says so.
        let end = start + Duration::from_secs(30);
        let after: Vec<_> = (0..60).map(|n| speed.at(u64::MAX / 2, end + Duration::from_millis(n * 100))).collect();
        assert_eq!(after[59], 0);
    }
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Round 16 F5: a fast stream (64 KiB per ms, far above the 512 KiB rule) emits at most 10 times a second
    /// plus the final frame, and the first chunk emits at once.
    #[test]
    fn progress_emits_at_most_ten_per_second_plus_the_final_frame() {
        let total = 1_u64 << 40;
        let mut last_emit_at = progress_clock_start();
        let mut last_emit_done = 0_u64;
        let mut done = 0_u64;
        let mut emits = 0_u32;
        assert!(should_emit_progress(last_emit_at, 0, 64 * 1024, total), "first chunk emits at once");
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(600) {
            done += 64 * 1024;
            if should_emit_progress(last_emit_at, last_emit_done, done, total) {
                emits += 1;
                last_emit_done = done;
                last_emit_at = Instant::now();
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!((3..=7).contains(&emits), "{emits} emits in 600 ms");
        assert!(should_emit_progress(Instant::now(), done, total, total), "the final frame always goes");
    }

    #[test]
    fn test_bandwidth_limit_holds_the_configured_rate() {
        // 1 MiB at 1024 KiB/s: 256 KiB burst, then 768 KiB paced = 0.75 s. Crediting the sleeps back took ~0.4 s.
        let mut tokens = 0u64;
        let mut clock = Instant::now();
        let started = Instant::now();
        for _ in 0..16 {
            if let Some(wait) = apply_bandwidth_limit(Some(1024), &mut tokens, &mut clock, 64 * 1024) {
                thread::sleep(wait);
            }
        }
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(700), "1 MiB at 1 MiB/s took {elapsed:?}");
        assert!(elapsed < Duration::from_millis(1500), "limiter over-throttles: {elapsed:?}");
    }

    #[test]
    fn test_shared_bandwidth_limiter_does_not_hold_lock_while_sleeping() {
        // Set a limit of 100 KB/s (= 102,400 B/s).
        // Sending 10,240 bytes with empty window triggers deficit ~10,240 / 102,400 = 100ms sleep.
        let limit_kbps = Some(100);
        let shared_window = Arc::new(Mutex::new((Instant::now(), 0u64)));

        let shared_window_clone = Arc::clone(&shared_window);
        let thread1_started = Arc::new(AtomicBool::new(false));
        let thread1_started_clone = Arc::clone(&thread1_started);
        let thread1_done = Arc::new(AtomicBool::new(false));
        let thread1_done_clone = Arc::clone(&thread1_done);

        // Thread 1: Calls apply_shared_bandwidth_limit triggering sleep
        let t1 = thread::spawn(move || {
            thread1_started_clone.store(true, Ordering::SeqCst);
            apply_shared_bandwidth_limit(limit_kbps, &shared_window_clone, 10_240);
            thread1_done_clone.store(true, Ordering::SeqCst);
        });

        // Wait until thread 1 has started
        while !thread1_started.load(Ordering::SeqCst) {
            thread::yield_now();
        }
        // Small yield to let Thread 1 acquire lock, release it, and enter sleep
        thread::sleep(Duration::from_millis(15));

        // Thread 2: Try to acquire lock while Thread 1 is sleeping
        let lock_acquire_start = Instant::now();
        let guard_res = shared_window.try_lock();

        // If the lock was held across sleep (Finding 1.3 bug), try_lock would fail.
        // Since the lock is released before sleep, try_lock succeeds immediately!
        assert!(guard_res.is_ok(), "Thread 2 must acquire lock while Thread 1 is sleeping!");
        assert!(
            lock_acquire_start.elapsed() < Duration::from_millis(20),
            "Lock acquisition must be immediate and not blocked by thread sleeping"
        );

        // Verify Thread 1 is indeed still sleeping and has NOT finished yet
        assert!(
            !thread1_done.load(Ordering::SeqCst),
            "Thread 1 must still be sleeping when Thread 2 acquires lock"
        );

        drop(guard_res);
        t1.join().unwrap();
        assert!(thread1_done.load(Ordering::SeqCst));
    }

    #[test]
    fn test_concurrent_transfers_share_one_rate() {
        // Limit: 100 KB/s (= 102,400 B/s), shared. Two threads send 10,240 bytes each = 20,480 bytes, so together they
        // need ~200 ms. (The lock-not-held-while-sleeping invariant is the test above; timing cannot show it, because a
        // correct shared limit takes ~200 ms either way.) Before the virtual clock, the second thread was credited the
        // first one's sleep and both finished in ~100 ms, twice the limit.
        let limit_kbps = Some(100);
        let shared_window = Arc::new(Mutex::new((Instant::now(), 0u64)));

        let shared_1 = Arc::clone(&shared_window);
        let shared_2 = Arc::clone(&shared_window);

        let t0 = Instant::now();
        let h1 = thread::spawn(move || {
            apply_shared_bandwidth_limit(limit_kbps, &shared_1, 10_240);
        });
        let h2 = thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            apply_shared_bandwidth_limit(limit_kbps, &shared_2, 10_240);
        });

        h1.join().unwrap();
        h2.join().unwrap();
        let total_elapsed = t0.elapsed();

        assert!(
            total_elapsed >= Duration::from_millis(180),
            "two threads beat the shared limit: {total_elapsed:?}"
        );
        assert!(total_elapsed < Duration::from_millis(400), "shared limit over-throttles: {total_elapsed:?}");
    }

    /// The limit went down when transfers had to retry and never up again.
    #[test]
    fn the_parallel_limit_recovers_when_nothing_retries_any_more() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("recover.sqlite"));
        autotuned_limits(&state);
        {
            let mut tune = state.transfer_autotune.lock().unwrap();
            (tune.current_parallel_limit, tune.current_session_pool_size) = (16, 8);
        }
        for _ in 0..4 {
            let long_ago = Instant::now().checked_sub(AUTOTUNE_SAMPLE_INTERVAL);
            state.transfer_autotune.lock().unwrap().last_sample_at = long_ago;
            autotuned_limits(&state);
        }
        assert_eq!(autotuned_limits(&state), (24, 12));
    }

    #[test]
    fn max_parallel_files_is_the_autotune_ceiling() {
        for (setting, expected) in [(Some(3), 3), (None, 24)] {
            let dir = crate::test_dir::tempdir().unwrap();
            let state = crate::mcp::create_headless_app_state(dir.path().join("limits.sqlite"));
            state.default_transfer_settings.lock().unwrap().max_parallel_files = setting;
            assert_eq!(autotuned_limits(&state).0, expected, "max_parallel_files {setting:?}");
        }
    }
}
