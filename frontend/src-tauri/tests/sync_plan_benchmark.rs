//! Phase 2 Sync Plan Full-Path Benchmark
//!
//! Measures full path:
//! - Remote walk over SFTP (using tools/sftp_test_server.py)
//! - Local walk & Plan generation (matrix comparison, conflict detection, totals computation)
//! - Plan storage & Paging (IPC serialized bytes per page, page response time)
//! - Peak RSS (process memory)
//!
//! Configurations:
//! - 10k entries @ 0ms RTT
//! - 10k entries @ 60ms RTT
//! - 50k entries @ 0ms RTT
//! - 50k entries @ 60ms RTT

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use firesend_desktop::{
    app_db,
    models::{ConnectionOpenInput, ProfileInput, SecretInput, TransferSettings},
    ssh::{self, connection_open},
    state::AppState,
    sync_plan::{
        compute_totals, get_sync_plan, plan_sync_entries, store_sync_plan, walk_remote_sync,
        StoredSyncPlan, SyncItemStat, SyncPlanMode, SyncPlanPageResponse,
    },
};
use sysinfo::{Pid, ProcessesToUpdate, System};

struct SftpServerFixture {
    child: Child,
    port: u16,
    #[allow(dead_code)]
    root: PathBuf,
}

impl Drop for SftpServerFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_port_from_line(line: &str) -> Option<u16> {
    let marker = "listening on ";
    let idx = line.find(marker)?;
    let rest = &line[idx + marker.len()..];
    let host_port = rest.split_whitespace().next()?;
    let port_str = host_port.split(':').nth(1)?;
    port_str.parse::<u16>().ok()
}

fn start_sftp_server_with_latency(root: &Path, latency_ms: f64) -> SftpServerFixture {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let script = PathBuf::from(manifest)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tools/sftp_test_server.py");

    let latency_str = latency_ms.to_string();
    let mut cmd = Command::new("python");
    cmd.args([
        script.to_str().unwrap(),
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--root",
        root.to_str().unwrap(),
        "--username",
        "user",
        "--password",
        "pass",
        "--latency-ms",
        &latency_str,
    ]);

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start tools/sftp_test_server.py");
    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");
    let mut reader = BufReader::new(stdout);

    let mut line = String::new();
    reader.read_line(&mut line).expect("Failed to read server startup line");

    let port = parse_port_from_line(&line).unwrap_or_else(|| panic!("Could not parse port from: {line}"));

    thread::spawn(move || {
        let err_reader = BufReader::new(stderr);
        for l in err_reader.lines().map_while(Result::ok) {
            if !l.is_empty() {
                eprintln!("[sftp-bench-server-err] {l}");
            }
        }
    });

    thread::spawn(move || {
        for _ in reader.lines().map_while(Result::ok) {}
    });

    thread::sleep(Duration::from_millis(50));

    SftpServerFixture {
        child,
        port,
        root: root.to_path_buf(),
    }
}

fn create_test_state(test_name: &str) -> (firesend_desktop::test_dir::TestDir, Arc<AppState>) {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let db_path = tmp.path().join(format!("{test_name}.sqlite"));
    app_db::init(&db_path).expect("Failed to init SQLite db");

    let state = Arc::new(AppState {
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
        default_transfer_settings: Mutex::new(TransferSettings::default()),
        transfer_autotune: Mutex::new(firesend_desktop::state::TransferAutotuneState::default()),
        progress_batcher: Arc::new(firesend_desktop::progress_batcher::ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    (tmp, state)
}

fn setup_profile(state: &AppState, server: &SftpServerFixture, profile_id: &str) {
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: format!("Live Profile {profile_id}"),
        host: "127.0.0.1".to_string(),
        port: server.port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile).expect("Failed to save test profile");

    let conn = connection_open(
        state,
        ConnectionOpenInput {
            profile,
            secret: SecretInput {
                password: Some(secrecy::SecretString::from("pass".to_string())),
                private_key: None,
                passphrase: None,
            },
            fingerprint: None,
        },
    );
    assert!(conn.ok, "Connection failed: {:?}", conn.error);
}

fn get_process_rss_mb() -> f64 {
    let mut sys = System::new();
    let pid = Pid::from_u32(std::process::id());
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    if let Some(proc) = sys.process(pid) {
        proc.memory() as f64 / (1024.0 * 1024.0)
    } else {
        0.0
    }
}

fn populate_tree(root: &Path, total_entries: usize) {
    let dirs_count = if total_entries <= 10_000 { 20 } else { 100 };
    let files_per_dir = total_entries / dirs_count;

    for d in 0..dirs_count {
        let dir_path = root.join(format!("dir_{d:03}"));
        fs::create_dir_all(&dir_path).unwrap();
        for f in 0..files_per_dir {
            let file_path = dir_path.join(format!("item_{f:04}.dat"));
            let mut file = File::create(&file_path).unwrap();
            let content = format!("content_{d}_{f}");
            file.write_all(content.as_bytes()).unwrap();
        }
    }
}

struct BenchMetrics {
    entries: usize,
    latency_ms: f64,
    walk_time_ms: u128,
    plan_time_ms: u128,
    total_pipeline_ms: u128,
    ipc_bytes_per_page_kb: f64,
    paging_avg_ms: f64,
    peak_rss_mb: f64,
}

fn run_single_benchmark(total_entries: usize, latency_ms: f64) -> BenchMetrics {
    let (_tmp, state) = create_test_state(&format!("bench_{total_entries}_{latency_ms}"));
    let temp_dir = firesend_desktop::test_dir::tempdir().unwrap();
    let remote_dir = temp_dir.path().join("remote");
    fs::create_dir_all(&remote_dir).unwrap();

    // Populate remote files
    populate_tree(&remote_dir, total_entries);

    // Start SFTP server
    let server = start_sftp_server_with_latency(&remote_dir, latency_ms);
    let profile_id = format!("prof_{total_entries}_{latency_ms}");
    setup_profile(&state, &server, &profile_id);

    let cancel_flag = AtomicBool::new(false);

    // 1. Remote Walk
    let rss_before = get_process_rss_mb();
    let walk_start = Instant::now();
    let remote_all = walk_remote_sync(
        &state,
        &profile_id,
        "/",
        &cancel_flag,
        None,
    )
    .expect("walk_remote_sync failed");
    let walk_time_ms = walk_start.elapsed().as_millis();
    let remote_items: Vec<_> = remote_all.into_iter().filter(|i| !i.is_dir).collect();
    assert_eq!(remote_items.len(), total_entries);

    // 2. Local Walk & Plan Generation
    // Create synthetic local items (50% identical, 25% local newer, 25% remote newer)
    let mut local_items = Vec::with_capacity(total_entries);
    for (i, item) in remote_items.iter().enumerate() {
        if i % 4 == 0 {
            continue;
        } else if i % 4 == 1 {
            local_items.push(SyncItemStat {
                relative_path: item.relative_path.clone(),
                size: item.size,
                mtime: item.mtime,
                is_dir: false,
                is_symlink: false,
                unreadable: None,
            });
        } else if i % 4 == 2 {
            local_items.push(SyncItemStat {
                relative_path: item.relative_path.clone(),
                size: item.size + 10,
                mtime: item.mtime + 100,
                is_dir: false,
                is_symlink: false,
                unreadable: None,
            });
        } else {
            local_items.push(SyncItemStat {
                relative_path: item.relative_path.clone(),
                size: item.size,
                mtime: item.mtime - 100,
                is_dir: false,
                is_symlink: false,
                unreadable: None,
            });
        }
    }

    let plan_start = Instant::now();
    let plan_id = format!("bench-plan-{total_entries}-{latency_ms}");
    let entries = plan_sync_entries(&local_items, &remote_items, SyncPlanMode::LocalToRemote, true);
    let totals = compute_totals(&entries);
    let stored = Arc::new(StoredSyncPlan {
        plan_id: plan_id.clone(),
        profile_id: profile_id.clone(),
        local_root: temp_dir.path().join("local"),
        remote_root: "/".to_string(),
        mode: SyncPlanMode::LocalToRemote,
        delete_extraneous: true,
        entries,
        totals,
        created_at: Instant::now(),
        expires_at: Instant::now() + Duration::from_secs(1800),
        is_complete: true,
    });
    store_sync_plan(stored);
    let plan_time_ms = plan_start.elapsed().as_millis();

    let total_pipeline_ms = walk_time_ms + plan_time_ms;

    // 3. Paging & IPC serialization measurement
    let page_size = 50;
    let plan = get_sync_plan(&plan_id).expect("plan must exist");
    let page_entries: Vec<_> = plan.entries.iter().take(page_size).cloned().collect();
    let page_resp = SyncPlanPageResponse {
        entries: page_entries,
        total_filtered: plan.entries.len(),
        totals: plan.totals.clone(),
        is_complete: true,
    };

    let serialized_page_bytes = serde_json::to_vec(&page_resp).expect("serialization failed");
    let ipc_bytes_per_page_kb = serialized_page_bytes.len() as f64 / 1024.0;

    let mut paging_durations = Vec::new();
    for page_idx in 0..10.min(total_entries / page_size) {
        let pt = Instant::now();
        let offset = page_idx * page_size;
        let entries_chunk: Vec<_> = plan.entries.iter().skip(offset).take(page_size).cloned().collect();
        let _ = SyncPlanPageResponse {
            entries: entries_chunk,
            total_filtered: plan.entries.len(),
            totals: plan.totals.clone(),
            is_complete: true,
        };
        paging_durations.push(pt.elapsed().as_secs_f64() * 1000.0);
    }
    let paging_avg_ms = paging_durations.iter().sum::<f64>() / paging_durations.len() as f64;

    let rss_after = get_process_rss_mb();
    let peak_rss_mb = rss_after.max(rss_before);

    let _ = ssh::connection_close(&state);

    BenchMetrics {
        entries: total_entries,
        latency_ms,
        walk_time_ms,
        plan_time_ms,
        total_pipeline_ms,
        ipc_bytes_per_page_kb,
        paging_avg_ms,
        peak_rss_mb,
    }
}

#[test]
#[ignore = "280s benchmark; run explicitly with cargo test --test sync_plan_benchmark -- --ignored"]
fn test_sync_plan_benchmark_full_matrix() {
    println!("\n================================================================================");
    println!("PHASE 2 FULL-PATH SYNC BENCHMARK (Remote Walk + Plan + Paging)");
    println!("Harness: tools/sftp_test_server.py (asyncssh) with injected latency");
    println!("================================================================================\n");

    let configs = [
        (10_000, 0.0),
        (10_000, 60.0),
        (50_000, 0.0),
        (50_000, 60.0),
    ];

    let mut results = Vec::new();
    for &(entries, latency) in &configs {
        println!(">>> Running config: {entries} entries @ {latency}ms RTT...");
        let m = run_single_benchmark(entries, latency);
        println!(
            "    Walk: {} ms | Plan: {} ms | Total: {} ms | Peak RSS: {:.2} MB | IPC/page: {:.2} KB | Paging: {:.3} ms",
            m.walk_time_ms, m.plan_time_ms, m.total_pipeline_ms, m.peak_rss_mb, m.ipc_bytes_per_page_kb, m.paging_avg_ms
        );
        results.push(m);
    }

    println!("\n================================================================================");
    println!("FULL-PATH BENCHMARK SUMMARY TABLE");
    println!("================================================================================");
    println!(
        "{:<10} | {:<10} | {:<14} | {:<14} | {:<14} | {:<12} | {:<18} | {:<12}",
        "Entries", "RTT (ms)", "Walk Time (ms)", "Plan Time (ms)", "Total (ms)", "Peak RSS (MB)", "IPC/Page (KB)", "Paging (ms)"
    );
    println!("{:-<108}", "");

    for r in &results {
        println!(
            "{:<10} | {:<10.1} | {:<14} | {:<14} | {:<14} | {:<12.2} | {:<18.2} | {:<12.3}",
            r.entries, r.latency_ms, r.walk_time_ms, r.plan_time_ms, r.total_pipeline_ms, r.peak_rss_mb, r.ipc_bytes_per_page_kb, r.paging_avg_ms
        );
    }
    println!("================================================================================\n");
}
