//! Small files of a queue fetched ahead, many in one command. One by one each costs four round trips (stat, open, read,
//! close), so 2,000 files took a minute at 100 ms. The rows stay one per file: each still gets its own name check,
//! checksum, part file and rename. Whatever goes wrong here only means that a file comes the usual way.
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use super::*;
use crate::state::{AppState, SessionPool};

const MAX_FILE: u64 = 256 * 1024;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Bytes of names in one command: some servers take no request over about 32 KiB.
const MAX_NAMES: usize = 24 * 1024;
/// Fewer files are not worth a command.
pub(super) const MIN_FILES: usize = 8;
/// What was fetched is used within this time, or fetched again.
const KEEP: Duration = Duration::from_secs(30);
const SILENCE: Duration = Duration::from_secs(15);
/// After a failure the files come one by one for this long.
const PAUSE: Duration = Duration::from_secs(300);

pub(crate) struct Fetched {
    pub content: Vec<u8>,
    pub mtime: u64,
    /// The server's SHA-256, made after it had sent the content.
    digest: Option<String>,
    at: Instant,
}

#[derive(Default)]
struct Group {
    /// A new login (perhaps to another server) starts with nothing.
    pool: Weak<SessionPool>,
    here: HashMap<String, Fetched>,
    coming: HashSet<String>,
    fetching: bool,
    /// The files of the next command are not chosen yet.
    choosing: bool,
    paused_until: Option<Instant>,
}

static GROUPS: std::sync::LazyLock<Mutex<HashMap<String, Group>>> = std::sync::LazyLock::new(Mutex::default);
static CHANGED: Condvar = Condvar::new();

fn groups() -> MutexGuard<'static, HashMap<String, Group>> {
    GROUPS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The content of `item`'s file when it came, or comes now, with others. `None`: fetch it the usual way.
pub(crate) fn take(state: &Arc<AppState>, item: &crate::models::TransferListItem, profile_id: &str, settings: &crate::models::TransferSettings, temp: &str) -> Option<Fetched> {
    if item.size == 0
        || item.size > MAX_FILE
        || item.done > 0
        || transfer_limits_for_settings(settings).1.is_some()
        || !crate::ssh::get_profile_allows_exec(state, profile_id)
        || std::path::Path::new(temp).exists()
    {
        return None;
    }
    let pool = crate::ssh::ensure_session_pool(state, profile_id).ok()?;
    let key = format!("{}|{profile_id}", state.db_path.display());
    let stopped = || should_pause_or_cancel(state, &item.id).is_some_and(|(paused, cancelled)| paused || cancelled);
    let fetch = |first: bool| {
        let (state, pool, key, profile_id, check) = (Arc::clone(state), Arc::clone(&pool), key.clone(), profile_id.to_string(), integrity_verify_enabled(settings));
        std::thread::spawn(move || fetch(&state, &pool, &key, &profile_id, first, check));
    };
    let mut started = false;
    let mut all = groups();
    loop {
        let group = all.entry(key.clone()).or_default();
        if !group.pool.upgrade().is_some_and(|known| Arc::ptr_eq(&known, &pool)) {
            *group = Group { pool: Arc::downgrade(&pool), ..Group::default() };
        }
        if let Some(file) = group.here.remove(&item.remote_path) {
            let paused = group.paused_until.is_some_and(|until| until > Instant::now());
            if !group.fetching && !paused && group.here.len() < 256 {
                (group.fetching, group.choosing) = (true, true);
                fetch(false);
            }
            return (file.at.elapsed() < KEEP).then_some(file);
        }
        if !group.fetching {
            if started || group.paused_until.is_some_and(|until| until > Instant::now()) {
                return None;
            }
            started = true;
            (group.fetching, group.choosing) = (true, true);
            fetch(true);
        } else if !group.choosing && !group.coming.contains(&item.remote_path) {
            return None;
        }
        all = CHANGED.wait_timeout(all, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
        if stopped() {
            return None;
        }
    }
}

/// `first`: transfers wait for it, so the ones that already started belong to it too.
fn fetch(state: &Arc<AppState>, pool: &Arc<SessionPool>, key: &str, profile_id: &str, first: bool, check: bool) {
    let known: HashSet<String> = groups().get(key).map(|group| group.here.keys().cloned().collect()).unwrap_or_default();
    let mut paths = Vec::new();
    let (mut bytes, mut names) = (0, 0);
    for (path, size) in crate::app_db::next_small_downloads(&state.db_path, profile_id, MAX_FILE, first).unwrap_or_default() {
        // A path from the login folder means something else to the shell.
        if known.contains(&path) || !path.starts_with('/') || crate::ssh::listed_remote_path(&path).is_err() {
            continue;
        }
        (bytes, names) = (bytes + size, names + shell_quote_posix(&path).len() + 3);
        if bytes > MAX_BYTES || names > MAX_NAMES {
            break;
        }
        paths.push(path);
    }
    let worth_it = paths.len() >= MIN_FILES;
    let with_group = |change: &dyn Fn(&mut Group)| {
        // A group of a newer login is not this one's.
        if let Some(group) = groups().get_mut(key).filter(|group| group.pool.upgrade().is_some_and(|known| Arc::ptr_eq(&known, pool))) {
            change(group);
        }
        CHANGED.notify_all();
    };
    with_group(&|group| {
        group.choosing = false;
        group.fetching = worth_it;
        group.coming = if worth_it { paths.iter().cloned().collect() } else { HashSet::new() };
    });
    if !worth_it {
        return;
    }
    let files = Mutex::new(fetch_files(state, pool, profile_id, &paths, bytes, check));
    with_group(&|group| {
        group.fetching = false;
        group.coming.clear();
        match std::mem::replace(&mut *files.lock().unwrap_or_else(|e| e.into_inner()), Ok(HashMap::new())) {
            Ok(files) => group.here.extend(files),
            Err(err) => {
                eprintln!("[FETCH_AHEAD] {profile_id}: {err}; small files come one by one for now");
                group.paused_until = Some(Instant::now() + PAUSE);
            }
        }
    });
    // Files of a batch that was stopped must not stay in memory.
    std::thread::sleep(KEEP);
    with_group(&|group| group.here.retain(|_, file| file.at.elapsed() < KEEP));
}

/// The longest folder that all paths are in ("" for the root), so that a command holds more names.
fn common_folder(paths: &[String]) -> &str {
    let mut folder = paths[0].rsplit_once('/').map_or("", |(folder, _)| folder);
    while !paths.iter().all(|path| path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))) {
        folder = folder.rsplit_once('/').map_or("", |(folder, _)| folder);
    }
    folder
}

/// Follows links like an SFTP open does. The checksums go to stderr, after the content.
fn command(folder: &str, names: &[String], check: bool) -> String {
    let names = names.iter().map(|name| shell_quote_posix(name)).collect::<Vec<_>>().join(" ");
    let hash = if check { "; if command -v sha256sum >/dev/null 2>&1; then sha256sum -- \"$@\" >&2 2>/dev/null; fi" } else { "" };
    format!("cd -- {} && set -- {names} && {{ tar -chf - -- \"$@\" 2>/dev/null; code=$?{hash}; exit $code; }}", shell_quote_posix(&format!("{folder}/")))
}

fn fetch_files(state: &Arc<AppState>, pool: &Arc<SessionPool>, profile_id: &str, paths: &[String], bytes: u64, check: bool) -> Result<HashMap<String, Fetched>, String> {
    let folder = common_folder(paths);
    let names: Vec<String> = paths.iter().map(|path| format!(".{}", &path[folder.len()..])).collect();
    // The shell may see other files under these names than SFTP does (a server with its own root folder), so size and
    // time must be those that SFTP tells.
    let (stats, answer) = std::thread::scope(|scope| {
        let stats = scope.spawn(|| super::queue::remote_stats(state, profile_id, crate::sftp_pipeline::SSH_FXP_STAT, paths.to_vec()));
        let limit = bytes as usize * 2 + paths.len() * 4096 + (1 << 20);
        let answer = tauri::async_runtime::block_on(run(pool, &command(folder, &names, check), limit));
        (stats.join().unwrap_or_else(|_| Err("the server gave no file details".into())), answer)
    });
    let (stats, (archive, digests, code)) = (stats?, answer?);
    let stats: HashMap<&str, _> = names.iter().map(String::as_str).zip(stats).filter_map(|(name, stat)| Some((name, stat.ok()?))).collect();
    let digests = super::checksum::parse_digest_list(&crate::sftp_pipeline::name_from_bytes(digests));
    let files = unpack(&archive, |name, size, mtime| stats.get(name).is_some_and(|stat| stat.size == Some(size) && stat.mtime.map(u64::from) == Some(mtime)))?;
    let now = Instant::now();
    let files: HashMap<String, Fetched> = files
        .into_iter()
        .filter_map(|(name, content, mtime)| {
            let name = name.strip_prefix("./")?;
            let digest = digests.get(name).cloned();
            // An archive that did not end well may hold zeros for a file that got shorter meanwhile.
            (code == 0 || digest.is_some()).then(|| (format!("{folder}/{name}"), Fetched { content, mtime, digest, at: now }))
        })
        .collect();
    if files.is_empty() { Err(format!("the server sent no files (exit code {code})")) } else { Ok(files) }
}

/// The plain files of an archive that `expected` knows by name, size and time.
fn unpack(archive: &[u8], expected: impl Fn(&str, u64, u64) -> bool) -> Result<Vec<(String, Vec<u8>, u64)>, String> {
    let mut files = Vec::new();
    for entry in tar::Archive::new(archive).entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let name = crate::sftp_pipeline::name_from_bytes(entry.path_bytes().into_owned());
        let (size, mtime) = (entry.size(), entry.header().mtime().unwrap_or(0));
        if !entry.header().entry_type().is_file() || size > MAX_FILE || !expected(&name, size, mtime) {
            continue;
        }
        let mut content = Vec::with_capacity(size as usize);
        entry.read_to_end(&mut content).map_err(|e| e.to_string())?;
        if content.len() as u64 != size {
            return Err("the archive ended early".into());
        }
        files.push((name, content, mtime));
    }
    Ok(files)
}

/// stdout, stderr and exit code, as bytes. Ends when the server is silent or sends more than `limit`.
async fn run(pool: &Arc<SessionPool>, command: &str, limit: usize) -> Result<(Vec<u8>, Vec<u8>, i32), String> {
    let (mut channel, _place) = crate::russh_client::russh_pool_open_exec(pool).await.map_err(|e| e.to_string())?;
    let answer = async {
        channel.exec(true, crate::sftp_pipeline::name_to_bytes(command).into_owned()).await.map_err(|e| e.to_string())?;
        let (mut out, mut err, mut code) = (Vec::new(), Vec::new(), None);
        loop {
            match tokio::time::timeout(SILENCE, channel.wait()).await.map_err(|_| "no answer to the command")? {
                Some(russh::ChannelMsg::Data { data }) => out.extend_from_slice(&data),
                Some(russh::ChannelMsg::ExtendedData { data, .. }) => err.extend_from_slice(&data),
                Some(russh::ChannelMsg::ExitStatus { exit_status }) => code = Some(exit_status as i32),
                Some(russh::ChannelMsg::Failure) => return Err("the server refused the command".to_string()),
                Some(russh::ChannelMsg::Close) | None => break,
                Some(_) => {}
            }
            if out.len() + err.len() > limit {
                return Err("the server sent more than was asked for".into());
            }
        }
        code.map(|code| (out, err, code)).ok_or_else(|| "the command did not end".to_string())
    }
    .await;
    let _ = channel.close().await;
    answer
}

/// Puts the content in place like a download does: part file, checksum, rename. `Ok(false)`: the content is not what the
/// server has now, or the transfer is to stop; the usual way deals with both.
#[allow(clippy::too_many_arguments)]
pub(crate) fn save(
    file: &Fetched,
    observer: &Arc<dyn crate::transfer_observer::TransferObserver>,
    state: &Arc<AppState>,
    item: &mut crate::models::TransferListItem,
    profile_id: &str,
    settings: &crate::models::TransferSettings,
    target: &str,
    temp: &str,
) -> Result<bool, String> {
    let digest = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&file.content));
    let check = integrity_verify_enabled(settings);
    if check && file.digest.as_ref().is_some_and(|server| *server != digest)
        || should_pause_or_cancel(state, &item.id).is_some_and(|(paused, cancelled)| paused || cancelled)
    {
        return Ok(false);
    }
    let guard = mcp_guard::for_transfer(state, &item.id)?;
    mcp_guard::prepare_download_temp(guard.as_ref(), target, temp)?;
    mcp_guard::recheck_download_temp(guard.as_ref(), temp)?;
    let size = file.content.len() as u64;
    let mut part = mcp_guard::open_download_temp(guard.as_ref(), temp)?;
    let written = part.write_all(&file.content).and_then(|()| if settings.sftp_fsync_before_close == Some(true) { part.sync_all() } else { Ok(()) });
    drop(part);
    if let Err(err) = written {
        cleanup_download_temp(temp);
        return Err(format!("Disk write error: {err}"));
    }
    if std::fs::metadata(temp).map(|meta| meta.len()).ok() != Some(size) {
        cleanup_download_temp(temp);
        return Err("The part file has another size than was written".into());
    }
    if check && file.digest.is_none() {
        match verify_download_with(None, state, profile_id, settings, &item.remote_path, &digest, size) {
            Ok(warning) => item.error = warning,
            Err(err) => {
                cleanup_download_temp(temp);
                return Err(err);
            }
        }
    }
    item.local_path = Some(target.to_string());
    set_transfer_telemetry(item, "russh_bundle", 1, 0, "bundle");
    mcp_guard::finish_download(state, item, guard.as_ref(), temp, target, size, Some(file.mtime))?;
    (item.size, item.done, item.speed, item.updated_at) = (size, size, 0, now_ms());
    let _ = crate::app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:completed", item);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cut_at_the_folder_they_share() {
        let paths = |list: &[&str]| list.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        for (list, folder) in [
            (vec!["/srv/a/1", "/srv/a/b/2"], "/srv/a"),
            (vec!["/srv/ab/1", "/srv/a/1"], "/srv"),
            (vec!["/1", "/srv/a/1"], ""),
            (vec!["/srv/a", "/srv/a/1"], "/srv"),
        ] {
            assert_eq!(common_folder(&paths(&list)), folder, "{list:?}");
        }
        let text = command("/a b", &paths(&["./it's", "./-x"]), true);
        assert!(text.starts_with("cd -- '/a b/' && set -- "), "{text}");
        assert!(command("", &paths(&["./x"]), false).starts_with("cd -- '/' "));
    }

    #[test]
    fn only_expected_plain_files_leave_the_archive() {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, kind, body) in [("./a", tar::EntryType::Regular, &b"one"[..]), ("./other-size", tar::EntryType::Regular, b"three"), ("./link", tar::EntryType::Symlink, b""), ("../up", tar::EntryType::Regular, b"one")] {
            let mut header = tar::Header::new_gnu();
            header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_entry_type(kind);
            header.set_size(body.len() as u64);
            header.set_mtime(7);
            header.set_cksum();
            builder.append(&header, body).unwrap();
        }
        let archive = builder.into_inner().unwrap();
        let known = |name: &str, size: u64, mtime: u64| (["./a", "./other-size", "./link"].contains(&name)) && size == 3 && mtime == 7;
        assert_eq!(unpack(&archive, known).unwrap(), [("./a".to_string(), b"one".to_vec(), 7)]);
        assert!(unpack(&archive[..514], known).is_err(), "cut off in the first file");
    }
}
