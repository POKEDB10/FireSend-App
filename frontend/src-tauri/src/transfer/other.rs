//! Transfers of connections that are not SFTP (`crate::remote`). `maybe_start_next` sends a claimed row here before
//! any SFTP code sees it. The rules are the same: temp name, size check, then the final name; pause, cancel, limits,
//! retries and conflict rules come from the shared helpers.

use super::*;
use crate::remote::{self, Remote, RemoteError, CHANGED};
use std::collections::HashSet;

const STOPPED: &str = "__STOPPED__";
/// From this size on a download uses several connections, when few transfers run.
const SPLIT_FROM: u64 = 32 << 20;
const PIECE: u64 = 8 << 20;
/// Where each piece needs a connection of its own (FTP), which takes a while to get fast.
const LONG_PIECE: u64 = 64 << 20;
const PIECES_AT_ONCE: usize = 6;

/// Err for the row: `__PERMANENT__:` ends it, anything else is tried again.
fn row_error(remote: &Remote, err: RemoteError) -> String {
    match err {
        RemoteError::Temporary(why) => why,
        RemoteError::Stopped(why) => why,
        RemoteError::SignIn(_) => {
            remote.sign_in_refused();
            format!("__PERMANENT__:{err}")
        }
        // Plain JSON: `retry_or_fail` knows it and ends the row with its text.
        RemoteError::Certificate(json) => json,
        _ => format!("__PERMANENT__:{err}"),
    }
}

/// The live row: counts bytes, waits for the speed limit, ends the engine on pause or cancel.
struct Meter<'a> {
    observer: &'a Arc<dyn TransferObserver>,
    state: &'a Arc<AppState>,
    item: &'a mut TransferListItem,
    temps: (Option<String>, Option<String>),
    limit_kbps: Option<u64>,
    speed: Speed,
    emitted: (Instant, u64),
    persisted: Instant,
}

impl<'a> Meter<'a> {
    fn start(observer: &'a Arc<dyn TransferObserver>, state: &'a Arc<AppState>, item: &'a mut TransferListItem, temps: (Option<String>, Option<String>), streams: usize, mode: &str) -> Self {
        let settings = transfer_settings_for_profile(state, &item.profile_id);
        let (up, down) = transfer_limits_for_settings(&settings);
        let lane = scheduler_lane_for_transfer(&item.direction, item.batch_kind.as_deref(), item.size, &settings);
        set_transfer_telemetry(item, mode, streams, remote::BLOCK, lane);
        item.status = "running".into();
        item.updated_at = now_ms();
        let _ = app_db::upsert_transfer(&state.db_path, &item.profile_id, item, temps.0.as_deref(), temps.1.as_deref());
        emit_transfer(observer.as_ref(), "transfer:state", item);
        let limit_kbps = if item.direction == "up" { up } else { down };
        let done = item.done;
        Self { observer, state, item, temps, limit_kbps, speed: Speed::from(done), emitted: (progress_clock_start(), done), persisted: Instant::now() }
    }

    /// Bytes that are asked for again.
    fn take_back(&mut self, bytes: u64) {
        self.item.done = self.item.done.saturating_sub(bytes);
    }

    fn stopped(&self) -> bool {
        should_pause_or_cancel(self.state, &self.item.id).is_some_and(|(paused, cancelled)| paused || cancelled)
    }

    fn add(&mut self, bytes: usize) -> Result<(), String> {
        let shared = if self.item.direction == "up" { &self.state.global_upload_limiter } else { &self.state.global_download_limiter };
        // In steps: under a low limit this takes a minute, and everybody else in this transfer waits for the meter.
        let until = Instant::now() + limiter::shared_limit_wait(self.limit_kbps, shared, bytes).unwrap_or_default();
        while Instant::now() < until && !self.stopped() {
            thread::sleep(until.saturating_duration_since(Instant::now()).min(Duration::from_millis(250)));
        }
        if self.stopped() {
            return Err(STOPPED.into());
        }
        self.item.done += bytes as u64;
        self.item.speed = self.speed.now(self.item.done);
        if should_emit_progress(self.emitted.0, self.emitted.1, self.item.done, self.item.size) {
            if should_persist_progress(self.persisted, self.item.done, self.item.size) {
                self.item.updated_at = now_ms();
                app_db::enqueue_transfer_progress_upsert(&self.state.db_path, &self.item.profile_id, self.item, self.temps.0.as_deref(), self.temps.1.as_deref());
                self.persisted = Instant::now();
            }
            emit_transfer(self.observer.as_ref(), "transfer:progress", self.item);
            self.emitted = (Instant::now(), self.item.done);
        }
        Ok(())
    }
}

/// The local file as the server client reads it.
struct Source<'a, 'b> {
    file: fs::File,
    meter: &'a mut Meter<'b>,
    left: u64,
    /// Looks once more before the last bytes go out: on some servers they make the file final.
    last: &'a dyn Fn() -> Result<(), String>,
}

impl Read for Source<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let got = self.file.read(buf)?;
        self.meter.add(got).map_err(io::Error::other)?;
        let before = self.left;
        self.left = before.saturating_sub(got as u64);
        if before > 0 && self.left == 0 {
            (self.last)().map_err(io::Error::other)?;
        }
        Ok(got)
    }
}

/// Runs a claimed row; the caller has registered its worker.
pub(crate) fn run(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, mut item: TransferListItem, remote: Result<Arc<Remote>, String>) {
    thread::spawn(move || {
        let id = item.id.clone();
        if is_lazy_marker(&item) {
            scan_folder(&observer, &state, item, remote);
        } else {
            let settings = transfer_settings_for_profile(&state, &item.profile_id);
            let result = remote.and_then(|remote| match item.direction.as_str() {
                // The folder limit of an assistant is checked over SFTP only; without the check nothing is written.
                _ if app_db::get_transfer_mcp_roots(&state.db_path, &item.id)?.is_some() => Err("__PERMANENT__:Assistants can use SFTP connections only".into()),
                "up" => upload(&observer, &state, &mut item, &remote),
                "down" => download(&observer, &state, &mut item, &remote, &settings),
                _ => Err("__PERMANENT__:This is only possible between SFTP servers; download the files and upload them instead".into()),
            });
            finish(&observer, &state, item, result);
        }
        forget_worker(&state, &id);
        maybe_start_next(observer, state);
    });
}

fn finish(observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, mut item: TransferListItem, result: Result<(), String>) {
    let profile_id = item.profile_id.clone();
    let local_temp = item.local_temp_path.clone();
    let Err(err) = result else {
        item.speed = 0;
        item.done = item.size;
        if item.status != "skipped" {
            item.status = "completed".into();
        }
        item.updated_at = now_ms();
        let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None);
        emit_transfer(observer.as_ref(), "transfer:completed", &item);
        return;
    };
    // Unfinished uploads leave nothing on the server, so the next try starts at 0.
    if item.direction == "up" {
        item.done = 0;
    }
    match err.strip_prefix("__PERMANENT__:") {
        Some(why) => {
            if let Some(temp) = &local_temp {
                cleanup_download_temp(temp);
            }
            item.status = "permanently_failed".into();
            item.speed = 0;
            item.error = Some(why.to_owned());
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None);
            emit_transfer(observer.as_ref(), "transfer:error", &item);
        }
        // Pause and cancel, too: it looks at the flags first.
        None => retry_or_fail(Arc::clone(observer), Arc::clone(state), item, &profile_id, local_temp, None, err),
    }
}

/// A name next to `path` that is free on the server.
fn free_remote_name(remote: &Remote, path: &str) -> Result<String, RemoteError> {
    let (dir, name) = (remote::parent(path), path.rsplit('/').next().unwrap_or(path));
    let used: HashSet<String> = remote.store.list(dir)?.into_iter().map(|e| e.name).collect();
    let mut names = (1..10_000).map(|attempt| conflict_renamed_name(name, attempt)).filter(|n| !used.contains(n));
    names.next().map(|n| remote::join(dir, &n)).ok_or(RemoteError::Exists)
}

fn upload(observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, item: &mut TransferListItem, remote: &Remote) -> Result<(), String> {
    let local = item.local_path.clone().ok_or("__PERMANENT__:Missing local path")?;
    if super::upload::became_a_link(item) {
        return Err(format!("__PERMANENT__:{}", super::upload::LINK_NOW));
    }
    let file = fs::File::open(&local).map_err(|e| format!("{local}: {e}"))?;
    let before = file.metadata().map_err(|e| e.to_string())?;
    let target = remote::clean_path(&item.remote_path).map_err(|e| row_error(remote, e))?;
    let policy = queued_upload_policy(state, &item.id)?;
    let fail = |err| row_error(remote, err);

    let mut target = target;
    let direct = remote.store.abilities().whole_files_only;
    if policy.is_some() && !(remote.was_free(&target) && !direct) && remote.store.in_use(&target).map_err(fail)? {
        if policy == Some(ConflictPolicy::Skip) {
            item.error = Some(upload_skipped_note(&target));
            item.status = "skipped".into();
            return Ok(());
        }
        target = free_remote_name(remote, &target).map_err(fail)?;
        item.remote_path = target.clone();
    }
    let looked = policy.is_some().then(Instant::now);
    remote.ensure_dir(remote::parent(&target)).map_err(fail)?;

    // Never the name of another transfer, and one that a listing shows for what it is.
    let place = if direct { target.clone() } else { format!("{target}.firesend-uploading-{}", item.id) };
    item.size = before.len();
    item.done = 0;
    let size = item.size;
    let temp = (!direct).then(|| place.clone());
    let local_time = before.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|t| t.as_secs() as i64);
    let note = |path: &str, tag: Option<&str>, server_time: Option<i64>| {
        if let Some(time) = local_time {
            remote::sync::remember(&state.db_path, &remote.server, path, size, tag, server_time, time);
        }
    };
    // A file that changed while it was read is a mixture of both versions.
    let same = || match fs::metadata(&local) {
        Ok(after) if (after.len(), after.modified().ok()) == (before.len(), before.modified().ok()) => Ok(()),
        Ok(_) => Err("The file changed while it was sent".to_owned()),
        Err(err) => Err(err.to_string()),
    };
    // With a temporary name the rename finds out whether the final one is still free.
    let last = || {
        same()?;
        // A small file is sent within a moment of the first look.
        if direct && looked.is_some_and(|at| at.elapsed() > Duration::from_secs(1)) && remote.store.in_use(&target).map_err(|e| e.to_string())? {
            return Err("Another file came under this name on the server meanwhile".into());
        }
        Ok(())
    };
    // An empty file is sent without a look at the pause button.
    still_wanted(state, &item.id)?;
    // From the look to the moment the file has its name. Without a temporary name that is the whole upload.
    let id = item.id.clone();
    let alone = |target: &str| policy.is_some().then(|| remote.alone_at(target, || still_wanted(state, &id))).transpose();
    let _placing = if direct { alone(&target)? } else { None };
    let sent = {
        let mut meter = Meter::start(observer, state, item, (None, temp), 1, "other_single");
        let source = &mut Source { file, meter: &mut meter, left: size, last: &last };
        if direct && policy.is_some() { remote.store.write_new(&place, size, source) } else { remote.store.write(&place, size, source) }
    };
    let discard = |err: String| {
        if !direct {
            let _ = remote.store.delete_file(&place);
        }
        err
    };
    let tag = match sent {
        Ok(tag) => tag,
        Err(RemoteError::Exists) if direct && policy == Some(ConflictPolicy::Skip) => {
            item.error = Some(upload_skipped_note(&target));
            item.status = "skipped".into();
            return Ok(());
        }
        // The next try looks for another free name.
        Err(RemoteError::Exists) if direct && policy.is_some() => return Err("Another file came under this name on the server meanwhile".into()),
        Err(err) => {
            if err == RemoteError::NotFound || matches!(err, RemoteError::Refused(_)) {
                remote.forget_dirs();
            }
            return Err(discard(fail(err)));
        }
    };
    if direct {
        let time = if tag.is_none() { remote.store.stat(&target).ok().and_then(|e| e.modified) } else { None };
        note(&target, tag.as_deref(), time);
        return Ok(());
    }
    let mut placing = alone(&target).map_err(discard)?;
    let (arrived, mut in_use) = remote.store.look_before_rename(&place, &target).map_err(|e| discard(fail(e)))?;
    if arrived.size != size {
        return Err(discard(format!("The server has {} of {size} bytes", arrived.size)));
    }
    for _ in 0..16 {
        still_wanted(state, &item.id).map_err(discard)?;
        match remote.store.rename_seen(&place, &target, policy.is_none(), in_use.take()) {
            Ok(()) => {
                note(&target, None, arrived.modified);
                item.remote_path = target;
                return Ok(());
            }
            Err(RemoteError::Exists) if policy == Some(ConflictPolicy::Skip) => {
                discard(String::new());
                item.error = Some(upload_skipped_note(&target));
                item.status = "skipped".into();
                return Ok(());
            }
            Err(RemoteError::Exists) if policy == Some(ConflictPolicy::Rename) => {
                target = free_remote_name(remote, &target).map_err(|e| discard(fail(e)))?;
                // Never two at once, or two uploads could wait for each other.
                drop(placing.take());
                placing = alone(&target).map_err(discard)?;
            }
            Err(err) => return Err(discard(fail(err))),
        }
    }
    Err(discard(format!("No free name next to {target}")))
}

fn download(observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, item: &mut TransferListItem, remote: &Remote, settings: &crate::models::TransferSettings) -> Result<(), String> {
    let fail = |err| row_error(remote, err);
    let path = remote::clean_path(&item.remote_path).map_err(fail)?;
    let target = match item.local_path.clone() {
        Some(target) => target,
        None => {
            let name = local_name_for_remote(&remote_basename(&path))?;
            let dir = settings.default_download_dir.clone().unwrap_or_else(|| ".".into());
            Path::new(&dir).join(name).to_string_lossy().into_owned()
        }
    };
    let temp = item.local_temp_path.clone().unwrap_or_else(|| download_temp_path(&target, &item.id, settings.temp_download_file_extension.as_deref()));
    item.local_path = Some(target.clone());
    item.local_temp_path = Some(temp.clone());
    if let Some(dir) = Path::new(&target).parent() {
        fs::create_dir_all(dir).map_err(|e| local_create_error(&dir.to_string_lossy(), e))?;
    }

    // A small file: without a question before it, where the server's answer says all that is needed.
    if (1..=PIECE).contains(&item.size) && fs::symlink_metadata(&temp).is_err() {
        let mut file = OpenOptions::new().create_new(true).write(true).open(&temp).map_err(|e| local_create_error(&temp, e))?;
        item.done = 0;
        let got = {
            let mut meter = Meter::start(observer, state, item, (Some(temp.clone()), None), 1, "other_single");
            remote.store.read_whole(&path, &mut |part| {
                file.write_all(part).map_err(|e| e.to_string())?;
                meter.add(part.len())
            })
        };
        drop(file);
        match got {
            Some(Ok(entry)) => {
                item.size = entry.size;
                return finish_file(state, item, &temp, &target, &entry);
            }
            // The usual way finds out what it is instead, and starts again.
            None | Some(Err(RemoteError::NotFound)) => {}
            Some(Err(err)) => return Err(fail(err)),
        }
    }

    let entry = remote.store.stat(&path).map_err(fail)?;
    if entry.is_dir {
        return Err("__PERMANENT__:This is a folder, not a file".into());
    }
    // Going on needs the same file as before: same server and name, same size, and the same version or time.
    let version = version_of(&remote.server, &path, &entry);
    let meta = sidecar_meta_path(&temp);
    let have = fs::symlink_metadata(&temp).ok().filter(|m| m.is_file()).map_or(0, |m| m.len());
    let same = version.is_some() && read_resume_sidecar(&meta) == version.map(|v| (entry.size, v));
    let whole_only = remote.whole_only.load(Ordering::Relaxed);
    let mut from = if same && have <= entry.size && !whole_only { have } else { 0 };
    let few = state.active_transfer_count.load(Ordering::Relaxed) <= 2;
    let parts = remote.store.abilities().split_download && !whole_only;
    // Started in pieces: the temp file has its full length already.
    let mut missing = version.filter(|_| parts && have == entry.size).and_then(|v| read_missing(&meta, entry.size, v));
    // What is there may be the start of the file twice.
    if (from > 0 || missing.is_some()) && remote.store.hides_the_start() && entry.size > 0 && !begins_where_asked(remote, &path, entry.size).map_err(fail)? {
        (from, missing) = (0, None);
    }
    let parts = parts && !remote.whole_only.load(Ordering::Relaxed);
    // Without a version or a time nobody could tell that the pieces are of two files.
    let split = missing.is_some() || parts && few && version.is_some() && entry.size - from >= SPLIT_FROM;
    let mut file = OpenOptions::new().create(true).truncate(false).write(true).open(&temp).map_err(|e| local_create_error(&temp, e))?;
    // First, or the note about the new version would lie next to bytes of the old one.
    if missing.is_none() {
        file.set_len(from).map_err(|e| e.to_string())?;
    }
    match version {
        Some(_) if missing.is_some() => {}
        Some(version) => write_resume_sidecar(&meta, entry.size, version).map_err(|e| local_create_error(&meta, e))?,
        None => drop(fs::remove_file(&meta)),
    }

    item.size = entry.size;
    let mut whole = false;
    if split {
        let size = entry.size;
        let versions = entry.tag.is_some();
        let long = if versions { PIECE.max(size / 16_384) } else { ((size - from) / (2 * PIECES_AT_ONCE as u64)).clamp(PIECE, LONG_PIECE) };
        let begun = missing.is_some();
        let (left, tag) = missing.take().map_or((None, None), |(left, tag)| (Some(left), tag));
        let mut pieces = Pieces {
            missing: left.unwrap_or_else(|| (0..(size - from).div_ceil(long)).map(|n| (from + n * long, size.min(from + (n + 1) * long))).collect()),
            at_once: if few { PIECES_AT_ONCE } else { 1 },
            versions,
            size,
            // What a single stream left is of the version that is there now, so the pieces have to be.
            tag: tag.or_else(|| entry.tag.as_deref().filter(|_| from > 0).map(|tag| Some(tag_number(tag)))),
        };
        let done = |pieces: &Pieces| size - pieces.missing.iter().map(|(from, to)| to - from).sum::<u64>();
        // Before the file gets its full length, or that would count as all of it.
        let note = |left: &[(u64, u64)], tag: Option<Option<u64>>| {
            if let Some(version) = version {
                let _ = write_missing(&meta, size, version, tag, left);
            }
        };
        if !begun {
            if let Some(version) = version {
                write_missing(&meta, size, version, pieces.tag, &pieces.missing).map_err(|e| local_create_error(&meta, e))?;
            }
            preallocate_file_zero_stall(&file, size)?;
        }
        item.done = done(&pieces);
        let meter = Mutex::new(Meter::start(observer, state, item, (Some(temp.clone()), None), pieces.at_once, "other_split"));
        let got = read_split(remote, &path, &file, &mut pieces, &note, &meter);
        drop(meter);
        item.done = done(&pieces);
        match got {
            Ok(()) => whole = true,
            // No parts from this server: all of it, from the start.
            Err(RemoteError::NoResume | RemoteError::NoParts) => {
                if let Some(version) = version {
                    file.set_len(0).map_err(|e| e.to_string())?;
                    write_resume_sidecar(&meta, size, version).map_err(|e| local_create_error(&meta, e))?;
                }
                from = 0;
            }
            // Nobody knows which pieces are of which version.
            Err(RemoteError::Temporary(why)) if why == CHANGED => {
                drop(file);
                cleanup_download_temp(&temp);
                return Err(why);
            }
            Err(err) => return Err(fail(err)),
        }
    }
    while !whole {
        file.set_len(from).and_then(|()| file.seek(SeekFrom::Start(from))).map_err(|e| e.to_string())?;
        item.done = from;
        let mut meter = Meter::start(observer, state, item, (Some(temp.clone()), None), 1, "other_single");
        let (mut left, mut too_much) = (entry.size - from, false);
        let mut take = |part: &[u8]| {
            let Some(rest) = left.checked_sub(part.len() as u64) else {
                too_much = true;
                return Err(CHANGED.into());
            };
            left = rest;
            file.write_all(part).map_err(|e| e.to_string())?;
            meter.add(part.len())
        };
        let got = match &entry.tag {
            _ if from == entry.size => Ok(()),
            // What is there is of the version that is told now, so the rest has to be.
            Some(tag) if from > 0 => remote.store.read_rest(&path, from, tag, &mut take),
            _ => remote.store.read(&path, from, None, &mut take).map(drop),
        };
        match got {
            Ok(()) => whole = true,
            Err(RemoteError::Temporary(why)) if why == CHANGED => {
                drop(file);
                cleanup_download_temp(&temp);
                return Err(why);
            }
            // No parts from this server: all of it, from the start.
            Err(RemoteError::NoResume | RemoteError::NoParts) if from > 0 => from = 0,
            // It sent the file from its start, whatever was asked for.
            Err(_) if too_much && from > 0 => {
                remote.whole_only.store(true, Ordering::Relaxed);
                from = 0;
            }
            Err(err) => return Err(fail(err)),
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);
    let now = remote.store.stat(&path).map_err(fail)?;
    if (now.size, now.modified, &now.tag) != (entry.size, entry.modified, &entry.tag) {
        cleanup_download_temp(&temp);
        return Err(CHANGED.into());
    }
    finish_file(state, item, &temp, &target, &entry)
}

/// Looked at right before a file takes its final name: the questions before that can take a while.
fn still_wanted(state: &AppState, id: &str) -> Result<(), String> {
    if should_pause_or_cancel(state, id).is_some_and(|(paused, cancelled)| paused || cancelled) { Err(STOPPED.into()) } else { Ok(()) }
}

fn finish_file(state: &Arc<AppState>, item: &mut TransferListItem, temp: &str, target: &str, entry: &remote::Entry) -> Result<(), String> {
    still_wanted(state, &item.id)?;
    let id = item.id.clone();
    let mtime = entry.modified.and_then(|t| u64::try_from(t).ok()).unwrap_or(0);
    super::mcp_guard::finish_download(state, item, None, temp, target, entry.size, Some(mtime)).map_err(|err| {
        eprintln!("[TRANSFER] {id}: {err}");
        err
    })
}

/// One number for one version of one file, for the note next to an unfinished download.
fn version_of(server: &str, path: &str, entry: &remote::Entry) -> Option<u64> {
    if entry.tag.is_none() && entry.modified.is_none() {
        return None;
    }
    Some(number_of(&format!("{server}\n{path}\n{:?}\n{:?}", entry.tag, entry.modified)))
}

/// The same version can have a weak tag at first and a strong one later.
fn tag_number(tag: &str) -> u64 {
    number_of(tag.trim_start_matches("W/"))
}

/// Asks for the last byte only.
fn begins_where_asked(remote: &Remote, path: &str, size: u64) -> Result<bool, RemoteError> {
    let mut got = 0;
    let read = remote.store.read(path, size - 1, None, &mut |part| {
        got += part.len();
        if got > 1 { Err("The server sent more than was asked for".into()) } else { Ok(()) }
    });
    if got > 1 || read == Err(RemoteError::NoParts) {
        remote.whole_only.store(true, Ordering::Relaxed);
    }
    match read {
        _ if got > 1 => Ok(false),
        Err(RemoteError::NoResume | RemoteError::NoParts) => Ok(false),
        read => read.map(|_| got == 1),
    }
}

fn number_of(text: &str) -> u64 {
    use sha2::{Digest, Sha256};
    u64::from_be_bytes(Sha256::digest(text)[..8].try_into().expect("a digest has 32 bytes"))
}

/// What is still to come of a download in pieces, from-to, for the note next to it.
type Missing = Vec<(u64, u64)>;

/// `tag`: a number for the version the server named when it sent the pieces that are there; `Some(None)`: it named none.
fn write_missing(meta: &str, size: u64, version: u64, tag: Option<Option<u64>>, missing: &[(u64, u64)]) -> io::Result<()> {
    let parts: Vec<_> = missing.iter().map(|(from, to)| format!("{from}-{to}")).collect();
    // The last character says that the note is whole: half of one would call pieces done that are not there.
    fs::write(meta, format!("pieces:{size}:{version}:{}:{};", tag.map(|tag| tag.map_or("-".into(), |tag| tag.to_string())).unwrap_or_default(), parts.join(",")))
}

/// `None` for the note of a download in one stream, for another file or version, and for one that makes no sense.
fn read_missing(meta: &str, size: u64, version: u64) -> Option<(Missing, Option<Option<u64>>)> {
    let note = fs::read_to_string(meta).ok()?;
    let (tag, parts) = note.strip_prefix(&format!("pieces:{size}:{version}:"))?.strip_suffix(';')?.split_once(':')?;
    let tag = match tag {
        "" => None,
        "-" => Some(None),
        tag => Some(Some(tag.parse().ok()?)),
    };
    let missing: Missing = parts.split(',').filter(|part| !part.is_empty()).map(|part| {
        let (from, to) = part.split_once('-')?;
        Some((from.parse().ok()?, to.parse().ok()?))
    }).collect::<Option<_>>()?;
    let mut end = 0;
    missing.iter().all(|&(from, to)| end <= from && from < to && to <= size && { end = to; true }).then_some((missing, tag))
}

fn write_at(file: &fs::File, mut part: &[u8], mut at: u64) -> io::Result<()> {
    while !part.is_empty() {
        #[cfg(windows)]
        let wrote = std::os::windows::fs::FileExt::seek_write(file, part, at)?;
        #[cfg(unix)]
        let wrote = std::os::unix::fs::FileExt::write_at(file, part, at)?;
        if wrote == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        (part, at) = (&part[wrote..], at + wrote as u64);
    }
    Ok(())
}

type Note<'a> = dyn Fn(&[(u64, u64)], Option<Option<u64>>) + Sync + 'a;

struct Pieces {
    missing: Missing,
    at_once: usize,
    /// The server tells the version of what it sends. Then a piece counts only as a whole: that of a part is not known.
    versions: bool,
    size: u64,
    /// The version of the pieces that are there, as the answers named it; `Some(None)`: they named none.
    tag: Option<Option<u64>>,
}

/// Pieces over several connections, each written to its place. `note` hears what is still missing.
fn read_split(remote: &Remote, path: &str, file: &fs::File, pieces: &mut Pieces, note: &Note, meter: &Mutex<Meter>) -> Result<(), RemoteError> {
    struct Shared {
        next: usize,
        parts: Missing,
        noted: Instant,
        tag: Option<Option<u64>>,
        failed: Option<RemoteError>,
    }
    let (versions, size) = (pieces.versions, pieces.size);
    let count = pieces.missing.len();
    let shared = Mutex::new(Shared { next: 0, parts: std::mem::take(&mut pieces.missing), noted: Instant::now(), tag: pieces.tag, failed: None });
    let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
    let meter = || meter.lock().unwrap_or_else(|e| e.into_inner());
    let left = |parts: &[(u64, u64)]| parts.iter().copied().filter(|(from, to)| from < to).collect::<Missing>();
    let end = |err| {
        lock().failed.get_or_insert(err);
    };
    thread::scope(|scope| {
        for _ in 0..pieces.at_once.min(count) {
            scope.spawn(|| loop {
                let (piece, start, to) = {
                    let mut now = lock();
                    if now.failed.is_some() || now.next >= count {
                        return;
                    }
                    // The last one first: it shows whether the server knows parts at all.
                    let piece = now.next.checked_sub(1).unwrap_or(count - 1);
                    now.next += 1;
                    (piece, now.parts[piece].0, now.parts[piece].1)
                };
                let (mut at, mut tries) = (start, 0);
                loop {
                    let (before, mut too_much) = (at, false);
                    // FTP cannot ask for a length. A server that begins at the start of the file whatever it is asked for
                    // shows it where the file must end.
                    let len = (versions || to < size).then_some(to - at);
                    let read = remote.store.read(path, at, len, &mut |part| {
                        if part.len() as u64 > to - at {
                            too_much = true;
                            return Err("The server sent more than was asked for".into());
                        }
                        write_at(file, part, at).map_err(|e| e.to_string())?;
                        at += part.len() as u64;
                        meter().add(part.len())?;
                        let mut now = lock();
                        if now.failed.is_some() {
                            return Err(STOPPED.into());
                        }
                        if !versions {
                            now.parts[piece].0 = at;
                            if now.noted.elapsed() >= Duration::from_secs(2) {
                                note(&left(&now.parts), now.tag);
                                now.noted = Instant::now();
                            }
                        }
                        Ok(())
                    });
                    if too_much {
                        remote.whole_only.store(true, Ordering::Relaxed);
                        return end(RemoteError::NoResume);
                    }
                    match read {
                        Ok(tag) if at == to => {
                            let mut now = lock();
                            let tag = tag.map(|tag| tag_number(&tag));
                            // Also one that names no version after others did: it may come from an old copy on the way.
                            if *now.tag.get_or_insert(tag) != tag {
                                drop(now);
                                return end(RemoteError::Temporary(CHANGED.into()));
                            }
                            now.parts[piece].0 = to;
                            if now.noted.elapsed() >= Duration::from_secs(2) {
                                note(&left(&now.parts), now.tag);
                                now.noted = Instant::now();
                            }
                            break;
                        }
                        Err(RemoteError::Temporary(_)) | Ok(_) if tries < 3 => {
                            // A megabyte is worth a new start of the count, a byte at a time is not.
                            tries = if at - before >= 1 << 20 && !versions { 1 } else { tries + 1 };
                            if versions {
                                meter().take_back(at - start);
                                at = start;
                            }
                            thread::sleep(Duration::from_millis(200 << tries));
                            if lock().failed.is_some() {
                                return;
                            }
                        }
                        Err(RemoteError::NoParts) => {
                            remote.whole_only.store(true, Ordering::Relaxed);
                            return end(RemoteError::NoParts);
                        }
                        Ok(_) => return end(RemoteError::Temporary("A piece of the file is incomplete".into())),
                        Err(err) => return end(err),
                    }
                }
            });
        }
    });
    let ended = shared.into_inner().unwrap_or_else(|e| e.into_inner());
    pieces.missing = left(&ended.parts);
    note(&pieces.missing, ended.tag);
    ended.failed.map_or(Ok(()), Err)
}

/// Queues every file of a folder; one entry that cannot be read becomes a failed row and the rest goes on.
fn scan_folder(observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, mut marker: TransferListItem, remote: Result<Arc<Remote>, String>) {
    let profile_id = marker.profile_id.clone();
    let (mut count, mut bytes) = (0_u64, 0_u64);
    let mut left_out: Vec<(String, &str)> = Vec::new();
    let result = (|| -> Result<(), String> {
        let remote = remote?;
        let id = marker.id.clone();
        if app_db::get_transfer_mcp_roots(&state.db_path, &id)?.is_some() {
            return Err("Assistants can use SFTP connections only".into());
        }
        if app_db::bulk_set_transfer_status(&state.db_path, Some(std::slice::from_ref(&id)), &["connecting"], "running")? != 1 {
            return Ok(());
        }
        marker.status = "running".into();
        emit_transfer(observer.as_ref(), "transfer:state", &marker);
        let batch_id = marker.batch_id.clone().ok_or("Missing folder batch")?;
        let batch = marker.name.clone();
        let local_root = PathBuf::from(marker.local_path.as_deref().ok_or("Missing folder path")?);
        let policy = queued_upload_policy(state, &id)?;
        let up = marker.direction == "up";
        let skip_empty = transfer_settings_for_profile(state, &profile_id).skip_zero_byte_files == Some(true);
        let kind = if up { "folder_upload" } else { "folder_download" };
        let remote_root = if up { remote::join(remote::parent(&marker.remote_path), &batch) } else { marker.remote_path.clone() };
        let remote_root = remote::clean_path(&remote_root).map_err(|e| row_error(&remote, e))?;
        // A paused scan starts again: what it queued before is not queued twice.
        let stored = stored_paths(state, &batch_id, &id, up)?;
        let mut pending: Vec<TransferListItem> = Vec::new();
        let mut last_flush = Instant::now();
        let row = |relative: &str, local: &Path, path: String, size: u64, status: &str| {
            queue_item(
                Uuid::new_v4().to_string(), profile_id.clone(), relative.to_owned(), &marker.direction, Some(local.to_string_lossy().into_owned()), path,
                None, None, Some(batch_id.clone()), Some(batch.clone()), Some(kind.into()), Some(relative.to_owned()), size, 0, status,
            )
        };
        let failed = |relative: &str, local: &Path, path: String, error: String| {
            let mut item = row(relative, local, path, 0, "permanently_failed");
            item.error = Some(error);
            item
        };
        // (local folder, folder on the server, the part below the chosen folder)
        let mut stack = vec![(local_root, remote_root.clone(), String::new())];
        let ahead = (!up).then(|| lists_ahead(&remote, &remote_root));
        loop {
            check_scan(state, &id)?;
            // The server's folders come in the order in which it answers, a folder always before those in it.
            let (next, listed) = match &ahead {
                None => (stack.pop(), None),
                Some(ahead) => match ahead.recv_timeout(Duration::from_millis(200)) {
                    Ok((path, listed)) => match stack.iter().position(|(_, waiting, _)| *waiting == path) {
                        Some(at) => (Some(stack.swap_remove(at)), Some(listed)),
                        // Below a folder whose name this PC cannot keep.
                        None => continue,
                    },
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if !pending.is_empty() {
                            flush_lazy_transfer_batch(observer, state, &marker, &mut pending, None, policy)?;
                            last_flush = Instant::now();
                        }
                        continue;
                    }
                    Err(_) if stack.is_empty() => (None, None),
                    Err(_) => return Err("Reading the folders on the server ended early".into()),
                },
            };
            let Some((local, path, relative)) = next else { break };
            let below = |name: &str| if relative.is_empty() { name.to_owned() } else { format!("{relative}/{name}") };
            let listed = match listed {
                None => list_local(&local, skip_empty, &below, &mut left_out),
                Some(all) => all.map_err(|e| row_error(&remote, e)).and_then(|all| list_remote(&local, all, skip_empty, &below, &mut left_out)),
            };
            let (entries, refused) = match listed {
                Ok(listed) => listed,
                Err(err) if relative.is_empty() => return Err(err),
                Err(err) => {
                    pending.push(failed(&relative, &local, path, format!("Cannot list this folder: {}", err.trim_start_matches("__PERMANENT__:"))));
                    continue;
                }
            };
            let new = up && remote.ensure_dir(&path).map_err(|e| row_error(&remote, e))?;
            if !up {
                fs::create_dir_all(&local).map_err(|e| local_create_error(&local.to_string_lossy(), e))?;
            }
            for (name, error) in refused {
                pending.push(failed(&below(&name), &local, remote::join(&path, &name), error));
            }
            for (name, local, is_dir, size) in entries {
                let (path, relative) = (remote::join(&path, &name), below(&name));
                if is_dir {
                    stack.push((local, path, relative));
                    continue;
                }
                let key = if up { local.to_string_lossy().into_owned() } else { path.clone() };
                if stored.contains(&key) || (!up && policy == Some(ConflictPolicy::Skip) && local.exists()) {
                    continue;
                }
                count += 1;
                bytes += size;
                if new {
                    remote.note_free(path.clone());
                }
                pending.push(row(&relative, &local, path, size, "queued"));
                if pending.len() >= LAZY_TRANSFER_BATCH_SIZE || last_flush.elapsed() >= LAZY_TRANSFER_BATCH_INTERVAL {
                    flush_lazy_transfer_batch(observer, state, &marker, &mut pending, None, policy)?;
                    last_flush = Instant::now();
                }
            }
        }
        flush_lazy_transfer_batch(observer, state, &marker, &mut pending, None, policy)
    })();
    let result = result.map_err(|err| err.trim_start_matches("__PERMANENT__:").to_owned());
    finalize_lazy_marker(observer.as_ref(), state, &profile_id, marker, (count, bytes), &left_out, result);
}

fn stored_paths(state: &AppState, batch_id: &str, marker: &str, up: bool) -> Result<HashSet<String>, String> {
    app_db::with_read_conn(&state.db_path, |conn| {
        let column = if up { "local_path" } else { "remote_path" };
        let mut rows = conn
            .prepare(&format!("SELECT {column} FROM transfer_queue WHERE batch_id = ?1 AND id <> ?2 AND status <> 'cancelled'"))
            .map_err(|e| e.to_string())?;
        let found = rows.query_map(rusqlite::params![batch_id, marker], |row| row.get::<_, String>(0)).map_err(|e| e.to_string())?;
        found.collect::<Result<_, _>>().map_err(|e| e.to_string())
    })
}

/// (name on the server, path on this PC, folder, size) of each entry, and (name, why) of those refused.
type Listed = (Vec<(String, PathBuf, bool, u64)>, Vec<(String, String)>);

fn list_local(dir: &Path, skip_empty: bool, below: &dyn Fn(&str) -> String, left_out: &mut Vec<(String, &str)>) -> Result<Listed, String> {
    let (mut entries, mut refused) = (Vec::new(), Vec::new());
    for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let name = entry.map_err(|e| e.to_string())?.file_name();
        let path = dir.join(&name);
        let found = crate::local_fs::utf8_child_name(&name, dir).and_then(|name| fs::symlink_metadata(&path).map(|m| (name, m)).map_err(|e| e.to_string()));
        match found {
            Err(err) => refused.push((name.to_string_lossy().into_owned(), err)),
            // A link can lead outside the chosen folder.
            Ok((name, meta)) if meta.file_type().is_symlink() => left_out.push((below(&name), "link")),
            Ok((name, meta)) if !meta.is_dir() && !meta.is_file() => left_out.push((below(&name), "not a file")),
            Ok((_, meta)) if skip_empty && meta.is_file() && meta.len() == 0 => {}
            Ok((name, meta)) => entries.push((name.to_string(), path, meta.is_dir(), if meta.is_dir() { 0 } else { meta.len() })),
        }
    }
    entries.sort();
    Ok((entries, refused))
}

/// The folders of the server, read a few at a time; the reading ends when nobody takes them any more.
fn lists_ahead(remote: &Arc<Remote>, root: &str) -> std::sync::mpsc::Receiver<(String, Result<Vec<remote::Entry>, RemoteError>)> {
    let (tx, rx) = std::sync::mpsc::sync_channel(64);
    let (remote, root) = (Arc::clone(remote), root.to_owned());
    thread::spawn(move || remote::sync::walk_folders(&remote, &root, false, &|| false, &|dir, _, listed| tx.send((dir.to_owned(), listed)).is_ok()));
    rx
}

fn list_remote(dir: &Path, all: Vec<remote::Entry>, skip_empty: bool, below: &dyn Fn(&str) -> String, left_out: &mut Vec<(String, &str)>) -> Result<Listed, String> {
    let (mut entries, mut refused) = (Vec::new(), Vec::new());
    let mut taken = HashSet::new();
    for entry in all {
        // One that leads back up would never end.
        if entry.is_link && entry.is_dir {
            left_out.push((below(&entry.name), "link"));
            continue;
        }
        if skip_empty && !entry.is_dir && entry.size == 0 && !entry.no_size {
            continue;
        }
        match local_name_for_remote(&entry.name) {
            Ok(safe) => {
                let local = dir.join(local_sibling_name(safe, &mut taken));
                entries.push((entry.name, local, entry.is_dir, entry.size));
            }
            Err(err) => refused.push((entry.name, err)),
        }
    }
    entries.sort();
    Ok((entries, refused))
}

/// `queue::remote_stats` for a server that is not SFTP, with the kind in the SFTP mode bits.
pub(crate) fn stats(state: &AppState, remote: &Remote, op: u8, paths: &[String]) -> Result<Vec<super::queue::StatReply>, String> {
    if op == crate::sftp_pipeline::SSH_FXP_MKDIR {
        return Err(crate::remote::app::ONLY_SFTP.into());
    }
    Ok(replies(state, remote, paths, remote.store.stat_many(paths)))
}

/// `queue::remote_stats` with LSTAT before a sync. `new`: nothing is replaced or deleted for the path with this number.
pub(crate) fn stats_for_sync(state: &AppState, profile_id: &str, paths: Vec<String>, new: impl Fn(usize) -> bool) -> Result<Vec<super::queue::StatReply>, String> {
    let Some(remote) = remote::for_profile(state, profile_id)? else {
        return super::queue::remote_stats(state, profile_id, crate::sftp_pipeline::SSH_FXP_LSTAT, paths);
    };
    let mut found = vec![Err(RemoteError::NotFound); paths.len()];
    for only_new in [true, false] {
        let (numbers, some): (Vec<usize>, Vec<String>) = paths.iter().cloned().enumerate().filter(|(n, _)| new(*n) == only_new).unzip();
        let answers = if some.is_empty() { Vec::new() } else if only_new { remote.store.stat_new(&some) } else { remote.store.stat_many(&some) };
        numbers.into_iter().zip(answers).for_each(|(n, answer)| found[n] = answer);
    }
    Ok(replies(state, &remote, &paths, found))
}

fn replies(state: &AppState, remote: &Remote, paths: &[String], mut found: Vec<remote::Result<remote::Entry>>) -> Vec<super::queue::StatReply> {
    for (path, _) in paths.iter().zip(&found).filter(|(_, found)| **found == Err(RemoteError::NotFound)) {
        remote.note_free(path.clone());
    }
    // A sync compares this with its scan, which shows the same time.
    let _ = remote::sync::with_our_times(&state.db_path, &remote.server, &mut found.iter_mut().flatten().collect::<Vec<_>>());
    found.into_iter().map(|entry| match entry {
        Ok(entry) => Ok(crate::sftp_pipeline::SftpAttrs {
            size: (!entry.is_dir).then_some(entry.size),
            permissions: Some(if entry.is_dir { 0o040_000 } else { 0o100_000 }),
            mtime: entry.modified.and_then(|time| u32::try_from(time).ok()),
            ..Default::default()
        }),
        Err(RemoteError::NotFound) => Err((2, "No such file".into())),
        Err(err) => Err((crate::sftp_pipeline::SSH_FX_FAILURE, err.to_string())),
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unfinished_download_goes_on_only_with_the_same_file() {
        let entry = |tag: Option<&str>, modified| remote::Entry { size: 5, tag: tag.map(str::to_owned), modified, ..Default::default() };
        let first = version_of("a:21/me", "/x", &entry(Some("1"), Some(7)));
        assert!(first.is_some());
        assert_eq!(first, version_of("a:21/me", "/x", &entry(Some("1"), Some(7))));
        for other in [version_of("a:21/me", "/x", &entry(Some("2"), Some(7))), version_of("b:21/me", "/x", &entry(Some("1"), Some(7))), version_of("a:21/me", "/y", &entry(Some("1"), Some(7)))] {
            assert_ne!(first, other);
        }
        assert_eq!(version_of("a:21/me", "/x", &entry(None, None)), None, "nothing tells two versions apart");
    }

    /// A web server that sends whole files only, whatever part of one is asked for.
    #[test]
    fn a_big_file_comes_from_a_server_without_parts() {
        const SIZE: usize = (SPLIT_FROM + 5) as usize;
        let port = remote::test_server(|head, _| if head.starts_with("GET") { ("200 OK".into(), vec![7; SIZE]) } else { ("207 Multi-Status".into(), about(SIZE)) });
        let (item, content) = big(port, SIZE);
        assert!(item.unwrap().status == "completed" && content == vec![7; SIZE]);
    }

    /// What a WebDAV server says about the file "/big".
    fn about(size: usize) -> Vec<u8> {
        format!("<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/big</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>{size}</d:getcontentlength><d:getetag>\"1\"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>").into_bytes()
    }

    /// Downloads "/big" from a WebDAV server on this PC.
    fn big(port: u16, size: usize) -> (Result<TransferListItem, String>, Vec<u8>) {
        big_in(crate::test_dir::tempdir().unwrap().path(), port, size)
    }

    fn big_in(dir: &Path, port: u16, size: usize) -> (Result<TransferListItem, String>, Vec<u8>) {
        big_from(dir, "webdav-http", port, size)
    }

    fn big_from(dir: &Path, protocol: &str, port: u16, size: usize) -> (Result<TransferListItem, String>, Vec<u8>) {
        let state = crate::mcp::create_headless_app_state(dir.join("parts.sqlite"));
        let remote = remote::open(&state.db_path, protocol, "127.0.0.1", port, "", String::new().into(), Duration::from_secs(20)).unwrap();
        let target = dir.join("big");
        let mut item = queue_item(
            "big".into(), "p".into(), "big".into(), "down", Some(target.to_string_lossy().into_owned()), "/big".into(), None, None, None, None, None, None, size as u64, 0, "connecting",
        );
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::default());
        let done = download(&observer, &state, &mut item, &remote, &crate::models::TransferSettings::default());
        (done.map(|()| item), fs::read(&target).unwrap_or_default())
    }

    /// A name a sync has just found free, or one in a folder made for this upload, is not asked for again.
    #[test]
    fn an_upload_asks_only_for_what_nobody_has_just_asked() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (log, taken) = (Arc::clone(&asked), Arc::new(AtomicBool::new(false)));
        let in_use = Arc::clone(&taken);
        let port = remote::test_server(move |head, _| {
            let method = head.split(' ').next().unwrap().to_owned();
            let temp = head.contains(".firesend-uploading-");
            log.lock().unwrap().push(method.clone());
            match method.as_str() {
                "PROPFIND" if temp => {
                    let path = head.split(' ').nth(1).unwrap();
                    ("207 Multi-Status".into(), String::from_utf8(about(3)).unwrap().replace("/big", path).into_bytes())
                }
                "PROPFIND" => ("404 Not Found".into(), Vec::new()),
                "MOVE" if in_use.load(Ordering::Relaxed) => ("412 Precondition Failed".into(), Vec::new()),
                _ => ("201 Created".into(), Vec::new()),
            }
        });
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("asked.sqlite"));
        let remote = remote::open(&state.db_path, "webdav-http", "127.0.0.1", port, "", String::new().into(), Duration::from_secs(20)).unwrap();
        let local = dir.path().join("a");
        fs::write(&local, b"abc").unwrap();
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::default());
        let mut item = queue_item("a".into(), "p".into(), "a".into(), "up", Some(local.to_string_lossy().into_owned()), "/a".into(), None, None, None, None, None, None, 3, 0, "queued");
        app_db::upsert_queued_transfers(&state.db_path, "p", std::slice::from_ref(&item), None, Some("skip"), false).unwrap();
        item.status = "running".into();
        app_db::upsert_transfer(&state.db_path, "p", &item, None, None).unwrap();
        let mut send = || {
            item.remote_path = "/a".into();
            item.status = "running".into();
            upload(&observer, &state, &mut item, &remote).unwrap();
            (item.status.clone(), std::mem::take(&mut *asked.lock().unwrap()))
        };
        assert_eq!(send().1, ["PROPFIND", "PROPFIND", "PUT", "PROPFIND", "MOVE"]);
        stats(&state, &remote, crate::sftp_pipeline::SSH_FXP_STAT, &["/a".into()]).unwrap();
        asked.lock().unwrap().clear();
        assert_eq!(send().1, ["PUT", "PROPFIND", "MOVE"]);
        // Another program took the name meanwhile: its file stays.
        remote.note_free("/a".into());
        taken.store(true, Ordering::Relaxed);
        assert_eq!(send(), ("skipped".into(), ["PUT", "PROPFIND", "MOVE", "DELETE"].map(String::from).to_vec()));
    }

    /// The file is replaced while its pieces come, and is the old one again at the end.
    #[test]
    fn pieces_of_two_versions_never_become_one_file() {
        const SIZE: usize = (SPLIT_FROM + 5) as usize;
        for (other, fits) in [("W/\"1\"", true), ("\"2\"", false)] {
            let port = remote::test_server(move |head, _| {
                let Some(range) = head.lines().find_map(|l| l.strip_prefix("range: bytes=")) else { return ("207 Multi-Status".into(), about(SIZE)) };
                let (from, to) = range.split_once('-').unwrap();
                let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
                let tag = if from == PIECE as usize { other } else { "\"1\"" };
                (format!("206 Partial Content\r\nContent-Range: bytes {from}-{to}/{SIZE}\r\nETag: {tag}"), vec![7; to + 1 - from])
            });
            let (item, content) = big(port, SIZE);
            assert_eq!((item.is_ok(), content.len()), (fits, if fits { SIZE } else { 0 }), "{item:?}");
        }
    }

    /// A download in pieces that ended half-way asks only for what is missing, and a piece that ended early goes on
    /// where it stopped unless the server tells versions.
    #[test]
    fn a_download_in_pieces_goes_on_where_it_stopped() {
        const SIZE: usize = (SPLIT_FROM + 5) as usize;
        const LAST: usize = SPLIT_FROM as usize;
        for versions in [true, false] {
            let asked = Arc::new(Mutex::new(Vec::new()));
            let (log, closed) = (Arc::clone(&asked), Arc::new(AtomicBool::new(true)));
            let refuse = Arc::clone(&closed);
            let port = remote::test_server(move |head, _| {
                let about = String::from_utf8(about(SIZE)).unwrap();
                let about = if versions { about } else { about.replace("<d:getetag>\"1\"</d:getetag>", "<d:getlastmodified>Mon, 28 Dec 2026 10:00:00 GMT</d:getlastmodified>") };
                let Some(range) = head.lines().find_map(|l| l.strip_prefix("range: bytes=")) else { return ("207 Multi-Status".into(), about.into_bytes()) };
                let (from, to) = range.split_once('-').unwrap();
                let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap_or(SIZE - 1));
                let first = {
                    let mut log = log.lock().unwrap();
                    let first = !log.contains(&from);
                    log.push(from);
                    first
                };
                if refuse.load(Ordering::Relaxed) && from == LAST {
                    thread::sleep(Duration::from_secs(2));
                    return ("403 Forbidden".into(), Vec::new());
                }
                // The second piece ends early the first time.
                let to = if from == PIECE as usize && first { from + 999 } else { to };
                let tag = if versions { "\r\nETag: \"1\"" } else { "" };
                (format!("206 Partial Content\r\nContent-Range: bytes {from}-{to}/{SIZE}{tag}"), (from..=to).map(|n| (n / 1000) as u8).collect())
            });
            let dir = crate::test_dir::tempdir().unwrap();
            assert!(big_in(dir.path(), port, SIZE).0.is_err());
            let mut first = std::mem::take(&mut *asked.lock().unwrap());
            first.sort_unstable();
            let p = PIECE as usize;
            assert_eq!(first, if versions { vec![0, p, p, 2 * p, 3 * p, LAST] } else { vec![0, p, p + 1000, 2 * p, 3 * p, LAST] });
            closed.store(false, Ordering::Relaxed);
            let (item, content) = big_in(dir.path(), port, SIZE);
            assert_eq!(item.unwrap().done, SIZE as u64);
            assert!(content.iter().enumerate().all(|(n, byte)| *byte == (n / 1000) as u8) && content.len() == SIZE);
            assert_eq!(*asked.lock().unwrap(), [LAST], "only what was missing");
        }
    }

    #[test]
    fn a_note_about_pieces_is_believed_only_when_it_makes_sense() {
        let dir = crate::test_dir::tempdir().unwrap();
        let meta = dir.path().join("n").to_string_lossy().into_owned();
        for tag in [None, Some(None), Some(Some(5))] {
            write_missing(&meta, 100, 7, tag, &[(0, 10), (50, 100)]).unwrap();
            assert_eq!(read_missing(&meta, 100, 7), Some((vec![(0, 10), (50, 100)], tag)));
        }
        assert_eq!((read_missing(&meta, 101, 7), read_missing(&meta, 100, 8), read_resume_sidecar(&meta)), (None, None, None));
        // Only a part of the note was written.
        let whole = fs::read_to_string(&meta).unwrap();
        for end in 0..whole.len() {
            fs::write(&meta, &whole[..end]).unwrap();
            assert_eq!((read_missing(&meta, 100, 7), read_resume_sidecar(&meta)), (None, None), "{end}");
        }
        write_missing(&meta, 100, 7, None, &[]).unwrap();
        assert_eq!(read_missing(&meta, 100, 7), Some((vec![], None)));
        for wrong in ["100:7", "pieces:100:7::0-10,5-20;", "pieces:100:7::10-10;", "pieces:100:7::0-101;", "pieces:100:7::0-;", "pieces:100:7::0-5,x;", "pieces:100:7:x:0-5;"] {
            fs::write(&meta, wrong).unwrap();
            assert_eq!(read_missing(&meta, 100, 7), None, "{wrong}");
        }
    }

    /// What is there is of version 1; the server says 1 when asked, and sends 2.
    #[test]
    fn the_rest_of_a_file_is_of_the_same_version() {
        const SIZE: usize = (SPLIT_FROM + 5) as usize;
        let second = Arc::new(AtomicBool::new(false));
        let now = Arc::clone(&second);
        let port = remote::test_server(move |head, _| {
            let Some(range) = head.lines().find_map(|l| l.strip_prefix("range: bytes=")) else { return ("207 Multi-Status".into(), about(SIZE)) };
            let (from, to) = range.split_once('-').unwrap();
            let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
            let version = if now.load(Ordering::Relaxed) { 2 } else { 1 };
            if version == 1 && from == PIECE as usize {
                thread::sleep(Duration::from_secs(1));
                return ("403 Forbidden".into(), Vec::new());
            }
            (format!("206 Partial Content\r\nContent-Range: bytes {from}-{to}/{SIZE}\r\nETag: \"{version}\""), vec![version; to + 1 - from])
        });
        let dir = crate::test_dir::tempdir().unwrap();
        assert!(big_in(dir.path(), port, SIZE).0.is_err());
        second.store(true, Ordering::Relaxed);
        assert_eq!(big_in(dir.path(), port, SIZE).0.unwrap_err(), CHANGED);
        let (item, content) = big_in(dir.path(), port, SIZE);
        assert!(item.is_ok() && content == vec![2; SIZE]);
    }

    /// Puts `there` where an earlier try would have left it, with the note of a single stream.
    fn left_there(dir: &Path, protocol: &str, port: u16, there: &[u8]) {
        let remote = remote::open(&dir.join("look.sqlite"), protocol, "127.0.0.1", port, "", String::new().into(), Duration::from_secs(20)).unwrap();
        let entry = remote.store.stat("/big").unwrap();
        let temp = download_temp_path(&dir.join("big").to_string_lossy(), "big", None);
        fs::write(&temp, there).unwrap();
        write_resume_sidecar(&sidecar_meta_path(&temp), entry.size, version_of(&remote.server, "/big", &entry).unwrap()).unwrap();
    }

    /// The listing still tells version 1, and an old copy or a newer file comes.
    #[test]
    fn what_an_earlier_try_left_goes_on_only_with_its_own_version() {
        for (size, there) in [(1000, 400), (SPLIT_FROM as usize * 2, PIECE as usize)] {
            for tag in ["\"1\"", "W/\"1\"", "\"2\"", "\"1-gzip\"", ""] {
                let port = remote::test_server(move |head, _| {
                    let Some(range) = head.lines().find_map(|l| l.strip_prefix("range: bytes=")) else { return ("207 Multi-Status".into(), about(size)) };
                    let (from, to) = range.split_once('-').unwrap();
                    let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap_or(size - 1));
                    (format!("206 Partial Content\r\nContent-Range: bytes {from}-{to}/{size}{}", if tag.is_empty() { String::new() } else { format!("\r\nETag: {tag}") }), vec![7; to + 1 - from])
                });
                let dir = crate::test_dir::tempdir().unwrap();
                left_there(dir.path(), "webdav-http", port, &vec![1; there]);
                let (item, content) = big_in(dir.path(), port, size);
                if !tag.ends_with("\"1\"") {
                    assert_eq!(item.unwrap_err(), CHANGED, "{size} {tag}");
                    assert!(!Path::new(&download_temp_path(&dir.path().join("big").to_string_lossy(), "big", None)).exists());
                } else {
                    assert!(item.is_ok() && content[..there].iter().all(|b| *b == 1) && content[there..].iter().all(|b| *b == 7), "{size} {tag}");
                }
            }
        }
    }

    /// Bytes of a newer version, and then the line ends before the answer is complete.
    #[test]
    fn nothing_of_another_version_stays_when_the_line_ends() {
        const SIZE: usize = 200_000;
        const THERE: usize = 1000;
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        thread::spawn(move || {
            for mut line in server.incoming().flatten() {
                let mut head = [0; 4096];
                let got = line.read(&mut head).unwrap_or(0);
                let (says, length, body) = if head[..got].starts_with(b"GET") {
                    (format!("206 Partial Content\r\nContent-Range: bytes {THERE}-{}/{SIZE}\r\nETag: \"2\"", SIZE - 1), SIZE - THERE, vec![7; 50_000])
                } else {
                    ("207 Multi-Status".into(), about(SIZE).len(), about(SIZE))
                };
                let _ = write!(line, "HTTP/1.1 {says}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
                let _ = line.write_all(&body);
            }
        });
        let dir = crate::test_dir::tempdir().unwrap();
        left_there(dir.path(), "webdav-http", port, &[1; THERE]);
        assert!(big_in(dir.path(), port, SIZE).0.is_err());
        let left = fs::read(download_temp_path(&dir.path().join("big").to_string_lossy(), "big", None)).unwrap_or_default();
        assert!(!left.contains(&7), "{} bytes", left.len());
    }

    /// One answer names no version while the others do.
    #[test]
    fn a_piece_without_a_version_among_others_is_not_taken() {
        const SIZE: usize = SPLIT_FROM as usize;
        let port = remote::test_server(|head, _| {
            let Some(range) = head.lines().find_map(|l| l.strip_prefix("range: bytes=")) else { return ("207 Multi-Status".into(), about(SIZE)) };
            let (from, to) = range.split_once('-').unwrap();
            let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap_or(SIZE - 1));
            let tag = if from == PIECE as usize { "" } else { "\r\nETag: \"1\"" };
            (format!("206 Partial Content\r\nContent-Range: bytes {from}-{to}/{SIZE}{tag}"), vec![7; to + 1 - from])
        });
        let dir = crate::test_dir::tempdir().unwrap();
        assert_eq!(big_in(dir.path(), port, SIZE).0.unwrap_err(), CHANGED);
    }

    /// Paused at the wrong moment, the partial file had the right length and the start of the file twice.
    #[test]
    fn a_partial_file_with_the_start_twice_is_not_taken_for_the_file() {
        const SIZE: usize = 300_000;
        let port = ftp_from_the_start(SIZE, false);
        let byte = |n: usize| (n / 1000) as u8;
        for there in [SIZE, SIZE / 2] {
            let dir = crate::test_dir::tempdir().unwrap();
            left_there(dir.path(), "ftp", port, &(0..there).map(|n| byte(n % (SIZE / 2))).collect::<Vec<_>>());
            let (item, content) = big_from(dir.path(), "ftp", port, SIZE);
            assert_eq!(item.unwrap().done, SIZE as u64);
            assert!(content.len() == SIZE && content.iter().enumerate().all(|(n, b)| *b == byte(n)), "{there}");
        }
    }

    /// Replaces without a word, as many FTP servers do, and trusts the look before.
    #[derive(Default)]
    struct Silent(Mutex<std::collections::BTreeMap<String, Vec<u8>>>, bool);
    impl remote::RemoteStore for Arc<Silent> {
        fn abilities(&self) -> remote::Abilities {
            remote::Abilities { whole_files_only: self.1, resume_upload: false, split_download: false, folder_rename_copies: true }
        }
        /// As S3 without conditions: a look, and then it writes.
        fn write_new(&self, path: &str, size: u64, source: &mut dyn Read) -> remote::Result<Option<String>> {
            if self.stat(path).is_ok() {
                return Err(RemoteError::Exists);
            }
            thread::sleep(Duration::from_millis(300));
            self.write(path, size, source)
        }
        fn list(&self, _: &str) -> remote::Result<Vec<remote::Entry>> { Ok(Vec::new()) }
        fn stat(&self, path: &str) -> remote::Result<remote::Entry> {
            self.0.lock().unwrap().get(path).map(|c| remote::Entry { size: c.len() as u64, ..Default::default() }).ok_or(RemoteError::NotFound)
        }
        fn read(&self, _: &str, _: u64, _: Option<u64>, _: remote::Sink) -> remote::Result<Option<String>> { unreachable!() }
        fn write(&self, path: &str, _: u64, source: &mut dyn Read) -> remote::Result<Option<String>> {
            let mut all = Vec::new();
            source.read_to_end(&mut all).unwrap();
            self.0.lock().unwrap().insert(path.to_owned(), all);
            Ok(None)
        }
        fn make_dir(&self, _: &str) -> remote::Result<()> { Ok(()) }
        fn delete_file(&self, path: &str) -> remote::Result<()> { self.0.lock().unwrap().remove(path).map(drop).ok_or(RemoteError::NotFound) }
        fn delete_dir(&self, _: &str) -> remote::Result<()> { unreachable!() }
        fn look_before_rename(&self, place: &str, target: &str) -> remote::Result<(remote::Entry, Option<bool>)> {
            let there = self.stat(target).is_ok();
            thread::sleep(Duration::from_millis(300));
            Ok((self.stat(place)?, Some(there)))
        }
        fn rename(&self, from: &str, to: &str, replace: bool) -> remote::Result<()> { self.rename_seen(from, to, replace, None) }
        fn rename_seen(&self, from: &str, to: &str, replace: bool, in_use: Option<bool>) -> remote::Result<()> {
            let mut files = self.0.lock().unwrap();
            if !replace && in_use.unwrap_or_else(|| files.contains_key(to)) {
                return Err(RemoteError::Exists);
            }
            let content = files.remove(from).ok_or(RemoteError::NotFound)?;
            files.insert(to.to_owned(), content);
            Ok(())
        }
    }

    /// Two files of one name into one folder, with "skip": both looked, both saw a free name.
    #[test]
    fn the_second_of_two_uploads_to_one_name_does_not_go_over_the_first() {
        two_uploads_to_one_name(false);
        two_uploads_to_one_name(true);
    }

    fn two_uploads_to_one_name(direct: bool) {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("two.sqlite"));
        let server = Arc::new(Silent(Mutex::default(), direct));
        let mut remote = remote::open(&state.db_path, "ftp", "127.0.0.1", 9, "", String::new().into(), Duration::from_secs(5)).unwrap();
        remote.store = Box::new(Arc::clone(&server));
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::default());
        let send = |id: &str| {
            let local = dir.path().join(id);
            fs::write(&local, id).unwrap();
            let mut item = queue_item(id.into(), "p".into(), "x".into(), "up", Some(local.to_string_lossy().into_owned()), "/x".into(), None, None, None, None, None, None, 1, 0, "connecting");
            app_db::upsert_queued_transfers(&state.db_path, "p", std::slice::from_ref(&item), None, Some("skip"), false).unwrap();
            upload(&observer, &state, &mut item, &remote).unwrap();
            item.status == "skipped"
        };
        let send = &send;
        let skipped = thread::scope(|scope| ["a", "b"].map(|id| scope.spawn(move || send(id))).map(|one| one.join().unwrap()));
        assert_eq!(skipped.iter().filter(|s| **s).count(), 1);
        let kept = if skipped[0] { "b" } else { "a" };
        assert_eq!(*server.0.lock().unwrap(), std::collections::BTreeMap::from([("/x".to_owned(), kept.as_bytes().to_vec())]));
    }

    /// An empty file asks nobody for its bytes, so nothing noticed the stop.
    #[test]
    fn a_stopped_empty_file_replaces_nothing() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("empty.sqlite"));
        let (log, asked) = std::sync::mpsc::channel();
        let log = Mutex::new(log);
        let port = remote::test_server(move |head, _| {
            log.lock().unwrap().send(head.split(' ').next().unwrap().to_owned()).unwrap();
            ("200 OK".into(), Vec::new())
        });
        let remote = remote::open(&state.db_path, "s3-http", "127.0.0.1", port, "k", "s".to_owned().into(), Duration::from_secs(5)).unwrap();
        let local = dir.path().join("empty");
        fs::write(&local, "").unwrap();
        let mut item = queue_item("e".into(), "p".into(), "x".into(), "up", Some(local.to_string_lossy().into_owned()), "/b/x".into(), None, None, None, None, None, None, 0, 0, "connecting");
        lifecycle::register_worker(&state, "e", "p").lock().unwrap().cancelled = true;
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::default());
        assert_eq!(upload(&observer, &state, &mut item, &remote), Err(STOPPED.into()));
        assert!(!asked.try_iter().any(|method| method == "PUT"));
    }

    /// What it leads to was not in the folder that was chosen.
    #[test]
    fn what_became_a_link_in_an_uploaded_folder_is_not_sent() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("link.sqlite"));
        let (private, link) = (dir.path().join("private"), dir.path().join("link"));
        fs::create_dir(&private).unwrap();
        crate::mcp::security::tests::make_dir_link(&link, &private);
        let remote = remote::open(&state.db_path, "ftp", "127.0.0.1", 9, "", String::new().into(), Duration::from_secs(5)).unwrap();
        let mut item = queue_item("l".into(), "p".into(), "x".into(), "up", Some(link.to_string_lossy().into_owned()), "/x".into(), None, None, None, None, Some("folder_upload".into()), None, 0, 0, "connecting");
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::default());
        assert_eq!(upload(&observer, &state, &mut item, &remote), Err(format!("__PERMANENT__:{}", super::super::upload::LINK_NOW)));
    }

    /// Says yes to "begin at byte n" and sends the file from its start; or refuses it only at RETR.
    fn ftp_from_the_start(size: usize, refuses: bool) -> u16 {
        use std::io::BufRead;
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        thread::spawn(move || {
            for mut line in server.incoming().flatten() {
                thread::spawn(move || {
                    let data = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                    let mut rest = false;
                    let _ = line.write_all(b"220 hello\r\n");
                    for said in io::BufReader::new(line.try_clone().unwrap()).lines().map_while(Result::ok) {
                        let answer = match said.split(' ').next().unwrap() {
                            "USER" => "230 in".into(),
                            "FEAT" | "CWD" => "550 no".into(),
                            "SIZE" => format!("213 {size}"),
                            "MDTM" => "213 20260102030405".into(),
                            "EPSV" => format!("229 here (|||{}|)", data.local_addr().unwrap().port()),
                            "REST" => { rest = true; "350 ok".into() }
                            "RETR" => {
                                let (mut out, _) = data.accept().unwrap();
                                if std::mem::take(&mut rest) && refuses {
                                    "554 cannot begin there".to_owned()
                                } else {
                                    let _ = line.write_all(b"150 it comes\r\n");
                                    let all: Vec<u8> = (0..size).map(|n| (n / 1000) as u8).collect();
                                    if out.write_all(&all).is_ok() { "226 done".into() } else { "426 you closed it".into() }
                                }
                            }
                            _ => "200 ok".into(),
                        };
                        let _ = line.write_all(format!("{answer}\r\n").as_bytes());
                    }
                });
            }
        });
        port
    }

    #[test]
    fn a_big_file_comes_from_an_ftp_server_that_cannot_begin_in_the_middle() {
        const SIZE: usize = SPLIT_FROM as usize + 5;
        for refuses in [false, true] {
            let dir = crate::test_dir::tempdir().unwrap();
            let (item, content) = big_from(dir.path(), "ftp", ftp_from_the_start(SIZE, refuses), SIZE);
            assert_eq!(item.unwrap().done, SIZE as u64);
            assert!(content.len() == SIZE && content.iter().enumerate().all(|(n, byte)| *byte == (n / 1000) as u8), "{refuses}");
        }
    }

    /// Under a low limit the next bytes wait for a minute; "Cancel" does not.
    #[test]
    fn a_stop_does_not_wait_for_the_speed_limit() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("limit.sqlite"));
        let mut item = queue_item("slow".into(), "p".into(), "x".into(), "down", None, "/x".into(), None, None, None, None, None, None, 1 << 30, 0, "running");
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::default());
        let worker = lifecycle::register_worker(&state, "slow", "p");
        let mut meter = Meter::start(&observer, &state, &mut item, (None, None), 1, "other_single");
        meter.limit_kbps = Some(1);
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(500));
                worker.lock().unwrap().cancelled = true;
            });
            let begun = Instant::now();
            assert_eq!(meter.add(1 << 20), Err(STOPPED.into()));
            assert!(begun.elapsed() < Duration::from_secs(5));
        });
    }

    #[test]
    fn a_folder_leaves_out_empty_files_when_it_shall() {
        let dir = crate::test_dir::tempdir().unwrap();
        fs::write(dir.path().join("empty"), b"").unwrap();
        fs::write(dir.path().join("full"), b"1").unwrap();
        fs::create_dir(dir.path().join("dir")).unwrap();
        let entry = |name: &str, size, no_size, is_dir| remote::Entry { name: name.into(), size, no_size, is_dir, ..Default::default() };
        let there = || vec![entry("empty", 0, false, false), entry("full", 1, false, false), entry("silent", 0, true, false), entry("dir", 0, true, true)];
        let names = |listed: Result<Listed, String>| listed.unwrap().0.into_iter().map(|e| e.0).collect::<Vec<_>>();
        let below = |name: &str| name.to_owned();
        assert_eq!(names(list_local(dir.path(), true, &below, &mut Vec::new())), ["dir", "full"]);
        assert_eq!(names(list_local(dir.path(), false, &below, &mut Vec::new())), ["dir", "empty", "full"]);
        assert_eq!(names(list_remote(dir.path(), there(), true, &below, &mut Vec::new())), ["dir", "full", "silent"]);
        assert_eq!(names(list_remote(dir.path(), there(), false, &below, &mut Vec::new())), ["dir", "empty", "full", "silent"]);
    }
}
