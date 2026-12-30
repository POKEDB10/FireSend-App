//! Round 49 live tests (transfer findings 1 to 7 of the bug hunt), on the stall watchdog's harness.

use super::round33_live_tests::{relay, second};
use super::stall_watchdog::tests::live::{content, live, pinned, Live, SIZE};
use crate::app_db;
use crate::models::{ConnectionOpenInput, SecretInput, TransferListItem};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

fn assert_completed(l: &Live, row: &TransferListItem) {
    assert_eq!(row.status, "completed", "{:?}; errors {:?}", row.error, l.errors(&row.id));
}

// ── 1: the active connection ─────────────────────────────────────────────────

/// While the active connection's session is busy, "the active server" is still that server; with no active connection
/// and several open pools it is an error, never one of them.
#[test]
fn a_busy_active_connection_is_never_mistaken_for_another_server() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    let others: Vec<_> = (0..4).map(|_| second(&l, &[])).collect();
    assert!(crate::ssh::active_profile(&l.state).is_err(), "no active connection, five pools");

    let record = app_db::list_profiles(&l.state.db_path).unwrap().into_iter().find(|p| p.id == l.profile_id).unwrap();
    let input = ConnectionOpenInput {
        profile: crate::models::ProfileInput {
            id: Some(record.id.clone()),
            name: record.name.clone(),
            host: record.host.clone(),
            port: record.port,
            username: record.username.clone(),
            auth_kind: record.auth_kind.clone(),
            default_remote_path: record.default_remote_path.clone(),
            transfer_settings: record.transfer_settings.clone(),
            ..Default::default()
        },
        secret: SecretInput { password: Some("pass".to_string().into()), private_key: None, passphrase: None },
        fingerprint: None,
    };
    let opened = crate::ssh::connection_open(&l.state, input);
    assert!(opened.ok, "{:?}", opened.error);
    let session = l.state.sessions.lock().unwrap().get(&opened.data.unwrap().session_id).cloned().unwrap();
    let _busy = session.lock().unwrap();
    assert_eq!(crate::ssh::active_profile(&l.state).unwrap().id, l.profile_id);
    drop(others);
}

// ── 2: the russh relay ───────────────────────────────────────────────────────

/// Source and destination flags; the relay must end with the exact bytes, whatever engine finished it.
fn relayed_exactly(source: &[&str], dest: &[&str]) -> (Live, TransferListItem) {
    let l = live(source, false, Duration::from_secs(30));
    let b = second(&l, dest);
    let data = content();
    l.put("down", &data);
    let row = relay(&l, &b.profile_id, "/out", None);
    assert_completed(&l, &row);
    assert!(std::fs::read(b.root.join("out/f.bin")).unwrap() == data, "byte-identical");
    assert_eq!(names_in(&b.root.join("out")), ["f.bin"], "no temp left");
    (l, row)
}

#[test]
fn russh_relay_puts_short_reads_where_they_belong() {
    let _pin = pinned("russh");
    let (l, row) = relayed_exactly(&["--max-read-size", "10000"], &[]);
    assert!(l.errors(&row.id).is_empty(), "{:?}", l.errors(&row.id));
}

#[test]
fn russh_relay_never_publishes_a_file_after_a_failed_read_or_write() {
    let _pin = pinned("russh");
    relayed_exactly(&["--fail-read-unsupported-after-bytes", "1048576"], &[]);
    relayed_exactly(&[], &["--fail-write-unsupported-after-bytes", "1048576"]);
}

#[test]
fn russh_relay_with_a_refused_close_keeps_the_old_file() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(30));
    let b = second(&l, &["--fail-close-matching", ".firesend-"]);
    l.put("down", &content());
    std::fs::create_dir_all(b.root.join("out")).unwrap();
    std::fs::write(b.root.join("out/f.bin"), b"the old file").unwrap();
    let mut item = l.other("remote_relay", "f.bin", None, "/out/f.bin".into(), Some("/f.bin".into()), SIZE as u64);
    item.profile_id = b.profile_id.clone();
    let result = super::relay::run_russh_pipelined_relay(
        &l.observer(), &l.state, &mut item, &l.profile_id, &b.profile_id, "/f.bin", "/out/f.bin.firesend-relay-x", SIZE as u64,
    );
    assert!(result.is_err(), "{result:?}");
    assert_eq!(std::fs::read(b.root.join("out/f.bin")).unwrap(), b"the old file");
    assert_eq!(names_in(&b.root.join("out")), ["f.bin"], "no temp left");
}

// ── 3: Skip and Rename protect a file created after queueing ─────────────────

/// The download stalls half-way, the user saves a file under its name, then it finishes.
fn finish_onto_a_new_file(engine: &str, policy: &str) -> (Live, TransferListItem, Vec<u8>) {
    let l = live(&["--stall-after-bytes", "1048576", "--stall-secs", "3"], false, Duration::from_secs(30));
    let data = content();
    let target = l.put("down", &data);
    let item = l.other("down", "f.bin", Some(target.clone()), "/f.bin".into(), None, SIZE as u64);
    app_db::upsert_queued_transfers(&l.state.db_path, &l.profile_id, std::slice::from_ref(&item), None, Some(policy), false).unwrap();
    super::maybe_start_next(l.observer(), Arc::clone(&l.state));
    l.wait_moving(&item.id);
    std::fs::write(&target, b"the user's file").unwrap();
    let row = l.settle(&item.id);
    assert_eq!(std::fs::read(&target).unwrap(), b"the user's file", "{engine}: never replaced");
    (l, row, data)
}

fn skip_and_rename_keep_a_file_created_meanwhile(engine: &str) {
    let _pin = pinned(engine);
    let (l, row, _) = finish_onto_a_new_file(engine, "skip");
    assert_eq!(row.status, "skipped", "{:?}", row.error);
    assert_eq!(names_in(&l.local), ["f.bin"], "no temp left");

    let (l, row, data) = finish_onto_a_new_file(engine, "rename");
    assert_completed(&l, &row);
    assert_eq!(names_in(&l.local), ["f (1).bin", "f.bin"]);
    assert!(std::fs::read(l.local.join("f (1).bin")).unwrap() == data, "byte-identical");
    assert_eq!(row.local_path.as_deref(), Some(l.local.join("f (1).bin").to_string_lossy().as_ref()), "the row names the real file");
}

#[test]
fn russh_skip_and_rename_keep_a_file_created_meanwhile() {
    skip_and_rename_keep_a_file_created_meanwhile("russh");
}

#[test]
fn ssh2_skip_and_rename_keep_a_file_created_meanwhile() {
    skip_and_rename_keep_a_file_created_meanwhile("ssh2");
}

/// The policy a user picks for a download reaches the stored row (one file and a list of files).
#[test]
fn a_download_is_queued_with_its_conflict_policy() {
    let _pin = pinned("russh");
    let l = live(&["--stall-on", "open", "--stall-secs", "30"], false, Duration::from_secs(30));
    l.put("down", &content());
    std::fs::copy(l.server_root.join("f.bin"), l.server_root.join("g.bin")).unwrap();
    *l.state.active_profile_id.lock().unwrap() = Some(l.profile_id.clone());
    let local_dir = l.local.to_string_lossy().into_owned();
    let one = crate::models::DownloadRequest { remote_path: "/f.bin".into(), local_dir: local_dir.clone(), conflict_policy: Some("skip".into()) };
    let one = super::enqueue_download(l.observer(), Arc::clone(&l.state), one);
    assert!(one.ok, "{:?}", one.error);
    let list = crate::models::DownloadBatchRequest {
        remote_paths: vec!["/g.bin".into()],
        local_dir,
        conflict_policy: Some("rename".into()),
        files_only: Some(true),
        relative_paths: None,
    };
    let list = super::enqueue_download_batch(l.observer(), Arc::clone(&l.state), list);
    assert!(list.ok, "{:?}", list.error);
    let policy = |name: &str| {
        let rows = app_db::list_transfers(&l.state.db_path).unwrap();
        let id = &rows.iter().find(|r| r.remote_path == name).unwrap().id;
        app_db::get_transfer_upload_conflict_policy(&l.state.db_path, id).unwrap()
    };
    assert_eq!((policy("/f.bin").as_deref(), policy("/g.bin").as_deref()), (Some("skip"), Some("rename")));
}

// ── 4: range-parallel resume ─────────────────────────────────────────────────

/// The state file says "all segments done", but the part file is gone: everything is fetched again, not zeros.
#[test]
fn range_parallel_resume_without_its_part_file_starts_again() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, Duration::from_secs(30));
    let data = content();
    let dest = l.put("down", &data);
    l.state.default_transfer_settings.lock().unwrap().enable_experimental_multistream = Some(true);
    let item = l.other("down", "f.bin", Some(dest.clone()), "/f.bin".into(), None, SIZE as u64);
    let target = dest.to_string_lossy().into_owned();
    let temp = super::download_temp_path(&target, &item.id, None);
    let mtime = std::fs::metadata(l.server_root.join("f.bin")).unwrap().modified().unwrap();
    let mtime = mtime.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let mut state =
        super::load_or_init_range_state(&l.state, &item.id, "down", "/f.bin", &temp, &target, SIZE as u64, 16 * 1024 * 1024, Some(mtime)).unwrap();
    state.completed_segments.fill(true);
    super::save_range_state(&super::range_state_path(&l.state, &item.id), &state).unwrap();
    let id = l.start_item(item);
    let row = l.settle(&id);
    assert_completed(&l, &row);
    assert!(l.engines(&id).contains(&"sftp_range_parallel".to_string()), "the engine under test ran: {:?}", l.engines(&id));
    assert!(std::fs::read(dest).unwrap() == data, "the real bytes, not zeros");
}

// ── 5 and 6: what may be resumed ─────────────────────────────────────────────

/// A copy interrupted half-way, its kept temp marked with 7s. With the source unchanged it goes on behind them; when the
/// source was replaced by another version of the same size, everything is copied again.
#[test]
fn remote_copy_resumes_only_from_the_same_source() {
    let _pin = pinned("ssh2");
    let half = SIZE / 2;
    for changed in [true, false] {
        let l = live(&[], false, Duration::from_secs(30));
        let source = l.server_root.join("f.bin");
        std::fs::write(&source, content()).unwrap();
        let mtime = std::fs::metadata(&source).unwrap().modified().unwrap();
        let secs = mtime.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let mut item = l.other("remote_copy", "c.bin", None, "/c.bin".into(), Some("/f.bin".into()), SIZE as u64);
        item.done = half as u64;
        std::fs::write(l.server_root.join(format!("c.bin.firesend-remote-copy-{}", item.id)), vec![7u8; half]).unwrap();
        app_db::upsert_transfer(&l.state.db_path, &l.profile_id, &item, None, None).unwrap();
        app_db::set_upload_source_stamp(&l.state.db_path, &item.id, (SIZE as u64, secs * 1000)).unwrap();

        let mut want = content();
        if changed {
            want.iter_mut().for_each(|b| *b = !*b);
            std::fs::write(&source, &want).unwrap();
            std::fs::File::options().write(true).open(&source).unwrap().set_modified(mtime + Duration::from_secs(60)).unwrap();
        } else {
            want[..half].fill(7);
        }
        let id = l.start_item(item);
        let row = l.settle(&id);
        assert_completed(&l, &row);
        assert!(std::fs::read(l.server_root.join("c.bin")).unwrap() == want, "source changed: {changed}");
    }
}

/// The temp of an interrupted transfer is gone and the target still holds an older file of the same size: that is
/// not this transfer's work, so everything is sent again.
fn a_target_of_the_same_size_is_not_this_transfer(engine: &str, direction: &str) {
    let _pin = pinned(engine);
    let l = live(&[], false, Duration::from_secs(30));
    let data = content();
    let mut item = if direction == "up" {
        l.put("up", &data);
        l.other("up", "f.bin", Some(l.local.join("f.bin")), "/t.bin".into(), None, SIZE as u64)
    } else {
        std::fs::write(l.server_root.join("f.bin"), &data).unwrap();
        l.other("remote_copy", "t.bin", None, "/t.bin".into(), Some("/f.bin".into()), SIZE as u64)
    };
    let target = l.server_root.join("t.bin");
    std::fs::write(&target, vec![7u8; SIZE]).unwrap();
    item.done = SIZE as u64 / 2;
    let id = l.start_item(item);
    let row = l.settle(&id);
    assert_completed(&l, &row);
    assert!(std::fs::read(&target).unwrap() == data, "{engine} {direction}: the new bytes are there");
}

#[test]
fn russh_upload_does_not_take_an_old_target_for_its_own() {
    a_target_of_the_same_size_is_not_this_transfer("russh", "up");
}

#[test]
fn ssh2_upload_does_not_take_an_old_target_for_its_own() {
    a_target_of_the_same_size_is_not_this_transfer("ssh2", "up");
}

#[test]
fn remote_copy_does_not_take_an_old_target_for_its_own() {
    a_target_of_the_same_size_is_not_this_transfer("ssh2", "remote_copy");
}

// ── 7: a source that shrinks ─────────────────────────────────────────────────

/// The local file is cut short during its upload: that attempt ends with a clear error and the retry sends the file
/// as it is now.
fn a_shrinking_source_ends_the_attempt(engine: &str) {
    let _pin = pinned(engine);
    let l = live(&["--stall-after-bytes", "1048576", "--stall-secs", "3"], false, Duration::from_secs(30));
    let dest = l.put("up", &content());
    // Much longer than the engine reads ahead of the server's answers.
    std::fs::File::options().write(true).open(l.local.join("f.bin")).unwrap().set_len(256 * 1024 * 1024).unwrap();
    let id = l.start("up");
    l.wait_moving(&id);
    let short = SIZE as u64 / 2 + 4096;
    std::fs::File::options().write(true).open(l.local.join("f.bin")).unwrap().set_len(short).unwrap();
    let row = l.settle(&id);
    assert_completed(&l, &row);
    assert_eq!(l.errors(&id), ["The file got shorter while it was being uploaded"]);
    assert!(std::fs::read(dest).unwrap() == content()[..short as usize], "the file as it is now");
}

#[test]
fn russh_upload_of_a_shrinking_file_ends_and_retries() {
    a_shrinking_source_ends_the_attempt("russh");
}

#[test]
fn ssh2_upload_of_a_shrinking_file_ends_and_retries() {
    a_shrinking_source_ends_the_attempt("ssh2");
}
