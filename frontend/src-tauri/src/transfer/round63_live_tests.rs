//! Servers that serve only a few channels per connection, or only a few connections.
use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::ssh;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `count` SFTP channels in use at the same time; how long until all were open.
fn channels_at_once(l: &Live, count: usize) -> Duration {
    let pool = ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    tauri::async_runtime::block_on(async {
        let start = Instant::now();
        let mut tasks = Vec::new();
        for _ in 0..count {
            let pool = Arc::clone(&pool);
            tasks.push(tauri::async_runtime::spawn(async move { crate::russh_client::russh_pool_open_sftp(&pool).await.unwrap() }));
        }
        let mut open = Vec::new();
        for task in tasks {
            open.push(task.await.unwrap());
        }
        let took = start.elapsed();
        for mut stream in open {
            assert_eq!(crate::russh_client::russh_remote_realpath(&mut stream, "/").await.unwrap(), "/");
        }
        took
    })
}

fn connections(l: &Live) -> usize {
    ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap().state.lock().unwrap().russh_handles.len()
}

/// Each file more at once waited 5 s for an answer that never came, one after the other.
#[test]
fn a_server_with_one_channel_per_connection_gets_connections_quickly() {
    let _pin = pinned("russh");
    let l = live(&["--channels-per-connection", "1"], false, Duration::from_secs(30));
    let took = channels_at_once(&l, 12);
    eprintln!("MEASURE 12 channels, one per connection: {took:?}, {} connections", connections(&l));
    assert!(took < Duration::from_secs(8), "{took:?}");
    assert!(connections(&l) <= 13);
}

/// Round 69: every file at the start asked the first connection for a channel at the same time. A server written in Go
/// keeps 16 such questions; with more it reads nothing from that connection, and the file on it stood still until the
/// keep-alive gave the connection up after 30 s.
#[test]
fn many_files_at_the_start_do_not_jam_the_first_connection() {
    let _pin = pinned("russh");
    let l = live(&["--channels-per-connection", "1", "--more-channels", "jam"], false, Duration::from_secs(30));
    let start = Instant::now();
    let took = channels_at_once(&l, 24);
    eprintln!("MEASURE 24 channels, one per connection, questions wait: {took:?}, all answered after {:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_secs(12), "{:?}", start.elapsed());
}

#[test]
fn a_server_that_refuses_more_channels_gets_only_the_connections_it_needs() {
    let _pin = pinned("russh");
    let l = live(&["--channels-per-connection", "4", "--more-channels", "refuse"], false, Duration::from_secs(30));
    let took = channels_at_once(&l, 12);
    eprintln!("MEASURE 12 channels, four per connection: {took:?}, {} connections", connections(&l));
    assert!(took < Duration::from_secs(8), "{took:?}");
    assert!((3..=4).contains(&connections(&l)), "{}", connections(&l));
}

/// Any other server keeps one connection for a few files at a time; round 73 spreads many over a few.
#[test]
fn many_channels_still_share_one_connection() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    let took = channels_at_once(&l, 4);
    eprintln!("MEASURE 4 channels on one connection: {took:?}");
    assert_eq!(connections(&l), 1);
}

/// Round 66: half of the channels that 24 files at a time use were closed after each file and opened again.
#[test]
fn channels_of_many_files_at_a_time_are_kept_for_the_next_ones() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    let pool = ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    tauri::async_runtime::block_on(async {
        let mut open = Vec::new();
        for _ in 0..24 {
            open.push(crate::russh_client::russh_pool_open_sftp(&pool).await.unwrap());
        }
        for stream in open {
            crate::russh_client::russh_pool_return_sftp(&pool, stream);
        }
    });
    assert_eq!(pool.state.lock().unwrap().russh_sftp_channels.len(), 24);
}

/// Commands took a connection without looking whether it had room for one more channel.
#[test]
fn a_command_gets_a_connection_of_its_own_when_the_others_are_full() {
    let _pin = pinned("russh");
    let l = live(&["--channels-per-connection", "1", "--hash-delay-secs", "6"], true, Duration::from_secs(30));
    std::fs::write(l.server_root.join("a.txt"), "hello").unwrap();
    let pool = ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let start = Instant::now();
    tauri::async_runtime::block_on(async {
        // Every connection's only channel is in use: the command gets one of its own.
        let busy = crate::russh_client::russh_pool_open_sftp(&pool).await.unwrap();
        assert_eq!(crate::russh_client::russh_remote_exec(&pool, "", "cat a.txt").await.unwrap().output, "hello");
        // Longer than the wait for a channel: two on one connection would cost the second one its answer.
        let run = || crate::russh_client::russh_remote_exec(&pool, "", "sha256sum -- '/a.txt'");
        let (one, two, three) = tokio::join!(run(), run(), run());
        assert_eq!([one, two, three].map(|answer| answer.unwrap().exit_code), [0, 0, 0]);
        drop(busy);
    });
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

/// The server never answers the question for a second channel, and nothing limited that wait: an upload from an address
/// stayed "connecting" for ever.
#[test]
fn an_address_is_fetched_on_a_server_with_one_channel_per_connection() {
    let _pin = pinned("russh");
    let l = live(&["--channels-per-connection", "1", "--fake-url-tool", "real"], true, Duration::from_secs(30));
    let data = Arc::new(vec![7_u8; 300_000]);
    let (url, _) = super::round33_live_tests::http_source(Arc::clone(&data), super::round33_live_tests::Source::Full);
    let row = l.settle(&super::round33_live_tests::start_url(&l, &l.profile_id, "/u.bin", &url));
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert!(std::fs::read(l.server_root.join("u.bin")).unwrap() == *data);
}

/// Idle SFTP channels held every connection the server allows, and a command waited for one in vain.
#[test]
fn a_command_takes_the_place_of_an_idle_channel_when_no_more_connections_are_allowed() {
    let _pin = pinned("russh");
    let l = live(&["--channels-per-connection", "1", "--max-connections", "3"], true, Duration::from_secs(30));
    std::fs::write(l.server_root.join("a.txt"), "hello").unwrap();
    let pool = ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    tauri::async_runtime::block_on(async {
        let (one, two) = tokio::join!(crate::russh_client::russh_pool_open_sftp(&pool), crate::russh_client::russh_pool_open_sftp(&pool));
        crate::russh_client::russh_pool_return_sftp(&pool, one.unwrap());
        crate::russh_client::russh_pool_return_sftp(&pool, two.unwrap());
        let start = Instant::now();
        assert_eq!(crate::russh_client::russh_remote_exec(&pool, "", "cat a.txt").await.unwrap().output, "hello");
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    });
}

/// A login the server refuses while others work must not fail the transfer.
#[test]
fn a_server_with_few_connections_serves_everyone_in_turn() {
    let _pin = pinned("russh");
    // The pool of the older engine holds one connection itself.
    let l = live(&["--channels-per-connection", "1", "--max-connections", "4"], false, Duration::from_secs(30));
    let pool = ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let start = Instant::now();
    tauri::async_runtime::block_on(async {
        let mut tasks = Vec::new();
        for _ in 0..12 {
            let pool = Arc::clone(&pool);
            tasks.push(tauri::async_runtime::spawn(async move {
                let mut stream = crate::russh_client::russh_pool_checkout_sftp(&pool).await?;
                tokio::time::sleep(Duration::from_millis(300)).await;
                crate::russh_client::russh_remote_realpath(&mut *stream, "/").await
            }));
        }
        for task in tasks {
            assert_eq!(task.await.unwrap().unwrap(), "/");
        }
    });
    eprintln!("MEASURE 12 uses over at most 4 connections: {:?}", start.elapsed());
}
