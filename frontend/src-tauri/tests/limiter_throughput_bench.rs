use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

fn apply_bandwidth_limit(
    limit_kbps: Option<u64>,
    available_tokens: &mut u64,
    last_refill_at: &mut Instant,
    just_processed_bytes: usize,
) {
    let Some(kbps) = limit_kbps else {
        return;
    };
    if kbps == 0 {
        return;
    }
    let limit_bps = kbps.saturating_mul(1024);
    let now = Instant::now();
    let elapsed = now.saturating_duration_since(*last_refill_at);
    let elapsed_secs = elapsed.as_secs_f64();

    let burst_capacity = ((limit_bps / 4).max(64 * 1024)).min(1024 * 1024);

    let replenished = (elapsed_secs * (limit_bps as f64)) as u64;
    if replenished > 0 {
        *available_tokens = (*available_tokens + replenished).min(burst_capacity);
        *last_refill_at = now;
    }

    let needed = just_processed_bytes as u64;
    if *available_tokens >= needed {
        *available_tokens -= needed;
    } else {
        let deficit = needed - *available_tokens;
        *available_tokens = 0;
        let sleep_secs = (deficit as f64) / (limit_bps as f64);
        if sleep_secs > 0.0 {
            thread::sleep(Duration::from_secs_f64(sleep_secs));
            *last_refill_at = Instant::now();
        }
    }
}

fn apply_shared_bandwidth_limit(
    limit_kbps: Option<u64>,
    shared_window: &Arc<Mutex<(Instant, u64)>>,
    just_processed_bytes: usize,
) {
    let Some(kbps) = limit_kbps else {
        return;
    };
    if kbps == 0 {
        return;
    }
    if let Ok(mut guard) = shared_window.lock() {
        let (started_at, bytes_in_window) = &mut *guard;
        apply_bandwidth_limit(limit_kbps, bytes_in_window, started_at, just_processed_bytes);
    }
}

#[test]
fn test_unlimited_limiter_zero_lock_overhead_bench() {
    let thread_count = 8;
    let iterations_per_thread = 50_000;
    let chunk_size = 64 * 1024; // 64 KB per chunk -> 3.2 GB per thread -> 25.6 GB total

    let shared_limiter = Arc::new(Mutex::new((Instant::now(), 0u64)));
    let total_bytes = Arc::new(AtomicU64::new(0));

    // Measure raw baseline (no function call)
    let t0 = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..thread_count {
        handles.push(thread::spawn(move || {
            let mut sum = 0u64;
            for _ in 0..iterations_per_thread {
                sum += chunk_size as u64;
            }
            sum
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let baseline_duration = t0.elapsed();

    // Measure with apply_shared_bandwidth_limit(None, ...)
    let t1 = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..thread_count {
        let limiter = Arc::clone(&shared_limiter);
        let bytes_acc = Arc::clone(&total_bytes);
        handles.push(thread::spawn(move || {
            for _ in 0..iterations_per_thread {
                apply_shared_bandwidth_limit(None, &limiter, chunk_size);
                bytes_acc.fetch_add(chunk_size as u64, Ordering::Relaxed);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let unlimited_duration = t1.elapsed();

    println!(
        "\n[BENCHMARK] 8 Threads x 50,000 Chunks (25.6 GB synthetic throughput):\n  Baseline (tight loop): {:.2?}\n  Unlimited apply_shared_bandwidth_limit: {:.2?}\n  Time delta per call: {:.2} ns",
        baseline_duration,
        unlimited_duration,
        (unlimited_duration.as_nanos().saturating_sub(baseline_duration.as_nanos())) as f64 / (thread_count * iterations_per_thread) as f64
    );

    // Delta per call must be sub-microsecond (instant return before lock)
    let ns_per_call = (unlimited_duration.as_nanos().saturating_sub(baseline_duration.as_nanos())) as f64 / (thread_count * iterations_per_thread) as f64;
    assert!(ns_per_call < 500.0, "Unlimited mode must have zero lock overhead, took {:.2} ns per call", ns_per_call);
}

#[test]
fn test_throttled_shared_limiter_aggregate_accuracy() {
    let thread_count = 4;
    let target_limit_mbps = 20u64; // 20 MB/s = 20,480 KB/s
    let target_limit_kbps = target_limit_mbps * 1024;
    let chunk_size = 64 * 1024; // 64 KB
    let duration_to_run = Duration::from_millis(600);

    let shared_limiter = Arc::new(Mutex::new((Instant::now(), 0u64)));
    let total_bytes = Arc::new(AtomicU64::new(0));
    let stop_signal = Arc::new(AtomicBool::new(false));

    let t0 = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..thread_count {
        let limiter = Arc::clone(&shared_limiter);
        let bytes_acc = Arc::clone(&total_bytes);
        let stop = Arc::clone(&stop_signal);
        handles.push(thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                apply_shared_bandwidth_limit(Some(target_limit_kbps), &limiter, chunk_size);
                bytes_acc.fetch_add(chunk_size as u64, Ordering::Relaxed);
            }
        }));
    }

    thread::sleep(duration_to_run);
    stop_signal.store(true, Ordering::SeqCst);

    for h in handles {
        h.join().unwrap();
    }
    let actual_duration = t0.elapsed();
    let transferred = total_bytes.load(Ordering::SeqCst);
    let throughput_mbps = (transferred as f64 / (1024.0 * 1024.0)) / actual_duration.as_secs_f64();

    println!(
        "\n[BENCHMARK] 4 Concurrent Threads Clamped to {} MB/s Aggregate:\n  Transferred: {:.2} MB in {:.2?}\n  Actual Measured Aggregate Rate: {:.2} MB/s",
        target_limit_mbps,
        transferred as f64 / (1024.0 * 1024.0),
        actual_duration,
        throughput_mbps
    );

    // Aggregate rate must be within expected range of the target limit (20 MB/s), not scaling up 4x to 80 MB/s!
    assert!(
        throughput_mbps <= (target_limit_mbps as f64 * 1.25),
        "Throughput must be capped to aggregate {} MB/s, got {:.2} MB/s",
        target_limit_mbps,
        throughput_mbps
    );
}
