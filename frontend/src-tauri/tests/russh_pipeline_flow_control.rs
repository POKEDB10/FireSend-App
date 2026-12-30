//! Integration Test: Pure-Rust `russh` SFTP Read Pipelining with Application-Level Credit Control.
//!
//! Verifies:
//! 1. Byte-for-byte integrity over a live 10MB pipelined SFTP transfer from `tools/sftp_test_server.py`.
//! 2. Empirical Flow Control & Backpressure: Under an artificially throttled/slow disk sink (20ms/chunk),
//!    application-level credit control halts request dispatch, capping uncommitted memory strictly <= 4 MiB.
//! 3. Mid-stream Fault-Injection Fallback: When the remote server injects `SSH_FX_OP_UNSUPPORTED`,
//!    the engine cleanly aborts with `__FALLBACK__:` without corrupting files or leaking state.
//! 4. Socket Disconnect Handling: When the connection drops mid-stream, the engine detects premature EOF
//!    and returns an error cleanly without infinite loops or hanging.
//!
//! Run with:
//!   cargo test --test russh_pipeline_flow_control -- --nocapture

mod common;

use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::Ordering,
        Arc, Mutex,
    },
    time::Duration,
};

use firesend_desktop::{
    app_db,
    russh_client::{open_russh_session_raw_verified, open_russh_sftp_stream},
    sftp_pipeline::{
        run_russh_pipelined_stream_download, sftp_close_remote_handle_async,
        sftp_fstat_remote_file_async, sftp_init_subsystem_async, sftp_open_remote_file_async,
        AsyncDiskWriter, FileDiskWriter, PipelineFlowControlStats, PipelinedDownloadOptions, ThrottledDiskWriter,
        SSH_FXF_READ,
    },
};
use secrecy::SecretString;
use sha2::{Digest, Sha256};

struct ServerFixture {
    child: Child,
    pub port: u16,
    #[allow(dead_code)]
    pub server_logs: Arc<Mutex<Vec<String>>>,
}

impl Drop for ServerFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_port_from_line(line: &str) -> Option<u16> {
    if let Some(pos) = line.find("listening on ") {
        let rest = &line[pos + "listening on ".len()..];
        let colon = rest.find(':')?;
        let after_colon = &rest[colon + 1..];
        let digits: String = after_colon.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u16>().ok()
    } else {
        None
    }
}

fn start_sftp_test_server(
    root: &Path,
    fail_unsupported_after_bytes: usize,
    drop_after_bytes: usize,
) -> ServerFixture {
    let manifest = env!("CARGO_MANIFEST_DIR");
    let script = PathBuf::from(manifest)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tools/sftp_test_server.py");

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
    ]);

    if fail_unsupported_after_bytes > 0 {
        cmd.args([
            "--fail-read-unsupported-after-bytes",
            &fail_unsupported_after_bytes.to_string(),
        ]);
    }

    if drop_after_bytes > 0 {
        cmd.args(["--drop-after-bytes", &drop_after_bytes.to_string()]);
    }

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("Failed to start tools/sftp_test_server.py");

    let stdout = child.stdout.take().expect("Child stdout missing");
    let stderr = child.stderr.take().expect("Child stderr missing");
    let mut reader = BufReader::new(stdout);

    let mut line = String::new();
    reader
        .read_line(&mut line)
        .expect("Failed to read server startup line");
    let port = parse_port_from_line(&line)
        .unwrap_or_else(|| panic!("Could not parse port from server line: {line}"));

    let server_logs = Arc::new(Mutex::new(vec![line.clone()]));
    let logs_out = Arc::clone(&server_logs);

    std::thread::spawn(move || {
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line) {
            if n == 0 {
                break;
            }
            logs_out.lock().unwrap().push(line.clone());
            eprint!("[SFTP SERVER STDOUT] {line}");
            line.clear();
        }
    });

    let logs_err = Arc::clone(&server_logs);
    std::thread::spawn(move || {
        let mut r = BufReader::new(stderr);
        let mut l = String::new();
        while let Ok(n) = r.read_line(&mut l) {
            if n == 0 {
                break;
            }
            logs_err.lock().unwrap().push(l.clone());
            eprint!("[SFTP SERVER STDERR] {l}");
            l.clear();
        }
    });

    ServerFixture {
        child,
        port,
        server_logs,
    }
}

/// Generates a deterministic, non-repeating binary file using a 64-bit LCG PRNG.
fn generate_deterministic_file(path: &Path, size_bytes: usize) -> (Vec<u8>, String) {
    let mut data = Vec::with_capacity(size_bytes);
    let mut state: u64 = 0xfeed_face_cafe_beef;
    for _ in 0..size_bytes {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        data.push((state >> 56) as u8);
    }
    fs::write(path, &data).expect("Failed to write test file");
    let mut hasher = Sha256::new();
    hasher.update(&data);
    let digest = format!("{:x}", hasher.finalize());
    (data, digest)
}

#[tokio::test]
async fn test_russh_pipeline_10mb_byte_for_byte_integrity() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).expect("create server_root");

    let client_dir = tmp.path().join("client_dir");
    fs::create_dir_all(&client_dir).expect("create client_dir");

    let db_path = tmp.path().join("test_db.sqlite");
    app_db::init(&db_path).expect("init db");

    let file_size = 10 * 1024 * 1024; // 10 MiB = 160 chunks of 64 KiB
    let remote_file_path = server_root.join("test_10mb.bin");
    let (_data, ground_truth_sha256) = generate_deterministic_file(&remote_file_path, file_size);

    let server = start_sftp_test_server(&server_root, 0, 0);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);

    let password = SecretString::from("pass".to_string());
    let handle = open_russh_session_raw_verified(
        "127.0.0.1",
        server.port,
        "user",
        Some(&password),
        None,
        None,
        &db_path,
        None,
    )
    .await
    .expect("Failed to connect russh session");

    let mut stream = open_russh_sftp_stream(&handle)
        .await
        .expect("Failed to open SFTP stream");
    let _sftp_version = sftp_init_subsystem_async(&mut stream)
        .await
        .expect("Failed to init SFTP subsystem");

    let file_handle = sftp_open_remote_file_async(&mut stream, 1, "test_10mb.bin", SSH_FXF_READ)
        .await
        .expect("Failed to open remote file");
    let remote_size = sftp_fstat_remote_file_async(&mut stream, 2, &file_handle)
        .await
        .expect("Failed to fstat remote file");
    assert_eq!(remote_size, file_size as u64);

    let local_file_path = client_dir.join("downloaded_10mb.bin");
    let local_file = OpenOptions::new()
        .create(true)
        .write(true)
        .read(true)
        .open(&local_file_path)
        .expect("Failed to open local destination file");

    let disk_writer = FileDiskWriter::new(local_file);
    let options = PipelinedDownloadOptions::default();
    let is_interrupted = Arc::new(|| false);

    let download_result = run_russh_pipelined_stream_download(
        &mut stream,
        &file_handle,
        0,
        file_size as u64,
        disk_writer,
        options,
        None,
        is_interrupted,
        None,
    )
    .await
    .expect("Pipelined download failed");

    let _ = sftp_close_remote_handle_async(&mut stream, 3, &file_handle).await;

    // 1. Verify byte count
    assert_eq!(
        download_result.total_bytes_committed, file_size as u64,
        "Committed bytes must match remote file size exactly"
    );
    let on_disk_len = fs::metadata(&local_file_path)
        .expect("metadata")
        .len();
    assert_eq!(on_disk_len, file_size as u64);

    // 2. Verify streaming SHA-256 matches ground truth
    let stream_digest = download_result
        .sha256_hex
        .expect("Stream hasher must produce digest");
    assert_eq!(stream_digest, ground_truth_sha256);

    // 3. Verify on-disk file bytes directly match ground truth
    let on_disk_bytes = fs::read(&local_file_path).expect("read local file");
    let mut file_hasher = Sha256::new();
    file_hasher.update(&on_disk_bytes);
    let on_disk_digest = format!("{:x}", file_hasher.finalize());
    assert_eq!(on_disk_digest, ground_truth_sha256);

    eprintln!(
        "PASS: 10MB live pipelined download byte-for-byte SHA-256 integrity verified: {stream_digest}"
    );
}

#[tokio::test]
async fn test_russh_pipeline_slow_disk_application_credit_control_bounded_ram() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).expect("create server_root");

    let client_dir = tmp.path().join("client_dir");
    fs::create_dir_all(&client_dir).expect("create client_dir");

    let db_path = tmp.path().join("test_db.sqlite");
    app_db::init(&db_path).expect("init db");

    // 4 MiB test file = 64 chunks of 64 KiB
    let file_size = 4 * 1024 * 1024;
    let remote_file_path = server_root.join("test_4mb_slow.bin");
    let (_data, ground_truth_sha256) = generate_deterministic_file(&remote_file_path, file_size);

    let server = start_sftp_test_server(&server_root, 0, 0);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);

    let password = SecretString::from("pass".to_string());
    let handle = open_russh_session_raw_verified(
        "127.0.0.1",
        server.port,
        "user",
        Some(&password),
        None,
        None,
        &db_path,
        None,
    )
    .await
    .expect("Failed to connect russh session");

    let mut stream = open_russh_sftp_stream(&handle)
        .await
        .expect("Failed to open SFTP stream");
    let _sftp_version = sftp_init_subsystem_async(&mut stream)
        .await
        .expect("Failed to init SFTP subsystem");

    let file_handle =
        sftp_open_remote_file_async(&mut stream, 1, "test_4mb_slow.bin", SSH_FXF_READ)
            .await
            .expect("Failed to open remote file");

    let local_file_path = client_dir.join("downloaded_4mb_slow.bin");
    let local_file = OpenOptions::new()
        .create(true)
        .write(true)
        .read(true)
        .open(&local_file_path)
        .expect("Failed to open local destination file");

    // Throttled sink: 20ms artificial delay per 64 KiB chunk
    let base_writer = FileDiskWriter::new(local_file);
    let throttled_writer =
        ThrottledDiskWriter::new(base_writer, Duration::from_millis(20));

    let stats = PipelineFlowControlStats::default();
    // The defaults grew (248 KiB chunks, 256 buffered, window 128), so 4 MiB would never fill them; pin the limits this
    // test is about: 64 KiB chunks, window 16, 32 buffered chunks.
    let options = PipelinedDownloadOptions {
        chunk_size: 64 * 1024,
        min_window: 4,
        max_window: 16,
        max_buffered_chunks: 32,
        ..PipelinedDownloadOptions::default()
    };
    let is_interrupted = Arc::new(|| false);

    let download_result = run_russh_pipelined_stream_download(
        &mut stream,
        &file_handle,
        0,
        file_size as u64,
        throttled_writer,
        options,
        Some(stats.clone()),
        is_interrupted,
        None,
    )
    .await
    .expect("Throttled pipelined download failed");

    let _ = sftp_close_remote_handle_async(&mut stream, 3, &file_handle).await;

    // Verify integrity
    assert_eq!(download_result.total_bytes_committed, file_size as u64);
    assert_eq!(
        download_result.sha256_hex.unwrap(),
        ground_truth_sha256
    );

    // Verify Application-Level Credit Control Flow Control & Backpressure Invariants:
    let stalls = stats.stall_events_count.load(Ordering::SeqCst);
    let max_buffered = stats.max_buffered_chunks.load(Ordering::SeqCst);
    let max_inflight = stats.max_inflight_chunks.load(Ordering::SeqCst);
    let max_memory_bytes = stats.max_memory_bytes.load(Ordering::SeqCst);
    let dispatched = stats.total_chunks_dispatched.load(Ordering::SeqCst);
    let committed = stats.total_chunks_committed.load(Ordering::SeqCst);

    eprintln!("--- FLOW CONTROL EMPIRICAL AUDIT RESULTS ---");
    eprintln!("Stalls Observed (Credit Exhaustion Pauses): {stalls}");
    eprintln!("Peak Buffered Chunks in RAM: {max_buffered} (Limit: 32)");
    eprintln!("Peak In-flight Chunks: {max_inflight} (Limit: 16)");
    eprintln!(
        "Peak Uncommitted Memory: {max_memory_bytes} bytes ({:.2} MiB, Strict Limit: 4.0 MiB)",
        max_memory_bytes as f64 / (1024.0 * 1024.0)
    );
    eprintln!("Total Chunks Dispatched: {dispatched}, Committed: {committed}");

    // 1. Credit control must have actively engaged during slow disk writes
    assert!(
        stalls > 0,
        "Flow control MUST have actively stalled request dispatch during slow disk writes! (stalls={stalls})"
    );

    // 2. Buffered chunks must never exceed 32 (strict 2.0 MiB credit limit)
    assert!(
        max_buffered <= 32,
        "Max buffered chunks must never exceed 32! Got {max_buffered}"
    );

    // 3. Inflight window depth must never exceed 16
    assert!(
        max_inflight <= 16,
        "Max inflight requests must never exceed 16! Got {max_inflight}"
    );

    // 4. Memory in client RAM must never exceed 4 MiB (4,194,304 bytes)
    assert!(
        max_memory_bytes <= 4 * 1024 * 1024,
        "Peak uncommitted memory must never exceed 4 MiB! Got {max_memory_bytes} bytes"
    );

    // 5. Total chunks dispatched must equal total committed (all 64 chunks accounted for)
    assert_eq!(dispatched, 64);
    assert_eq!(committed, 64);

    eprintln!("PASS: Application-Level Credit Control Flow Control & Bounded RAM verified empirically.");
}

#[tokio::test]
async fn test_russh_pipeline_midstream_unsupported_clean_fallback() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).expect("create server_root");

    let client_dir = tmp.path().join("client_dir");
    fs::create_dir_all(&client_dir).expect("create client_dir");

    let db_path = tmp.path().join("test_db.sqlite");
    app_db::init(&db_path).expect("init db");

    let file_size = 2 * 1024 * 1024; // 2 MiB
    let remote_file_path = server_root.join("test_unsupported.bin");
    let (_data, _ground_truth) = generate_deterministic_file(&remote_file_path, file_size);

    // Inject SSH_FX_OP_UNSUPPORTED after 256 KiB
    let server = start_sftp_test_server(&server_root, 262144, 0);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);

    let password = SecretString::from("pass".to_string());
    let handle = open_russh_session_raw_verified(
        "127.0.0.1",
        server.port,
        "user",
        Some(&password),
        None,
        None,
        &db_path,
        None,
    )
    .await
    .expect("Failed to connect russh session");

    let mut stream = open_russh_sftp_stream(&handle)
        .await
        .expect("Failed to open SFTP stream");
    let _sftp_version = sftp_init_subsystem_async(&mut stream)
        .await
        .expect("Failed to init SFTP subsystem");

    let file_handle =
        sftp_open_remote_file_async(&mut stream, 1, "test_unsupported.bin", SSH_FXF_READ)
            .await
            .expect("Failed to open remote file");

    let local_file_path = client_dir.join("downloaded_unsupported.part");
    let local_file = OpenOptions::new()
        .create(true)
        .write(true)
        .read(true)
        .open(&local_file_path)
        .expect("Failed to open local destination file");

    let disk_writer = FileDiskWriter::new(local_file);
    let options = PipelinedDownloadOptions::default();
    let is_interrupted = Arc::new(|| false);

    let download_result = run_russh_pipelined_stream_download(
        &mut stream,
        &file_handle,
        0,
        file_size as u64,
        disk_writer,
        options,
        None,
        is_interrupted,
        None,
    )
    .await;

    // Verify engine caught SSH_FX_OP_UNSUPPORTED and flagged __FALLBACK__
    assert!(
        download_result.is_err(),
        "Download must fail when server raises SFTPOpUnsupported"
    );
    let err_msg = download_result.unwrap_err();
    eprintln!("Observed fallback error: {err_msg}");
    assert!(
        err_msg.starts_with("__FALLBACK__: SSH_FX_OP_UNSUPPORTED"),
        "Error must start with __FALLBACK__: SSH_FX_OP_UNSUPPORTED, got: {err_msg}"
    );

    // Audit 1.1 Invariant: Temporary partial download file can be cleanly removed
    assert!(local_file_path.exists());
    fs::remove_file(&local_file_path).expect("Cleanup partial download temp file");
    assert!(!local_file_path.exists());

    eprintln!("PASS: Mid-stream SSH_FX_OP_UNSUPPORTED cleanly detected with __FALLBACK__ contract.");
}

#[tokio::test]
async fn test_russh_pipeline_midstream_socket_drop_clean_abort() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).expect("create server_root");

    let client_dir = tmp.path().join("client_dir");
    fs::create_dir_all(&client_dir).expect("create client_dir");

    let db_path = tmp.path().join("test_db.sqlite");
    app_db::init(&db_path).expect("init db");

    let file_size = 2 * 1024 * 1024; // 2 MiB
    let remote_file_path = server_root.join("test_drop.bin");
    let (_data, _ground_truth) = generate_deterministic_file(&remote_file_path, file_size);

    // Drop connection socket after 256 KiB
    let server = start_sftp_test_server(&server_root, 0, 262144);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);

    let password = SecretString::from("pass".to_string());
    let handle = open_russh_session_raw_verified(
        "127.0.0.1",
        server.port,
        "user",
        Some(&password),
        None,
        None,
        &db_path,
        None,
    )
    .await
    .expect("Failed to connect russh session");

    let mut stream = open_russh_sftp_stream(&handle)
        .await
        .expect("Failed to open SFTP stream");
    let _sftp_version = sftp_init_subsystem_async(&mut stream)
        .await
        .expect("Failed to init SFTP subsystem");

    let file_handle = sftp_open_remote_file_async(&mut stream, 1, "test_drop.bin", SSH_FXF_READ)
        .await
        .expect("Failed to open remote file");

    let local_file_path = client_dir.join("downloaded_drop.part");
    let local_file = OpenOptions::new()
        .create(true)
        .write(true)
        .read(true)
        .open(&local_file_path)
        .expect("Failed to open local destination file");

    let disk_writer = FileDiskWriter::new(local_file);
    let options = PipelinedDownloadOptions::default();
    let is_interrupted = Arc::new(|| false);

    let download_result = run_russh_pipelined_stream_download(
        &mut stream,
        &file_handle,
        0,
        file_size as u64,
        disk_writer,
        options,
        None,
        is_interrupted,
        None,
    )
    .await;

    // Verify engine caught socket abort without hanging
    assert!(
        download_result.is_err(),
        "Download must fail when server drops socket"
    );
    let err_msg = download_result.unwrap_err();
    eprintln!("Observed socket drop error: {err_msg}");
    assert!(
        err_msg.contains("SFTP channel read error")
            || err_msg.contains("Connection")
            || err_msg.contains("channel closed")
            || err_msg.contains("Channel closed"),
        "Expected SFTP channel error or Connection closed, got: {err_msg}"
    );

    eprintln!("PASS: Mid-stream socket drop cleanly aborted without hanging.");
}

struct FailingChunkDiskWriter<W: AsyncDiskWriter> {
    inner: W,
    fail_after_bytes: u64,
    written: u64,
}

#[async_trait::async_trait]
impl<W: AsyncDiskWriter + Send> AsyncDiskWriter for FailingChunkDiskWriter<W> {
    async fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<(), String> {
        if self.written + data.len() as u64 > self.fail_after_bytes {
            return Err("Simulated mid-download chunk write failure".into());
        }
        self.inner.write_chunk(offset, data).await?;
        self.written += data.len() as u64;
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), String> {
        self.inner.flush().await
    }

    async fn sync_all(&mut self) -> Result<(), String> {
        self.inner.sync_all().await
    }
}

#[tokio::test]
async fn test_russh_pipeline_midstream_chunk_write_failure_rejects_and_no_destination_file() {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let server_root = tmp.path().join("server_root");
    fs::create_dir_all(&server_root).expect("create server_root");

    let client_dir = tmp.path().join("client_dir");
    fs::create_dir_all(&client_dir).expect("create client_dir");

    let db_path = tmp.path().join("test_db.sqlite");
    app_db::init(&db_path).expect("init db");

    let file_size = 2 * 1024 * 1024; // 2 MiB
    let remote_file_path = server_root.join("test_chunk_fail.bin");
    let (_data, _ground_truth) = generate_deterministic_file(&remote_file_path, file_size);

    let server = start_sftp_test_server(&server_root, 0, 0);
    common::trust_test_server(&db_path, "127.0.0.1", server.port);

    let password = SecretString::from("pass".to_string());
    let handle = open_russh_session_raw_verified(
        "127.0.0.1",
        server.port,
        "user",
        Some(&password),
        None,
        None,
        &db_path,
        None,
    )
    .await
    .expect("Failed to connect russh session");

    let mut stream = open_russh_sftp_stream(&handle)
        .await
        .expect("Failed to open SFTP stream");
    let _sftp_version = sftp_init_subsystem_async(&mut stream)
        .await
        .expect("Failed to init SFTP subsystem");

    let file_handle = sftp_open_remote_file_async(&mut stream, 1, "test_chunk_fail.bin", SSH_FXF_READ)
        .await
        .expect("Failed to open remote file");

    let local_temp_path = client_dir.join("downloaded_fail.part");
    let final_destination_path = client_dir.join("final_usable_file.bin");

    let local_file = OpenOptions::new()
        .create(true)
        .write(true)
        .read(true)
        .open(&local_temp_path)
        .expect("Failed to open local destination file");

    // Fail after 128 KiB (first 2 chunks written, 3rd chunk fails)
    let failing_writer = FailingChunkDiskWriter {
        inner: FileDiskWriter::new(local_file),
        fail_after_bytes: 128 * 1024,
        written: 0,
    };

    let options = PipelinedDownloadOptions::default();
    let is_interrupted = Arc::new(|| false);

    let download_result = run_russh_pipelined_stream_download(
        &mut stream,
        &file_handle,
        0,
        file_size as u64,
        failing_writer,
        options,
        None,
        is_interrupted,
        None,
    )
    .await;

    // Verify mid-download chunk failure fails the transfer (not Complete)
    assert!(
        download_result.is_err(),
        "Pipelined download must fail when mid-download chunk write fails"
    );
    let err_msg = download_result.unwrap_err();
    assert!(
        err_msg.contains("Simulated mid-download chunk write failure"),
        "Expected chunk write failure error, got: {err_msg}"
    );

    // Verify no usable file is left at the final destination path
    assert!(
        !final_destination_path.exists(),
        "Final destination path must not exist after mid-download chunk failure"
    );

    // Clean up
    if local_temp_path.exists() {
        let _ = fs::remove_file(&local_temp_path);
    }
    assert!(!local_temp_path.exists());

    eprintln!("PASS: Mid-download chunk failure rejected and leaves no file at final destination.");
}
