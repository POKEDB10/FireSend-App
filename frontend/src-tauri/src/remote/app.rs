//! What the page and the commands need from a connection that is not SFTP. Each public SFTP function in `ssh.rs` asks
//! `active` first; whatever has no answer here refuses, because there is no SSH session behind these connections.

use super::{clean_path, close, for_profile, for_saved_profile, join, open, Entry, Remote, RemoteError, OPEN, PROTOCOLS};
use crate::app_db;
use crate::connection_state::{self, REASON_LOST};
use crate::models::{
    ActiveConnectionInfo, ApiResponse, ConnectionInfo, ConnectionState, ConnectionStatePayload, ProfileRecord, RemoteDirSizePayload, RemoteEntry,
    RemoteListPayload, RemoteReadPayload, RemoteSearchPayload, RemoteStat,
};
use crate::state::AppState;
use secrecy::{ExposeSecret, SecretString};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

pub const ONLY_SFTP: &str = "This needs an SFTP connection; the connected server has no such function";
const TEXT_LIMIT: u64 = 10 << 20;
const WALK_LIMIT: Duration = Duration::from_secs(20);
const FOUND_LIMIT: usize = 1000;

pub struct Open {
    pub session_id: String,
    pub profile: ProfileRecord,
    pub real_path: String,
}

/// Session id to connection, next to `AppState::sessions`, which holds the SSH ones.
static SESSIONS: LazyLock<Mutex<HashMap<String, Arc<Open>>>> = LazyLock::new(Mutex::default);

pub fn is_other(protocol: Option<&str>) -> bool {
    protocol.is_some_and(|p| PROTOCOLS.contains(&p))
}

pub fn session(session_id: &str) -> Option<Arc<Open>> {
    SESSIONS.lock().ok()?.get(session_id).cloned()
}

/// Ends a session; true when it was one of ours.
pub fn forget(session_id: &str) -> Option<Arc<Open>> {
    let gone = SESSIONS.lock().ok()?.remove(session_id)?;
    close(&gone.profile.id);
    Some(gone)
}

fn active_open(state: &AppState) -> Option<Arc<Open>> {
    let id = state.active_session_id.lock().ok()?.clone()?;
    session(&id)
}

/// The connected server when it is not SFTP.
pub fn active(state: &AppState) -> Option<Result<Arc<Remote>, String>> {
    let open = active_open(state)?;
    for_profile(state, &open.profile.id).transpose()
}

/// The server of a profile that is connected now and is not SFTP.
pub fn connected(db_path: &Path, profile_id: &str) -> Option<Result<Arc<Remote>, String>> {
    is_connected(profile_id).then(|| for_saved_profile(db_path, profile_id)).and_then(Result::transpose)
}

/// `user@host:port` of the open connection of this saved server.
pub fn connected_address(profile_id: &str) -> Option<String> {
    let sessions = SESSIONS.lock().ok()?;
    let profile = &sessions.values().find(|open| open.profile.id == profile_id)?.profile;
    Some(crate::viewer::server_name(profile))
}

pub(super) fn is_connected(profile_id: &str) -> bool {
    SESSIONS.lock().is_ok_and(|sessions| sessions.values().any(|open| open.profile.id == profile_id))
}

pub fn active_info(state: &AppState) -> Option<ActiveConnectionInfo> {
    let open = active_open(state)?;
    let profile = open.profile.clone();
    Some(ActiveConnectionInfo {
        server: crate::viewer::server_name(&profile),
        session_id: open.session_id.clone(),
        profile_id: profile.id,
        host: profile.host,
        port: profile.port,
        username: profile.username,
        host_fingerprint: String::new(),
        real_path: open.real_path.clone(),
        allow_remote_exec: false,
        protocol: profile.protocol,
    })
}

/// Signs in and looks at the start folder; that is the whole connection test. Gives the folder to open.
fn sign_in(remote: &Remote, start: &str) -> Result<String, RemoteError> {
    let start = clean_path(start.trim_start_matches('~'))?;
    match remote.store.list(&start) {
        Ok(_) => Ok(start),
        // A start folder that is gone must not lock the user out.
        Err(RemoteError::NotFound) if start != "/" => remote.store.list("/").map(|_| "/".to_owned()),
        Err(err) => Err(err),
    }
}

fn stall(profile: &crate::models::TransferSettings) -> Duration {
    Duration::from_secs(profile.status_timeout_secs.unwrap_or(120).clamp(10, 900) as u64)
}

fn copied(password: Option<&SecretString>) -> SecretString {
    password.map(|p| SecretString::from(p.expose_secret().to_owned())).unwrap_or_default()
}

/// Tries a connection without keeping anything.
pub fn test(db_path: &Path, protocol: &str, host: &str, port: i64, user: &str, password: Option<&SecretString>, start: &str) -> Result<String, String> {
    let remote = open(db_path, protocol, host, port as u16, user, copied(password), Duration::from_secs(20)).map_err(|e| e.to_string())?;
    sign_in(&remote, start).map_err(|e| e.to_string())
}

/// `--accept-new` of the command line for a certificate nobody vouches for; `ssh::host_key_preflight` does it for SSH.
pub fn accept_certificate(db_path: &Path, profile_id: &str, wanted: Option<&str>, interactive: bool) -> Result<(), String> {
    use crate::host_key_policy as policy;
    if !interactive {
        return Err(crate::ssh::NO_TRUST_IN_BATCH.into());
    }
    if let Some(wanted) = wanted {
        let protocol = app_db::get_profile(db_path, profile_id)?.and_then(|p| p.protocol);
        if protocol.is_some_and(|p| matches!(p.as_str(), "ftp" | "webdav-http" | "s3-http")) {
            return Err("This kind of connection is not encrypted, so there is no certificate to compare with --hostkey.".into());
        }
        // From now on each sign-in of this command compares it, before the password is sent.
        let _ = super::tls::WANTED.set(wanted.to_owned());
    }
    let Some(remote) = for_saved_profile(db_path, profile_id)? else { return Ok(()) };
    // Any other answer is for the command itself to report.
    let Err(RemoteError::Certificate(why)) = remote.store.list("/") else { return Ok(()) };
    let asked: serde_json::Value = serde_json::from_str(&why).map_err(|_| why.clone())?;
    let (Some("HOST_KEY_UNKNOWN"), Some(host), Some(shown)) = (asked["code"].as_str(), asked["host"].as_str(), asked["receivedFingerprint"].as_str()) else { return Err(why) };
    if wanted.is_some_and(|wanted| !policy::fingerprint_matches(wanted, shown)) {
        return Err(format!("The certificate of {host} is {shown}, not the --hostkey given. Nothing was stored."));
    }
    policy::trust(db_path, host, shown)
}

/// The sign-in of a real connect. The caller saves the profile afterwards and then calls `keep`.
pub fn connect(db_path: &Path, protocol: &str, profile: &crate::models::ProfileInput, password: Option<&SecretString>) -> Result<(Remote, String), String> {
    let remote = open(db_path, protocol, &profile.host, profile.port as u16, &profile.username, copied(password), stall(&profile.transfer_settings)).map_err(|e| e.to_string())?;
    let real_path = sign_in(&remote, &profile.default_remote_path).map_err(|e| e.to_string())?;
    Ok((remote, real_path))
}

pub fn keep(profile: ProfileRecord, remote: Remote, real_path: String) -> ConnectionInfo {
    let session_id = uuid::Uuid::new_v4().to_string();
    if let Ok(mut open) = OPEN.lock() {
        open.insert(profile.id.clone(), (super::settings_of(&profile), Arc::new(remote)));
    }
    let info = ConnectionInfo { session_id: session_id.clone(), profile_id: profile.id.clone(), server: crate::viewer::server_name(&profile), host_fingerprint: String::new(), real_path: real_path.clone(), host_key_notice: None, secret_not_saved: None };
    if let Ok(mut sessions) = SESSIONS.lock() {
        sessions.insert(session_id.clone(), Arc::new(Open { session_id, profile, real_path }));
    }
    info
}

/// Asks the server something small. These connections are made anew for each need, so "lost" ends with the next answer.
pub fn alive(state: &AppState, always_ask: bool) -> Option<ApiResponse<ConnectionStatePayload>> {
    static ASKED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);
    let open = active_open(state)?;
    let payload = |now, why| connection_state::payload(&open.session_id, &open.profile.id, now, why);
    let recent = ASKED.lock().ok().and_then(|a| a.get(&open.session_id).copied()).is_some_and(|at| at.elapsed() < Duration::from_secs(30));
    if recent && !always_ask {
        return Some(ApiResponse::ok(connection_state::known(&open.session_id).unwrap_or_else(|| payload(ConnectionState::Connected, None))));
    }
    let answer = for_profile(state, &open.profile.id);
    let result = match answer {
        // The top folder is always there, so `stat` need not ask the server about it.
        Ok(Some(remote)) if open.real_path == "/" => remote.store.list("/").map(drop),
        Ok(Some(remote)) => remote.store.stat(&open.real_path).map(drop),
        Ok(None) => Err(RemoteError::Temporary("The connection was changed".into())),
        Err(err) => Err(RemoteError::Refused(err)),
    };
    if let Ok(mut asked) = ASKED.lock() {
        asked.retain(|_, at| at.elapsed() < Duration::from_secs(3600));
        asked.insert(open.session_id.clone(), Instant::now());
    }
    Some(ApiResponse::ok(connection_state::report(match result {
        // Any answer about the folder means that the server is there.
        Ok(()) | Err(RemoteError::NotFound | RemoteError::Refused(_)) => payload(ConnectionState::Connected, None),
        Err(RemoteError::Certificate(why) | RemoteError::SignIn(why)) => payload(connection_state::state_for_error(&why), Some(connection_state::reason_for_error(&why))),
        Err(_) => payload(ConnectionState::Disconnected, Some(REASON_LOST.to_string())),
    })))
}

fn answer<T: serde::Serialize>(result: Result<T, String>) -> ApiResponse<T> {
    match result {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err.trim_start_matches("__PERMANENT__:").to_owned()),
    }
}

/// Runs `step` on the connected server.
fn with<T: serde::Serialize>(remote: Result<Arc<Remote>, String>, step: impl FnOnce(&Remote) -> Result<T, RemoteError>) -> ApiResponse<T> {
    answer(remote.and_then(|remote| {
        step(&remote).map_err(|err| {
            if matches!(err, RemoteError::SignIn(_)) {
                remote.sign_in_refused();
            }
            err.to_string()
        })
    }))
}

fn shown(entry: Entry) -> RemoteEntry {
    RemoteEntry {
        is_hidden: entry.name.starts_with('.'),
        entry_type: if entry.is_dir { "d" } else { "f" }.into(),
        name: entry.name,
        path: entry.path,
        size: entry.size,
        mtime: entry.modified.unwrap_or(0),
        permissions: None,
        permissions_octal: None,
        uid: None,
        gid: None,
    }
}

pub fn list(remote: Result<Arc<Remote>, String>, path: &str) -> ApiResponse<RemoteListPayload> {
    with(remote, |r| {
        let real_path = clean_path(path.trim_start_matches('~'))?;
        Ok(RemoteListPayload { list: r.store.list(&real_path)?.into_iter().map(shown).collect(), real_path })
    })
}

pub fn stat(remote: Result<Arc<Remote>, String>, path: &str) -> ApiResponse<RemoteStat> {
    with(remote, |r| {
        let entry = shown(r.store.stat(path)?);
        Ok(RemoteStat { path: entry.path, entry_type: entry.entry_type, size: entry.size, mtime: entry.mtime, permissions: None, permissions_octal: None, uid: None, gid: None })
    })
}

/// A name typed by the user is one part of a path.
fn child(dir: &str, name: &str) -> Result<String, RemoteError> {
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err(RemoteError::Refused(format!("\"{name}\" is not a name")));
    }
    clean_path(&join(dir, name))
}

pub fn make_dir(remote: Result<Arc<Remote>, String>, dir: &str, name: &str) -> ApiResponse<serde_json::Value> {
    with(remote, |r| {
        let path = child(dir, name)?;
        // Some servers answer "made" for a name in use.
        if r.store.stat(&path).is_ok() {
            return Err(RemoteError::Exists);
        }
        r.store.make_dir(&path)?;
        Ok(serde_json::json!({ "path": path }))
    })
}

pub fn delete(remote: &Remote, path: &str) -> Result<(), RemoteError> {
    let entry = remote.store.shown(path)?;
    // A link goes alone, whatever it leads to.
    if entry.is_dir && !entry.is_link {
        remote.forget_dirs();
        remote.store.delete_dir(path)
    } else {
        remote.store.delete_file(path)
    }
}

pub fn delete_named(remote: Result<Arc<Remote>, String>, dir: &str, name: &str) -> ApiResponse<serde_json::Value> {
    with(remote, |r| {
        let path = child(dir, name)?;
        delete(r, &path)?;
        Ok(serde_json::json!({ "deleted": path }))
    })
}

pub fn rename(remote: Result<Arc<Remote>, String>, dir: &str, old: &str, new: &str) -> ApiResponse<serde_json::Value> {
    let in_use = crate::ssh::name_in_use(new);
    with(remote, |r| {
        let (from, to) = (child(dir, old)?, child(dir, new)?);
        r.forget_dirs();
        r.store.rename(&from, &to, false).map_err(|err| if err == RemoteError::Exists { RemoteError::Refused(in_use) } else { err })?;
        Ok(serde_json::json!({ "path": to }))
    })
}

/// Size, time and up to `len` bytes from `offset`, for the viewer.
pub fn read_part(remote: &Remote, path: &str, offset: u64, len: u64) -> Result<(u64, Option<u64>, Vec<u8>), RemoteError> {
    let entry = file_entry(remote, path)?;
    let want = len.min(entry.size.saturating_sub(offset));
    let mut part = Vec::with_capacity(want as usize);
    if want > 0 {
        remote.store.read(path, offset, Some(want), &mut |bytes| {
            part.extend_from_slice(bytes);
            Ok(())
        })?;
    }
    Ok((entry.size, seconds(&entry), part))
}

/// Copies a server file into the new local file `target`. A failed copy is removed.
pub fn copy_to(remote: &Remote, path: &str, target: &Path) -> Result<(u64, Option<u64>), RemoteError> {
    use std::io::Write;
    let entry = file_entry(remote, path)?;
    let copied = std::fs::File::create(target).map_err(|e| RemoteError::Refused(e.to_string())).and_then(|mut file| {
        let mut size = 0;
        remote.store.read(path, 0, None, &mut |bytes| {
            size += bytes.len() as u64;
            file.write_all(bytes).map_err(|e| e.to_string())
        })?;
        if size == entry.size { Ok(()) } else { Err(RemoteError::Temporary(format!("Unexpected end of {path}: {size} of {} bytes", entry.size))) }
    });
    if copied.is_err() {
        let _ = std::fs::remove_file(target);
    }
    copied.map(|()| (entry.size, seconds(&entry)))
}

/// Saves an edited file. `unchanged` gets its present time and size, `None` when it is gone.
pub fn save(remote: &Remote, path: &str, content: &[u8], unchanged: impl Fn(Option<(u64, u64)>) -> Result<(), String>) -> Result<serde_json::Value, String> {
    let check = || {
        let now = match remote.store.stat(path) {
            Ok(entry) if entry.is_dir => return Err(format!("{path} is a folder on the server.")),
            Ok(entry) => Some((seconds(&entry).unwrap_or_default(), entry.size)),
            Err(RemoteError::NotFound) => None,
            Err(err) => return Err(err.to_string()),
        };
        unchanged(now)
    };
    check()?;
    // Again right before the new file takes the name: sending it may have taken a while.
    put_all(remote, path, content, true, || check().map_err(RemoteError::Refused)).map_err(|e| e.to_string())?;
    let saved = remote.store.stat(path).map_err(|e| e.to_string())?;
    if saved.size != content.len() as u64 {
        return Err("The saved file does not have the expected size".into());
    }
    Ok(serde_json::json!({ "path": path, "size": saved.size, "mtime": seconds(&saved) }))
}

fn seconds(entry: &Entry) -> Option<u64> {
    entry.modified.and_then(|time| u64::try_from(time).ok())
}

fn file_entry(remote: &Remote, path: &str) -> Result<Entry, RemoteError> {
    let entry = remote.store.stat(path)?;
    if entry.is_dir { Err(RemoteError::Refused(format!("{path} is a folder on the server."))) } else { Ok(entry) }
}

pub fn read_all(remote: &Remote, path: &str, limit: u64) -> Result<Vec<u8>, RemoteError> {
    let size = remote.store.stat(path)?.size;
    if size > limit {
        return Err(RemoteError::Refused(format!("The file is larger than {} MiB", limit >> 20)));
    }
    let mut all = Vec::with_capacity(size as usize);
    remote.store.read(path, 0, None, &mut |part| {
        all.extend_from_slice(part);
        if all.len() as u64 > limit { Err("The file grew while it was read".into()) } else { Ok(()) }
    })?;
    Ok(all)
}

pub fn write_all(remote: &Remote, path: &str, content: &[u8], replace: bool) -> Result<(), RemoteError> {
    put_all(remote, path, content, replace, || Ok(()))
}

/// Puts a whole file in place: temp name first where a cut line could leave half a file. `last` can refuse it before the
/// file gets its name.
fn put_all(remote: &Remote, path: &str, content: &[u8], replace: bool, last: impl Fn() -> Result<(), RemoteError>) -> Result<(), RemoteError> {
    let size = content.len() as u64;
    if remote.store.abilities().whole_files_only {
        if !replace && !matches!(remote.store.stat(path), Err(RemoteError::NotFound)) {
            return Err(RemoteError::Exists);
        }
        return remote.store.write(path, size, &mut &content[..]).map(drop);
    }
    let temp = format!("{path}.firesend-saving-{}", uuid::Uuid::new_v4().simple());
    let done = remote.store.write(&temp, size, &mut &content[..]).and_then(|_| {
        if remote.store.stat(&temp)?.size != size {
            return Err(RemoteError::Temporary("The server did not take the whole file".into()));
        }
        last()?;
        remote.store.rename(&temp, path, replace)
    });
    if done.is_err() {
        let _ = remote.store.delete_file(&temp);
    }
    done
}

pub fn read_text(remote: Result<Arc<Remote>, String>, path: &str) -> ApiResponse<RemoteReadPayload> {
    with(remote, |r| {
        let content = String::from_utf8(read_all(r, path, TEXT_LIMIT)?).map_err(|e| RemoteError::Refused(format!("File contains non-UTF-8 characters: {e}")))?;
        Ok(RemoteReadPayload { path: path.to_owned(), content })
    })
}

/// As over SFTP, empty content means "new file" and never replaces one.
pub fn write_text(remote: Result<Arc<Remote>, String>, path: &str, content: &str) -> ApiResponse<serde_json::Value> {
    with(remote, |r| {
        let path = clean_path(path)?;
        write_all(r, &path, content.as_bytes(), !content.is_empty())?;
        Ok(serde_json::json!({ "path": path }))
    })
}

/// Every entry below `dir`, until `each` or the clock says stop. True when something was left out.
fn walk(remote: &Remote, dir: &str, each: impl FnMut(Entry) -> bool + Send) -> Result<bool, RemoteError> {
    let until = Instant::now() + WALK_LIMIT;
    let result = Mutex::new((each, Ok(false)));
    super::sync::walk_folders(remote, &clean_path(dir)?, false, &|| Instant::now() > until, &|_, depth, listed| {
        let Ok(mut now) = result.lock() else { return false };
        let (each, answer) = &mut *now;
        match listed {
            Err(err) if depth == 0 => *answer = Err(err),
            Err(_) => *answer = Ok(true),
            Ok(entries) => {
                if !entries.into_iter().all(each) {
                    *answer = Ok(true);
                    return false;
                }
            }
        }
        true
    });
    let (_, answer) = result.into_inner().unwrap_or_else(|e| e.into_inner());
    answer.map(|left_out| left_out || Instant::now() > until)
}

pub fn dir_size(remote: Result<Arc<Remote>, String>, path: &str) -> ApiResponse<RemoteDirSizePayload> {
    with(remote, |r| {
        let mut size = 0;
        let truncated = walk(r, path, |entry| {
            size += entry.size;
            true
        })?;
        Ok(RemoteDirSizePayload { path: path.to_owned(), size, truncated })
    })
}

pub fn search(remote: Result<Arc<Remote>, String>, path: &str, query: &str) -> ApiResponse<RemoteSearchPayload> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return ApiResponse::ok(RemoteSearchPayload::default());
    }
    with(remote, |r| {
        let mut list = Vec::new();
        let truncated = walk(r, path, |entry| {
            if entry.name.to_lowercase().contains(&needle) {
                list.push(shown(entry));
            }
            list.len() < FOUND_LIMIT
        })?;
        Ok(RemoteSearchPayload { list, truncated })
    })
}
