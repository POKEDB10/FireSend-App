use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    sync::{Arc, RwLock},
    thread,
    time::Duration,
};

use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use sysinfo::{Pid, ProcessesToUpdate, System};
use tempfile::TempDir;

#[cfg(windows)]
mod win32 {
    use std::os::raw::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentProcess() -> *mut c_void;
        pub fn GetProcessHandleCount(process: *mut c_void, count: *mut u32) -> i32;
    }

    pub fn get_handles() -> u32 {
        let mut count = 0u32;
        unsafe {
            let proc = GetCurrentProcess();
            GetProcessHandleCount(proc, &mut count);
        }
        count
    }
}

#[cfg(not(windows))]
mod win32 {
    pub fn get_handles() -> u32 { 0 }
}

fn get_process_memory_bytes() -> usize {
    let mut sys = System::new();
    let pid = Pid::from_u32(std::process::id());
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid).map(|p| p.memory() as usize).unwrap_or(0)
}

#[test]
fn test_heavy_streaming_memory_invariance() {
    let total_bytes = 250 * 1024 * 1024u64; // 250 MB in test
    let chunk_size = 1024 * 1024;
    let mut buffer = vec![0u8; chunk_size];
    for (i, b) in buffer.iter_mut().enumerate() {
        *b = ((i ^ 0x3C) & 0xFF) as u8;
    }

    let base_rss = get_process_memory_bytes();
    let mut hasher = Sha256::new();
    let mut streamed = 0u64;
    let mut max_rss = base_rss;

    while streamed < total_bytes {
        let to_process = ((total_bytes - streamed) as usize).min(chunk_size);
        hasher.update(&buffer[..to_process]);
        streamed += to_process as u64;

        let cur_rss = get_process_memory_bytes();
        if cur_rss > max_rss {
            max_rss = cur_rss;
        }
    }

    let final_rss = get_process_memory_bytes();
    let growth_mb = (final_rss as i64 - base_rss as i64) as f64 / (1024.0 * 1024.0);
    assert!(growth_mb < 40.0, "Streaming memory growth must remain bounded O(1), grew {:+.2} MB", growth_mb);
}

#[test]
fn test_heavy_queue_concurrency_accounting() {
    let item_count = 20_000;
    let queue = Arc::new(RwLock::new(HashMap::with_capacity(item_count)));
    let thread_count = 8;
    let per_thread = item_count / thread_count;
    let mut handles = Vec::new();

    for t in 0..thread_count {
        let q = Arc::clone(&queue);
        let h = thread::spawn(move || {
            let mut local = HashMap::with_capacity(per_thread);
            for i in 0..per_thread {
                let id = format!("item-{}-{}", t, i);
                local.insert(id.clone(), (id, "queued", 0u64));
            }
            let mut guard = q.write().unwrap();
            guard.extend(local);
        });
        handles.push(h);
    }

    for h in handles {
        h.join().unwrap();
    }

    let guard = queue.read().unwrap();
    assert_eq!(guard.len(), item_count);
}

#[test]
fn test_heavy_sqlite_wal_churn_integrity() {
    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join("wal_churn.db");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE test_churn (id TEXT PRIMARY KEY, val INTEGER);",
        ).unwrap();
    }

    {
        let mut conn = Connection::open(&db_path).unwrap();
        let tx = conn.transaction().unwrap();
        {
            let mut stmt = tx.prepare("INSERT INTO test_churn VALUES (?1, ?2)").unwrap();
            for i in 0..5000 {
                stmt.execute(params![format!("id-{}", i), i]).unwrap();
            }
        }
        tx.commit().unwrap();
    }

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        let count: i64 = conn.query_row("SELECT count(*) FROM test_churn", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 5000);
    }
}

#[test]
fn test_heavy_handle_and_memory_leak_audit() {
    let base_handles = win32::get_handles();
    let base_rss = get_process_memory_bytes();
    let temp_dir = TempDir::new().unwrap();

    let cycles = 200;
    for i in 0..cycles {
        let fpath = temp_dir.path().join(format!("leak_check_{}.tmp", i));
        {
            let mut f = File::create(&fpath).unwrap();
            f.write_all(&[0xAA; 32 * 1024]).unwrap();
            f.flush().unwrap();
        }
        {
            let mut f = File::open(&fpath).unwrap();
            let mut buf = [0u8; 8192];
            let mut hasher = Sha256::new();
            while let Ok(n) = f.read(&mut buf) {
                if n == 0 { break; }
                hasher.update(&buf[..n]);
            }
            let _ = hasher.finalize();
        }
        fs::remove_file(&fpath).unwrap();
    }

    thread::sleep(Duration::from_millis(50));
    let final_handles = win32::get_handles();
    let final_rss = get_process_memory_bytes();
    let net_h_delta = final_handles as i64 - base_handles as i64;
    let net_rss_delta_mb = (final_rss as i64 - base_rss as i64) as f64 / (1024.0 * 1024.0);

    assert!(net_h_delta <= 5, "Handle leak detected: delta={:+}", net_h_delta);
    assert!(net_rss_delta_mb < 20.0, "Memory leak detected: growth={:+.2} MB", net_rss_delta_mb);
}
