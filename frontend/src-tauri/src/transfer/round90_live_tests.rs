//! Rare cases in which a transfer could leave a wrong, incomplete or unwanted file behind (review of round 90).
use super::stall_watchdog::tests::live::{content, live, pinned, Live, SIZE};
use super::MockTransferObserver;
use crate::app_db;
use crate::models::*;
use std::{fs, sync::Arc, time::Duration};

fn act(l: &Live, action: &str) {
    assert!(super::bulk_action(l.observer(), Arc::clone(&l.state), action, None).ok);
}

/// Pauses the upload of f.bin at about half (the speed limit keeps it slow) and returns its row.
fn half_an_upload(l: &Live) -> TransferListItem {
    l.state.default_transfer_settings.lock().unwrap().upload_bandwidth_limit_kbps = Some(1024);
    let id = l.start("up");
    l.wait_moving(&id);
    std::thread::sleep(Duration::from_millis(400));
    act(l, "pauseAll");
    l.state.default_transfer_settings.lock().unwrap().upload_bandwidth_limit_kbps = None;
    let row = l.settle(&id);
    assert_eq!(row.status, "paused", "{:?}", row.error);
    assert!(row.done > 0 && row.done < SIZE as u64, "{}", row.done);
    row
}

fn temp_on_server(l: &Live) -> std::path::PathBuf {
    let mut names = fs::read_dir(&l.server_root).unwrap().map(|e| e.unwrap().path());
    names.find(|path| path.to_string_lossy().contains(".firesend-")).expect("a temp on the server")
}

/// The retry of an upload with "skip" put another program's `.firesend-old` over the user's file of the same size.
#[test]
fn a_retry_with_skip_touches_nothing_on_the_server() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        l.put("up", &content());
        let theirs = vec![1u8; SIZE];
        fs::write(l.server_root.join("f.bin"), &theirs).unwrap();
        fs::write(l.server_root.join("f.bin.firesend-old"), "older").unwrap();
        let mut item = l.other("up", "f.bin", Some(l.local.join("f.bin")), "/f.bin".into(), None, SIZE as u64);
        item.attempts = 1;
        app_db::upsert_queued_transfers(&l.state.db_path, &l.profile_id, std::slice::from_ref(&item), None, Some("skip"), false).unwrap();
        super::maybe_start_next(l.observer(), Arc::clone(&l.state));
        l.settle(&item.id);
        assert!(fs::read(l.server_root.join("f.bin")).unwrap() == theirs, "{engine}: the file on the server was replaced");
        assert_eq!(fs::read_to_string(l.server_root.join("f.bin.firesend-old")).unwrap(), "older", "{engine}");
    }
}

/// A missing size counted as 0: an empty file took the place of the good one on this PC.
#[test]
fn a_file_whose_size_the_server_does_not_tell_is_refused() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--no-stat-size"], false, Duration::from_secs(30));
        let dest = l.put("down", b"on the server");
        fs::write(&dest, "on this PC").unwrap();
        let row = l.settle(&l.start("down"));
        assert_eq!((row.status.as_str(), row.attempts), ("permanently_failed", 0), "{engine}: {:?}", row.error);
        assert!(row.error.as_deref().is_some_and(|e| e.starts_with("The server does not say how big this file is")), "{engine}: {:?}", row.error);
        assert_eq!(fs::read_to_string(&dest).unwrap(), "on this PC", "{engine}");
        // The viewer and "Open with" showed an empty file, and saving it would have emptied the one on the server.
        let copy = l.local.join("copy.bin");
        let err = crate::viewer::download_to(&l.state, &l.profile_id, "/f.bin", &copy).unwrap_err();
        assert!(err.contains("does not say how big this file is") && !copy.exists(), "{err}");
    }
}

/// What counted as sent was the sum of all answers, also of those behind a block that had none yet; and a pause waited
/// for the answer that did not come.
#[test]
fn a_pause_does_not_wait_for_an_answer_and_counts_only_what_is_certain() {
    let _pin = pinned("russh");
    let l = live(&["--latency-ms", "1", "--slow-write-at", "0", "--stall-secs", "8"], false, Duration::from_secs(30));
    let data = content();
    let dest = l.put("up", &data);
    let id = l.start("up");
    std::thread::sleep(Duration::from_millis(1500)); // every block but the first is answered by now
    let asked = std::time::Instant::now();
    act(&l, "pauseAll");
    let row = l.settle(&id);
    assert_eq!((row.status.as_str(), row.done), ("paused", 0), "{:?}", row.error);
    assert!(asked.elapsed() < Duration::from_secs(6), "{:?}", asked.elapsed());
    act(&l, "resumeAll");
    let row = l.settle(&id);
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert!(fs::read(dest).unwrap() == data);
}

/// Without commands on the server only size and date decided about going on; a damaged first part stayed.
#[test]
fn what_an_earlier_attempt_sent_is_looked_at_before_the_file_is_put_in_place() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    let data = content();
    let dest = l.put("up", &data);
    let row = half_an_upload(&l);
    let temp = temp_on_server(&l);
    let mut part = fs::read(&temp).unwrap();
    part[..65536].fill(0);
    fs::write(&temp, part).unwrap();
    act(&l, "resumeAll");
    let row = l.settle(&row.id);
    assert_eq!(row.status, "completed", "{:?}", row.error);
    assert!(fs::read(dest).unwrap() == data, "the damaged part was put in place");
}

/// Several segments at once: the temp has its full length from the start, so its length says nothing.
#[test]
fn a_part_written_in_segments_is_not_taken_for_a_whole_one() {
    for (engine, direction) in [("russh", "up"), ("ssh2", "up"), ("ssh2", "remote_copy")] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        let data = content();
        l.put("up", &data);
        fs::write(l.server_root.join("src.bin"), &data).unwrap();
        let mut item = match direction {
            "up" => l.other("up", "f.bin", Some(l.local.join("f.bin")), "/f.bin".into(), None, SIZE as u64),
            _ => l.other("remote_copy", "f.bin", None, "/f.bin".into(), Some("/src.bin".into()), SIZE as u64),
        };
        item.done = SIZE as u64 / 2;
        let temp = "/.f.bin.firesend-part";
        item.remote_temp_path = Some(temp.into());
        fs::write(l.server_root.join(&temp[1..]), vec![0u8; SIZE]).unwrap();
        app_db::upsert_transfer(&l.state.db_path, &l.profile_id, &item, None, Some(temp)).unwrap();
        let modified = fs::metadata(l.local.join("f.bin")).unwrap().modified().unwrap();
        let mtime = modified.duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        app_db::set_upload_source_stamp(&l.state.db_path, &item.id, (SIZE as u64, mtime)).unwrap();
        let segments = super::types::range_state_path(&l.state, &item.id);
        fs::create_dir_all(segments.parent().unwrap()).unwrap();
        fs::write(&segments, "{}").unwrap();
        super::maybe_start_next(l.observer(), Arc::clone(&l.state));
        let row = l.settle(&item.id);
        assert_eq!(row.status, "completed", "{engine} {direction}: {:?}", row.error);
        assert!(fs::read(l.server_root.join("f.bin")).unwrap() == data, "{engine} {direction}: holes in the file");
        assert!(!segments.exists(), "{engine} {direction}");
    }
}

/// Cancelled while the server computed the checksum, the transfer replaced the old file all the same.
#[test]
fn a_transfer_stopped_during_its_check_replaces_nothing() {
    for (engine, direction) in [("russh", "up"), ("russh", "down"), ("ssh2", "up"), ("ssh2", "down")] {
        let _pin = pinned(engine);
        for (action, status) in [("cancelAll", "cancelled"), ("pauseAll", "paused")] {
            let l = live(&["--hash-delay-secs", "3"], true, Duration::from_secs(30));
            let data = content();
            let dest = l.put(direction, &data);
            fs::write(&dest, "old").unwrap();
            let id = l.start(direction);
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while !l.events(&id).iter().any(|(_, i)| i.done == SIZE as u64) {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(500));
            act(&l, action);
            let row = l.settle(&id);
            assert_eq!(row.status, status, "{engine} {direction} {action}: {:?}", row.error);
            assert_eq!(fs::read(&dest).unwrap(), b"old", "{engine} {direction} {action}");
            if action == "pauseAll" {
                act(&l, "resumeAll");
                assert_eq!(l.settle(&id).status, "completed", "{direction}");
                assert!(fs::read(&dest).unwrap() == data, "{direction}");
            }
        }
    }
}

/// Short answers with a speed limit: the rest of the last one was asked for after the end had been declared.
#[test]
fn short_answers_under_a_speed_limit_do_not_end_a_download_early() {
    let _pin = pinned("russh");
    let l = live(&["--max-read-size", "40000"], false, Duration::from_secs(30));
    l.state.default_transfer_settings.lock().unwrap().download_bandwidth_limit_kbps = Some(500);
    let data = content();
    let dest = l.put("down", &data);
    let row = l.settle(&l.start("down"));
    assert_eq!((row.status.as_str(), row.attempts), ("completed", 0), "{:?}", row.error);
    assert!(fs::read(dest).unwrap() == data);
}

/// One folder that cannot be made on this PC ended the whole scan; one that cannot be read had no place to go to later.
#[test]
fn a_folder_download_goes_on_past_a_folder_this_pc_cannot_make() {
    let _pin = pinned("russh");
    let l = live(&["--fail-list-matching", "locked"], false, Duration::from_secs(30));
    for file in ["a.txt", "blocked/x.txt", "locked/y.txt", "sub/b.txt"] {
        let path = l.server_root.join("tree").join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, file).unwrap();
    }
    fs::create_dir_all(l.local.join("tree")).unwrap();
    fs::write(l.local.join("tree/blocked"), "a file").unwrap();
    let request = DownloadBatchRequest {
        remote_paths: vec!["/tree".into()],
        local_dir: l.local.to_string_lossy().into_owned(),
        conflict_policy: None,
        files_only: None,
        relative_paths: None,
    };
    let queued = super::enqueue_download_batch_for_profile(l.observer(), Arc::clone(&l.state), &l.profile_id, request);
    let scan = l.settle(&queued.data.unwrap()[0].id);
    assert_eq!(scan.status, "completed", "{:?}", scan.error);
    let rows: Vec<_> = app_db::list_transfers(&l.state.db_path).unwrap().into_iter().map(|row| l.settle(&row.id)).collect();
    let row = |name: &str| rows.iter().find(|row| row.name == name).unwrap_or_else(|| panic!("no row {name}"));
    assert_eq!((row("a.txt").status.as_str(), row("sub/b.txt").status.as_str()), ("completed", "completed"));
    assert_eq!(row("blocked").status, "permanently_failed");
    assert!(row("blocked").error.as_deref().unwrap().starts_with("Cannot create this folder: "), "{:?}", row("blocked").error);
    assert_eq!(row("locked").local_path.as_deref().map(std::path::Path::new), Some(l.local.join("tree").join("locked").as_path()));
}

/// The sign-in for an address stayed in memory after its transfer was removed.
#[test]
fn the_sign_in_for_an_address_goes_with_its_transfer() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    let choices = || super::queue::URL_CHOICES.lock().unwrap();
    for (n, action) in ["remove", "clearAll"].into_iter().enumerate() {
        let mut item = l.other("up", "u.bin", None, "/u.bin".into(), None, 1);
        item.status = "cancelled".into();
        app_db::upsert_transfer(&l.state.db_path, &l.profile_id, &item, None, None).unwrap();
        choices().insert(item.id.clone(), Default::default());
        if n == 0 {
            let request = TransferCommandRequest { transfer_id: item.id.clone() };
            assert!(super::remove_transfer(Arc::new(MockTransferObserver::new()), &l.state, &request).ok);
        } else {
            act(&l, action);
        }
        assert!(!choices().contains_key(&item.id), "{action}");
    }
}

/// After two sign-ins that ended half-way no new one is made for 30 s. The retries of a transfer went by meanwhile, each
/// with the old answer, and it failed for good although the server was back (round 92).
#[test]
fn a_transfer_waits_until_the_server_may_be_asked_again() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        l.put("down", &content());
        let pool = l.state.session_pools.lock().unwrap().get(&l.profile_id).cloned().unwrap();
        let ended = std::time::Instant::now().checked_sub(Duration::from_secs(27)).unwrap();
        // The connections made ahead are gone, as after a crash of the server.
        std::thread::sleep(Duration::from_millis(1500));
        {
            let mut state = pool.state.lock().unwrap();
            crate::state::drop_russh_sftp_channels(std::mem::take(&mut state.russh_sftp_channels));
            state.russh_handles.clear();
            state.idle.clear();
            state.total = 0;
            state.login_refused = Some((ended, format!("SSH connection failed: {}", crate::ssh::ENDED_DURING_SIGN_IN)));
        }
        let id = l.start("down");
        let row = l.settle(&id);
        assert_eq!((row.status.as_str(), row.attempts), ("completed", 1), "{engine}: {:?}", row.error);
    }
}

/// "Retry" on a failed transfer removed what had arrived and began at zero; "Retry all failed" went on (round 93).
#[test]
fn retry_goes_on_with_what_has_arrived() {
    for (engine, direction) in [("russh", "down"), ("russh", "up"), ("ssh2", "down"), ("ssh2", "up")] {
        let _pin = pinned(engine);
        let l = live(&[], false, Duration::from_secs(30));
        let data = content();
        let dest = l.put(direction, &data);
        {
            let mut settings = l.state.default_transfer_settings.lock().unwrap();
            settings.upload_bandwidth_limit_kbps = Some(1024);
            settings.download_bandwidth_limit_kbps = Some(1024);
        }
        let id = l.start(direction);
        l.wait_moving(&id);
        std::thread::sleep(Duration::from_millis(400));
        act(&l, "pauseAll");
        let before = l.settle(&id).done;
        assert!(before > 0 && before < SIZE as u64, "{engine} {direction}: {before}");
        crate::app_db::bulk_set_transfer_status(&l.state.db_path, Some(&[id.clone()]), &["paused"], "permanently_failed").unwrap();
        let seen = l.events(&id).len();
        assert!(super::retry(l.observer(), Arc::clone(&l.state), &TransferCommandRequest { transfer_id: id.clone() }).ok);
        std::thread::sleep(Duration::from_millis(300));
        let row = l.settle(&id);
        assert_eq!(row.status, "completed", "{engine} {direction}: {:?}", row.error);
        assert!(fs::read(&dest).unwrap() == data, "{engine} {direction}");
        let least = l.events(&id)[seen..].iter().map(|(_, item)| item.done).min().unwrap();
        assert!(least >= before / 2, "{engine} {direction}: began again at {least}, {before} bytes were there");
    }
}
