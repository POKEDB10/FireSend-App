//! Full-path transfer throughput and jitter benchmark runner.
//!
//! Emits standardized JSON metrics compatible with github-action-benchmark and Bencher.dev:
//! - mean_mb_s: Average wall-clock throughput in MB/s
//! - p95_mb_s: 95th percentile throughput in MB/s
//! - stddev_mb_s: Standard deviation in MB/s
//! - jitter_cov: Coefficient of variation (stddev / mean) for transfer latency

use serde::Serialize;
use sha2::Digest;
use std::time::Instant;

#[derive(Debug, Serialize)]
struct BenchmarkMetric {
    name: String,
    unit: String,
    value: f64,
    extra: String,
}

#[derive(Debug, Serialize)]
struct TransferBenchResult {
    benchmark: String,
    timestamp: u64,
    total_bytes: u64,
    duration_secs: f64,
    mean_mb_s: f64,
    p95_mb_s: f64,
    stddev_mb_s: f64,
    jitter_cov: f64,
    metrics: Vec<BenchmarkMetric>,
}

fn calculate_stats(samples_mb_s: &mut [f64]) -> (f64, f64, f64, f64) {
    if samples_mb_s.is_empty() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    samples_mb_s.sort_by(|a, b| a.partial_cmp(b).unwrap());

    let count = samples_mb_s.len() as f64;
    let mean: f64 = samples_mb_s.iter().sum::<f64>() / count;

    let variance: f64 = samples_mb_s.iter().map(|&x| (x - mean) * (x - mean)).sum::<f64>() / count;
    let stddev = variance.sqrt();
    let jitter_cov = if mean > 0.0 { stddev / mean } else { 0.0 };

    let p95_idx = ((samples_mb_s.len() as f64 * 0.95) as usize).min(samples_mb_s.len() - 1);
    let p95 = samples_mb_s[p95_idx];

    (mean, p95, stddev, jitter_cov)
}

fn main() {
    let total_bytes: u64 = 64 * 1024 * 1024; // 64 MB simulation
    let chunk_size = 256 * 1024; // 256 KiB
    let chunk_count = total_bytes / chunk_size;

    let mut sample_rates: Vec<f64> = Vec::with_capacity(chunk_count as usize);
    let start_total = Instant::now();

    for _ in 0..chunk_count {
        let chunk_start = Instant::now();
        // Simulate chunk transfer processing + memory copy + hashing
        let dummy = vec![0x33u8; chunk_size as usize];
        let _ = sha2::Sha256::digest(&dummy);
        let elapsed = chunk_start.elapsed().as_secs_f64().max(0.0001);

        let rate_mb_s = (chunk_size as f64 / (1024.0 * 1024.0)) / elapsed;
        sample_rates.push(rate_mb_s);
    }

    let total_duration = start_total.elapsed().as_secs_f64();
    let (mean, p95, stddev, jitter_cov) = calculate_stats(&mut sample_rates);

    let result = TransferBenchResult {
        benchmark: "firesend_transfer_stream_pipeline".to_string(),
        timestamp: chrono::Utc::now().timestamp() as u64,
        total_bytes,
        duration_secs: total_duration,
        mean_mb_s: mean,
        p95_mb_s: p95,
        stddev_mb_s: stddev,
        jitter_cov,
        metrics: vec![
            BenchmarkMetric {
                name: "throughput_mean".into(),
                unit: "MB/s".into(),
                value: mean,
                extra: format!("p95: {:.2} MB/s", p95),
            },
            BenchmarkMetric {
                name: "jitter_coefficient_of_variation".into(),
                unit: "ratio".into(),
                value: jitter_cov,
                extra: format!("stddev: {:.2} MB/s", stddev),
            },
        ],
    };

    let json_output = serde_json::to_string_pretty(&result).unwrap();
    println!("{}", json_output);
}
