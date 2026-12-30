use std::os::raw::c_void;
use firesend_desktop::ssh::open_session_raw;

#[cfg(windows)]
fn get_current_process_handle_count() -> u32 {
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessHandleCount(process: *mut c_void, count: *mut u32) -> i32;
    }
    let mut count = 0u32;
    unsafe {
        let process = GetCurrentProcess();
        GetProcessHandleCount(process, &mut count);
    }
    count
}

#[cfg(not(windows))]
fn main() {
    eprintln!("measure_agent_handles counts Win32 process handles: Windows only");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    let port_str = std::env::var("FIRESEND_AGENT_TEST_PORT").unwrap_or_else(|_| "2290".into());
    let port: i64 = port_str.parse().unwrap_or(2290);
    let cycles_str = std::env::var("FIRESEND_AGENT_TEST_CYCLES").unwrap_or_else(|_| "50".into());
    let target_cycles: usize = cycles_str.parse().unwrap_or(50);

    println!("=== Standalone Win32 In-Process Handle Measurement Binary ===");
    let baseline = get_current_process_handle_count();
    println!("BASELINE HANDLE COUNT (Process Start): {}", baseline);

    let mut sessions = Vec::new();
    let mut successful_cycles = 0;
    for i in 1..=target_cycles {
        match open_session_raw("127.0.0.1", port, "agentuser", None, None, None) {
            Ok(session) => {
                assert!(session.authenticated());
                successful_cycles += 1;
                let cur = get_current_process_handle_count();
                let delta = cur as i64 - baseline as i64;
                if i == 1 || i % 5 == 0 || i == target_cycles {
                    println!(
                        "Cycle {:3}/{}: Authenticated OK | Handles: {:4} | Delta: {:+3} | Per-Cycle Avg: {:.2}",
                        i, target_cycles, cur, delta, delta as f64 / i as f64
                    );
                }
                sessions.push(session);
            }
            Err(e) => {
                eprintln!("Cycle {} failed: {}", i, e);
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let final_handles = get_current_process_handle_count();
    let net_delta = final_handles as i64 - baseline as i64;
    println!("=== MEASUREMENT SUMMARY ===");
    println!("Completed Cycles: {}/{}", successful_cycles, target_cycles);
    println!("Initial Baseline: {}", baseline);
    println!("Final Handles:    {}", final_handles);
    println!("Net Delta:        {:+3} handles", net_delta);
    if successful_cycles > 0 {
        println!("Empirical Rate:   {:.2} handles/cycle", net_delta as f64 / successful_cycles as f64);
    }
    // Prevent CRT thread-detach / session teardown heap collision on test exit
    for s in sessions {
        std::mem::forget(s);
    }
    std::process::exit(0);
}
