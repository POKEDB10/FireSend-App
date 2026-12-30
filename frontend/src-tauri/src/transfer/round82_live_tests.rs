//! A game host panel types every command into the console of the running game.
use super::stall_watchdog::tests::live::{live, pinned};
use crate::recheck::{recheck_directory_integrity, Progress, RecheckStatus as S};
use std::sync::atomic::Ordering;
use std::time::Duration;

#[test]
fn a_game_console_sees_one_line_of_ours_ever() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--console"], true, Duration::from_secs(60));
        let console = l.server_root.with_file_name(format!("{}.console.log", l.server_root.file_name().unwrap().to_string_lossy()));
        std::fs::write(l.local.join("f.bin"), vec![7u8; 300_000]).unwrap();
        for direction in ["up", "down", "up"] {
            let row = l.settle(&l.start(direction));
            assert_eq!(row.status, "completed", "{engine} {direction}: {:?}", row.error);
        }
        assert_eq!(std::fs::read_to_string(&console).unwrap().lines().collect::<Vec<_>>(), ["echo firesend-$((40+2))"], "{engine}");
        // Switched off and on again by the user: asked once more.
        crate::server_commands::forget(&l.state.db_path, &crate::app_db::get_profile(&l.state.db_path, &l.profile_id).unwrap().unwrap()).unwrap();
        assert!(!crate::ssh::get_profile_allows_exec(&l.state, &l.profile_id));
        assert_eq!(std::fs::read_to_string(&console).unwrap().lines().count(), 2, "{engine}");
    }
}

/// A busy console never ends by itself and never falls silent.
#[test]
fn a_console_that_goes_on_printing_is_known_at_once() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--console", "busy"], true, Duration::from_secs(60));
        let profile = crate::app_db::get_profile(&l.state.db_path, &l.profile_id).unwrap().unwrap();
        let asked = std::time::Instant::now();
        assert!(crate::server_commands::is_console(&l.state, &profile), "{engine}");
        assert!(asked.elapsed() < Duration::from_secs(5), "{engine}: {:?}", asked.elapsed());
    }
}

/// A shell that shows each command before it runs it is no console, also when its answer comes a moment later.
#[test]
fn a_shell_that_repeats_the_command_is_no_console() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--console", "repeats"], true, Duration::from_secs(60));
        let profile = crate::app_db::get_profile(&l.state.db_path, &l.profile_id).unwrap().unwrap();
        assert!(crate::server_commands::work(&l.state, &profile), "{engine}");
    }
}

/// Files on a server without commands are read back: a change is found, and a sampled file says so.
#[test]
fn files_are_compared_without_commands() {
    let _pin = pinned("russh");
    let l = live(&["--console"], true, Duration::from_secs(60));
    let (here, there) = (l.local.join("t"), l.server_root.join("t"));
    for dir in [&here, &there] {
        std::fs::create_dir_all(dir).unwrap();
        for n in 0..20 {
            std::fs::write(dir.join(format!("{n}.txt")), vec![n as u8; 100 * n]).unwrap();
        }
    }
    let mut big: Vec<u8> = (0..40_u32 << 20).map(|i| (i.wrapping_mul(2_654_435_761) >> 23) as u8).collect();
    std::fs::write(here.join("big.bin"), &big).unwrap();
    std::fs::write(there.join("big.bin"), &big).unwrap();
    // Block 16 of 544 is none of the 512 places.
    let place = 16 * (32 << 10) + 5;
    big[place] ^= 1;
    std::fs::write(here.join("one byte.bin"), &big[..17 << 20]).unwrap();
    big[place] ^= 1;
    std::fs::write(there.join("one byte.bin"), &big[..17 << 20]).unwrap();
    std::fs::write(there.join("7.txt"), vec![8u8; 700]).unwrap();

    let compare = |every_byte| {
        let progress = std::sync::Arc::new(Progress::default());
        let found = recheck_directory_integrity(&l.state, &l.profile_id, &here.to_string_lossy(), "/t", every_byte, &progress).unwrap();
        assert_eq!(progress.files.load(Ordering::Relaxed), 22);
        (found, progress.bytes.load(Ordering::Relaxed), progress.total_bytes.load(Ordering::Relaxed))
    };
    let (found, _, _) = compare(false);
    assert_eq!((found.verification_mode.as_str(), found.sampled_files, found.unverified_files), ("content", 2, 0), "{found:?}");
    assert!(found.items.iter().any(|item| item.relative_path == "7.txt" && item.status == S::Mismatch), "{found:?}");
    assert!(found.items.iter().any(|item| item.relative_path == "one byte.bin" && item.status == S::Matched), "only every byte finds it: {found:?}");
    assert!(found.items.iter().any(|item| item.relative_path == "big.bin" && item.detail.as_deref() == Some("Compared in 512 places")));

    let (found, bytes, total) = compare(true);
    assert_eq!((found.mismatched_files, found.matched_files, found.sampled_files), (2, 20, 0), "{found:?}");
    assert!(bytes <= total && total == found.items.iter().map(|item| item.local_size).sum::<u64>(), "{bytes} of {total}");
    let one = found.items.iter().find(|item| item.relative_path == "one byte.bin").unwrap();
    assert_eq!(one.detail.as_deref(), Some(format!("The content differs at byte {place}").as_str()));

    // One file: the page names the file on the server.
    for (remote, status) in [("/t/3.txt", S::Matched), ("/t/7.txt", S::Mismatch), ("/t/none.txt", S::MissingRemote)] {
        let name = if remote == "/t/7.txt" { "7.txt" } else { "3.txt" };
        let one = recheck_directory_integrity(&l.state, &l.profile_id, &here.join(name).to_string_lossy(), remote, false, &Default::default()).unwrap();
        assert_eq!((one.items.len(), &one.items[0].status), (1, &status), "{remote}: {one:?}");
    }

    let stopped = std::sync::Arc::new(Progress::default());
    stopped.stop.store(true, Ordering::Relaxed);
    assert!(recheck_directory_integrity(&l.state, &l.profile_id, &here.to_string_lossy(), "/t", true, &stopped).is_err());
}

#[test]
fn downloads_keep_the_servers_date_when_asked() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], true, Duration::from_secs(60));
        let old = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        // A folder and more small files than one tar command would leave to the single download.
        std::fs::create_dir_all(l.server_root.join("d")).unwrap();
        for n in 0..40 {
            let file = l.server_root.join(format!("d/{n}.txt"));
            std::fs::write(&file, "x").unwrap();
            std::fs::File::options().write(true).open(&file).unwrap().set_times(std::fs::FileTimes::new().set_modified(old)).unwrap();
        }
        for keep in [None, Some(true)] {
            l.state.default_transfer_settings.lock().unwrap().preserve_timestamps = keep;
            let _ = std::fs::remove_dir_all(l.local.join("d"));
            let request = crate::models::DownloadBatchRequest { remote_paths: vec!["/d".into()], local_dir: l.local.to_string_lossy().into_owned(), conflict_policy: None, files_only: None, relative_paths: None };
            let rows = super::queue::enqueue_download_batch_with_mcp_roots(l.observer(), l.state.clone(), &l.profile_id, request, None).data.unwrap();
            for row in &rows {
                assert_eq!(l.settle(&row.id).status, "completed", "{engine}");
            }
            for n in [0, 39] {
                let time = l.local.join(format!("d/{n}.txt")).metadata().unwrap().modified().unwrap();
                assert_eq!(time == old, keep.is_some(), "{engine} {n} {keep:?}");
            }
        }
    }
}
