//! In a program of its own: the number of memory pools is set once for the whole process.
#![cfg(all(target_os = "linux", target_env = "gnu"))]
use std::sync::{Arc, Barrier};

#[test]
fn many_threads_share_two_memory_pools() {
    firesend_desktop::share_memory_pools();
    let all_hold_theirs = Arc::new(Barrier::new(16));
    let threads: Vec<_> = (0..16)
        .map(|_| {
            let all_hold_theirs = Arc::clone(&all_hold_theirs);
            std::thread::spawn(move || {
                let block = vec![1u8; 32 << 10];
                all_hold_theirs.wait();
                block.as_ptr() as usize >> 26 // a pool begins at a multiple of 64 MiB
            })
        })
        .collect();
    let mut pools: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    pools.sort_unstable();
    pools.dedup();
    assert!(pools.len() <= 3, "{} pools", pools.len()); // the first pool can lie across such a multiple
}
