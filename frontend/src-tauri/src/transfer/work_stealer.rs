use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub const MIN_STEAL_SPLIT_BYTES: u64 = 4 * 1024 * 1024; // 4 MiB
pub const ALIGN_64K: u64 = 64 * 1024;

#[derive(Debug)]
pub struct WorkerLeaseState {
    pub worker_id: usize,
    pub current_start: AtomicU64,
    pub current_end: AtomicU64,
}

#[derive(Debug)]
pub struct StripeWorkStealer {
    pub leases: Vec<Arc<WorkerLeaseState>>,
}

impl StripeWorkStealer {
    pub fn new(num_workers: usize) -> Self {
        let mut leases = Vec::with_capacity(num_workers);
        for id in 0..num_workers {
            leases.push(Arc::new(WorkerLeaseState {
                worker_id: id,
                current_start: AtomicU64::new(0),
                current_end: AtomicU64::new(0),
            }));
        }
        Self { leases }
    }

    /// Initializes worker leases over a total range of `total_size`, splitting into
    /// `num_workers` contiguous 64 KiB-aligned slices.
    pub fn initialize_ranges(&self, total_size: u64) {
        let num = self.leases.len();
        if num == 0 || total_size == 0 {
            return;
        }
        let chunk = total_size / (num as u64);
        for (i, lease) in self.leases.iter().enumerate() {
            let start = (i as u64 * chunk) & !(ALIGN_64K - 1);
            let end = if i + 1 == num {
                total_size
            } else {
                ((i as u64 + 1) * chunk) & !(ALIGN_64K - 1)
            };
            lease.current_start.store(start, Ordering::SeqCst);
            lease.current_end.store(end, Ordering::SeqCst);
        }
    }

    /// Attempts to steal work from the worker with the largest active tail range >= MIN_STEAL_SPLIT_BYTES (4 MiB).
    /// Splits the range at a 64 KiB-aligned midpoint via compare_exchange on current_end.
    pub fn acquire_next_lease(&self, _worker_id: usize) -> Option<(u64, u64)> {
        let mut best_target: Option<(&Arc<WorkerLeaseState>, u64, u64)> = None;
        let mut max_remaining = 0u64;

        for lease in &self.leases {
            let start = lease.current_start.load(Ordering::SeqCst);
            let end = lease.current_end.load(Ordering::SeqCst);
            if end > start {
                let remaining = end - start;
                if remaining >= MIN_STEAL_SPLIT_BYTES && remaining > max_remaining {
                    max_remaining = remaining;
                    best_target = Some((lease, start, end));
                }
            }
        }

        if let Some((target_lease, start, end)) = best_target {
            let half = (end - start) / 2;
            let split_point = (start + half) & !(ALIGN_64K - 1);
            if split_point > start && end > split_point && (end - split_point) >= ALIGN_64K
                && target_lease
                    .current_end
                    .compare_exchange(end, split_point, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    return Some((split_point, end));
                }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::thread;

    #[test]
    fn test_stripe_work_stealer_4_workers_64mb_full_coverage_no_overlap_no_gap() {
        const TOTAL_SIZE: u64 = 64 * 1024 * 1024; // 64 MiB
        const NUM_WORKERS: usize = 4;

        let stealer = Arc::new(StripeWorkStealer::new(NUM_WORKERS));
        stealer.initialize_ranges(TOTAL_SIZE);

        // Verify initial ranges are contiguous and 64 KiB aligned
        let mut prev_end = 0u64;
        for (i, lease) in stealer.leases.iter().enumerate() {
            let s = lease.current_start.load(Ordering::SeqCst);
            let e = lease.current_end.load(Ordering::SeqCst);
            assert_eq!(s, prev_end, "Worker {i} start must match previous end");
            if i + 1 < NUM_WORKERS {
                assert_eq!(e % ALIGN_64K, 0, "Worker {i} boundary must be 64K aligned");
            } else {
                assert_eq!(e, TOTAL_SIZE, "Last worker end must equal total size");
            }
            prev_end = e;
        }

        // Shared log of all processed sub-ranges (start, end)
        let processed_ranges = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
        let mut handles = Vec::new();

        for worker_id in 0..NUM_WORKERS {
            let stealer_clone = Arc::clone(&stealer);
            let processed_clone = Arc::clone(&processed_ranges);

            handles.push(thread::spawn(move || {
                // Different workers consume at different rates to force work stealing
                let chunk_step = match worker_id {
                    0 => 256 * 1024,        // slow worker: 256 KiB steps
                    1 => 512 * 1024,        // medium worker: 512 KiB steps
                    2 => 1024 * 1024,       // fast worker: 1 MiB steps
                    _ => 4 * 1024 * 1024,   // ultra-fast worker: 4 MiB steps (finishes quickly & steals)
                };

                let lease = &stealer_clone.leases[worker_id];

                loop {
                    let cur_start = lease.current_start.load(Ordering::SeqCst);
                    let cur_end = lease.current_end.load(Ordering::SeqCst);

                    if cur_start < cur_end {
                        let step = chunk_step.min(cur_end - cur_start);
                        let next_start = cur_start + step;
                        if lease
                            .current_start
                            .compare_exchange(cur_start, next_start, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                        {
                            processed_clone.lock().unwrap().push((cur_start, next_start));
                        }
                    } else {
                        // Work exhausted, try to steal
                        if let Some((stolen_start, stolen_end)) = stealer_clone.acquire_next_lease(worker_id) {
                            assert_eq!(stolen_start % ALIGN_64K, 0, "Stolen split must be 64K aligned");
                            lease.current_start.store(stolen_start, Ordering::SeqCst);
                            lease.current_end.store(stolen_end, Ordering::SeqCst);
                        } else {
                            // No work left to steal across all workers
                            break;
                        }
                    }
                }
            }));
        }

        for h in handles {
            h.join().expect("Worker thread join");
        }

        // Verify total coverage
        let mut ranges = processed_ranges.lock().unwrap().clone();
        assert!(!ranges.is_empty(), "Must have processed ranges");
        ranges.sort_by_key(|&(s, _)| s);

        let mut covered = 0u64;
        let mut cursor = 0u64;

        for (s, e) in ranges {
            assert!(e > s, "Range must be non-empty: [{s}, {e})");
            assert_eq!(
                s, cursor,
                "Gap or overlap detected! Expected start {cursor}, got {s}"
            );
            covered += e - s;
            cursor = e;
        }

        assert_eq!(cursor, TOTAL_SIZE, "Must reach exact total size");
        assert_eq!(covered, TOTAL_SIZE, "100% byte coverage required (no gaps, no overlaps)");
    }
}
