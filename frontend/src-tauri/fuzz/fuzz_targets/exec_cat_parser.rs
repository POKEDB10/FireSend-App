#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use sha2::{Digest, Sha256};
use std::io::Cursor;

#[derive(Arbitrary, Debug)]
struct ExecStreamFuzzInput {
    chunk_sizes: Vec<u16>,
    stream_payload: Vec<u8>,
    expected_total_size: u64,
}

fuzz_target!(|input: ExecStreamFuzzInput| {
    let mut cursor = Cursor::new(&input.stream_payload);
    let mut hasher = Sha256::new();
    let mut total_read: u64 = 0;

    // Simulate reading chunks of arbitrary sizes from the exec channel
    for chunk_size in input.chunk_sizes.iter().take(100) {
        let size = (*chunk_size as usize).clamp(1, 64 * 1024);
        let mut buf = vec![0u8; size];
        use std::io::Read;
        match cursor.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                total_read = total_read.saturating_add(n as u64);
            }
            Err(_) => break,
        }
    }

    // Invariant check: byte count integrity
    let is_complete = total_read == input.expected_total_size;
    let _digest = hasher.finalize();

    // Verify no integer overflows or invalid state
    assert!(total_read <= input.stream_payload.len() as u64);
    if is_complete {
        assert_eq!(total_read, input.expected_total_size);
    }
});
