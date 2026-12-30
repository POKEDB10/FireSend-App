//! The server's checksum of a big download runs while the file is on its way.
use super::stall_watchdog::tests::live::{live, pinned};
use std::time::{Duration, Instant};

#[test]
fn the_server_hashes_a_big_file_while_it_is_downloaded() {
    let _pin = pinned("russh");
    let l = live(&["--hash-delay-secs", "5"], true, Duration::from_secs(60));
    // About 5 s for 64 MiB, as long as the checksum.
    l.state.default_transfer_settings.lock().unwrap().download_bandwidth_limit_kbps = Some(13 * 1024);
    let data = vec![5_u8; 64 * 1024 * 1024];
    std::fs::write(l.server_root.join("f.bin"), &data).unwrap();
    let start = Instant::now();
    let row = l.settle(&l.start("down"));
    let took = start.elapsed();
    assert_eq!((row.status.as_str(), row.error), ("completed", None), "verified, no warning");
    assert!(std::fs::read(l.local.join("f.bin")).unwrap() == data);
    eprintln!("MEASURE 64 MiB with a 5 s checksum: {took:?}");
    assert!(took >= Duration::from_secs(5), "the checksum was waited for: {took:?}");
    assert!(took < Duration::from_millis(8500), "one after the other: {took:?}");
}
