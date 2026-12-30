//! Transfers queued by an MCP tool carry the MCP folder limits they were queued under
//! (`transfer_queue.mcp_local_roots`). At the points where an engine opens the local source of an upload, creates
//! the local temp file of a download and renames it to the final name, such an item re-runs `LocalPathGuard`.
//! A refusal is permanent (`__PERMANENT__:`). GUI items carry no roots: every helper then does exactly what the
//! engines did before.
//!
//! Engines (see `run_download` / `run_upload`): russh pipelined, ssh2 pipelined and single-stream go through these
//! points. exec-stream and range-parallel are skipped for MCP items (the next engine takes them); tar-stream items
//! are never queued for MCP and are refused if one appears.
//!
//! Before any engine runs, an MCP item's remote path is also re-checked on the server against the connection's
//! remote root (`mcp::remote_jail`): a server-side link that leads out is refused for good.

use std::{
    fs::{File, OpenOptions},
    path::Path,
};

use crate::{
    app_db,
    mcp::{
        remote_jail::{JailError, RemoteJail},
        security::{HeldAncestors, LocalPathGuard},
    },
    state::AppState,
};

pub(crate) const TAR_STREAM_REFUSED: &str =
    "__PERMANENT__:Transfers queued by an AI assistant do not use the tar-stream engine.";

fn refused(reason: String) -> String {
    format!("__PERMANENT__:{reason}")
}

/// The guard for an MCP-queued transfer; `None` for GUI transfers (and items not in the queue table).
pub(crate) fn for_transfer(state: &AppState, transfer_id: &str) -> Result<Option<LocalPathGuard>, String> {
    app_db::get_transfer_mcp_roots(&state.db_path, transfer_id)
        .map(|roots| roots.map(|r| r.guard()))
        .map_err(|e| format!("Cannot read the AI assistant folder limits of this transfer: {e}"))
}

/// Before a download engine starts: the temp and final paths still lead inside the roots, and the remote source
/// still resolves inside the connection's remote root on the server. Creates nothing.
pub(crate) fn preflight_download(
    state: &AppState,
    transfer_id: &str,
    final_local_path: &str,
    local_temp_path: &str,
) -> Result<(), String> {
    match for_transfer(state, transfer_id)? {
        Some(guard) => {
            check_paths(&guard, &[local_temp_path, final_local_path])?;
            check_remote(state, transfer_id, false)
        }
        None => Ok(()),
    }
}

/// Before an upload engine starts: the source opens inside the roots (checked by handle, then closed), and the
/// remote destination still resolves inside the connection's remote root on the server.
pub(crate) fn preflight_upload(state: &AppState, transfer_id: &str, local_path: &str) -> Result<(), String> {
    match for_transfer(state, transfer_id)? {
        Some(guard) => {
            open_checked(Some(&guard), Path::new(local_path))?;
            check_remote(state, transfer_id, true)
        }
        None => Ok(()),
    }
}

/// Relay and remote URL upload (no local file), when the item starts: for an MCP item, the relay source (`source`:
/// profile and path; it must exist) and the destination (`dest`; a new name, maybe in folders the transfer creates)
/// still resolve inside each connection's remote root on the server.
pub(crate) fn preflight_remote(
    state: &AppState,
    transfer_id: &str,
    source: Option<(&str, &str)>,
    dest: (&str, &str),
) -> Result<(), String> {
    if for_transfer(state, transfer_id)?.is_none() {
        return Ok(());
    }
    if let Some((profile_id, path)) = source {
        check_remote_path(state, profile_id, path, Check::Exists)?;
    }
    check_remote_path(state, dest.0, dest.1, Check::CreateNested)
}

#[derive(Clone, Copy)]
enum Check {
    Exists,
    Create,
    CreateNested,
}

/// The MCP remote root of the transfer's connection (its policy now), on the server's real paths
/// (`mcp::remote_jail`), over the connection's russh pool whichever engine runs the transfer. A path that leads
/// out is refused for good; a check that cannot run is an ordinary (retried) error.
fn check_remote(state: &AppState, transfer_id: &str, create: bool) -> Result<(), String> {
    let Some(item) = app_db::get_transfer(&state.db_path, transfer_id)? else { return Ok(()) };
    check_remote_path(state, &item.profile_id, &item.remote_path, if create { Check::Create } else { Check::Exists })
}

fn check_remote_path(state: &AppState, profile_id: &str, remote_path: &str, how: Check) -> Result<(), String> {
    let policy = crate::mcp::security::get_profile_policy(&state.db_path, profile_id);
    if policy.allowed_remote_root.is_none() {
        return Ok(());
    }
    let path = crate::mcp::security::McpSecurityManager::new().validate_remote_path(&policy, remote_path).map_err(refused)?;
    let pool = crate::ssh::ensure_session_pool(state, profile_id)?;
    tauri::async_runtime::block_on(async {
        let mut stream = crate::russh_client::russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
        let checked = match RemoteJail::open(&mut stream, &policy).await {
            Ok(Some(jail)) => match how {
                Check::Exists => jail.check(&mut stream, &path).await,
                Check::Create => jail.check_create(&mut stream, &path).await,
                Check::CreateNested => jail.check_create_nested(&mut stream, &path).await,
            },
            Ok(None) => Ok(()),
            Err(e) => Err(e),
        };
        crate::russh_client::russh_pool_return_sftp(&pool, stream);
        checked.map_err(|e| match e {
            JailError::Refused(reason) => refused(reason),
            JailError::Failed(reason) => reason,
        })
    })
}

/// Test seam: hooks keyed by a local path, each run once right before an engine's local open of that path (the
/// download's final path at temp creation, the upload source) for an MCP item, after the preflight passed.
/// Live tests use it to swap a folder inside a connected engine.
#[cfg(test)]
pub(crate) static BEFORE_ENGINE_OPEN: std::sync::Mutex<Vec<(std::path::PathBuf, Box<dyn FnOnce() + Send>)>> =
    std::sync::Mutex::new(Vec::new());

fn before_engine_open(_path: &Path) {
    #[cfg(test)]
    {
        let hook = {
            let mut hooks = BEFORE_ENGINE_OPEN.lock().unwrap_or_else(|e| e.into_inner());
            hooks.iter().position(|(p, _)| p == _path).map(|i| hooks.remove(i).1)
        };
        if let Some(hook) = hook {
            hook();
        }
    }
}

fn check_paths(guard: &LocalPathGuard, paths: &[&str]) -> Result<(), String> {
    paths.iter().try_for_each(|p| guard.check(Path::new(p))).map_err(refused)
}

/// Right before the download temp file is created: the parent folder (created through the guard for MCP items)
/// and the temp path must lead inside the roots. GUI: `ensure_local_parent` as before.
pub(crate) fn prepare_download_temp(
    guard: Option<&LocalPathGuard>,
    final_local_path: &str,
    local_temp_path: &str,
) -> Result<(), String> {
    let Some(guard) = guard else {
        return crate::ssh::ensure_local_parent(Path::new(final_local_path));
    };
    before_engine_open(Path::new(final_local_path));
    if let Some(parent) = Path::new(final_local_path).parent() {
        guard.create_dir_all(parent).map_err(refused)?;
    }
    check_paths(guard, &[local_temp_path])
}

/// The real-location check of the temp path again, right before the resume sidecar and temp file are touched.
pub(crate) fn recheck_download_temp(guard: Option<&LocalPathGuard>, local_temp_path: &str) -> Result<(), String> {
    guard.map_or(Ok(()), |g| check_paths(g, &[local_temp_path]))
}

/// Handle check on the opened temp file. On refusal the engine's permanent-failure path removes this transfer's
/// temp file (its name carries the transfer id); an existing final file is never touched.
pub(crate) fn check_download_temp(guard: Option<&LocalPathGuard>, file: &File, local_temp_path: &str) -> Result<(), String> {
    guard.map_or(Ok(()), |g| g.check_opened(file, Path::new(local_temp_path)).map_err(refused))
}

/// Creates or reopens the download temp file (read/write, never truncated: it may hold a resumable part). GUI: the
/// plain `OpenOptions` open the engines always did. MCP items: on Linux with a root, `openat` in the temp's folder
/// opened beneath the root with no link followed (a link at the temp name or on the way is refused for good);
/// elsewhere the same plain open; then the handle check. A name the file system refuses fails for good with the
/// name (`local_create_error`).
pub(crate) fn open_download_temp(guard: Option<&LocalPathGuard>, local_temp_path: &str) -> Result<File, String> {
    let plain = || {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(local_temp_path)
            .map_err(|e| super::local_create_error(local_temp_path, e))
    };
    let Some(guard) = guard else {
        return plain();
    };
    #[cfg(target_os = "linux")]
    let file = match guard.held_parent(Path::new(local_temp_path)).map_err(refused)? {
        Some((dir, name)) => {
            use rustix::fs::{openat, Mode, OFlags};
            let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            match openat(&dir, name.as_os_str(), flags, Mode::from_bits_truncate(0o666)) {
                Ok(fd) => File::from(fd),
                Err(e) if crate::mcp::beneath::is_refusal(&e.into()) => {
                    return Err(refused(format!(
                        "Download temp file '{local_temp_path}' was replaced by a link; it is not followed"
                    )));
                }
                Err(e) => return Err(super::local_create_error(local_temp_path, e.into())),
            }
        }
        None => plain()?,
    };
    #[cfg(not(target_os = "linux"))]
    let file = plain()?;
    check_download_temp(Some(guard), &file, local_temp_path)?;
    Ok(file)
}

/// Right before the final rename: the temp path is checked and the final path's folders are held (on Windows they
/// cannot be swapped until the returned value is dropped; on Linux the final path's folder is held open beneath
/// the root). Keep it alive across `finalize_download`.
pub(crate) fn hold_for_finalize(
    guard: Option<&LocalPathGuard>,
    local_temp_path: &str,
    final_local_path: &str,
) -> Result<Option<HeldAncestors>, String> {
    let Some(guard) = guard else {
        return Ok(None);
    };
    check_paths(guard, &[local_temp_path])?;
    guard.hold_ancestors(Path::new(final_local_path), false).map(Some).map_err(refused)
}

pub(crate) fn finish_download(
    state: &AppState,
    item: &mut crate::models::TransferListItem,
    guard: Option<&LocalPathGuard>,
    temp: &str,
    target: &str,
    size: u64,
    remote_mtime: Option<u64>,
) -> Result<(), String> {
    super::lifecycle::still_wanted(state, &item.id)?;
    let policy = super::queued_upload_policy(state, &item.id)?;
    let mtime = super::kept_mtime(state, &item.id, remote_mtime);
    let held = hold_for_finalize(guard, temp, target)?;
    let held = held.as_ref();
    let Some(policy) = policy else {
        finalize_download(held, temp, target, size, mtime)?;
        item.status = "completed".into();
        return Ok(());
    };

    let path = Path::new(target);
    let name = path.file_name().and_then(|n| n.to_str()).ok_or("Missing download name")?;
    let mut candidate = path.to_path_buf();
    for attempt in 1..=10_000 {
        let claimed = match take_free_name(held, temp, &candidate, size, mtime) {
            Ok(()) => {
                let _ = std::fs::remove_file(super::sidecar_meta_path(temp));
                item.local_path = Some(candidate.to_string_lossy().into_owned());
                item.status = "completed".into();
                return Ok(());
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Err(err),
            Err(_) => claim_download(held, &candidate),
        };
        match claimed {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                if policy == super::ConflictPolicy::Skip {
                    discard_download(held, temp)?;
                    item.status = "skipped".into();
                    item.error = None;
                    return Ok(());
                }
                candidate.set_file_name(super::conflict_renamed_name(name, attempt));
                continue;
            }
            Err(err) => return Err(super::local_create_error(&candidate.to_string_lossy(), err)),
        }
        let chosen = candidate.to_string_lossy();
        if let Err(err) = finalize_download(held, temp, &chosen, size, mtime) {
            remove_empty_claim(held, &candidate);
            return Err(err);
        }
        item.local_path = Some(chosen.into_owned());
        item.status = "completed".into();
        return Ok(());
    }
    Err(format!("No free name next to {target}"))
}

/// Gives the finished temp file a name nobody has, in one step. Reserving the name first made two more changes in the
/// folder, a third of the time of a small file on Windows. Where this does not work the longer way does.
fn take_free_name(held: Option<&HeldAncestors>, temp: &str, target: &Path, size: u64, mtime: Option<u64>) -> std::io::Result<()> {
    if held.is_some() || !std::fs::symlink_metadata(temp).is_ok_and(|m| m.is_file() && m.len() == size) {
        return Err(std::io::ErrorKind::Unsupported.into());
    }
    super::download::set_temp_mtime(temp, mtime);
    rename_if_free(Path::new(temp), target)
}

/// `rename_if_free`, and where the file system cannot do that in one step, a look at the name first.
pub(crate) fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    or_look_first(rename_if_free(from, to), to, || std::fs::rename(from, to))
}

pub(crate) fn or_look_first(renamed: std::io::Result<()>, to: &Path, rename: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
    use std::io::ErrorKind::{AlreadyExists, InvalidInput, Unsupported};
    match renamed {
        Err(err) if matches!(err.kind(), InvalidInput | Unsupported) => match std::fs::symlink_metadata(to) {
            Ok(_) => Err(AlreadyExists.into()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => rename(),
            Err(err) => Err(err),
        },
        done => done,
    }
}

#[cfg(windows)]
fn rename_if_free(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    let wide = |path: &Path| path.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    let (from, to) = (wide(from), wide(to));
    if [&from, &to].iter().any(|name| name[..name.len() - 1].contains(&0)) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: both names end with a zero and live until the call returns. No flags: never replaces, never copies.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

#[cfg(target_os = "linux")]
fn rename_if_free(from: &Path, to: &Path) -> std::io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    Ok(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn rename_if_free(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Creates the empty file that reserves the name; the finished temp file is then renamed over it.
fn claim_download(_held: Option<&HeldAncestors>, path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    if let Some((dir, _)) = _held.and_then(HeldAncestors::parent_at) {
        use rustix::fs::{openat, Mode, OFlags};
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::WRONLY | OFlags::CLOEXEC;
        openat(dir, path.file_name().unwrap(), flags, Mode::from_bits_truncate(0o600))?;
        return Ok(());
    }
    OpenOptions::new().write(true).create_new(true).open(path).map(drop)
}

/// Only an empty file is removed: whatever another program wrote under this name since then stays.
fn remove_empty_claim(_held: Option<&HeldAncestors>, path: &Path) {
    #[cfg(target_os = "linux")]
    if let Some((dir, _)) = _held.and_then(HeldAncestors::parent_at) {
        use rustix::fs::{statat, unlinkat, AtFlags};
        let name = path.file_name().unwrap();
        if statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|s| s.st_size == 0) {
            let _ = unlinkat(dir, name, AtFlags::empty());
        }
        return;
    }
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0) {
        let _ = std::fs::remove_file(path);
    }
}

fn discard_download(_held: Option<&HeldAncestors>, temp: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if let Some((dir, _)) = _held.and_then(HeldAncestors::parent_at) {
        use rustix::fs::{unlinkat, AtFlags};
        let mut name = Path::new(temp).file_name().ok_or("Missing download temp name")?.to_os_string();
        unlinkat(dir, name.as_os_str(), AtFlags::empty()).map_err(|e| e.to_string())?;
        name.push(".meta");
        let _ = unlinkat(dir, name.as_os_str(), AtFlags::empty());
        return Ok(());
    }
    std::fs::remove_file(temp).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(super::sidecar_meta_path(temp));
    Ok(())
}

/// Moves the finished temp file onto the final name. GUI items (no `held`), and MCP items off Linux or without a
/// root: `finalize_download_file` as before. MCP items on Linux with a root: in the held folder, with `*at()` calls
/// only: the temp must be a regular file (not a link) of the expected size, a folder at the final name is refused,
/// `renameat` replaces the final name (the old file stays until the new one takes its name), and the entry that
/// took the final name must be the temp that was checked (same device and inode).
/// `mtime`: the time the finished file gets (sync).
pub(crate) fn finalize_download(
    held: Option<&HeldAncestors>,
    local_temp_path: &str,
    final_local_path: &str,
    expected_size: u64,
    mtime: Option<u64>,
) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        if let Some((dir, _)) = held.and_then(HeldAncestors::parent_at) {
            let final_name = Path::new(final_local_path).file_name().ok_or("Missing download name")?;
            return finalize_at(dir, final_name, local_temp_path, final_local_path, expected_size, mtime);
        }
    }
    let _ = held;
    super::download::set_temp_mtime(local_temp_path, mtime);
    super::finalize_download_file(local_temp_path, final_local_path, expected_size)
}

#[cfg(target_os = "linux")]
fn finalize_at(
    dir: std::os::fd::BorrowedFd<'_>,
    final_name: &std::ffi::OsStr,
    local_temp_path: &str,
    final_local_path: &str,
    expected_size: u64,
    mtime: Option<u64>,
) -> Result<(), String> {
    use rustix::fs::{renameat, statat, unlinkat, utimensat, AtFlags, FileType, Timespec, Timestamps, UTIME_OMIT};
    let temp = Path::new(local_temp_path);
    let Some(temp_name) = temp.file_name().filter(|_| temp.parent() == Path::new(final_local_path).parent()) else {
        return Err(refused(format!("Download temp file '{local_temp_path}' is not next to '{final_local_path}'")));
    };
    let kind = |st: &rustix::fs::Stat| FileType::from_raw_mode(st.st_mode);
    let is_complete = |st: &rustix::fs::Stat| kind(st) == FileType::RegularFile && st.st_size as u64 == expected_size;
    let checked = statat(dir, temp_name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|e| format!("Downloaded temp file is missing before finalize: {}", std::io::Error::from(e)))?;
    if kind(&checked) != FileType::RegularFile {
        return Err(refused(format!(
            "Download temp file '{local_temp_path}' was replaced by a link or another kind of entry; it is not moved into place"
        )));
    }
    if !is_complete(&checked) {
        return Err("Downloaded file size does not match remote file size".into());
    }
    if statat(dir, final_name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|st| kind(&st) == FileType::Directory) {
        return Err(format!("Local destination already exists as a directory: {final_local_path}"));
    }
    if let Some(mtime) = mtime {
        let times = Timestamps {
            last_access: Timespec { tv_sec: 0, tv_nsec: UTIME_OMIT },
            last_modification: Timespec { tv_sec: mtime as i64, tv_nsec: 0 },
        };
        if let Err(err) = utimensat(dir, temp_name, &times, AtFlags::SYMLINK_NOFOLLOW) {
            eprintln!("[DOWNLOAD] the server's file time could not be kept: {err}");
        }
    }
    renameat(dir, temp_name, dir, final_name)
        .map_err(|e| format!("Failed to finalize download: {}", std::io::Error::from(e)))?;
    match statat(dir, final_name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) if (st.st_dev, st.st_ino) == (checked.st_dev, checked.st_ino) => {}
        _ => {
            return Err(refused(format!(
                "Download temp file '{local_temp_path}' was replaced while it was moved into place"
            )))
        }
    }
    let mut meta_name = temp_name.to_os_string();
    meta_name.push(".meta");
    let _ = unlinkat(dir, meta_name.as_os_str(), AtFlags::empty());
    Ok(())
}

/// Opens the upload source. MCP items: real-location check, open, handle check (a refusal is permanent; an open
/// error stays an ordinary error). GUI: a plain open as before.
pub(crate) fn open_upload_source(guard: Option<&LocalPathGuard>, path: &Path) -> Result<File, String> {
    if guard.is_some() {
        before_engine_open(path);
    }
    open_checked(guard, path)
}

fn open_checked(guard: Option<&LocalPathGuard>, path: &Path) -> Result<File, String> {
    if let Some(guard) = guard {
        guard.check(path).map_err(refused)?;
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    if let Some(guard) = guard {
        guard.check_opened(&file, path).map_err(refused)?;
    }
    Ok(file)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        mcp::security::{tests::make_dir_link, McpLocalRoots},
        models::TransferListItem,
        transfer::{maybe_start_next, queue_item, MockTransferObserver, TransferObserver},
    };
    use std::{
        path::PathBuf,
        sync::{atomic::Ordering, Arc},
        time::{Duration, Instant},
    };

    #[test]
    fn a_finished_file_takes_only_a_free_name() {
        let dir = crate::test_dir::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let take = |target: &str, size: u64| {
            std::fs::write(at("temp"), "new").unwrap();
            take_free_name(None, at("temp").to_str().unwrap(), &at(target), size, Some(1_600_000_000))
        };
        take("free", 3).unwrap();
        assert_eq!(std::fs::read_to_string(at("free")).unwrap(), "new");
        assert!(!at("temp").exists());
        let time = std::fs::metadata(at("free")).unwrap().modified().unwrap();
        assert_eq!(time.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1_600_000_000);

        std::fs::write(at("taken"), "old").unwrap();
        std::fs::create_dir(at("folder")).unwrap();
        for name in ["taken", "folder"] {
            assert_eq!(take(name, 3).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists, "{name}");
            assert!(at("temp").exists(), "{name}");
        }
        assert_eq!(std::fs::read_to_string(at("taken")).unwrap(), "old");
        // Not the whole file: it takes no name.
        assert!(take("short", 4).is_err() && !at("short").exists());
    }

    /// base/root (the app-wide MCP folder) and base/outside; the profile does not exist, so a transfer that gets
    /// past the local checks fails at the connection without writing anything.
    struct Fixture {
        _base: crate::test_dir::TestDir,
        root: PathBuf,
        outside: PathBuf,
        state: Arc<AppState>,
    }

    fn fixture() -> Fixture {
        let base = crate::test_dir::tempdir().unwrap();
        let root = base.path().join("root");
        let outside = base.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let state = crate::mcp::create_headless_app_state(base.path().join("t.sqlite"));
        Fixture { _base: base, root, outside, state }
    }

    fn roots(f: &Fixture) -> McpLocalRoots {
        McpLocalRoots { profile_root: None, app_root: Some(f.root.to_string_lossy().into_owned()) }
    }

    fn queue(f: &Fixture, direction: &str, local: &Path, mcp_roots: Option<&McpLocalRoots>) -> String {
        let item = queue_item(
            uuid::Uuid::new_v4().to_string(),
            "p-missing".into(),
            "f.txt".into(),
            direction,
            Some(local.to_string_lossy().into_owned()),
            "/remote/f.txt".into(),
            None,
            None,
            None,
            None,
            None,
            None,
            4,
            0,
            "queued",
        );
        app_db::upsert_transfers_batch_with_mcp_roots(&f.state.db_path, "p-missing", std::slice::from_ref(&item), mcp_roots).unwrap();
        item.id
    }

    /// Starts the queue and waits until the transfer settled and its worker thread ended.
    fn run(f: &Fixture, id: &str) -> TransferListItem {
        run_with(f, id).0
    }

    /// `run`, also returning the events the engines reported.
    fn run_with(f: &Fixture, id: &str) -> (TransferListItem, MockTransferObserver) {
        let mock = MockTransferObserver::new();
        let observer: Arc<dyn TransferObserver> = Arc::new(mock.clone());
        maybe_start_next(observer, Arc::clone(&f.state));
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let item = app_db::get_transfer(&f.state.db_path, id).unwrap().unwrap();
            let busy = matches!(item.status.as_str(), "queued" | "connecting" | "running")
                || f.state.active_transfer_count.load(Ordering::SeqCst) > 0;
            if !busy {
                return (item, mock);
            }
            assert!(Instant::now() < deadline, "transfer did not settle: {}", item.status);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn refused_outside(item: &TransferListItem) {
        assert_eq!(item.status, "permanently_failed");
        let error = item.error.as_deref().unwrap_or_default();
        assert!(error.contains("resolves outside the app-wide MCP folder limit"), "{error}");
        assert_eq!(item.attempts, 0, "no retry");
    }

    /// Queued inside the root, then the local folder is swapped for a junction to outside: the download fails
    /// permanently, nothing is written outside and the existing files on both sides are untouched.
    #[test]
    fn mcp_download_whose_folder_is_swapped_after_queueing_fails_permanently() {
        let f = fixture();
        let dl = f.root.join("dl");
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::write(dl.join("f.txt"), b"old").unwrap();
        std::fs::write(f.outside.join("f.txt"), b"outside").unwrap();
        let id = queue(&f, "down", &dl.join("f.txt"), Some(&roots(&f)));
        assert_eq!(app_db::get_transfer_mcp_roots(&f.state.db_path, &id).unwrap(), Some(roots(&f)));

        std::fs::rename(&dl, f.root.join("dl-moved")).unwrap();
        make_dir_link(&dl, &f.outside);
        refused_outside(&run(&f, &id));

        assert_eq!(names(&f.outside), vec!["f.txt".to_string()], "nothing written outside");
        assert_eq!(std::fs::read(f.outside.join("f.txt")).unwrap(), b"outside");
        assert_eq!(std::fs::read(f.root.join("dl-moved").join("f.txt")).unwrap(), b"old");
    }

    #[test]
    fn mcp_upload_whose_source_folder_is_swapped_after_queueing_fails_permanently() {
        let f = fixture();
        let up = f.root.join("up");
        std::fs::create_dir_all(&up).unwrap();
        std::fs::write(up.join("f.txt"), b"mine").unwrap();
        std::fs::write(f.outside.join("f.txt"), b"secret").unwrap();
        let id = queue(&f, "up", &up.join("f.txt"), Some(&roots(&f)));

        std::fs::rename(&up, f.root.join("up-moved")).unwrap();
        make_dir_link(&up, &f.outside);
        refused_outside(&run(&f, &id));
        assert_eq!(names(&f.outside), vec!["f.txt".to_string()]);
        assert_eq!(std::fs::read(f.outside.join("f.txt")).unwrap(), b"secret");
    }

    /// A GUI item (no roots) with the same swap is not checked: it goes on to the connection, as before.
    #[test]
    fn gui_transfer_without_roots_is_not_checked() {
        let f = fixture();
        let dl = f.root.join("dl");
        std::fs::create_dir_all(&dl).unwrap();
        let id = queue(&f, "down", &dl.join("f.txt"), None);
        assert_eq!(app_db::get_transfer_mcp_roots(&f.state.db_path, &id).unwrap(), None);
        std::fs::remove_dir(&dl).unwrap();
        make_dir_link(&dl, &f.outside);

        let mut item = run(&f, &id);
        let error = item.error.clone().unwrap_or_default();
        assert!(!error.contains("MCP folder limit"), "{error}");
        assert!(names(&f.outside).is_empty());
        // Stop a scheduled retry from re-running it after the test.
        item.status = "cancelled".into();
        app_db::upsert_transfer(&f.state.db_path, "p-missing", &item, None, None).unwrap();
    }

    /// Live: the MCP refusals inside connected engines, against tools/sftp_test_server.py (asyncssh). The local
    /// folder is swapped for a link to outside by the `BEFORE_ENGINE_OPEN` seam, after the preflight passed and the
    /// remote side was reached, so the refusal comes from the engine's own open point.
    pub(crate) mod live {
        use super::*;
        use std::io::{BufRead, BufReader};
        use std::process::{Child, Command, Stdio};

        struct Server(Child, u16);

        impl Drop for Server {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        fn start_server(root: &Path) -> Server {
            let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/sftp_test_server.py");
            let mut child = Command::new("python")
                .arg(&script)
                .args(["--host", "127.0.0.1", "--port", "0", "--username", "user", "--password", "pass", "--root"])
                .arg(root)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("start sftp_test_server.py");
            let mut reader = BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).expect("server startup line");
            let port = line
                .split("127.0.0.1:")
                .nth(1)
                .and_then(|rest| rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok())
                .unwrap_or_else(|| panic!("no port in: {line}"));
            std::thread::spawn(move || {
                let mut sink = String::new();
                while reader.read_line(&mut sink).map(|n| n > 0).unwrap_or(false) {
                    sink.clear();
                }
            });
            Server(child, port)
        }

        /// Pins FIRESEND_SSH_ENGINE ("russh" or "ssh2"; a profile's protocol "ssh2" is migrated to "sftp" on save) and
        /// restores it on drop. Only set while `LIVE` is held.
        pub(crate) struct Engine(Option<String>);

        impl Engine {
            pub(crate) fn pin(engine: &str) -> Self {
                let previous = std::env::var("FIRESEND_SSH_ENGINE").ok();
                std::env::set_var("FIRESEND_SSH_ENGINE", engine);
                Engine(previous)
            }
        }

        impl Drop for Engine {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("FIRESEND_SSH_ENGINE", value),
                    None => std::env::remove_var("FIRESEND_SSH_ENGINE"),
                }
            }
        }

        /// The fixture's host key trusted the way the UI does it, a password profile and a primed pool.
        fn setup_profile(f: &Fixture, profile_id: &str, port: u16) {
            let refused = crate::ssh::open_session_raw_verified("127.0.0.1", port as i64, "probe", None, None, None, None)
                .err()
                .expect("an untrusted host must be refused");
            let details: serde_json::Value = serde_json::from_str(&refused).expect("HOST_KEY_UNKNOWN json");
            let trust = crate::models::HostKeyTrustInput {
                host: details["host"].as_str().unwrap().to_string(),
                fingerprint: details["receivedFingerprint"].as_str().unwrap().to_string(),
            };
            assert!(crate::ssh::trust_host_key(&f.state.db_path, &trust).ok);
            let profile = crate::models::ProfileInput {
                id: Some(profile_id.to_string()),
                name: profile_id.to_string(),
                host: "127.0.0.1".into(),
                port: port as i64,
                username: "user".into(),
                auth_kind: "password".into(),
                default_remote_path: "/".into(),
                transfer_settings: crate::models::TransferSettings { retry_cap: Some(0), ..Default::default() },
                protocol: Some(Some("sftp".to_string())),
                ..Default::default()
            };
            app_db::save_profile(&f.state.db_path, &profile).unwrap();
            let record = app_db::list_profiles(&f.state.db_path).unwrap().into_iter().find(|p| p.id == profile_id).unwrap();
            let password = Arc::new(secrecy::SecretString::from("pass".to_string()));
            crate::ssh::prime_session_pool(&f.state, &record, Some(password), None, None);
        }

        fn queue_live(f: &Fixture, profile_id: &str, direction: &str, local: &Path) -> String {
            let item = queue_item(
                uuid::Uuid::new_v4().to_string(),
                profile_id.into(),
                "f.txt".into(),
                direction,
                Some(local.to_string_lossy().into_owned()),
                "/f.txt".into(),
                None,
                None,
                None,
                None,
                None,
                None,
                6,
                0,
                "queued",
            );
            app_db::upsert_transfers_batch_with_mcp_roots(&f.state.db_path, profile_id, std::slice::from_ref(&item), Some(&roots(f)))
                .unwrap();
            item.id
        }

        /// Swaps `folder` for a link to outside right before the engine opens `opened` (the old folder is kept).
        fn swap_at_engine_open(f: &Fixture, opened: PathBuf, folder: PathBuf) {
            let (outside, moved) = (f.outside.clone(), folder.with_extension("moved"));
            let hook: Box<dyn FnOnce() + Send> = Box::new(move || {
                std::fs::rename(&folder, &moved).unwrap();
                make_dir_link(&folder, &outside);
            });
            BEFORE_ENGINE_OPEN.lock().unwrap().push((opened, hook));
        }

        /// root/dl/f.txt ("old") is downloaded from the server's /f.txt ("remote"); returns the row and the server.
        fn download(f: &Fixture, swap: bool) -> (TransferListItem, Option<String>, Server) {
            let server_root = f._base.path().join("server");
            std::fs::create_dir_all(&server_root).unwrap();
            std::fs::write(server_root.join("f.txt"), b"remote").unwrap();
            let server = start_server(&server_root);
            let profile_id = format!("p-live-{}", uuid::Uuid::new_v4().simple());
            setup_profile(f, &profile_id, server.1);
            let dl = f.root.join("dl");
            std::fs::create_dir_all(&dl).unwrap();
            std::fs::write(dl.join("f.txt"), b"old").unwrap();
            std::fs::write(f.outside.join("f.txt"), b"outside").unwrap();
            let id = queue_live(f, &profile_id, "down", &dl.join("f.txt"));
            if swap {
                swap_at_engine_open(f, dl.join("f.txt"), dl);
            }
            let (row, observer) = run_with(f, &id);
            (row, last_engine(&observer), server)
        }

        /// root/up/f.txt ("mine") is uploaded to the server's /f.txt; returns the row and the server root.
        fn upload(f: &Fixture, swap: bool) -> (TransferListItem, Option<String>, PathBuf, Server) {
            let server_root = f._base.path().join("server");
            std::fs::create_dir_all(&server_root).unwrap();
            let server = start_server(&server_root);
            let profile_id = format!("p-live-{}", uuid::Uuid::new_v4().simple());
            setup_profile(f, &profile_id, server.1);
            let up = f.root.join("up");
            std::fs::create_dir_all(&up).unwrap();
            std::fs::write(up.join("f.txt"), b"mine").unwrap();
            std::fs::write(f.outside.join("f.txt"), b"secret").unwrap();
            let id = queue_live(f, &profile_id, "up", &up.join("f.txt"));
            if swap {
                swap_at_engine_open(f, up.join("f.txt"), up);
            }
            let (row, observer) = run_with(f, &id);
            (row, last_engine(&observer), server_root, server)
        }

        /// The last transport mode an engine reported (the engine that ran).
        fn last_engine(observer: &MockTransferObserver) -> Option<String> {
            use crate::transfer::TransferEvent as E;
            observer.events().into_iter().rev().find_map(|event| match event {
                E::StateChanged(i) | E::Progress(i) | E::Completed(i) | E::Error(i) => i.transport_mode,
                E::ListChanged(_) => None,
            })
        }

        fn assert_download_refused_in_engine() {
            let f = fixture();
            let (row, _, _server) = download(&f, true);
            assert!(BEFORE_ENGINE_OPEN.lock().unwrap().is_empty(), "the swap must have run inside the engine");
            assert_eq!(f.state.russh_fallback_count.load(Ordering::SeqCst), 0, "refused, not fallen back");
            refused_outside(&row);
            assert_eq!(names(&f.outside), vec!["f.txt".to_string()], "nothing written outside");
            assert_eq!(std::fs::read(f.outside.join("f.txt")).unwrap(), b"outside");
            assert_eq!(std::fs::read(f.root.join("dl.moved").join("f.txt")).unwrap(), b"old", "the existing file is untouched");
            assert_eq!(names(&f.root.join("dl.moved")), vec!["f.txt".to_string()], "no temp left behind");
        }

        fn assert_download_completes(engine: &str) {
            let f = fixture();
            let (row, ran, _server) = download(&f, false);
            assert_eq!(row.status, "completed", "{:?}", row.error);
            assert_eq!(ran.as_deref(), Some(engine));
            assert_eq!(f.state.russh_fallback_count.load(Ordering::SeqCst), 0, "no russh -> ssh2 fallback");
            assert_eq!(std::fs::read(f.root.join("dl").join("f.txt")).unwrap(), b"remote");
            assert_eq!(std::fs::read(f.outside.join("f.txt")).unwrap(), b"outside");
        }

        fn assert_upload_refused_in_engine() {
            let f = fixture();
            let (row, _, server_root, _server) = upload(&f, true);
            assert!(BEFORE_ENGINE_OPEN.lock().unwrap().is_empty(), "the swap must have run inside the engine");
            assert_eq!(f.state.russh_fallback_count.load(Ordering::SeqCst), 0, "refused, not fallen back");
            refused_outside(&row);
            assert!(names(&server_root).is_empty(), "nothing uploaded: {:?}", names(&server_root));
            assert_eq!(names(&f.outside), vec!["f.txt".to_string()]);
            assert_eq!(std::fs::read(f.outside.join("f.txt")).unwrap(), b"secret");
        }

        fn assert_upload_completes(engine: &str) {
            let f = fixture();
            let (row, ran, server_root, _server) = upload(&f, false);
            assert_eq!(row.status, "completed", "{:?}", row.error);
            assert_eq!(ran.as_deref(), Some(engine));
            assert_eq!(f.state.russh_fallback_count.load(Ordering::SeqCst), 0, "no russh -> ssh2 fallback");
            assert_eq!(std::fs::read(server_root.join("f.txt")).unwrap(), b"mine");
        }

        // One test per engine and direction; the seam and the engine pin are process-wide, so they share a lock
        // (the stall watchdog's live tests take it too).
        pub(crate) static LIVE: std::sync::Mutex<()> = std::sync::Mutex::new(());

        #[test]
        fn russh_pipelined_download_refuses_a_folder_swapped_inside_the_engine_and_completes_without() {
            let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            let _engine = Engine::pin("russh");
            assert_download_refused_in_engine();
            assert_download_completes("russh_sftp_pipelined");
        }

        #[test]
        fn ssh2_download_refuses_a_folder_swapped_inside_the_engine_and_completes_without() {
            let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            let _engine = Engine::pin("ssh2");
            assert_download_refused_in_engine();
            assert_download_completes("sftp_pipelined");
        }

        #[test]
        fn russh_upload_refuses_a_source_folder_swapped_inside_the_engine_and_completes_without() {
            let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            let _engine = Engine::pin("russh");
            assert_upload_refused_in_engine();
            assert_upload_completes("russh_sftp_single");
        }

        #[test]
        fn ssh2_upload_refuses_a_source_folder_swapped_inside_the_engine_and_completes_without() {
            let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            let _engine = Engine::pin("ssh2");
            assert_upload_refused_in_engine();
            assert_upload_completes("sftp_single");
        }

        /// Round 31: the MCP upload tool queues one file through the shared upload enqueue, so the app-wide Skip
        /// keeps an existing remote file (same SHA-256) and Rename puts the upload beside it.
        #[test]
        fn mcp_single_file_upload_honours_the_skip_and_rename_policies() {
            use sha2::{Digest, Sha256};
            let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            let f = fixture();
            let server_root = f._base.path().join("server");
            std::fs::create_dir_all(&server_root).unwrap();
            std::fs::write(server_root.join("f.txt"), b"theirs").unwrap();
            let server = start_server(&server_root);
            let profile_id = format!("p-live-{}", uuid::Uuid::new_v4().simple());
            setup_profile(&f, &profile_id, server.1);
            let up = f.root.join("up");
            std::fs::create_dir_all(&up).unwrap();
            std::fs::write(up.join("f.txt"), b"mine").unwrap();
            let upload = |policy: &str| {
                f.state.default_transfer_settings.lock().unwrap().upload_conflict_policy = Some(policy.into());
                let request = crate::models::UploadRequest {
                    local_paths: vec![up.join("f.txt").to_string_lossy().into_owned()],
                    remote_dir: "/".into(),
                    conflict_policy: None,
                    relative_paths: None,
                };
                let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
                let queued = crate::transfer::enqueue_uploads_with_mcp_roots(observer, Arc::clone(&f.state), &profile_id, request, Some(roots(&f)));
                assert!(queued.ok, "{:?}", queued.error);
                queued.data.unwrap().into_iter().map(|item| run(&f, &item.id)).collect::<Vec<_>>()
            };
            let sha = |name: &str| hex::encode(Sha256::digest(std::fs::read(server_root.join(name)).unwrap()));

            assert!(upload("skip").is_empty(), "nothing queued");
            assert_eq!(names(&server_root), vec!["f.txt".to_string()]);
            assert_eq!(sha("f.txt"), hex::encode(Sha256::digest(b"theirs")));

            let rows = upload("rename");
            assert!(rows.iter().all(|row| row.status == "completed"), "{rows:?}");
            assert_eq!(names(&server_root), vec!["f (1).txt".to_string(), "f.txt".to_string()]);
            assert_eq!(sha("f.txt"), hex::encode(Sha256::digest(b"theirs")));
            assert_eq!(sha("f (1).txt"), hex::encode(Sha256::digest(b"mine")));
        }
    }

    /// The points inside the engines, for a swap that happens after the engine started: temp creation, the handle
    /// check, the final rename and the upload source. Without a guard they do what the engines did before.
    #[test]
    fn engine_points_refuse_a_swapped_folder_and_gui_is_unchanged() {
        let f = fixture();
        let sub = f.root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(f.outside.join("f.txt"), b"outside").unwrap();
        let guard = roots(&f).guard();
        let final_path = sub.join("deep").join("f.txt");
        let temp_path = format!("{}.firesend-part-x", final_path.display());
        let final_str = final_path.to_string_lossy().into_owned();
        prepare_download_temp(Some(&guard), &final_str, &temp_path).unwrap();
        assert!(sub.join("deep").is_dir(), "parent created through the guard");

        std::fs::rename(&sub, f.root.join("sub-moved")).unwrap();
        make_dir_link(&sub, &f.outside);
        let permanent = |res: Result<(), String>, what: &str| {
            let err = res.expect_err(what);
            assert!(err.starts_with("__PERMANENT__:") && err.contains("resolves outside"), "{what}: {err}");
        };
        permanent(prepare_download_temp(Some(&guard), &final_str, &temp_path), "temp creation");
        permanent(recheck_download_temp(Some(&guard), &temp_path), "recheck");
        permanent(hold_for_finalize(Some(&guard), &temp_path, &final_str).map(drop), "final rename");
        let opened = std::fs::File::open(sub.join("f.txt")).unwrap();
        permanent(check_download_temp(Some(&guard), &opened, &sub.join("f.txt").to_string_lossy()), "temp handle");
        drop(opened);
        permanent(open_upload_source(Some(&guard), &sub.join("f.txt")).map(drop), "upload source");
        assert_eq!(names(&f.outside), vec!["f.txt".to_string()], "nothing created outside");

        // GUI (no guard): parent created as before, the source opens wherever it leads.
        let gui_final = f.root.join("gui").join("g.txt").to_string_lossy().into_owned();
        prepare_download_temp(None, &gui_final, &format!("{gui_final}.part")).unwrap();
        assert!(f.root.join("gui").is_dir());
        assert!(hold_for_finalize(None, "x", "y").unwrap().is_none());
        open_upload_source(None, &sub.join("f.txt")).unwrap();
    }

    /// Linux: the temp file is opened and moved into place through the held folder fds. A temp replaced by a link
    /// (to an outside file of the right size) is neither opened nor moved; the final file and the outside file stay
    /// as they were. GUI items keep the plain open and `finalize_download_file`.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_temp_open_and_finalize_refuse_a_temp_replaced_by_a_link() {
        use std::{io::Write, os::unix::fs::symlink};
        let f = fixture();
        let guard = roots(&f).guard();
        let final_path = f.root.join("dl").join("f.txt");
        let final_str = final_path.to_string_lossy().into_owned();
        let temp = format!("{final_str}.firesend-part-x");
        prepare_download_temp(Some(&guard), &final_str, &temp).unwrap();

        open_download_temp(Some(&guard), &temp).unwrap().write_all(b"12345").unwrap();
        std::fs::write(format!("{temp}.meta"), b"5:0").unwrap();
        let held = hold_for_finalize(Some(&guard), &temp, &final_str).unwrap();
        finalize_download(held.as_ref(), &temp, &final_str, 5, None).unwrap();
        drop(held);
        assert_eq!(std::fs::read(&final_path).unwrap(), b"12345");
        assert!(!Path::new(&temp).exists() && !Path::new(&format!("{temp}.meta")).exists(), "temp and sidecar gone");

        std::fs::write(&temp, b"123").unwrap();
        let held = hold_for_finalize(Some(&guard), &temp, &final_str).unwrap();
        let err = finalize_download(held.as_ref(), &temp, &final_str, 5, None).unwrap_err();
        assert!(err.contains("does not match"), "{err}");

        // Swapped after the hold: the temp is now a link to an outside file of the same size.
        std::fs::write(f.outside.join("secret.txt"), b"SECRT").unwrap();
        std::fs::remove_file(&temp).unwrap();
        symlink(f.outside.join("secret.txt"), &temp).unwrap();
        let err = finalize_download(held.as_ref(), &temp, &final_str, 5, None).unwrap_err();
        assert!(err.starts_with("__PERMANENT__:") && err.contains("replaced by a link"), "{err}");
        drop(held);
        let err = open_download_temp(Some(&guard), &temp).unwrap_err();
        assert!(err.starts_with("__PERMANENT__:") && err.contains("replaced by a link"), "{err}");
        assert_eq!(std::fs::read(&final_path).unwrap(), b"12345", "final file untouched");
        assert_eq!(std::fs::read(f.outside.join("secret.txt")).unwrap(), b"SECRT", "outside file untouched");
        assert!(std::fs::symlink_metadata(&temp).unwrap().file_type().is_symlink(), "the link was not moved");

        // GUI items: plain open and finalize, as before.
        let gui_final = f.root.join("gui.txt").to_string_lossy().into_owned();
        let gui_temp = format!("{gui_final}.part");
        open_download_temp(None, &gui_temp).unwrap().write_all(b"ab").unwrap();
        finalize_download(None, &gui_temp, &gui_final, 2, None).unwrap();
        assert_eq!(std::fs::read(&gui_final).unwrap(), b"ab");
    }
}
