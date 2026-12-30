use firesend_desktop::ssh::{authenticate_via_agent, open_session_raw};
use ssh2::Session;

#[cfg(windows)]
fn get_current_process_handle_count() -> u32 {
    use std::os::raw::c_void;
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

#[test]
#[ignore = "requires live test SSH server"]
fn test_plain_session_loop() {
    let port_str = std::env::var("FIRESEND_AGENT_TEST_PORT").unwrap_or_else(|_| "2260".into());
    let port: i64 = port_str.parse().unwrap_or(2260);

    for i in 1..=5 {
        println!("[PLAIN TEST] Iteration {} starting...", i);
        let mut session = Session::new().unwrap();
        let tcp = std::net::TcpStream::connect(format!("127.0.0.1:{}", port)).unwrap();
        session.set_tcp_stream(tcp);
        session.handshake().unwrap();
        session.userauth_password("testuser", "testpass").unwrap();
        assert!(session.authenticated());
        drop(session);
        println!("[PLAIN TEST] Iteration {} finished.", i);
    }
    std::process::exit(0);
}

#[test]
#[ignore = "requires live SSH agent fixture"]
fn test_live_ssh_agent_auth_success() {
    let port_str = std::env::var("FIRESEND_AGENT_TEST_PORT").unwrap_or_else(|_| "2260".into());
    let port: i64 = port_str.parse().unwrap_or(2260);

    let session_res = open_session_raw(
        "127.0.0.1",
        port,
        "agentuser",
        None,
        None,
        None,
    );

    match session_res {
        Ok(session) => {
            assert!(session.authenticated(), "Session must be authenticated via SSH agent");
            println!("LIVE AGENT TEST PASS: Successfully authenticated via Windows named pipe agent!");
            std::mem::forget(session);
        }
        Err(err) => {
            panic!("Live SSH agent authentication failed: {err}");
        }
    }
    std::process::exit(0);
}

#[cfg(windows)] // counts Win32 process handles
#[test]
#[ignore = "requires live SSH agent fixture"]
fn test_live_ssh_agent_handle_leak_loop() {
    let port_str = std::env::var("FIRESEND_AGENT_TEST_PORT").unwrap_or_else(|_| "2260".into());
    let port: i64 = port_str.parse().unwrap_or(2260);

    let iterations = 100;
    println!("[HANDLE TEST] Starting {} agent authentication cycles...", iterations);

    // Warm-up 1 cycle
    println!("[HANDLE TEST] Running warmup cycle...");
    {
        let session = open_session_raw("127.0.0.1", port, "agentuser", None, None, None)
            .expect("Warmup agent auth failed");
        assert!(session.authenticated());
        println!("[HANDLE TEST] Warmup session authenticated, now dropping session...");
    }
    println!("[HANDLE TEST] Warmup session dropped successfully.");

    let initial_handles = get_current_process_handle_count();
    println!("[HANDLE TEST] Baseline process handle count after warmup: {}", initial_handles);

    for i in 1..=iterations {
        match open_session_raw("127.0.0.1", port, "agentuser", None, None, None) {
            Ok(session) => {
                assert!(session.authenticated());
                drop(session);
                if i % 10 == 0 || i == 1 || i == iterations {
                    let cur = get_current_process_handle_count();
                    let delta = cur as i64 - initial_handles as i64;
                    println!("[HANDLE TEST] Cycle {:3}/{} | Current Handles: {:4} | Delta from baseline: {:+3}", i, iterations, cur, delta);
                }
            }
            Err(e) => {
                panic!("[HANDLE TEST] Iteration {} failed: {}", i, e);
            }
        }
    }

    // Allow any OS socket async close transitions to settle
    std::thread::sleep(std::time::Duration::from_millis(100));

    let final_handles = get_current_process_handle_count();
    let diff = final_handles as i64 - initial_handles as i64;
    let rate = diff as f64 / iterations as f64;
    println!(
        "[HANDLE TEST] Final process handle count: {} | Initial: {} | Diff across {} iterations: {:+3} handles | Rate: {:.2} handles/cycle",
        final_handles, initial_handles, iterations, diff, rate
    );
    println!("HANDLE LEAK MEASUREMENT COMPLETE: Measured delta = {:+3} handles across {} cycles (rate = {:.2} handles/cycle)", diff, iterations, rate);
    std::process::exit(0);
}

#[test]
fn test_ssh_agent_no_agent_returns_clear_error() {
    // The no-agent case: hide an agent the environment runs (linux-test.sh starts one for ssh_agent_russh_live).
    // The only other tests in this binary are ignored or Windows-only, so no parallel test reads this variable.
    std::env::remove_var("SSH_AUTH_SOCK");
    let mut session = Session::new().unwrap();
    // Test direct call to authenticate_via_agent when no agent pipe is available
    let res = authenticate_via_agent(&mut session, "testuser");
    assert!(res.is_err());
    let err = res.unwrap_err();
    println!("No-agent error message: {}", err);
    assert!(
        err.contains("SSH agent connection failed") || err.contains("unable to connect to agent pipe") || err.contains("SSH agent error"),
        "Error message should clearly indicate agent connection failure, got: {}",
        err
    );
}

#[cfg(windows)] // counts Win32 process handles
#[test]
#[ignore = "requires live SSH agent fixture"]
fn test_f1_in_process_handle_growth() {
    let port_str = std::env::var("FIRESEND_AGENT_TEST_PORT").unwrap_or_else(|_| "2260".into());
    let port: i64 = port_str.parse().unwrap_or(2260);

    let initial = get_current_process_handle_count();
    println!("[HANDLE BENCHMARK] Initial baseline handles: {}", initial);

    let mut sessions = Vec::new();
    let total_cycles = 50;

    for i in 1..=total_cycles {
        let session = open_session_raw("127.0.0.1", port, "agentuser", None, None, None)
            .unwrap_or_else(|e| panic!("Cycle {} failed: {}", i, e));
        assert!(session.authenticated());
        sessions.push(session);

        if i == 1 || i % 10 == 0 || i == total_cycles {
            let cur = get_current_process_handle_count();
            let delta = cur as i64 - initial as i64;
            let rate = delta as f64 / i as f64;
            println!(
                "[HANDLE BENCHMARK] Cycle {:2}/{}: handles = {:4} | delta = {:+3} | cumulative rate = {:.2} handles/session",
                i, total_cycles, cur, delta, rate
            );
        }
    }

    let final_handles = get_current_process_handle_count();
    let net_delta = final_handles as i64 - initial as i64;
    let final_rate = net_delta as f64 / total_cycles as f64;
    println!(
        "[HANDLE BENCHMARK] SUMMARY: 50 active sessions created. Initial: {}, Final: {}, Delta: {:+3} handles ({:.2} handles/session)",
        initial, final_handles, net_delta, final_rate
    );
    for s in sessions {
        std::mem::forget(s);
    }
    std::process::exit(0);
}
