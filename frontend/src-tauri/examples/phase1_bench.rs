//! Phase 1 Range Parallel Transfer Benchmark Harness.
//!
//! Measures streams {1, 2, 4, 8} x sizes {64MB, 1GB} x latency {0ms, 60ms}.
//! Metrics: Median throughput (MB/s) over >=5 runs, stddev (jitter), TTFB (ms), peak RSS (MB),
//! and instrumented phase timestamps: connect, sftp-open, first-read-reply, last-read, hash, rename.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use firesend_desktop::{
    app_db,
    models::{ProfileInput, TransferListItem, TransferSettings},
    progress_batcher::ProgressBatcher,
    ssh::prime_session_pool,
    state::{AppState, TransferAutotuneState},
    transfer::run_download,
    transfer_observer::TransferObserver,
};
use secrecy::SecretString;
use sysinfo::{Pid, ProcessesToUpdate, System};
use uuid::Uuid;

struct ServerFixture {
    child: Child,
    port: u16,
    port_b: Option<u16>,
    #[allow(dead_code)]
    root: PathBuf,
}

impl Drop for ServerFixture {
    fn drop(&mut self) {
        let pid_str = self.child.id().to_string();
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid_str])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_port_from_line(line: &str) -> Option<u16> {
    for prefix in &["127.0.0.1:", "127.0.0.2:"] {
        if let Some(pos) = line.find(prefix) {
            let after = &line[pos + prefix.len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            return digits.parse::<u16>().ok();
        }
    }
    None
}

fn start_sftp_server(root: &Path, latency_ms: f64) -> ServerFixture {
    let root_buf = root.to_path_buf();
    fs::create_dir_all(&root_buf).expect("create server root");

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let venv_python = repo_root.join(".venv/Scripts/python.exe");
    let python_cmd = if let Ok(custom) = std::env::var("BENCH_PYTHON") {
        custom
    } else if venv_python.exists() {
        venv_python.to_string_lossy().to_string()
    } else {
        "python".to_string()
    };

    let script = if let Ok(custom) = std::env::var("BENCH_SERVER_SCRIPT") {
        PathBuf::from(custom)
    } else {
        repo_root.join("tools/sftp_test_server.py")
    };

    let mut cmd = Command::new(&python_cmd);
    cmd.args([
        script.to_str().unwrap(),
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--root",
        root_buf.to_str().unwrap(),
        "--username",
        "user",
        "--password",
        "pass",
        "--latency-ms",
        &latency_ms.to_string(),
    ]);

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start sftp_test_server.py");
    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("Failed to read server startup line");

    let port = match parse_port_from_line(&line) {
        Some(p) => p,
        None => {
            let mut err_str = String::new();
            let mut err_reader = BufReader::new(stderr);
            let _ = err_reader.read_to_string(&mut err_str);
            panic!("Could not parse port from: '{line}'. Script: '{}', Python: '{}', Stderr: {err_str}", script.display(), python_cmd);
        }
    };

    // Spawn drains
    thread::spawn(move || {
        let mut r = BufReader::new(reader.into_inner());
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 { break; }
            l.clear();
        }
    });

    thread::spawn(move || {
        let mut r = BufReader::new(stderr);
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 { break; }
            let trimmed = l.trim();
            if !trimmed.is_empty() {
                eprintln!("[server-stderr] {trimmed}");
            }
            l.clear();
        }
    });

    ServerFixture {
        child,
        port,
        port_b: None,
        root: root_buf,
    }
}

fn start_dual_sftp_server(root_a: &Path, root_b: &Path, latency_ms: f64) -> ServerFixture {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let venv_python = repo_root.join(".venv/Scripts/python.exe");
    let python_cmd = if let Ok(custom) = std::env::var("BENCH_PYTHON") {
        custom
    } else if venv_python.exists() {
        venv_python.to_string_lossy().to_string()
    } else {
        "python".to_string()
    };

    let script = if let Ok(custom) = std::env::var("BENCH_SERVER_SCRIPT") {
        PathBuf::from(custom)
    } else {
        repo_root.join("tools/sftp_test_server.py")
    };

    let mut cmd = Command::new(&python_cmd);
    cmd.args([
        script.to_str().unwrap(),
        "--dual",
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--root",
        root_a.to_str().unwrap(),
        "--username",
        "user",
        "--password",
        "pass",
        "--host-b",
        "127.0.0.2",
        "--port-b",
        "0",
        "--root-b",
        root_b.to_str().unwrap(),
        "--latency-ms",
        &latency_ms.to_string(),
    ]);

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start dual sftp_test_server.py");
    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");

    let mut reader = BufReader::new(stdout);
    let mut line1 = String::new();
    reader.read_line(&mut line1).expect("Failed to read server A startup line");
    let port_a = parse_port_from_line(&line1).expect("Could not parse port A");

    let mut line2 = String::new();
    reader.read_line(&mut line2).expect("Failed to read server B startup line");
    let port_b = parse_port_from_line(&line2).expect("Could not parse port B");

    thread::spawn(move || {
        let mut r = BufReader::new(reader.into_inner());
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 { break; }
            l.clear();
        }
    });

    thread::spawn(move || {
        let mut r = BufReader::new(stderr);
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 { break; }
            l.clear();
        }
    });

    ServerFixture {
        child,
        port: port_a,
        port_b: Some(port_b),
        root: root_a.to_path_buf(),
    }
}

fn create_sparse_payload(path: &Path, size_bytes: u64) {
    if path.exists() && fs::metadata(path).map(|m| m.len()).unwrap_or(0) == size_bytes {
        return;
    }
    let mut f = File::create(path).expect("create payload file");
    f.set_len(size_bytes).expect("set_len on payload file");
    // Write distinctive non-zero bytes at beginning and end
    f.write_all(b"FIRESEND_BENCH_HEADER").unwrap();
    f.flush().unwrap();
}

fn get_process_memory_mb() -> f64 {
    #[cfg(target_os = "windows")]
    {
        use std::mem::MaybeUninit;
        #[repr(C)]
        #[allow(non_snake_case)]
        struct PROCESS_MEMORY_COUNTERS {
            cb: u32,
            PageFaultCount: u32,
            PeakWorkingSetSize: usize,
            WorkingSetSize: usize,
            QuotaPeakPagedPoolUsage: usize,
            QuotaPagedPoolUsage: usize,
            QuotaPeakNonPagedPoolUsage: usize,
            QuotaNonPagedPoolUsage: usize,
            PagefileUsage: usize,
            PeakPagefileUsage: usize,
        }
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn K32GetProcessMemoryInfo(hProcess: isize, ppsmps: *mut PROCESS_MEMORY_COUNTERS, cb: u32) -> i32;
        }
        unsafe {
            let mut pmc = MaybeUninit::<PROCESS_MEMORY_COUNTERS>::zeroed();
            (*pmc.as_mut_ptr()).cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if K32GetProcessMemoryInfo(GetCurrentProcess(), pmc.as_mut_ptr(), std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32) != 0 {
                return pmc.assume_init().WorkingSetSize as f64 / (1024.0 * 1024.0);
            }
        }
    }
    0.0
}

struct BenchObserver {
    start_time: Instant,
    ttfb: Mutex<Option<Duration>>,
    completed: AtomicBool,
    error: Mutex<Option<String>>,
    phases: Mutex<HashMap<String, Duration>>,
    last_bytes: AtomicU64,
}

impl BenchObserver {
    fn new(start_time: Instant) -> Self {
        Self {
            start_time,
            ttfb: Mutex::new(None),
            completed: AtomicBool::new(false),
            error: Mutex::new(None),
            phases: Mutex::new(HashMap::new()),
            last_bytes: AtomicU64::new(0),
        }
    }
}

impl TransferObserver for BenchObserver {
    fn on_state_changed(&self, transfer: &TransferListItem) {
        self.last_bytes.store(transfer.done, Ordering::Relaxed);
        let elapsed = self.start_time.elapsed();
        if transfer.done > 0 {
            let mut guard = self.ttfb.lock().unwrap();
            if guard.is_none() {
                *guard = Some(elapsed);
            }
            let mut phases = self.phases.lock().unwrap();
            phases.entry("first_read_reply".to_string()).or_insert(elapsed);
            phases.insert("last_read".to_string(), elapsed);
        }
    }

    fn on_progress(&self, transfer: &TransferListItem) {
        self.last_bytes.store(transfer.done, Ordering::Relaxed);
        let elapsed = self.start_time.elapsed();
        if transfer.done > 0 {
            let mut guard = self.ttfb.lock().unwrap();
            if guard.is_none() {
                *guard = Some(elapsed);
            }
            let mut phases = self.phases.lock().unwrap();
            phases.entry("first_read_reply".to_string()).or_insert(elapsed);
            phases.insert("last_read".to_string(), elapsed);
        }
    }

    fn on_completed(&self, transfer: &TransferListItem) {
        self.last_bytes.store(transfer.done, Ordering::Relaxed);
        let elapsed = self.start_time.elapsed();
        let mut guard = self.ttfb.lock().unwrap();
        if guard.is_none() {
            *guard = Some(elapsed);
        }
        let mut phases = self.phases.lock().unwrap();
        phases.entry("first_read_reply".to_string()).or_insert(elapsed);
        phases.entry("last_read".to_string()).or_insert(elapsed);
        self.completed.store(true, Ordering::SeqCst);
    }

    fn on_error(&self, transfer: &TransferListItem) {
        let mut guard = self.error.lock().unwrap();
        *guard = Some(transfer.error.clone().unwrap_or_else(|| "Unknown error".into()));
    }

    fn on_phase(&self, phase: &str, _elapsed: Duration) {
        let now_elapsed = self.start_time.elapsed();
        if phase == "first_read_reply" {
            let mut ttfb_guard = self.ttfb.lock().unwrap();
            if ttfb_guard.is_none() {
                *ttfb_guard = Some(now_elapsed);
            }
        }
        let mut guard = self.phases.lock().unwrap();
        guard.entry(phase.to_string()).or_insert(now_elapsed);
    }
}

#[derive(Debug, Clone)]
struct SingleRunResult {
    throughput_mb_s: f64,
    transfer_mb_s: f64,
    ttfb_ms: f64,
    peak_rss_mb: f64,
    total_elapsed_ms: f64,
    connect_ms: f64,
    sftp_open_ms: f64,
    first_read_ms: f64,
    last_read_ms: f64,
    hash_ms: f64,
    rename_ms: f64,
}

#[derive(Debug, Clone)]
struct CellSummary {
    streams: usize,
    size_mb: u64,
    latency_ms: f64,
    runs: Vec<SingleRunResult>,
    median_mb_s: f64,
    median_transfer_mb_s: f64,
    #[allow(dead_code)]
    mean_mb_s: f64,
    stddev_mb_s: f64,
    median_ttfb_ms: f64,
    peak_rss_mb: f64,
    median_connect_ms: f64,
    median_sftp_open_ms: f64,
    median_first_read_ms: f64,
    median_last_read_ms: f64,
    median_hash_ms: f64,
    median_rename_ms: f64,
    median_total_ms: f64,
}

fn median_of(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    sorted[sorted.len() / 2]
}

fn run_single_benchmark(
    port: u16,
    streams: usize,
    file_name: &str,
    size_bytes: u64,
) -> Result<SingleRunResult, String> {
    let bench_runs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/bench_runs");
    fs::create_dir_all(&bench_runs_dir)
        .map_err(|e| format!("create bench_runs_dir ({}): {e}", bench_runs_dir.display()))?;
    let run_id = Uuid::new_v4().simple().to_string();
    let run_dir = bench_runs_dir.join(format!("run_{run_id}"));
    fs::create_dir_all(&run_dir)
        .map_err(|e| format!("create run_dir ({}): {e}", run_dir.display()))?;
    let db_path = run_dir.join("bench.sqlite");
    app_db::init(&db_path)
        .map_err(|e| format!("app_db::init ({}): {e}", db_path.display()))?;

    let state = Arc::new(AppState {
        db_path: db_path.clone(),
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
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    let pipeline_depth: Option<i64> = std::env::var("BENCH_PIPELINE_WINDOW")
        .ok()
        .and_then(|s| s.parse().ok());
    let sftp_request_kib: Option<i64> = std::env::var("BENCH_CHUNK_SIZE_KB")
        .ok()
        .and_then(|s| s.parse().ok());
    let force_verify = std::env::var("BENCH_FORCE_VERIFY").as_deref() == Ok("1");

    let effective_pipeline_depth = if streams == 1 {
        pipeline_depth.unwrap_or(128)
    } else if std::env::var("FIRESEND_RANGE_PIPELINING").as_deref() == Ok("1") {
        pipeline_depth.unwrap_or(16)
    } else {
        1
    };
    let effective_chunk_kb = sftp_request_kib.unwrap_or(256);
    let function_entered = if streams == 1 {
        "sftp_pipeline::run_russh_pipelined_stream_download"
    } else if std::env::var("FIRESEND_RANGE_PIPELINING").as_deref() == Ok("1") {
        "download::download_range_pipelined"
    } else {
        "download::download_range_sequential"
    };

    println!(
        "    [SETTINGS] streams: {streams}, pipeline_depth: {effective_pipeline_depth}, chunk: {effective_chunk_kb} KB, function: {function_entered}"
    );

    let profile_id = "bench_profile";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Bench Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            large_file_streams: Some(streams as i64),
            large_file_parallel_threshold_mb: Some(4),
            session_pool_size: Some(if streams == 1 { 1 } else { 64 }),
            retry_cap: Some(1),
            pipeline_depth,
            sftp_request_kib,
            integrity_verify_sha256: if force_verify { Some(true) } else { None },
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile)?;

    let prof_rec = app_db::list_profiles(&state.db_path)?
        .into_iter()
        .find(|p| p.id == profile_id)
        .ok_or_else(|| "Profile not found".to_string())?;

    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );

    let client_dl_dir = run_dir.join("downloads");
    fs::create_dir_all(&client_dl_dir).map_err(|e| e.to_string())?;
    let final_dest = client_dl_dir.join(file_name);
    let final_dest_str = final_dest.to_string_lossy().to_string();

    let transfer_id = format!("bench_{}", Uuid::new_v4().simple());
    let temp_part_path = format!("{final_dest_str}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: file_name.to_string(),
        direction: "down".to_string(),
        status: "queued".to_string(),
        local_path: Some(final_dest_str.clone()),
        remote_path: file_name.to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: Some(temp_part_path.clone()),
        remote_temp_path: None,
        transport_mode: if streams == 1 { Some("single".to_string()) } else { None },
        stream_count: Some(streams as i64),
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: size_bytes,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: false,
        session_label: None,
        resume_capable: true,
        error: None,
        attempts: 1,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };
    app_db::upsert_transfer(&state.db_path, profile_id, &item, Some(&temp_part_path), None)?;

    let start_time = Instant::now();
    let observer = Arc::new(BenchObserver::new(start_time));
    let local_dir_str = client_dl_dir.to_string_lossy().to_string();

    run_download(observer.clone(), state.clone(), item, profile_id.to_string(), local_dir_str);

    let mut peak_rss = get_process_memory_mb();

    // Poll until completion or timeout
    let timeout = Duration::from_secs(600); // 10 min hard cap per run
    let mut last_progress_bytes = 0u64;
    let mut last_progress_at = Instant::now();

    while !observer.completed.load(Ordering::SeqCst) {
        if let Some(err) = observer.error.lock().unwrap().clone() {
            return Err(format!("Transfer failed: {err}"));
        }
        if start_time.elapsed() > timeout {
            let current_done = observer.last_bytes.load(Ordering::Relaxed);
            let active_w = state.active_transfer_count.load(Ordering::SeqCst);
            let phases = observer.phases.lock().unwrap().clone();
            return Err(format!(
                "Benchmark run timed out (cap=600s): stuck at {}/{} bytes (active_transfers={}, phases={:?})",
                current_done, size_bytes, active_w, phases
            ));
        }

        let current_done = observer.last_bytes.load(Ordering::Relaxed);
        if current_done != last_progress_bytes {
            last_progress_bytes = current_done;
            last_progress_at = Instant::now();
        } else if last_progress_at.elapsed() > Duration::from_secs(30) && !observer.completed.load(Ordering::SeqCst) {
            eprintln!(
                "    [STUCK WORKER CHECK] No progress for {:.1}s: {}/{} bytes transferred. Active transfers: {}",
                last_progress_at.elapsed().as_secs_f64(),
                current_done,
                size_bytes,
                state.active_transfer_count.load(Ordering::SeqCst)
            );
        }

        let current_rss = get_process_memory_mb();
        if current_rss > peak_rss {
            peak_rss = current_rss;
        }

        thread::sleep(Duration::from_millis(5));
    }

    let elapsed = start_time.elapsed().as_secs_f64().max(0.0001);
    let throughput_mb_s = (size_bytes as f64 / (1024.0 * 1024.0)) / elapsed;
    let ttfb_ms = observer
        .ttfb
        .lock()
        .unwrap()
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);

    let phases = observer.phases.lock().unwrap();
    let connect_ms = phases.get("connect").map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
    let sftp_open_ms = phases.get("sftp_open").map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
    let first_read_ms = phases.get("first_read_reply").map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
    let last_read_ms = phases.get("last_read").map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
    let hash_ms = phases.get("hash").map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
    let rename_ms = phases.get("rename").map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
    let total_elapsed_ms = elapsed * 1000.0;

    let transfer_elapsed_sec = if last_read_ms > first_read_ms {
        (last_read_ms - first_read_ms) / 1000.0
    } else {
        elapsed
    };
    let transfer_mb_s = (size_bytes as f64 / (1024.0 * 1024.0)) / transfer_elapsed_sec;

    // Verify downloaded file size
    let downloaded_len = fs::metadata(&final_dest).map(|m| m.len()).unwrap_or(0);
    if downloaded_len != size_bytes {
        return Err(format!(
            "Size mismatch: expected {size_bytes} bytes, found {downloaded_len} bytes"
        ));
    }

    // Explicit cleanup
    let _ = fs::remove_file(&final_dest);
    let _ = fs::remove_file(&temp_part_path);
    let _ = fs::remove_dir_all(&run_dir);

    let drain_deadline = Instant::now() + Duration::from_secs(2);
    while state.active_transfer_count.load(Ordering::SeqCst) > 0
        && Instant::now() < drain_deadline
    {
        thread::sleep(Duration::from_millis(10));
    }

    if let Ok(mut pools) = state.session_pools.lock() {
        for (_id, pool) in pools.drain() {
            pool.shutdown.store(true, Ordering::SeqCst);
            pool.available.notify_all();
            if let Ok(mut st) = pool.state.lock() {
                st.idle.clear();
                st.total = 0;
            }
        }
    }

    Ok(SingleRunResult {
        throughput_mb_s,
        transfer_mb_s,
        ttfb_ms,
        peak_rss_mb: peak_rss,
        total_elapsed_ms,
        connect_ms,
        sftp_open_ms,
        first_read_ms,
        last_read_ms,
        hash_ms,
        rename_ms,
    })
}

fn calculate_summary(
    streams: usize,
    size_mb: u64,
    latency_ms: f64,
    mut runs: Vec<SingleRunResult>,
) -> CellSummary {
    runs.sort_by(|a, b| a.throughput_mb_s.partial_cmp(&b.throughput_mb_s).unwrap());

    let count = runs.len() as f64;
    let median_idx = runs.len() / 2;
    let median_mb_s = runs[median_idx].throughput_mb_s;
    let mean_mb_s: f64 = runs.iter().map(|r| r.throughput_mb_s).sum::<f64>() / count;

    let variance: f64 = runs
        .iter()
        .map(|r| (r.throughput_mb_s - mean_mb_s) * (r.throughput_mb_s - mean_mb_s))
        .sum::<f64>()
        / count;
    let stddev_mb_s = variance.sqrt();

    let median_transfer_mb_s = median_of(&runs.iter().map(|r| r.transfer_mb_s).collect::<Vec<_>>());

    let mut ttfbs: Vec<f64> = runs.iter().map(|r| r.ttfb_ms).collect();
    ttfbs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median_ttfb_ms = ttfbs[ttfbs.len() / 2];

    let peak_rss_mb = runs.iter().map(|r| r.peak_rss_mb).fold(0.0f64, f64::max);

    let median_connect_ms = median_of(&runs.iter().map(|r| r.connect_ms).collect::<Vec<_>>());
    let median_sftp_open_ms = median_of(&runs.iter().map(|r| r.sftp_open_ms).collect::<Vec<_>>());
    let median_first_read_ms = median_of(&runs.iter().map(|r| r.first_read_ms).collect::<Vec<_>>());
    let median_last_read_ms = median_of(&runs.iter().map(|r| r.last_read_ms).collect::<Vec<_>>());
    let median_hash_ms = median_of(&runs.iter().map(|r| r.hash_ms).collect::<Vec<_>>());
    let median_rename_ms = median_of(&runs.iter().map(|r| r.rename_ms).collect::<Vec<_>>());
    let median_total_ms = median_of(&runs.iter().map(|r| r.total_elapsed_ms).collect::<Vec<_>>());

    CellSummary {
        streams,
        size_mb,
        latency_ms,
        runs,
        median_mb_s,
        median_transfer_mb_s,
        mean_mb_s,
        stddev_mb_s,
        median_ttfb_ms,
        peak_rss_mb,
        median_connect_ms,
        median_sftp_open_ms,
        median_first_read_ms,
        median_last_read_ms,
        median_hash_ms,
        median_rename_ms,
        median_total_ms,
    }
}

fn load_baseline_map(path: &Path) -> HashMap<(usize, u64, u64), (f64, f64, f64)> {
    let mut map = HashMap::new();
    if let Ok(file) = File::open(path) {
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(Result::ok) {
            let parts: Vec<&str> = line.split('|').map(|s| s.trim()).collect();
            if parts.len() >= 8 {
                if let (Ok(streams), Ok(size), Ok(lat)) = (
                    parts[1].parse::<usize>(),
                    parts[2].trim_end_matches(" MB").trim().parse::<u64>(),
                    parts[3].trim_end_matches(" ms").trim().parse::<u64>(),
                ) {
                    if parts.len() >= 13 && parts[4].starts_with("**") {
                        let total = parts[4].trim_matches('*').trim().parse::<f64>().unwrap_or(0.0);
                        let transfer = parts[5].trim_matches('*').trim().parse::<f64>().unwrap_or(total);
                        let stddev = parts[6].parse::<f64>().unwrap_or(0.0);
                        map.insert((streams, size, lat), (total, transfer, stddev));
                    } else if let (Ok(median), Ok(stddev)) = (
                        parts[4].trim_matches('*').trim().parse::<f64>(),
                        parts[5].parse::<f64>(),
                    ) {
                        map.insert((streams, size, lat), (median, median, stddev));
                    }
                }
            }
        }
    }
    map
}

fn run_timeout_repro_loop() {
    println!("============================================================");
    println!("FireSend Phase 1 Timeout Repro & Verification Loop");
    println!("Target cell: 1GB @ 60ms latency, 2 streams and 4 streams");
    println!("Testing 20 runs per stream count. Hard timeout cap per run: 600s (10 min)");
    println!("============================================================");

    let size_mb = 1024u64;
    let size_bytes = size_mb * 1024 * 1024;
    let file_name = format!("bench_{size_mb}mb.bin");

    let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(".bench_server_root");
    fs::create_dir_all(&server_root).expect("create bench server root");
    let path = server_root.join(&file_name);
    create_sparse_payload(&path, size_bytes);

    println!("\n>>> Launching sftp_test_server with latency = 60 ms...");
    let server = start_sftp_server(&server_root, 60.0);
    println!(">>> Server listening on port {}", server.port);

    for &streams in &[2usize, 4usize] {
        println!("\n--- Running 20x Loop: Streams = {streams}, Size = 1024 MB, Latency = 60 ms ---");
        let mut pass_count = 0usize;
        let mut fail_count = 0usize;
        let mut results = Vec::new();

        for run_idx in 1..=20 {
            print!("  Run #{run_idx}/20 ... ");
            std::io::stdout().flush().unwrap();
            match run_single_benchmark(server.port, streams, &file_name, size_bytes) {
                Ok(res) => {
                    pass_count += 1;
                    println!(
                        "PASS: {:.2} MB/s | total: {:.1}ms | connect: {:.1}ms | first_read: {:.1}ms | last_read: {:.1}ms | RSS: {:.1} MB",
                        res.throughput_mb_s, res.total_elapsed_ms, res.connect_ms, res.first_read_ms, res.last_read_ms, res.peak_rss_mb
                    );
                    results.push(res);
                }
                Err(err) => {
                    fail_count += 1;
                    println!("FAILED: {err}");
                }
            }
        }
        println!("\n>>> Result for Streams = {streams}: {pass_count}/20 PASS, {fail_count}/20 FAIL");
        if !results.is_empty() {
            let summary = calculate_summary(streams, size_mb, 60.0, results);
            println!("    Median: {:.2} MB/s | StdDev: {:.2} MB/s", summary.median_mb_s, summary.stddev_mb_s);
        }
    }
}

fn run_ab_toggle_benchmark() {
    println!("============================================================");
    println!("FireSend Phase 1 Authentic A/B Toggle Benchmark");
    println!("Comparing download_range_sequential vs download_range_pipelined");
    println!("Same harness, same run, single variable toggle");
    println!("============================================================");
    let size_mb = 1024u64;
    let size_bytes = size_mb * 1024 * 1024;
    let file_name = format!("bench_{size_mb}mb.bin");
    let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent().unwrap().parent().unwrap().join(".bench_server_root");
    fs::create_dir_all(&server_root).expect("create bench server root");
    let path = server_root.join(&file_name);
    create_sparse_payload(&path, size_bytes);

    for &lat in &[0.0f64, 60.0f64] {
        println!("\n>>> Launching sftp_test_server with latency = {:.0} ms...", lat);
        let server = start_sftp_server(&server_root, lat);
        println!(">>> Server listening on port {}", server.port);

        println!("\n--- Mode A: download_range_sequential (FIRESEND_RANGE_PIPELINING=0) ---");
        std::env::set_var("FIRESEND_RANGE_PIPELINING", "0");
        let mut runs_a = Vec::new();
        for i in 1..=3 {
            match run_single_benchmark(server.port, 4, &file_name, size_bytes) {
                Ok(res) => {
                    println!("  Run #{i}/3: {:.2} MB/s | Peak RSS: {:.1} MB", res.throughput_mb_s, res.peak_rss_mb);
                    runs_a.push(res);
                }
                Err(e) => println!("  Run #{i}/3: FAILED ({e})"),
            }
        }
        let summary_a = calculate_summary(4, size_mb, lat, runs_a);

        println!("\n--- Mode B: download_range_pipelined (FIRESEND_RANGE_PIPELINING=1) ---");
        std::env::set_var("FIRESEND_RANGE_PIPELINING", "1");
        let mut runs_b = Vec::new();
        for i in 1..=3 {
            match run_single_benchmark(server.port, 4, &file_name, size_bytes) {
                Ok(res) => {
                    println!("  Run #{i}/3: {:.2} MB/s | Peak RSS: {:.1} MB", res.throughput_mb_s, res.peak_rss_mb);
                    runs_b.push(res);
                }
                Err(e) => println!("  Run #{i}/3: FAILED ({e})"),
            }
        }
        let summary_b = calculate_summary(4, size_mb, lat, runs_b);

        println!("\n| Mode | Latency | Streams | Size | Median Total (MB/s) | StdDev (MB/s) | Peak RSS (MB) | Samples |");
        println!("|---|---|---|---|---|---|---|---|");
        let a_smp = summary_a.runs.iter().map(|r| format!("{:.2}", r.throughput_mb_s)).collect::<Vec<_>>().join(", ");
        let b_smp = summary_b.runs.iter().map(|r| format!("{:.2}", r.throughput_mb_s)).collect::<Vec<_>>().join(", ");
        println!("| Sequential (Mode A) | {:.0} ms | 4 | 1024 MB | **{:.2}** | {:.2} | {:.1} | [{}] |", lat, summary_a.median_mb_s, summary_a.stddev_mb_s, summary_a.peak_rss_mb, a_smp);
        println!("| Pipelined (Mode B)  | {:.0} ms | 4 | 1024 MB | **{:.2}** | {:.2} | {:.1} | [{}] |", lat, summary_b.median_mb_s, summary_b.stddev_mb_s, summary_b.peak_rss_mb, b_smp);
    }
}

fn run_window_tuning_benchmark() {
    println!("============================================================");
    println!("FireSend Phase 1 Window Tuning Benchmark");
    println!("============================================================");

    let windows = [16usize, 32, 64, 128];
    let chunk_sizes_kb = [32usize, 64, 256];
    let latency_ms = 60.0f64;
    let size_mb = 1024u64;
    let size_bytes = size_mb * 1024 * 1024;
    let stream_options = [1usize, 4usize];
    let num_runs = 3usize;

    let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(".bench_server_root");
    fs::create_dir_all(&server_root).expect("create bench server root");

    let file_name = format!("bench_{size_mb}mb.bin");
    let path = server_root.join(&file_name);
    create_sparse_payload(&path, size_bytes);

    println!("\n>>> Launching sftp_test_server with latency = {:.0} ms...", latency_ms);
    let server = start_sftp_server(&server_root, latency_ms);
    println!(">>> Server listening on port {}", server.port);

    println!("\n| Streams | Window (in-flight) | Chunk Size (KB) | Median Total (MB/s) | Median Transfer (MB/s) | StdDev (MB/s) | Median TTFB (ms) | Peak RSS (MB) | Raw Samples (MB/s) |");
    println!("|---|---|---|---|---|---|---|---|---|");

    for &streams in &stream_options {
        println!("\n--- Testing Streams = {} (1GB @ 60ms) ---", streams);
        let mut stream_results = Vec::new();

        for &w in &windows {
            for &c_kb in &chunk_sizes_kb {
                std::env::set_var("BENCH_PIPELINE_WINDOW", w.to_string());
                std::env::set_var("BENCH_CHUNK_SIZE_KB", c_kb.to_string());

                let mut runs = Vec::new();
                for run_idx in 1..=num_runs {
                    match run_single_benchmark(server.port, streams, &file_name, size_bytes) {
                        Ok(res) => {
                            println!(
                                "  Streams: {} | Window: {:>3} | Chunk: {:>3} KB | Run #{}/{}: {:.2} MB/s (transfer: {:.2} MB/s)",
                                streams, w, c_kb, run_idx, num_runs, res.throughput_mb_s, res.transfer_mb_s
                            );
                            runs.push(res);
                        }
                        Err(err) => {
                            println!(
                                "  Streams: {} | Window: {:>3} | Chunk: {:>3} KB | Run #{}/{}: FAILED ({})",
                                streams, w, c_kb, run_idx, num_runs, err
                            );
                        }
                    }
                }

                if !runs.is_empty() {
                    let summary = calculate_summary(streams, size_mb, latency_ms, runs);
                    let samples_str = summary
                        .runs
                        .iter()
                        .map(|r| format!("{:.2}", r.throughput_mb_s))
                        .collect::<Vec<_>>()
                        .join(", ");
                    println!(
                        "| {} | {} | {} KB | **{:.2}** | {:.2} | {:.2} | {:.1} | {:.1} | [{}] |",
                        streams, w, c_kb, summary.median_mb_s, summary.median_transfer_mb_s, summary.stddev_mb_s, summary.median_ttfb_ms, summary.peak_rss_mb, samples_str
                    );
                    stream_results.push((w, c_kb, summary));
                }
            }
        }

        stream_results.sort_by(|a, b| b.2.median_mb_s.partial_cmp(&a.2.median_mb_s).unwrap());
        if !stream_results.is_empty() {
            let (best_w, best_c, best_summary) = &stream_results[0];
            let worst_summary = &stream_results.last().unwrap().2;
            let spread = (best_summary.median_mb_s - worst_summary.median_mb_s).abs();
            let mean_stddev = stream_results.iter().map(|r| r.2.stddev_mb_s).sum::<f64>() / stream_results.len() as f64;
            if spread >= mean_stddev {
                println!(
                    "\n>>> WINNER (Streams = {}): Window = {}, Chunk Size = {} KB ({:.2} MB/s, spread={:.2} >= stddev={:.2})",
                    streams, best_w, best_c, best_summary.median_mb_s, spread, mean_stddev
                );
            } else {
                println!(
                    "\n>>> NO CLEAR WINNER (Streams = {}): Spread ({:.2} MB/s) < stddev ({:.2} MB/s)",
                    streams, spread, mean_stddev
                );
            }
        }
    }
}

fn run_threshold_sweep_benchmark() {
    println!("============================================================");
    println!("FireSend Phase 1 Threshold Sweep Benchmark");
    println!("============================================================");

    let latencies_ms = [0.0f64, 60.0f64];
    let stream_options = [1usize, 4usize];
    let num_runs = 3usize;

    let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(".bench_server_root");
    fs::create_dir_all(&server_root).expect("create bench server root");

    for &latency_ms in &latencies_ms {
        let sizes_mb: Vec<u64> = if latency_ms == 0.0 {
            vec![16, 32, 64, 128, 256, 512, 1024, 2048]
        } else {
            vec![16, 32, 64, 128, 256]
        };

        for &size_mb in &sizes_mb {
            let size_bytes = size_mb * 1024 * 1024;
            let file_name = format!("bench_{size_mb}mb.bin");
            let path = server_root.join(&file_name);
            create_sparse_payload(&path, size_bytes);
        }

        println!("\n>>> Launching sftp_test_server with latency = {:.0} ms...", latency_ms);
        let server = start_sftp_server(&server_root, latency_ms);
        println!(">>> Server listening on port {}", server.port);

        println!("\n--- Raw Per-Run Executions ({:.0} ms) ---", latency_ms);

        let mut table_rows = Vec::new();

        for &size_mb in &sizes_mb {
            let size_bytes = size_mb * 1024 * 1024;
            let file_name = format!("bench_{size_mb}mb.bin");

            let mut runs_1 = Vec::new();
            let mut runs_4 = Vec::new();

            for &streams in &stream_options {
                for run_idx in 1..=num_runs {
                    match run_single_benchmark(server.port, streams, &file_name, size_bytes) {
                        Ok(res) => {
                            println!(
                                "  Size: {:>4} MB | Latency: {:>2.0} ms | Stream: {} | Run #{}/{}: {:>6.2} MB/s (transfer: {:>6.2} MB/s)",
                                size_mb, latency_ms, streams, run_idx, num_runs, res.throughput_mb_s, res.transfer_mb_s
                            );
                            if streams == 1 {
                                runs_1.push(res);
                            } else {
                                runs_4.push(res);
                            }
                        }
                        Err(e) => {
                            println!(
                                "  Size: {:>4} MB | Latency: {:>2.0} ms | Stream: {} | Run #{}/{}: FAILED ({})",
                                size_mb, latency_ms, streams, run_idx, num_runs, e
                            );
                        }
                    }
                }
            }

            let s1 = if !runs_1.is_empty() {
                calculate_summary(1, size_mb, latency_ms, runs_1)
            } else {
                continue;
            };
            let s4 = if !runs_4.is_empty() {
                calculate_summary(4, size_mb, latency_ms, runs_4)
            } else {
                continue;
            };

            let speedup = if s1.median_mb_s > 0.0 { s4.median_mb_s / s1.median_mb_s } else { 0.0 };
            let s1_samples = s1.runs.iter().map(|r| format!("{:.2}", r.throughput_mb_s)).collect::<Vec<_>>().join(", ");
            let s4_samples = s4.runs.iter().map(|r| format!("{:.2}", r.throughput_mb_s)).collect::<Vec<_>>().join(", ");

            table_rows.push((size_mb, latency_ms, s1.median_mb_s, s4.median_mb_s, speedup, s1_samples, s4_samples));
        }

        println!("\n| Size | Latency | 1 Stream (MB/s) | 4 Streams (MB/s) | Speedup / Ratio | 1 Stream Samples | 4 Streams Samples |");
        println!("|---|---|---|---|---|---|---|");
        for (sz, lat, m1, m4, sp, smp1, smp4) in table_rows {
            println!(
                "| {} MB | {:.0} ms | {:.2} | {:.2} | {:.2}x | [{}] | [{}] |",
                sz, lat, m1, m4, sp, smp1, smp4
            );
        }
    }
}

fn run_single_upload_benchmark(
    port: u16,
    streams: usize,
    file_name: &str,
    size_bytes: u64,
) -> Result<SingleRunResult, String> {
    let bench_runs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/bench_runs");
    fs::create_dir_all(&bench_runs_dir)
        .map_err(|e| format!("create bench_runs_dir: {e}"))?;
    let run_id = Uuid::new_v4().simple().to_string();
    let run_dir = bench_runs_dir.join(format!("run_up_{run_id}"));
    fs::create_dir_all(&run_dir)
        .map_err(|e| format!("create run_dir: {e}"))?;
    let db_path = run_dir.join("bench.sqlite");
    app_db::init(&db_path).map_err(|e| format!("app_db::init: {e}"))?;

    let state = Arc::new(AppState {
        db_path: db_path.clone(),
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
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    let profile_id = "bench_profile_up";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Bench Profile Up".to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            large_file_streams: Some(streams as i64),
            large_file_parallel_threshold_mb: Some(4),
            session_pool_size: Some(if streams == 1 { 1 } else { 64 }),
            retry_cap: Some(1),
            pipeline_depth: Some(128),
            sftp_request_kib: Some(64),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile)?;

    let prof_rec = app_db::list_profiles(&state.db_path)?
        .into_iter()
        .find(|p| p.id == profile_id)
        .ok_or_else(|| "Profile not found".to_string())?;

    prime_session_pool(
        &state,
        &prof_rec,
        Some(Arc::new(SecretString::new("pass".to_string().into()))),
        None,
        None,
    );
    thread::sleep(Duration::from_millis(150));

    let local_file = run_dir.join(file_name);
    create_sparse_payload(&local_file, size_bytes);
    let local_file_str = local_file.to_string_lossy().to_string();

    let transfer_id = format!("bench_up_{}", Uuid::new_v4().simple());
    let remote_temp_path = format!("{file_name}.firesend-part-{transfer_id}");

    let item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: profile_id.to_string(),
        name: file_name.to_string(),
        direction: "up".to_string(),
        status: "queued".to_string(),
        local_path: Some(local_file_str.clone()),
        remote_path: file_name.to_string(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: Some(remote_temp_path.clone()),
        transport_mode: if streams == 1 { Some("single".to_string()) } else { None },
        stream_count: Some(streams as i64),
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: size_bytes,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: false,
        session_label: None,
        resume_capable: true,
        error: None,
        attempts: 1,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };
    app_db::upsert_transfer(&state.db_path, profile_id, &item, None, Some(&remote_temp_path))?;

    let start_time = Instant::now();
    let observer = Arc::new(BenchObserver::new(start_time));

    firesend_desktop::transfer::run_upload(observer.clone(), state.clone(), item, profile_id.to_string());

    let mut peak_rss = get_process_memory_mb();
    let timeout = Duration::from_secs(600);

    while !observer.completed.load(Ordering::SeqCst) {
        if let Some(err) = observer.error.lock().unwrap().clone() {
            return Err(format!("Upload failed: {err}"));
        }
        if start_time.elapsed() > timeout {
            return Err("Upload benchmark timed out".into());
        }
        let current_rss = get_process_memory_mb();
        if current_rss > peak_rss {
            peak_rss = current_rss;
        }
        thread::sleep(Duration::from_millis(5));
    }

    let elapsed = start_time.elapsed().as_secs_f64().max(0.0001);
    let throughput_mb_s = (size_bytes as f64 / (1024.0 * 1024.0)) / elapsed;
    let total_elapsed_ms = elapsed * 1000.0;

    let _ = fs::remove_file(&local_file);
    let _ = fs::remove_dir_all(&run_dir);

    Ok(SingleRunResult {
        throughput_mb_s,
        peak_rss_mb: peak_rss,
        ttfb_ms: 0.0,
        connect_ms: 0.0,
        sftp_open_ms: 0.0,
        first_read_ms: 0.0,
        last_read_ms: 0.0,
        hash_ms: 0.0,
        rename_ms: 0.0,
        total_elapsed_ms,
        transfer_mb_s: throughput_mb_s,
    })
}

fn run_list10k_benchmark(port: u16, server_root: &Path) -> Result<f64, String> {
    let list_dir = server_root.join("list10k_dir");
    fs::create_dir_all(&list_dir).map_err(|e| e.to_string())?;
    for i in 0..10_000 {
        let fpath = list_dir.join(format!("file_{:05}.txt", i));
        if !fpath.exists() {
            let _ = fs::File::create(&fpath);
        }
    }

    let bench_runs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/bench_runs");
    let run_id = Uuid::new_v4().simple().to_string();
    let run_dir = bench_runs_dir.join(format!("run_list_{run_id}"));
    fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;
    let db_path = run_dir.join("bench.sqlite");
    app_db::init(&db_path).map_err(|e| e.to_string())?;

    let state = Arc::new(AppState {
        db_path: db_path.clone(),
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
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    let profile_id = "bench_profile_list";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Bench Profile List".to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        protocol: Some(Some("sftp".to_string())),
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile)?;
    let prof_rec = app_db::list_profiles(&state.db_path)?
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();
    prime_session_pool(&state, &prof_rec, Some(Arc::new(SecretString::new("pass".into()))), None, None);
    thread::sleep(Duration::from_millis(150));

    let start_time = Instant::now();
    let res = firesend_desktop::russh_client::with_russh_transfer_sftp_sync(
        &state,
        profile_id,
        |mut stream| async move {
            firesend_desktop::russh_client::russh_remote_list(&mut stream, "/list10k_dir").await
        },
    )?;
    let elapsed_ms = start_time.elapsed().as_secs_f64() * 1000.0;
    println!(">>> Listed {} items in {:.1} ms ({:.0} entries/s)", res.list.len(), elapsed_ms, res.list.len() as f64 / (elapsed_ms / 1000.0));
    let _ = fs::remove_dir_all(&run_dir);
    Ok(elapsed_ms)
}

fn run_delete500_benchmark(port: u16, server_root: &Path) -> Result<f64, String> {
    let del_dir = server_root.join("delete500_dir");
    fs::create_dir_all(&del_dir).map_err(|e| e.to_string())?;
    for i in 0..500 {
        let fpath = del_dir.join(format!("del_{:03}.txt", i));
        let _ = fs::File::create(&fpath);
    }

    let bench_runs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/bench_runs");
    let run_id = Uuid::new_v4().simple().to_string();
    let run_dir = bench_runs_dir.join(format!("run_del_{run_id}"));
    fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;
    let db_path = run_dir.join("bench.sqlite");
    app_db::init(&db_path).map_err(|e| e.to_string())?;

    let state = Arc::new(AppState {
        db_path: db_path.clone(),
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
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    let profile_id = "bench_profile_del";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Bench Profile Del".to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        protocol: Some(Some("sftp".to_string())),
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile)?;
    let prof_rec = app_db::list_profiles(&state.db_path)?
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();
    prime_session_pool(&state, &prof_rec, Some(Arc::new(SecretString::new("pass".into()))), None, None);
    thread::sleep(Duration::from_millis(150));

    let start_time = Instant::now();
    firesend_desktop::russh_client::with_russh_transfer_sftp_sync(
        &state,
        profile_id,
        |mut stream| async move {
            firesend_desktop::russh_client::russh_remove_recursive(&mut stream, "/delete500_dir").await
        },
    )?;
    let elapsed_ms = start_time.elapsed().as_secs_f64() * 1000.0;
    println!(">>> Deleted 500 files in {:.1} ms", elapsed_ms);
    let _ = fs::remove_dir_all(&run_dir);
    Ok(elapsed_ms)
}

fn run_prop_c2s_benchmark(port: u16, server_root: &Path) -> Result<f64, String> {
    let c2s_dir = server_root.join("c2s_remote");
    let _ = fs::remove_dir_all(&c2s_dir);
    fs::create_dir_all(&c2s_dir).map_err(|e| e.to_string())?;

    let bench_runs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/bench_runs");
    let run_id = Uuid::new_v4().simple().to_string();
    let run_dir = bench_runs_dir.join(format!("run_c2s_{run_id}"));
    fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;
    let db_path = run_dir.join("bench.sqlite");
    app_db::init(&db_path).map_err(|e| e.to_string())?;

    let state = Arc::new(AppState {
        db_path: db_path.clone(),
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
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    let profile_id = "bench_profile_c2s";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Bench Profile C2S".to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            large_file_streams: Some(1),
            session_pool_size: Some(16),
            pipeline_depth: Some(128),
            sftp_request_kib: Some(64),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile)?;
    let prof_rec = app_db::list_profiles(&state.db_path)?
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();
    prime_session_pool(&state, &prof_rec, Some(Arc::new(SecretString::new("pass".into()))), None, None);

    // Warm up the russh SFTP session pool BEFORE starting the timer
    let pool = firesend_desktop::ssh::ensure_session_pool(&state, profile_id)?;
    tauri::async_runtime::block_on(async {
        let _ = firesend_desktop::russh_client::russh_pool_prewarm_sftp(&pool).await;
    });

    let file_name = "prop_c2s_test.txt";
    let local_file = run_dir.join(file_name);

    let start_time = Instant::now();
    fs::write(&local_file, b"FireSend C2S Zero-Lag Propagation Benchmark Payload\n").map_err(|e| e.to_string())?;

    let size_bytes = fs::metadata(&local_file).map(|m| m.len()).unwrap_or(0);
    let remote_path = format!("/c2s_remote/{file_name}");
    let temp_remote = format!("{remote_path}.firesend-sync-tmp-{}", Uuid::new_v4().simple());

    let local_file_clone = local_file.clone();
    let temp_remote_clone = temp_remote.clone();
    let remote_path_clone = remote_path.clone();

    // Fast-path: small delta inline upload over pre-warmed pooled stream
    let upload_res = firesend_desktop::russh_client::with_russh_transfer_sftp_sync(
        state.as_ref(),
        profile_id,
        |mut stream| async move {
            let contents = tokio::fs::read(&local_file_clone).await.map_err(|e| e.to_string())?;
            firesend_desktop::russh_client::russh_remote_write_file_from_reader(
                &mut stream,
                &temp_remote_clone,
                &mut &contents[..],
            )
            .await?;
            firesend_desktop::russh_client::russh_remote_rename_direct(
                &mut stream,
                &temp_remote_clone,
                &remote_path_clone,
            )
            .await
        },
    );
    upload_res?;

    let dest_file = c2s_dir.join(file_name);
    let mut verified = false;
    for _ in 0..100 {
        if dest_file.exists() && fs::metadata(&dest_file).map(|m| m.len()).unwrap_or(0) == size_bytes {
            verified = true;
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    if !verified {
        return Err("Remote file was not committed on server in time".to_string());
    }

    let elapsed_ms = start_time.elapsed().as_secs_f64() * 1000.0;
    println!(">>> Warm C->S propagation confirmed in {:.1} ms", elapsed_ms);
    let _ = fs::remove_dir_all(&run_dir);
    Ok(elapsed_ms)
}

fn run_prop_s2c_benchmark(port: u16, server_root: &Path) -> Result<f64, String> {
    let s2c_dir = server_root.join("s2c_remote");
    fs::create_dir_all(&s2c_dir).map_err(|e| e.to_string())?;

    let bench_runs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/bench_runs");
    let run_id = Uuid::new_v4().simple().to_string();
    let run_dir = bench_runs_dir.join(format!("run_s2c_{run_id}"));
    fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;
    let db_path = run_dir.join("bench.sqlite");
    app_db::init(&db_path).map_err(|e| e.to_string())?;

    let state = Arc::new(AppState {
        db_path: db_path.clone(),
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
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    let profile_id = "bench_profile_s2c";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Bench Profile S2C".to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        protocol: Some(Some("sftp".to_string())),
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile)?;
    let prof_rec = app_db::list_profiles(&state.db_path)?
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();
    prime_session_pool(&state, &prof_rec, Some(Arc::new(SecretString::new("pass".into()))), None, None);
    thread::sleep(Duration::from_millis(150));

    // Baseline directory listing over pooled SFTP
    let _ = firesend_desktop::russh_client::with_russh_transfer_sftp_sync(
        &state,
        profile_id,
        |mut stream| async move {
            firesend_desktop::russh_client::russh_remote_list(&mut stream, "/s2c_remote").await
        },
    )?;

    // Server mutates remote file
    let remote_file = s2c_dir.join("remote_mutation.txt");
    let start_time = Instant::now();
    fs::write(&remote_file, b"Server-side mutation event").map_err(|e| e.to_string())?;

    // Client detects change over pooled SFTP fingerprint
    let mut detected = false;
    for _ in 0..100 {
        let list_res = firesend_desktop::russh_client::with_russh_transfer_sftp_sync(
            &state,
            profile_id,
            |mut stream| async move {
                firesend_desktop::russh_client::russh_remote_list(&mut stream, "/s2c_remote").await
            },
        );
        if let Ok(payload) = list_res {
            if payload.list.iter().any(|e| e.name == "remote_mutation.txt") {
                detected = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }

    if !detected {
        return Err("S->C propagation detection timed out".to_string());
    }

    let elapsed_ms = start_time.elapsed().as_secs_f64() * 1000.0;
    println!(">>> S->C propagation detected in {:.1} ms", elapsed_ms);
    let _ = fs::remove_dir_all(&run_dir);
    Ok(elapsed_ms)
}

fn run_relay_benchmark(
    port_a: u16,
    port_b: u16,
    _root_a: &Path,
    root_b: &Path,
    file_name: &str,
    size_bytes: u64,
) -> Result<(f64, f64), String> {
    let bench_runs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/bench_runs");
    let run_id = Uuid::new_v4().simple().to_string();
    let run_dir = bench_runs_dir.join(format!("run_relay_{run_id}"));
    fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;
    let db_path = run_dir.join("bench.sqlite");
    app_db::init(&db_path).map_err(|e| e.to_string())?;

    let state = Arc::new(AppState {
        db_path: db_path.clone(),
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
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    let src_profile_id = "bench_profile_src";
    let src_profile = ProfileInput {
        id: Some(src_profile_id.to_string()),
        name: "Bench Server A (Source)".to_string(),
        host: "127.0.0.1".to_string(),
        port: port_a as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            pipeline_depth: Some(128),
            sftp_request_kib: Some(64),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &src_profile)?;

    let dst_profile_id = "bench_profile_dst";
    let dst_profile = ProfileInput {
        id: Some(dst_profile_id.to_string()),
        name: "Bench Server B (Dest)".to_string(),
        host: "127.0.0.2".to_string(),
        port: port_b as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings {
            pipeline_depth: Some(128),
            sftp_request_kib: Some(64),
            ..TransferSettings::default()
        },
        protocol: Some(Some("sftp".to_string())),
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &dst_profile)?;

    let src_rec = app_db::list_profiles(&state.db_path)?
        .into_iter()
        .find(|p| p.id == src_profile_id)
        .unwrap();
    prime_session_pool(&state, &src_rec, Some(Arc::new(SecretString::new("pass".into()))), None, None);

    let dst_rec = app_db::list_profiles(&state.db_path)?
        .into_iter()
        .find(|p| p.id == dst_profile_id)
        .unwrap();
    prime_session_pool(&state, &dst_rec, Some(Arc::new(SecretString::new("pass".into()))), None, None);

    let pool_a = firesend_desktop::ssh::ensure_session_pool(&state, src_profile_id)?;
    let pool_b = firesend_desktop::ssh::ensure_session_pool(&state, dst_profile_id)?;
    tauri::async_runtime::block_on(async {
        let _ = firesend_desktop::russh_client::russh_pool_prewarm_sftp(&pool_a).await;
        let _ = firesend_desktop::russh_client::russh_pool_prewarm_sftp(&pool_b).await;
    });

    let source_remote = format!("/{file_name}");
    let dest_remote = format!("/{file_name}");
    let transfer_id = format!("bench_relay_{}", Uuid::new_v4().simple());
    let remote_temp = format!("{dest_remote}.firesend-relay-{transfer_id}");

    let mut item = TransferListItem {
        id: transfer_id.clone(),
        profile_id: dst_profile_id.to_string(),
        name: file_name.to_string(),
        direction: "relay".to_string(),
        status: "queued".to_string(),
        local_path: None,
        remote_path: dest_remote.clone(),
        remote_source_path: Some(source_remote.clone()),
        source_profile_id: Some(src_profile_id.to_string()),
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: Some(remote_temp.clone()),
        transport_mode: Some("single".to_string()),
        stream_count: Some(1),
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size: size_bytes,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: false,
        session_label: Some("relay".to_string()),
        resume_capable: true,
        error: None,
        attempts: 1,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };

    let start_time = Instant::now();
    let observer: Arc<dyn TransferObserver> = Arc::new(BenchObserver::new(start_time));
    firesend_desktop::transfer::run_russh_pipelined_relay(
        &observer,
        &state,
        &mut item,
        src_profile_id,
        dst_profile_id,
        &source_remote,
        &remote_temp,
        size_bytes,
    )?;

    let elapsed_ms = start_time.elapsed().as_secs_f64() * 1000.0;
    let throughput_mb_s = (size_bytes as f64 / 1_048_576.0) / (elapsed_ms / 1000.0);

    // Verify file on destination server B
    let dst_file = root_b.join(file_name);
    if !dst_file.exists() {
        return Err("Destination file does not exist on Server B".to_string());
    }
    let dst_len = fs::metadata(&dst_file).map(|m| m.len()).unwrap_or(0);
    if dst_len != size_bytes {
        return Err(format!("Destination file size mismatch: expected {size_bytes}, got {dst_len}"));
    }

    println!(">>> Pipelined Relay confirmed: {size_bytes} bytes in {:.1} ms ({:.2} MB/s)", elapsed_ms, throughput_mb_s);
    let _ = fs::remove_dir_all(&run_dir);
    Ok((elapsed_ms, throughput_mb_s))
}

fn run_mono256mb_benchmark(port: u16, server_root: &Path) -> Result<(f64, f64, f64), String> {
    let size_bytes = 256 * 1024 * 1024;
    let file_name = "bench_mono_256mb.bin";
    let server_file = server_root.join(file_name);
    create_sparse_payload(&server_file, size_bytes);

    // 1. Measure NTFS preallocation zero-stall
    let bench_runs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/bench_runs");
    let _ = fs::create_dir_all(&bench_runs_dir);
    let run_id = Uuid::new_v4().simple().to_string();
    let run_dir = bench_runs_dir.join(format!("run_mono_{run_id}"));
    let _ = fs::create_dir_all(&run_dir);
    let prealloc_path = run_dir.join("prealloc_test.bin");
    let pf = fs::File::create(&prealloc_path).map_err(|e| format!("Create prealloc file: {e}"))?;
    let t_pre = Instant::now();
    firesend_desktop::transfer::preallocate_file_zero_stall(&pf, size_bytes)?;
    let prealloc_ms = t_pre.elapsed().as_secs_f64() * 1000.0;
    drop(pf);
    let _ = fs::remove_file(&prealloc_path);

    // 2. Measure download
    let dl_res = run_single_benchmark(port, 1, file_name, size_bytes)?;
    let download_mb_s = dl_res.throughput_mb_s;

    // 3. Measure upload
    let ul_res = run_single_upload_benchmark(port, 1, file_name, size_bytes)?;
    let upload_mb_s = ul_res.throughput_mb_s;

    let _ = fs::remove_dir_all(&run_dir);
    Ok((prealloc_ms, download_mb_s, upload_mb_s))
}

fn run_tree10k_benchmark(port: u16, _server_root: &Path) -> Result<(f64, f64, f64, f64, f64), String> {
    let bench_runs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/bench_runs");
    let _ = fs::create_dir_all(&bench_runs_dir);
    let run_id = Uuid::new_v4().simple().to_string();
    let run_dir = bench_runs_dir.join(format!("run_tree_{run_id}"));
    let _ = fs::create_dir_all(&run_dir);
    let db_path = run_dir.join("bench.sqlite");
    app_db::init(&db_path).map_err(|e| format!("app_db::init: {e}"))?;

    let state = Arc::new(AppState {
        db_path: db_path.clone(),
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
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    let profile_id = "bench_profile_tree";
    let profile = ProfileInput {
        id: Some(profile_id.to_string()),
        name: "Bench Profile Tree".to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/".to_string(),
        allow_remote_exec: false,
        protocol: Some(Some("sftp".to_string())),
        ..Default::default()
    };
    app_db::save_profile(&state.db_path, &profile)?;
    let prof_rec = app_db::list_profiles(&state.db_path)?
        .into_iter()
        .find(|p| p.id == profile_id)
        .unwrap();
    prime_session_pool(&state, &prof_rec, Some(Arc::new(SecretString::new("pass".into()))), None, None);
    thread::sleep(Duration::from_millis(150));

    let pool = firesend_desktop::ssh::ensure_session_pool(&state, profile_id)?;

    // Create 200 folders and 2,000 small (4 KB) files
    let local_tree = run_dir.join("local_tree");
    fs::create_dir_all(&local_tree).map_err(|e| format!("Create local_tree: {e}"))?;

    let payload_4kb = vec![0x5au8; 4096];
    let mut all_dirs = Vec::with_capacity(200);
    let mut all_files = Vec::with_capacity(2000);

    // 20 top-level dirs, each containing 10 subdirs = 200 directories
    for d1 in 0..20 {
        for d2 in 0..10 {
            let rel_dir = format!("dir_{:02}/sub_{:02}", d1, d2);
            let dir_path = local_tree.join(&rel_dir);
            fs::create_dir_all(&dir_path).map_err(|e| format!("create dir: {e}"))?;
            all_dirs.push(format!("/tree10k_remote/{rel_dir}"));

            // 10 files per directory = 2,000 files
            for f in 0..10 {
                let file_name = format!("file_{:02}.dat", f);
                let file_path = dir_path.join(&file_name);
                fs::write(&file_path, &payload_4kb).map_err(|e| format!("write file: {e}"))?;
                let remote_target = format!("/tree10k_remote/{rel_dir}/{file_name}");
                all_files.push((file_path, remote_target));
            }
        }
    }

    // (a) walk_local_sync
    let cancel_flag = AtomicBool::new(false);
    let t_walk_local = Instant::now();
    let local_items = firesend_desktop::sync_plan::walk_local_sync(&local_tree, &cancel_flag, None)?;
    let walk_local_ms = t_walk_local.elapsed().as_secs_f64() * 1000.0;
    println!(">>> (a) walk_local_sync found {} items in {:.1} ms", local_items.len(), walk_local_ms);

    // (b) prepare_remote_upload_dirs_pipelined
    let t_mkdir = Instant::now();
    tauri::async_runtime::block_on(async {
        firesend_desktop::transfer::upload::prepare_remote_upload_dirs_pipelined(&pool, &all_dirs).await
    })?;
    let mkdir_pipelined_ms = t_mkdir.elapsed().as_secs_f64() * 1000.0;
    println!(">>> (b) prepare_remote_upload_dirs_pipelined created 200 dirs in {:.1} ms", mkdir_pipelined_ms);

    // (c) russh_upload_small_files_pipelined
    let t_small_up = Instant::now();
    let uploaded_bytes = tauri::async_runtime::block_on(async {
        firesend_desktop::transfer::upload::russh_upload_small_files_pipelined(&pool, &all_files).await
    })?;
    let small_upload_ms = t_small_up.elapsed().as_secs_f64() * 1000.0;
    println!(">>> (c) russh_upload_small_files_pipelined uploaded {} bytes (2,000 files) in {:.1} ms", uploaded_bytes, small_upload_ms);

    // (d) russh_walk_tree_multiplexed_bfs
    let t_remote_walk = Instant::now();
    let remote_entries = firesend_desktop::russh_client::with_russh_transfer_sftp_sync(
        &state,
        profile_id,
        |mut stream| async move {
            firesend_desktop::russh_client::russh_walk_tree_multiplexed_bfs(&mut stream, "/tree10k_remote").await
        },
    )?;
    let remote_walk_bfs_ms = t_remote_walk.elapsed().as_secs_f64() * 1000.0;
    println!(">>> (d) russh_walk_tree_multiplexed_bfs discovered {} entries in {:.1} ms", remote_entries.entries.len(), remote_walk_bfs_ms);

    // (e) delete_path_recursive_russh (via russh_remove_recursive)
    let t_remote_del = Instant::now();
    firesend_desktop::russh_client::with_russh_transfer_sftp_sync(
        &state,
        profile_id,
        |mut stream| async move {
            firesend_desktop::russh_client::russh_remove_recursive(&mut stream, "/tree10k_remote").await
        },
    )?;
    let remote_delete_ms = t_remote_del.elapsed().as_secs_f64() * 1000.0;
    println!(">>> (e) delete_path_recursive_russh deleted tree in {:.1} ms", remote_delete_ms);

    let _ = fs::remove_dir_all(&run_dir);
    Ok((walk_local_ms, mkdir_pipelined_ms, small_upload_ms, remote_walk_bfs_ms, remote_delete_ms))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut cli_size_mb: Option<u64> = None;
    let mut cli_latency_ms: Option<f64> = None;
    let mut cli_streams: usize = 1;
    let mut cli_op: String = "download".to_string();

    let mut arg_idx = 1;
    while arg_idx < args.len() {
        match args[arg_idx].as_str() {
            "--op" => {
                if arg_idx + 1 < args.len() {
                    cli_op = args[arg_idx + 1].clone();
                    arg_idx += 1;
                }
            }
            "--size-mb" => {
                if arg_idx + 1 < args.len() {
                    cli_size_mb = args[arg_idx + 1].parse().ok();
                    arg_idx += 1;
                }
            }
            "--latency-ms" => {
                if arg_idx + 1 < args.len() {
                    cli_latency_ms = args[arg_idx + 1].parse().ok();
                    arg_idx += 1;
                }
            }
            "--streams" if arg_idx + 1 < args.len() => {
                cli_streams = args[arg_idx + 1].parse().unwrap_or(1);
                arg_idx += 1;
            }
            _ => {}
        }
        arg_idx += 1;
    }

    if cli_op == "list10k" {
        let latency_ms = cli_latency_ms.unwrap_or(20.0);
        let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".bench_server_root");
        fs::create_dir_all(&server_root).expect("create bench server root");
        let server = start_sftp_server(&server_root, latency_ms);
        let res = run_list10k_benchmark(server.port, &server_root);
        drop(server);
        match res {
            Ok(elapsed_ms) => {
                println!("BENCH_RESULT op=list10k entries=10000 elapsed_ms={:.1}", elapsed_ms);
                return;
            }
            Err(e) => {
                eprintln!("BENCH_ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    if cli_op == "delete500" {
        let latency_ms = cli_latency_ms.unwrap_or(20.0);
        let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".bench_server_root");
        fs::create_dir_all(&server_root).expect("create bench server root");
        let server = start_sftp_server(&server_root, latency_ms);
        let res = run_delete500_benchmark(server.port, &server_root);
        drop(server);
        match res {
            Ok(elapsed_ms) => {
                println!("BENCH_RESULT op=delete500 files=500 elapsed_ms={:.1}", elapsed_ms);
                return;
            }
            Err(e) => {
                eprintln!("BENCH_ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    if cli_op == "mono256mb" {
        let latency_ms = cli_latency_ms.unwrap_or(20.0);
        let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".bench_server_root");
        fs::create_dir_all(&server_root).expect("create bench server root");
        let server = start_sftp_server(&server_root, latency_ms);
        let res = run_mono256mb_benchmark(server.port, &server_root);
        drop(server);
        let _ = fs::remove_dir_all(&server_root);
        match res {
            Ok((prealloc_ms, download_mb_s, upload_mb_s)) => {
                println!(
                    "BENCH_RESULT op=mono256mb prealloc_ms={:.2} download_mb_s={:.2} upload_mb_s={:.2}",
                    prealloc_ms, download_mb_s, upload_mb_s
                );
                return;
            }
            Err(e) => {
                eprintln!("BENCH_ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    if cli_op == "tree10k" {
        let latency_ms = cli_latency_ms.unwrap_or(20.0);
        let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".bench_server_root");
        fs::create_dir_all(&server_root).expect("create bench server root");
        let server = start_sftp_server(&server_root, latency_ms);
        let res = run_tree10k_benchmark(server.port, &server_root);
        drop(server);
        let _ = fs::remove_dir_all(&server_root);
        match res {
            Ok((walk_local_ms, mkdir_pipelined_ms, small_upload_ms, remote_walk_bfs_ms, remote_delete_ms)) => {
                println!(
                    "BENCH_RESULT op=tree10k walk_local_ms={:.1} mkdir_pipelined_ms={:.1} small_upload_ms={:.1} remote_walk_bfs_ms={:.1} remote_delete_ms={:.1}",
                    walk_local_ms, mkdir_pipelined_ms, small_upload_ms, remote_walk_bfs_ms, remote_delete_ms
                );
                return;
            }
            Err(e) => {
                eprintln!("BENCH_ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    if cli_op == "prop_c2s" {
        let latency_ms = cli_latency_ms.unwrap_or(20.0);
        let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".bench_server_root");
        fs::create_dir_all(&server_root).expect("create bench server root");
        let server = start_sftp_server(&server_root, latency_ms);
        let res = run_prop_c2s_benchmark(server.port, &server_root);
        drop(server);
        match res {
            Ok(elapsed_ms) => {
                println!("BENCH_RESULT op=prop_c2s elapsed_ms={:.1}", elapsed_ms);
                return;
            }
            Err(e) => {
                eprintln!("BENCH_ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    if cli_op == "prop_s2c" {
        let latency_ms = cli_latency_ms.unwrap_or(20.0);
        let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".bench_server_root");
        fs::create_dir_all(&server_root).expect("create bench server root");
        let server = start_sftp_server(&server_root, latency_ms);
        let res = run_prop_s2c_benchmark(server.port, &server_root);
        drop(server);
        match res {
            Ok(elapsed_ms) => {
                println!("BENCH_RESULT op=prop_s2c elapsed_ms={:.1}", elapsed_ms);
                return;
            }
            Err(e) => {
                eprintln!("BENCH_ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    if cli_op == "relay" {
        let latency_ms = cli_latency_ms.unwrap_or(20.0);
        let size_mb = cli_size_mb.unwrap_or(64);
        let size_bytes = size_mb * 1024 * 1024;
        let file_name = format!("bench_relay_{size_mb}mb.bin");

        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let root_a = repo_root.join(".bench_server_root_a");
        let root_b = repo_root.join(".bench_server_root_b");
        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);
        fs::create_dir_all(&root_a).expect("create root a");
        fs::create_dir_all(&root_b).expect("create root b");

        let payload_path = root_a.join(&file_name);
        create_sparse_payload(&payload_path, size_bytes);

        let server = start_dual_sftp_server(&root_a, &root_b, latency_ms);
        let res = run_relay_benchmark(server.port, server.port_b.unwrap(), &root_a, &root_b, &file_name, size_bytes);
        drop(server);
        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);

        match res {
            Ok((elapsed_ms, throughput_mb_s)) => {
                println!(
                    "BENCH_RESULT op=relay size_mb={} elapsed_ms={:.1} throughput_mb_s={:.2}",
                    size_mb, elapsed_ms, throughput_mb_s
                );
                return;
            }
            Err(e) => {
                eprintln!("BENCH_ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    if let Some(size_mb) = cli_size_mb {
        let latency_ms = cli_latency_ms.unwrap_or(60.0);
        let size_bytes = size_mb * 1024 * 1024;
        let file_name = format!("bench_{size_mb}mb.bin");

        println!("------------------------------------------------------------");
        println!("FireSend Realistic Benchmark Profile:");
        println!("  Operation:       {cli_op}");
        println!("  Payload Size:    {size_mb} MB");
        println!("  Simulated RTT:   {latency_ms:.1} ms (Realistic WAN link)");
        println!("  Streams:         {cli_streams}");
        println!("  SSH Window:      32 MiB (Pack Omega)");
        println!("  Packet Chunk:    256 KiB");
        println!("------------------------------------------------------------");

        let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".bench_server_root");
        fs::create_dir_all(&server_root).expect("create bench server root");
        let path = server_root.join(&file_name);
        create_sparse_payload(&path, size_bytes);

        let server = start_sftp_server(&server_root, latency_ms);
        let res = if cli_op == "upload" {
            run_single_upload_benchmark(server.port, cli_streams, &file_name, size_bytes)
        } else {
            run_single_benchmark(server.port, cli_streams, &file_name, size_bytes)
        };
        drop(server);
        match res {
            Ok(res) => {
                println!(
                    "BENCH_RESULT throughput={:.2} rss={:.1} elapsed_ms={:.1} connect_ms={:.1} transfer_mb_s={:.2}",
                    res.throughput_mb_s, res.peak_rss_mb, res.total_elapsed_ms, res.connect_ms, res.transfer_mb_s
                );
                println!(
                    "BENCH_JSON:{{\"throughput_mb_s\":{:.2},\"peak_rss_mb\":{:.1},\"elapsed_ms\":{:.1},\"connect_ms\":{:.1},\"transfer_mb_s\":{:.2}}}",
                    res.throughput_mb_s, res.peak_rss_mb, res.total_elapsed_ms, res.connect_ms, res.transfer_mb_s
                );
                return;
            }
            Err(e) => {
                eprintln!("BENCH_ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    if std::env::var("BENCH_MODE").as_deref() == Ok("timeout_repro") {
        run_timeout_repro_loop();
        return;
    }
    if std::env::var("BENCH_MODE").as_deref() == Ok("ab_toggle") {
        run_ab_toggle_benchmark();
        return;
    }
    if std::env::var("BENCH_MODE").as_deref() == Ok("window_tuning") {
        run_window_tuning_benchmark();
        return;
    }
    if std::env::var("BENCH_MODE").as_deref() == Ok("threshold_sweep") {
        run_threshold_sweep_benchmark();
        return;
    }

    println!("============================================================");
    println!("FireSend Phase 1 Benchmark Harness (Measurement)");
    println!("============================================================");

    let stream_options: Vec<usize> = std::env::var("BENCH_STREAMS")
        .ok()
        .map(|s| s.split(',').filter_map(|x| x.trim().parse().ok()).collect())
        .filter(|v: &Vec<usize>| !v.is_empty())
        .unwrap_or_else(|| vec![1, 2, 4, 8]);

    let size_options_mb: Vec<u64> = std::env::var("BENCH_SIZES_MB")
        .ok()
        .map(|s| s.split(',').filter_map(|x| x.trim().parse().ok()).collect())
        .filter(|v: &Vec<u64>| !v.is_empty())
        .unwrap_or_else(|| vec![64u64, 1024u64]);

    let latency_options_ms: Vec<f64> = std::env::var("BENCH_LATENCIES_MS")
        .ok()
        .map(|s| s.split(',').filter_map(|x| x.trim().parse().ok()).collect())
        .filter(|v: &Vec<f64>| !v.is_empty())
        .unwrap_or_else(|| vec![0.0f64, 60.0f64]);

    let num_runs: usize = std::env::var("BENCH_RUNS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(5usize);

    let server_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(".bench_server_root");
    fs::create_dir_all(&server_root).expect("create bench server root");

    // Pre-create payload files
    println!("Preparing benchmark test files on server root...");
    for &size_mb in &size_options_mb {
        let size_bytes = size_mb * 1024 * 1024;
        let file_name = format!("bench_{size_mb}mb.bin");
        let path = server_root.join(&file_name);
        create_sparse_payload(&path, size_bytes);
        println!("  Created/verified: {file_name} ({size_mb} MB)");
    }

    let mut summaries = Vec::new();

    for &latency_ms in &latency_options_ms {
        println!("\n>>> Launching sftp_test_server with latency = {:.0} ms...", latency_ms);
        let server = start_sftp_server(&server_root, latency_ms);
        println!(">>> Server listening on port {}", server.port);

        for &size_mb in &size_options_mb {
            let size_bytes = size_mb * 1024 * 1024;
            let file_name = format!("bench_{size_mb}mb.bin");

            for &streams in &stream_options {
                println!(
                    "\n--- Benchmarking: streams={}, size={}MB, latency={}ms ({} runs) ---",
                    streams, size_mb, latency_ms, num_runs
                );

                let mut cell_runs = Vec::new();
                for run_idx in 1..=num_runs {
                    print!("  Run #{}/{} ... ", run_idx, num_runs);
                    std::io::stdout().flush().unwrap();

                    match run_single_benchmark(server.port, streams, &file_name, size_bytes) {
                        Ok(res) => {
                            println!(
                                "{:.2} MB/s (transfer: {:.2} MB/s) | connect: {:.1}ms | sftp_open: {:.1}ms | first_read: {:.1}ms | last_read: {:.1}ms | hash: {:.1}ms | rename: {:.1}ms | total: {:.1}ms | Peak RSS: {:.1} MB",
                                res.throughput_mb_s,
                                res.transfer_mb_s,
                                res.connect_ms,
                                res.sftp_open_ms,
                                res.first_read_ms,
                                res.last_read_ms,
                                res.hash_ms,
                                res.rename_ms,
                                res.total_elapsed_ms,
                                res.peak_rss_mb
                            );
                            cell_runs.push(res);
                        }
                        Err(err) => {
                            println!("FAILED: {err}");
                        }
                    }
                }

                if !cell_runs.is_empty() {
                    let summary = calculate_summary(streams, size_mb, latency_ms, cell_runs);
                    println!(
                        "  => Median Total: {:.2} MB/s | Median Transfer: {:.2} MB/s | StdDev: {:.2} MB/s | TTFB: {:.1}ms | Peak RSS: {:.1} MB",
                        summary.median_mb_s, summary.median_transfer_mb_s, summary.stddev_mb_s, summary.median_ttfb_ms, summary.peak_rss_mb
                    );
                    summaries.push(summary);
                }
            }
        }
    }

    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("bench-results");
    let _ = fs::create_dir_all(&out_dir);

    let baseline_file = if let Ok(custom) = std::env::var("BENCH_BASELINE_FILE") {
        PathBuf::from(custom)
    } else {
        out_dir.join("phase1-baseline.md")
    };
    let baseline_map = load_baseline_map(&baseline_file);

    // Output Markdown table
    let mut md = String::new();
    let is_baseline_mode = std::env::var("BENCH_BASELINE_MODE").as_deref() == Ok("1");
    if is_baseline_mode {
        md.push_str("# Phase 1 Benchmark Baseline (Same-Harness on main)\n\n");
    } else {
        md.push_str("# Phase 1 Hardened (Pipelined) Benchmark Results\n\n");
    }
    md.push_str("**Environment:** Windows 64-bit, asyncssh local test server with latency injection.\n\n");
    md.push_str("| Streams | Size | Latency | Median Total (MB/s) | Median Transfer (MB/s) | StdDev (MB/s) | Baseline Total (MB/s) | Baseline Transfer (MB/s) | Delta Total (MB/s) | Status | Median TTFB (ms) | Peak RSS (MB) | Raw Samples (MB/s) |\n");
    md.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");

    for s in &summaries {
        let (b_total, b_trans, b_stddev) = baseline_map
            .get(&(s.streams, s.size_mb, s.latency_ms as u64))
            .copied()
            .unwrap_or((0.0, 0.0, 0.0));
        let delta = s.median_mb_s - b_total;
        let pass = if b_total > 0.0 {
            s.median_mb_s >= (b_total - b_stddev)
        } else {
            true
        };
        let status_str = if pass { "PASS" } else { "FAIL" };

        let samples_str = s
            .runs
            .iter()
            .map(|r| format!("{:.2}", r.throughput_mb_s))
            .collect::<Vec<_>>()
            .join(", ");

        md.push_str(&format!(
            "| {} | {} MB | {} ms | **{:.2}** | {:.2} | {:.2} | {:.2} | {:.2} | {:+.2} | {} | {:.1} | {:.1} | [{}] |\n",
            s.streams, s.size_mb, s.latency_ms, s.median_mb_s, s.median_transfer_mb_s, s.stddev_mb_s, b_total, b_trans, delta, status_str, s.median_ttfb_ms, s.peak_rss_mb, samples_str
        ));
    }

    md.push_str("\n\n## Phase Breakdown (Medians in ms)\n\n");
    md.push_str("| Streams | Size | Latency | Connect (ms) | SFTP Open (ms) | First Read (ms) | Last Read (ms) | Hash (ms) | Rename (ms) | Total (ms) |\n");
    md.push_str("|---|---|---|---|---|---|---|---|---|---|\n");

    for s in &summaries {
        md.push_str(&format!(
            "| {} | {} MB | {} ms | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} |\n",
            s.streams, s.size_mb, s.latency_ms, s.median_connect_ms, s.median_sftp_open_ms, s.median_first_read_ms, s.median_last_read_ms, s.median_hash_ms, s.median_rename_ms, s.median_total_ms
        ));
    }

    println!("\n\n=================== MARKDOWN SUMMARY ===================");
    println!("{md}");

    let out_file_name = if let Ok(custom) = std::env::var("BENCH_OUT_FILE") {
        out_dir.join(custom)
    } else if is_baseline_mode {
        out_dir.join("phase1-baseline.md")
    } else {
        out_dir.join("phase1-hardened.md")
    };
    if let Ok(mut f) = File::create(&out_file_name) {
        let _ = f.write_all(md.as_bytes());
        println!("Benchmark recorded to: {}", out_file_name.display());
    }
}
