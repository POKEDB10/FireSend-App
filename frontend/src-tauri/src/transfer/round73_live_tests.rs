//! One big file goes over several connections, down and up.
use super::stall_watchdog::tests::live::{live, pinned};
use crate::sftp_pipeline::open_lane;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[test]
fn a_big_file_comes_over_several_connections() {
    let _pin = pinned("russh");
    let l = live(&[], true, Duration::from_secs(60));
    let data: Vec<u8> = (0..70_u32 << 20).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    let remote = l.server_root.join("f.bin");
    std::fs::write(&remote, &data).unwrap();
    let pool = crate::ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let connections = || pool.state.lock().unwrap().russh_handles.len();

    // The setting still means one.
    l.state.default_transfer_settings.lock().unwrap().large_file_streams = Some(1);
    let row = l.settle(&l.start("down"));
    assert_eq!((row.status.as_str(), row.error, connections()), ("completed", None, 1));

    std::fs::remove_file(l.local.join("f.bin")).unwrap();
    l.state.default_transfer_settings.lock().unwrap().large_file_streams = None;
    let row = l.settle(&l.start("down"));
    assert_eq!((row.status.as_str(), row.error), ("completed", None), "checked, no warning");
    assert!(std::fs::read(l.local.join("f.bin")).unwrap() == data);
    assert!((2..=6).contains(&connections()), "{} connections", connections());

    // A file that took the place of the one asked for never mixes into it.
    let mtime = remote.metadata().unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let size = data.len() as u64;
    for (size, mtime, same) in [(size, mtime, true), (size, mtime - 1, false), (size + 1, mtime, false)] {
        let lane = open_lane(Arc::clone(&pool), Arc::new(Mutex::default()), 4, "/f.bin".into(), size, Some(mtime));
        let _in_runtime = tauri::async_runtime::handle().inner().enter();
        assert_eq!(tauri::async_runtime::block_on(async { tokio::time::timeout(Duration::from_secs(20), lane).await }).unwrap().is_some(), same);
    }
}

#[test]
fn a_big_file_goes_up_over_several_connections() {
    let _pin = pinned("russh");
    let l = live(&[], true, Duration::from_secs(60));
    let data: Vec<u8> = (0..70_u32 << 20).map(|i| (i.wrapping_mul(2_654_435_761) >> 23) as u8).collect();
    std::fs::write(l.local.join("f.bin"), &data).unwrap();
    std::fs::write(l.server_root.join("f.bin"), b"old").unwrap();
    let pool = crate::ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let row = l.settle(&l.start("up"));
    assert_eq!((row.status.as_str(), row.error), ("completed", None), "checked, no warning");
    assert!(std::fs::read(l.server_root.join("f.bin")).unwrap() == data);
    let connections = pool.state.lock().unwrap().russh_handles.len();
    assert!((2..=6).contains(&connections), "{connections} connections");
    let times = [l.local.join("f.bin"), l.server_root.join("f.bin")].map(|f| f.metadata().unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
    assert_eq!(times[0], times[1], "the file keeps its time");
    let left: Vec<_> = std::fs::read_dir(&l.server_root).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, ["f.bin"], "no part file stays");
}

/// A game host panel: no commands, so no checksum, and one channel per connection. The file still gets several
/// connections, and parts of it are read back.
#[test]
fn a_big_file_goes_up_over_several_connections_to_a_game_panel() {
    let _pin = pinned("russh");
    let l = live(&["--channels-per-connection", "1", "--more-channels", "refuse"], false, Duration::from_secs(60));
    let data: Vec<u8> = (0..70_u32 << 20).map(|i| (i.wrapping_mul(2_654_435_761) >> 23) as u8).collect();
    std::fs::write(l.local.join("f.bin"), &data).unwrap();
    let pool = crate::ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let row = l.settle(&l.start("up"));
    assert_eq!((row.status.as_str(), row.error), ("completed", None));
    assert!(std::fs::read(l.server_root.join("f.bin")).unwrap() == data);
    let connections = pool.state.lock().unwrap().russh_handles.len();
    assert!((2..=6).contains(&connections), "{connections} connections");
}

/// A server that empties the file when a second connection opens it: the parts read back show it, and the file is sent
/// again over one connection.
#[test]
fn a_server_that_loses_pieces_gets_the_file_again_over_one_connection() {
    let _pin = pinned("russh");
    let l = live(&["--open-truncates"], false, Duration::from_secs(60));
    let data: Vec<u8> = (0..70_u32 << 20).map(|i| (i.wrapping_mul(2_654_435_761) >> 23) as u8 | 1).collect();
    std::fs::write(l.local.join("f.bin"), &data).unwrap();
    for _ in 0..2 {
        let row = l.settle(&l.start("up"));
        assert_eq!(row.status, "completed", "{:?}", row.error);
        assert!(std::fs::read(l.server_root.join("f.bin")).unwrap() == data);
    }
}

/// Many transfers at once share out over a few connections, also through the channels that wait for reuse.
#[test]
fn many_channels_spread_over_connections() {
    let _pin = pinned("russh");
    let l = live(&[], true, Duration::from_secs(60));
    let pool = crate::ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let open = |count: usize| -> Vec<_> {
        tauri::async_runtime::block_on(async {
            let mut all = Vec::new();
            for _ in 0..count {
                all.push(crate::russh_client::russh_pool_open_sftp(&pool).await.unwrap());
            }
            all
        })
    };
    let connections = || pool.state.lock().unwrap().russh_handles.len();
    let few = open(3);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(connections(), 1, "a few transfers need no second login");
    let mut held = open(21);
    held.extend(few);
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while connections() < 6 {
        for stream in held.drain(..) {
            crate::russh_client::russh_pool_return_sftp(&pool, stream);
        }
        assert!(std::time::Instant::now() < until, "{} connections", connections());
        held = open(24);
        std::thread::sleep(Duration::from_millis(50));
    }
    for stream in held.drain(..) {
        crate::russh_client::russh_pool_return_sftp(&pool, stream);
    }
    held = open(24);
    let per: Vec<usize> = {
        let state = pool.state.lock().unwrap();
        state.russh_handles.iter().map(|entry| held.iter().filter(|stream| stream.is_on(entry)).count()).collect()
    };
    for stream in held.drain(..) {
        crate::russh_client::russh_pool_return_sftp(&pool, stream);
    }
    assert!(per.len() == 6 && per.iter().max().unwrap() - per.iter().min().unwrap() <= 2, "{per:?}");
}

/// After a big transfer up to six connections and 32 channels stayed open until the user disconnected: a process each on
/// the server.
#[test]
fn connections_nobody_uses_are_ended_but_one() {
    let _pin = pinned("russh");
    let l = live(&[], true, Duration::from_secs(60));
    let pool = crate::ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let open = |count: usize| -> Vec<_> {
        tauri::async_runtime::block_on(async {
            let mut all = Vec::new();
            for _ in 0..count {
                all.push(crate::russh_client::russh_pool_open_sftp(&pool).await.unwrap());
            }
            all
        })
    };
    let there = || {
        let state = pool.state.lock().unwrap();
        (state.russh_handles.len(), state.russh_sftp_channels.len())
    };
    let give_back = |streams: Vec<_>| streams.into_iter().for_each(|stream| crate::russh_client::russh_pool_return_sftp(&pool, stream));
    let end_idle = |after| crate::russh_client::russh_pool_end_idle(&pool, after);
    let until = std::time::Instant::now() + Duration::from_secs(20);
    let mut held = open(12);
    while there().0 < 3 {
        give_back(std::mem::take(&mut held));
        std::thread::sleep(Duration::from_millis(100));
        held = open(12);
        assert!(std::time::Instant::now() < until, "{:?}", there());
    }
    end_idle(Duration::ZERO);
    let in_use = there().0;
    let used = |stream: &_| crate::russh_client::russh_pool_connection_of(&pool, stream).is_some();
    assert!(in_use >= 1 && held.iter().all(used), "a connection in use was ended");
    give_back(held);
    end_idle(Duration::from_secs(60));
    assert_eq!(there().0, in_use, "only what was idle for long ends");
    std::thread::sleep(Duration::from_millis(20));
    end_idle(Duration::from_millis(10));
    assert_eq!(there(), (1, 2));
    // The one that stays still works.
    l.put("up", &super::stall_watchdog::tests::live::content());
    let row = l.settle(&l.start("up"));
    assert_eq!((row.status.as_str(), row.error), ("completed", None));
}
