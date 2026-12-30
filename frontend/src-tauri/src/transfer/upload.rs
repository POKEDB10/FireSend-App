use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use ssh2::{OpenFlags, OpenType, RenameFlags};
use tokio::io::AsyncWriteExt;

use crate::app_db;
use crate::models::TransferListItem;
use crate::sftp_pipeline;
use crate::ssh::{self, shell_quote_posix};
use crate::state::AppState;
use crate::transfer_observer::TransferObserver;

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use super::*;
pub use super::work_stealer::{ALIGN_64K, MIN_STEAL_SPLIT_BYTES, StripeWorkStealer, WorkerLeaseState};

static REMOTE_TAR_CACHE: LazyLock<Mutex<HashMap<String, bool>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn remote_tar_available(state: &AppState, profile_id: &str) -> bool {
    if !ssh::get_profile_allows_exec(state, profile_id) {
        return false;
    }
    if let Ok(cache) = REMOTE_TAR_CACHE.lock() {
        if let Some(&cached) = cache.get(profile_id) {
            return cached;
        }
    }
    let answer = (|| {
        if crate::ssh::should_use_russh(state, profile_id) {
            let res = crate::russh_client::with_russh_pool_sync(state, profile_id, |pool| async move {
                crate::russh_client::russh_remote_exec(&pool, "", "command -v tar >/dev/null 2>&1 || command -v bsdtar >/dev/null 2>&1")
                    .await
                    .map_err(|e| e.to_string())
            });
            if let Ok(output) = res {
                return Some(output.exit_code == 0);
            }
            // Russh is the primary engine; do not attempt slow fallback TCP connect during enqueue
            return None;
        }
        let Ok((profile, session)) = ssh::open_fresh_session_for_profile(&state.db_path, profile_id) else {
            return None;
        };
        if !profile.allow_remote_exec {
            return Some(false);
        }
        let mut channel = match session.channel_session() {
            Ok(channel) => channel,
            Err(_) => return None,
        };
        if channel
            .exec("command -v tar >/dev/null 2>&1 || command -v bsdtar >/dev/null 2>&1")
            .is_err()
        {
            return Some(false);
        }
        // wait_close fails at once until the server's EOF has arrived, and exit_status then still reads 0: an
        // SFTP-only server that refuses the command (exit 1) looked like it had tar. Read to EOF first.
        let mut output = Vec::new();
        let _ = channel.read_to_end(&mut output);
        let _ = channel.wait_close();
        Some(channel.exit_status().unwrap_or(-1) == 0)
    })();

    // Only an answer is kept: one lost connection must not mean the slow way until the app restarts.
    if let (Some(available), Ok(mut cache)) = (answer, REMOTE_TAR_CACHE.lock()) {
        cache.insert(profile_id.to_string(), available);
    }
    answer.unwrap_or(false)
}

/// Runs a command that changes files on the server. It never runs twice: the older engine takes over only when it did
/// not start. Moving or deleting thousands of files takes minutes on a slow disk.
pub(crate) fn remote_exec_simple(state: &AppState, profile_id: &str, command: &str) -> Result<(), String> {
    remote_exec_if(state, profile_id, command, || Ok(()))
}

/// `remote_exec_simple`; `wanted` is asked once more right before the command: a channel or a sign-in can take a while.
pub(super) fn remote_exec_if<W>(state: &AppState, profile_id: &str, command: &str, wanted: W) -> Result<(), String>
where
    W: Fn() -> Result<(), String> + Clone + Send + 'static,
{
    use crate::russh_client::RusshClientError;
    const LIMIT: Duration = Duration::from_secs(600);
    if !profile_allows_remote_exec(state, profile_id) {
        return Err("Remote exec disabled for this profile".into());
    }
    wanted()?;
    if crate::ssh::should_use_russh(state, profile_id) {
        let (cmd, wanted) = (command.to_string(), wanted.clone());
        let res = crate::russh_client::with_russh_pool_sync(state, profile_id, |pool| async move {
            match crate::russh_client::russh_pool_exec_if(&pool, cmd, LIMIT, move || wanted().is_ok()).await {
                Err(e @ (RusshClientError::ConnectionFailed(_) | RusshClientError::ChannelOpenFailed(_))) => Err(e.to_string()),
                ran => Ok(ran.map_err(|e| e.to_string())),
            }
        });
        if let Ok(ran) = res {
            let ran = ran?;
            let message = format!("{}{}", ran.stdout, ran.stderr);
            return match ran.exit_code {
                0 => Ok(()),
                code if message.trim().is_empty() => Err(format!("Remote command failed with exit code {code}")),
                _ => Err(message.trim().to_string()),
            };
        }
    }
    let (_, session) = ssh::open_fresh_session_for_profile(&state.db_path, profile_id)?;
    let mut channel = session.channel_session().map_err(|e| e.to_string())?;
    wanted()?;
    channel.exec(command).map_err(|e| e.to_string())?;
    let mut stderr = String::new();
    channel
        .stderr()
        .read_to_string(&mut stderr)
        .map_err(|e| e.to_string())?;
    let _ = channel.send_eof();
    let _ = channel.wait_close();
    let exit_code = channel.exit_status().unwrap_or(-1);
    if exit_code == 0 {
        Ok(())
    } else {
        Err(if stderr.trim().is_empty() {
            format!("Remote command failed with exit code {exit_code}")
        } else {
            stderr.trim().to_string()
        })
    }
}

pub(crate) fn cleanup_remote_dir_via_exec(state: &AppState, profile_id: &str, remote_path: &str) {
    let command = format!("rm -rf -- {}", shell_quote_posix(remote_path));
    let _ = remote_exec_simple(state, profile_id, &command);
}




pub(crate) fn wait_for_remote_size(sftp: &ssh2::Sftp, remote_path: &str, expected_size: u64) -> Result<(), String> {
    let mut last_error = String::new();

    for attempt in 0..8 {
        match sftp.stat(Path::new(remote_path)) {
            Ok(stat) => {
                let actual_size = stat.size.unwrap_or_default();
                if actual_size == expected_size {
                    return Ok(());
                }
                last_error = format!(
                    "Remote size is {actual_size} bytes, expected {expected_size} bytes"
                );
            }
            Err(err) => {
                last_error = err.to_string();
            }
        }

        if attempt < 7 {
            thread::sleep(Duration::from_millis(120));
        }
    }

    Err(format!(
        "Uploaded remote size does not match local file size: {last_error}"
    ))
}

/// `write_all` for a libssh2 SFTP file. libssh2 answers 0 ("nothing acked yet") while an SFTP write packet (30 KiB)
/// went out only in part because the server's channel window is smaller (Dropbear: 24 KiB); the next call with the same
/// bytes sends the rest. `write_all` takes that 0 for an error, and the file's CLOSE on drop then lands inside the
/// half-sent packet, so the server waits for bytes that never come (round 32: every ssh2 upload to Dropbear stalled).
pub(crate) fn sftp_write_all(file: &mut ssh2::File, mut buf: &[u8]) -> std::io::Result<()> {
    let mut zeros = 0u32;
    while !buf.is_empty() {
        match file.write(buf) {
            Ok(0) => {
                // libssh2 blocks on the socket while it waits for the window; this only paces a rare empty answer.
                zeros += 1;
                if zeros > 64 {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Ok(n) => {
                buf = &buf[n..];
                zeros = 0;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The refusal when an upload's target is a folder on the server: nothing is renamed over, into or aside of it.
pub(crate) fn folder_target_error(remote_path: &str) -> String {
    format!("{remote_path} is a folder on the server; the upload was not put in its place.")
}

/// Whether `path` is a folder on the server (LSTAT: a link is not followed); false when it does not exist.
async fn framed_is_folder<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    read_buf: &mut Vec<u8>,
    path: &str,
) -> Result<bool, String> {
    Ok(framed_lstat_is_dir(stream, read_buf, path).await? == Some(true))
}

/// LSTAT of `path`: `None` when the server has nothing there, else whether it is a folder.
async fn framed_lstat_is_dir<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    read_buf: &mut Vec<u8>,
    path: &str,
) -> Result<Option<bool>, String> {
    Ok(framed_lstat(stream, read_buf, path).await?.map(|attrs| ssh::is_dir_mode(attrs.permissions.unwrap_or(0))))
}

/// LSTAT of `path`: `None` when the server has nothing there.
pub(crate) async fn framed_lstat<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    read_buf: &mut Vec<u8>,
    path: &str,
) -> Result<Option<sftp_pipeline::SftpAttrs>, String> {
    let req_id = crate::russh_client::next_req_id();
    let mut payload = vec![sftp_pipeline::SSH_FXP_LSTAT];
    payload.extend_from_slice(&req_id.to_be_bytes());
    sftp_pipeline::encode_string(path, &mut payload);
    sftp_pipeline::write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;
    read_buf.clear();
    let (msg_type, resp_id) = sftp_pipeline::read_sftp_frame_zero_copy(stream, read_buf).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on lstat: expected {req_id}, got {resp_id}"));
    }
    if msg_type != sftp_pipeline::SSH_FXP_ATTRS {
        return Ok(None);
    }
    let mut offset = 9;
    Ok(Some(sftp_pipeline::decode_attrs(read_buf, &mut offset)?))
}

/// What `restore_moved_aside_target` may do with the file this transfer moved aside: `None` when there is no file of that name;
/// `Some(false)` when the target is not this upload's data (present, but not a regular file of `expected_size` bytes);
/// `Some(true)` when the backup may take the target's name.
fn may_restore(backup: Option<(u32, u64)>, target: Option<(u32, u64)>, temp_is_there: bool, expected_size: u64) -> Option<bool> {
    const REGULAR: u32 = 0o100000;
    let regular = |mode: u32| mode & 0o170000 == REGULAR;
    match backup {
        Some((mode, _)) if regular(mode) => {}
        _ => return None, // nothing moved aside (or a folder or link of that name: never ours)
    }
    // An interrupted finalize renames the whole upload into place (rename is atomic), so only a missing target or a
    // regular file of exactly the upload's size can be ours; anything else is the user's and stays. While our temp is still
    // there it never took the name: whoever wrote that file, it was not this upload.
    Some(match target {
        None => true,
        Some((mode, size)) => !temp_is_there && regular(mode) && size == expected_size,
    })
}

/// A previous attempt of this upload may have stopped inside its finalize (a stall reset, a dropped connection)
/// after the file at the target was moved aside (`remote_backup_path`). Before a retry runs, that file takes the
/// target's name again when the target is missing or is what an interrupted rename put there (a regular file of
/// `expected_size` bytes, this upload's size): a retry that then fails leaves the old file in place, one that succeeds
/// replaces it as usual. Any other target (a stale backup next to a newer file of the user's) keeps both files as they
/// are. The backup is only ever renamed, never removed. Only retries pay the round trip.
pub(crate) fn restore_moved_aside_target(
    state: &Arc<AppState>,
    transfer_id: &str,
    profile_id: &str,
    remote_temp_path: &str,
    remote_path: &str,
    expected_size: u64,
) {
    let backup = remote_backup_path(remote_temp_path, remote_path);
    let _io = super::stall_watchdog::io_phase(transfer_id, true);
    let restored = if ssh::should_use_russh(state.as_ref(), profile_id) {
        tauri::async_runtime::block_on(super::stall_watchdog::race_russh(transfer_id, async {
            let pool = ssh::ensure_session_pool(state.as_ref(), profile_id)?;
            let mut stream = crate::russh_client::russh_pool_open_sftp(&pool)
                .await
                .map_err(|e| crate::russh_client::pool_error_text("Failed to open pooled SFTP session", &e))?;
            let restored = framed_restore_moved_aside(&mut stream, &mut Vec::new(), [&backup, remote_temp_path], remote_path, expected_size).await;
            if restored.is_ok() {
                crate::russh_client::russh_pool_return_sftp(&pool, stream);
            }
            restored
        }))
    } else {
        ssh::with_transfer_sftp(state.as_ref(), profile_id, |sftp| restore_moved_aside_ssh2(sftp, [&backup, remote_temp_path], remote_path, expected_size))
    };
    match restored {
        Ok(Some(true)) => eprintln!("[UPLOAD] put the moved-aside {backup} back at {remote_path} before the retry"),
        Ok(Some(false)) => eprintln!("[UPLOAD] kept {backup}: the target is not this upload's data"),
        Ok(None) => {}
        Err(err) => eprintln!("[UPLOAD] could not put {backup} back at {remote_path}: {err}"),
    }
}

/// `restore_moved_aside_target` on a russh SFTP channel (result as `may_restore`).
async fn framed_restore_moved_aside<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    read_buf: &mut Vec<u8>,
    [backup, temp]: [&str; 2],
    target: &str,
    expected_size: u64,
) -> Result<Option<bool>, String> {
    let kind = |attrs: Option<sftp_pipeline::SftpAttrs>| attrs.map(|a| (a.permissions.unwrap_or(0), a.size.unwrap_or(u64::MAX)));
    let backup_kind = kind(framed_lstat(stream, read_buf, backup).await?);
    if backup_kind.is_none() {
        return Ok(None);
    }
    let target_kind = kind(framed_lstat(stream, read_buf, target).await?);
    let temp_is_there = target_kind.is_some() && framed_lstat(stream, read_buf, temp).await?.is_some();
    match may_restore(backup_kind, target_kind, temp_is_there, expected_size) {
        Some(true) => {}
        other => return Ok(other),
    }
    if target_kind.is_none() {
        // Refused when a file came to that name meanwhile: then both stay.
        let renamed = framed_rename_once(stream, read_buf, backup, target).await?;
        return renamed.map(|()| Some(true)).map_err(|(code, msg)| format!("SFTP Rename failed (code {code}): {msg}"));
    }
    let posix = framed_status_request(stream, read_buf, |req_id, payload| {
        payload.push(SSH_FXP_EXTENDED);
        payload.extend_from_slice(&req_id.to_be_bytes());
        sftp_pipeline::encode_string("posix-rename@openssh.com", payload);
        sftp_pipeline::encode_string(backup, payload);
        sftp_pipeline::encode_string(target, payload);
    })
    .await?;
    if posix.is_ok() {
        return Ok(Some(true));
    }
    // SFTP v3 refuses an existing target: checked above to be the interrupted upload's own data.
    framed_status_request(stream, read_buf, |req_id, payload| {
        payload.push(sftp_pipeline::SSH_FXP_REMOVE);
        payload.extend_from_slice(&req_id.to_be_bytes());
        sftp_pipeline::encode_string(target, payload);
    })
    .await?
    .map_err(|(code, msg)| format!("SFTP Remove failed (code {code}): {msg}"))?;
    framed_rename_once(stream, read_buf, backup, target)
        .await?
        .map_err(|(code, msg)| format!("SFTP Rename failed (code {code}): {msg}"))?;
    Ok(Some(true))
}

/// `restore_moved_aside_target` on an ssh2 SFTP session (result as `may_restore`).
fn restore_moved_aside_ssh2(sftp: &ssh2::Sftp, [backup, temp]: [&str; 2], target: &str, expected_size: u64) -> Result<Option<bool>, String> {
    let (backup, dst) = (Path::new(backup), Path::new(target));
    let kind = |path: &Path| sftp.lstat(path).ok().map(|stat| (stat.perm.unwrap_or(0), stat.size.unwrap_or(u64::MAX)));
    let target_kind = kind(dst);
    // Only "no such file" says that ours took the name.
    let temp_is_there = target_kind.is_some() && remote_path_exists(sftp, temp) != Ok(false);
    match may_restore(kind(backup), target_kind, temp_is_there, expected_size) {
        Some(true) => {}
        other => return Ok(other),
    }
    if target_kind.is_some() && sftp.rename(backup, dst, Some(RenameFlags::OVERWRITE | RenameFlags::ATOMIC | RenameFlags::NATIVE)).is_ok() {
        return Ok(Some(true));
    }
    // SFTP v3 refuses an existing target: checked above to be the interrupted upload's own data.
    if target_kind.is_some() {
        sftp.unlink(dst).map_err(|e| format!("Failed to remove the interrupted upload at {target}: {e}"))?;
    }
    sftp.rename(backup, dst, Some(RenameFlags::empty())).map_err(|e| format!("Failed to put {} back: {e}", backup.display()))?;
    Ok(Some(true))
}

pub(crate) const LINK_NOW: &str = "This is a link now. Links in a folder are not followed.";

/// Also a folder above it, up to the one that was chosen: that one may be a link. A file of a sync has a path below its
/// folder and no batch.
pub(crate) fn became_a_link(item: &TransferListItem) -> bool {
    let in_folder = item.batch_kind.as_deref().map_or(item.relative_path.is_some(), |kind| kind == "folder_upload");
    let Some(local) = item.local_path.as_deref().filter(|_| in_folder) else { return false };
    let below = item.relative_path.as_deref().map_or(1, |rel| Path::new(rel).components().count());
    Path::new(local).ancestors().take(below).any(|path| fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()))
}

/// Not the count of tries alone: "Retry" and a restart of the program begin it again.
pub(crate) fn began_before(item: &TransferListItem) -> bool {
    item.attempts > 0 || item.remote_temp_path.is_some()
}

/// Where an existing remote file waits while the uploaded temp takes its name. With the end of the temp's name, which is
/// the transfer's id: a file of a fixed name may be somebody else's.
pub(crate) fn remote_backup_path(temp: &str, remote_path: &str) -> String {
    let own = temp.len() - temp.bytes().rev().take(12).take_while(u8::is_ascii_alphanumeric).count();
    format!("{remote_path}.firesend-old-{}", &temp[own..])
}

/// Opens the temp of a file that goes to `target` (ssh2 engine). A new one is never wider than the file it replaces: who
/// opened it while everyone may read could read along later. For the same reason one that is there already is not used
/// for a private file. Going on needs the part that is there: a new file would begin with a hole.
pub(crate) fn open_remote_temp(sftp: &ssh2::Sftp, temp: &str, target: &str, from_start: bool) -> Result<ssh2::File, String> {
    let temp = Path::new(temp);
    let replaced = if from_start { sftp.stat(Path::new(target)).ok().filter(|stat| stat.is_file()).and_then(|stat| stat.perm) } else { None };
    let mode = replaced.map_or(0o644, |mode| mode & 0o777 | 0o600);
    if is_private(mode) && sftp.unlink(temp).is_err() && sftp.lstat(temp).is_ok() {
        return Err(format!("__PERMANENT__:{PRIVATE_TEMP}"));
    }
    let flags = if from_start { OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE } else { OpenFlags::WRITE };
    sftp.open_mode(temp, flags, mode as i32, OpenType::File).map_err(|e| e.to_string())
}

/// Whether not everybody may read a file with these permissions.
pub(crate) fn is_private(mode: u32) -> bool {
    !mode & 0o044 != 0
}

const PRIVATE_TEMP: &str = "The file on the server is private, and the server does not let FireSend remove a partial file that others could read. Nothing was sent.";

pub(crate) fn finalize_remote_upload(
    sftp: &ssh2::Sftp,
    remote_temp_path: &str,
    remote_path: &str,
    expected_size: u64,
    local_path: Option<&str>,
) -> Result<(), String> {
    wait_for_remote_size(sftp, remote_temp_path, expected_size)?;
    put_remote_in_place(sftp, remote_temp_path, remote_path, expected_size, local_path)
}

fn put_remote_in_place(sftp: &ssh2::Sftp, remote_temp_path: &str, remote_path: &str, expected_size: u64, local_path: Option<&str>) -> Result<(), String> {
    let src = Path::new(remote_temp_path);
    let dst = Path::new(remote_path);
    // As `russh_remote_replace`: the file that is replaced keeps its permissions.
    if let Some(mode) = sftp.stat(dst).ok().filter(|stat| stat.is_file()).and_then(|stat| stat.perm) {
        let keep = ssh2::FileStat { size: None, uid: None, gid: None, perm: Some(mode & 0o777), atime: None, mtime: None };
        let _ = sftp.setstat(src, keep);
    }

    if sftp.rename(src, dst, Some(RenameFlags::OVERWRITE)).is_err()
        && sftp.rename(src, dst, Some(RenameFlags::empty())).is_err()
    {
        match sftp.stat(dst) {
            Ok(existing) if ssh::is_directory_stat(&existing) => {
                // Never renamed over, into or aside; this attempt's temp (exact name) goes, the folder stays.
                let _ = sftp.unlink(src);
                return Err(format!("__PERMANENT__:{}", folder_target_error(remote_path)));
            }
            // SFTP v3 rename refuses an existing target: move the old file aside instead of
            // deleting it, and put it back if the temp cannot take its name.
            Ok(_) => {
                let backup = remote_backup_path(remote_temp_path, remote_path);
                let backup_path = Path::new(&backup);
                sftp.rename(dst, backup_path, Some(RenameFlags::empty())).map_err(|err| {
                    format!("Failed to finalize upload on the server (could not move the old file aside): {err}")
                })?;
                if let Err(err) = sftp.rename(src, dst, Some(RenameFlags::empty())) {
                    let _ = sftp.rename(backup_path, dst, Some(RenameFlags::empty()));
                    return Err(format!("Failed to finalize upload on the server: {err}"));
                }
                let _ = sftp.unlink(backup_path);
            }
            Err(_) => {
                sftp.rename(src, dst, Some(RenameFlags::empty())).map_err(|err| {
                    format!("Failed to finalize upload on the server: {err}")
                })?;
            }
        }
    }

    finish_remote_upload(sftp, remote_path, expected_size, local_path)
}

/// After the temp took the final name: the size is checked and the local mtime copied onto the remote file.
pub(crate) fn finish_remote_upload(sftp: &ssh2::Sftp, remote_path: &str, expected_size: u64, local_path: Option<&str>) -> Result<(), String> {
    let dst = Path::new(remote_path);
    wait_for_remote_size(sftp, remote_path, expected_size)?;

    // Preserve local mtime on the remote file via sftp.setstat
    if let Some(local) = local_path {
        if let Ok(meta) = fs::metadata(local) {
            if let Ok(mtime) = meta.modified() {
                if let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH) {
                    let mtime_secs = dur.as_secs();
                    let stat = ssh2::FileStat {
                        size: None,
                        uid: None,
                        gid: None,
                        perm: None,
                        atime: Some(mtime_secs),
                        mtime: Some(mtime_secs),
                    };
                    let _ = sftp.setstat(dst, stat);
                }
            }
        }
    }

    Ok(())
}


pub(crate) fn queued_upload_policy(state: &AppState, transfer_id: &str) -> Result<Option<ConflictPolicy>, String> {
    let stored = app_db::get_transfer_upload_conflict_policy(&state.db_path, transfer_id)?;
    Ok(parse_conflict_policy(stored.as_deref()).filter(|policy| *policy != ConflictPolicy::Overwrite))
}

/// What an upload under Skip reports when the target exists at finalize (with the end status "skipped").
pub(crate) fn upload_skipped_note(remote_path: &str) -> String {
    format!("Skipped: {remote_path} already exists on the server and was kept; the upload was discarded (upload conflict policy: skip)")
}

/// Finalize for the ssh2 upload engines: `finalize_remote_upload`, or under a queued Skip/Rename policy
/// `finalize_upload_no_clobber`.
pub(crate) fn finalize_upload(
    sftp: &ssh2::Sftp,
    state: &AppState,
    item: &mut TransferListItem,
    remote_temp_path: &str,
    expected_size: u64,
    local_path: Option<&str>,
) -> Result<(), String> {
    wait_for_remote_size(sftp, remote_temp_path, expected_size)?; // takes up to seconds: only then the look for a stop
    super::lifecycle::still_wanted(state, &item.id)?;
    match queued_upload_policy(state, &item.id)? {
        None => put_remote_in_place(sftp, remote_temp_path, &item.remote_path, expected_size, local_path),
        Some(policy) => finalize_upload_no_clobber(sftp, remote_temp_path, item, policy, expected_size, local_path),
    }
}

/// Skip/Rename at finalize, for a target that appeared after the enqueue check: the temp takes the name only with a
/// plain SFTP rename (no overwrite flag, no posix-rename), which a v3 server refuses when the name exists, so an
/// existing file is never replaced or moved aside. Skip: the temp is removed and `item.error` says so; Rename: the
/// next free "name (n).ext" (`item.remote_path` is updated).
fn finalize_upload_no_clobber(
    sftp: &ssh2::Sftp,
    remote_temp_path: &str,
    item: &mut TransferListItem,
    policy: ConflictPolicy,
    expected_size: u64,
    local_path: Option<&str>,
) -> Result<(), String> {
    for _ in 0..16 {
        if !remote_path_exists(sftp, &item.remote_path)? {
            match sftp.rename(Path::new(remote_temp_path), Path::new(&item.remote_path), Some(RenameFlags::empty())) {
                Ok(()) => return finish_remote_upload(sftp, &item.remote_path, expected_size, local_path),
                // Refused for another reason than a file at the name: keep the temp for the retry.
                Err(err) if !remote_path_exists(sftp, &item.remote_path)? => {
                    return Err(format!("Failed to finalize upload on the server: {err}"));
                }
                Err(_) => {}
            }
        }
        if policy == ConflictPolicy::Skip {
            let left = sftp.unlink(Path::new(remote_temp_path)).err();
            item.error = Some(upload_skipped_note(&item.remote_path) + &left.map_or(String::new(), |why| format!(" {remote_temp_path} could not be removed: {why}")));
            item.status = "skipped".into();
            return Ok(());
        }
        item.remote_path = resolve_available_remote_path(sftp, &item.remote_path);
    }
    Err(format!("Failed to finalize upload on the server: no free name next to {}", item.remote_path))
}

/// `finalize_upload_no_clobber` on a russh SFTP channel.
async fn framed_finalize_no_clobber(
    stream: &mut crate::russh_client::RusshSftpStream,
    read_buf: &mut Vec<u8>,
    remote_temp_path: &str,
    item: &mut TransferListItem,
    policy: ConflictPolicy,
    mut taken: Option<bool>, // when the server was asked a moment ago
) -> Result<(), String> {
    for _ in 0..16 {
        let taken = match taken.take() {
            Some(taken) => taken,
            None => crate::russh_client::russh_remote_exists(stream, &item.remote_path).await?,
        };
        if !taken {
            match framed_rename_once(stream, read_buf, remote_temp_path, &item.remote_path).await? {
                Ok(()) => return Ok(()),
                Err((code, msg)) if !crate::russh_client::russh_remote_exists(stream, &item.remote_path).await? => {
                    return Err(format!("SFTP Rename failed (code {code}): {msg}"));
                }
                Err(_) => {}
            }
        }
        if policy == ConflictPolicy::Skip {
            let left = framed_remove_file(stream, read_buf, remote_temp_path).await.err();
            item.error = Some(upload_skipped_note(&item.remote_path) + &left.map_or(String::new(), |why| format!(" {remote_temp_path} could not be removed: {why}")));
            item.status = "skipped".into();
            return Ok(());
        }
        item.remote_path = russh_resolve_available_remote_path(stream, &item.remote_path).await?;
    }
    Err(format!("SFTP Rename failed: no free name next to {}", item.remote_path))
}

pub async fn prepare_remote_upload_dirs_pipelined(
    pool: &Arc<crate::state::SessionPool>,
    target_parent_dirs: &[String],
) -> Result<(), String> {
    if target_parent_dirs.is_empty() {
        return Ok(());
    }
    let mut levels: std::collections::BTreeMap<usize, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    for raw_dir in target_parent_dirs {
        let norm = raw_dir.trim_end_matches('/');
        if norm.is_empty() || norm == "/" {
            continue;
        }
        let mut accum = String::with_capacity(norm.len());
        let mut depth = 0usize;
        for part in norm.split('/').filter(|s| !s.is_empty()) {
            accum.push('/');
            accum.push_str(part);
            depth += 1;
            levels.entry(depth).or_default().insert(accum.clone());
        }
    }

    let mut stream = crate::russh_client::russh_pool_open_sftp(pool)
        .await
        .map_err(|e| crate::russh_client::pool_error_text("Failed to open SFTP stream for MKDIR batch", &e))?;
    let mut ack_buf = Vec::with_capacity(512);
    let mut batch_buf = Vec::with_capacity(16384);

    for (_depth, dirs_at_level) in levels {
        let dir_vec: Vec<String> = dirs_at_level.into_iter().collect();
        for chunk in dir_vec.chunks(128) {
            batch_buf.clear();
            for dir_path in chunk {
                let req_id = crate::russh_client::next_req_id();
                let mut pkt = Vec::with_capacity(16 + dir_path.len());
                pkt.push(crate::sftp_pipeline::SSH_FXP_MKDIR);
                pkt.extend_from_slice(&req_id.to_be_bytes());
                crate::sftp_pipeline::encode_string(dir_path, &mut pkt);
                pkt.extend_from_slice(&0u32.to_be_bytes());
                let _ = crate::sftp_pipeline::write_sftp_packet_unflushed(&mut batch_buf, &pkt);
            }
            stream.write_all(&batch_buf).await.map_err(|e| e.to_string())?;
            stream.flush().await.map_err(|e| e.to_string())?;

            for _ in 0..chunk.len() {
                ack_buf.clear();
                let _ = crate::sftp_pipeline::read_sftp_frame_zero_copy(&mut stream, &mut ack_buf).await?;
            }
        }
    }
    Ok(())
}

pub(crate) fn prepare_remote_upload_dirs(
    state: &AppState,
    profile_id: &str,
    entries: &[UploadQueueEntry],
) -> Result<(), String> {
    if entries.is_empty() {
        return Ok(());
    }

    if crate::ssh::should_use_russh(state, profile_id) {
        let parents: Vec<String> = entries
            .iter()
            .filter_map(|e| remote_parent(&e.remote_path))
            .collect();
        if parents.is_empty() {
            return Ok(());
        }
        let pool = crate::ssh::ensure_session_pool(state, profile_id)?;
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            return tokio::task::block_in_place(|| {
                rt.block_on(prepare_remote_upload_dirs_pipelined(&pool, &parents))
            });
        } else {
            return tokio::runtime::Runtime::new()
                .map_err(|e| e.to_string())?
                .block_on(prepare_remote_upload_dirs_pipelined(&pool, &parents));
        }
    }

    if entries.len() > 100 {
        if let Some(first) = entries.first() {
            if let Some(parent) = remote_parent(&first.remote_path) {
                let parts: Vec<&str> = parent.split('/').filter(|s| !s.is_empty()).collect();
                if !parts.is_empty() {
                    let top_parent = if parent.starts_with('/') {
                        format!("/{}", parts[0])
                    } else {
                        parts[0].to_string()
                    };
                    ssh::with_transfer_sftp(state, profile_id, |sftp| {
                        let _ = ssh::create_remote_parent_dirs(sftp, &top_parent);
                        Ok(())
                    })?;
                }
            }
        }
        return Ok(());
    }

    let mut parents = BTreeSet::new();
    for entry in entries {
        if let Some(parent) = remote_parent(&entry.remote_path) {
            parents.insert(parent);
        }
    }

    if parents.is_empty() {
        return Ok(());
    }

    let mut ordered = parents.into_iter().collect::<Vec<_>>();
    ordered.sort_by_key(|path| remote_depth(path));

    ssh::with_transfer_sftp(state, profile_id, |sftp| {
        for parent in &ordered {
            ssh::create_remote_parent_dirs(sftp, parent)?;
        }
        Ok(())
    })
}

pub fn cleanup_upload_temp(remote_temp: &str, profile_id: &str, state: &AppState) {
    if crate::ssh::should_use_russh(state, profile_id) {
        let temp = remote_temp.to_string();
        let removed = crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, |mut stream| async move {
            let removed = tokio::time::timeout(Duration::from_secs(15), crate::russh_client::russh_remote_remove_file(&mut stream, &temp)).await;
            if removed.is_err() {
                stream.discard();
            }
            removed.unwrap_or(Ok(())) // it does not answer: nor would it on another connection
        });
        // Asked and answered (code 2: no such file): no second login over the other engine.
        if removed.as_ref().map_or_else(|err| err.contains("(code 2)"), |_| true) {
            return;
        }
    }
    let _ = ssh::with_transfer_sftp(state, profile_id, |sftp| {
        let _ = sftp.unlink(Path::new(remote_temp));
        Ok(())
    });
}

/// Why the server refused to write, when its disk is full: SFTP itself only says "failure".
fn server_disk_full(state: &AppState, profile_id: &str, remote_temp: &str, size: u64) -> Option<String> {
    let temp = remote_temp.to_string();
    let (free, sent) = crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, |mut stream| async move {
        let free = crate::russh_client::russh_remote_free_bytes(&mut stream, &temp).await?;
        Ok((free, crate::russh_client::russh_remote_stat(&mut stream, &temp).await?.size))
    })
    .ok()?;
    let mb = |bytes: u64| bytes as f64 / 1e6;
    (free.saturating_add(sent) < size).then(|| {
        format!("Not enough space on the server: {:.1} MB free, {:.1} MB needed.", mb(free.saturating_add(sent)), mb(size))
    })
}

/// The slowest remote hashing an upload's SHA-256 check allows for (a busy HDD or a small ARM board is well above).
const REMOTE_HASH_FLOOR_BYTES_PER_SEC: u64 = 4 * 1024 * 1024;

/// The upload's SHA-256 check of the remote temp (`verify_remote_digest`), its exec bounded by `statusTimeoutSecs`
/// (+ the engines' margin) plus the time to hash `size` bytes at the floor rate: a server that never answers ends as
/// "SHA-256 unverified" instead of hanging the upload after its last byte.
fn verify_upload_digest(state: &AppState, profile_id: &str, remote_temp_path: &str, local_digest: &str, size: u64) -> Result<Option<String>, String> {
    verify_remote_digest_within(state, profile_id, remote_temp_path, local_digest, "upload", hash_wait(state, profile_id, size))
}

pub(crate) fn hash_wait(state: &AppState, profile_id: &str, size: u64) -> Duration {
    super::stall_watchdog::engine_give_up(state, profile_id) + Duration::from_secs(size / REMOTE_HASH_FLOOR_BYTES_PER_SEC)
}

/// Hash the finished remote temp file before it replaces the destination. A mismatch removes
/// the temp and range state and leaves the destination untouched; "unverified" is recorded on the item.
fn verify_upload_temp(
    state: &AppState,
    item: &mut TransferListItem,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    local_path: &str,
    remote_temp_path: &str,
) -> Result<(), String> {
    if !integrity_verify_enabled(transfer_settings) {
        return Ok(());
    }
    let local_digest = hash_local_file_sha256(local_path)?;
    let size = fs::metadata(local_path).map_err(|e| e.to_string())?.len();
    match verify_upload_digest(state, profile_id, remote_temp_path, &local_digest, size) {
        Ok(Some(warning)) => item.error = Some(warning),
        Ok(None) => {}
        Err(e) => {
            cleanup_upload_temp(remote_temp_path, profile_id, state);
            cleanup_range_state(state, &item.id);
            return Err(e);
        }
    }
    Ok(())
}

pub fn select_upload_engine(
    settings: &crate::models::TransferSettings,
    file_size: u64,
    item: &mut TransferListItem,
) -> super::download::EngineChoice {
    if item.transport_mode.as_deref() == Some("single") || item.stream_count == Some(1) {
        return super::download::EngineChoice::SingleStreamPipelined;
    }
    if !settings.enable_experimental_multistream.unwrap_or(false) {
        item.transport_mode = Some("single".into());
        item.stream_count = Some(1);
        return super::download::EngineChoice::SingleStreamPipelined;
    }
    let segment_size = range_segment_size_for_settings(settings);
    let stream_count = range_parallel_stream_count(settings, file_size, segment_size);
    if stream_count < 2 {
        item.transport_mode = Some("single".into());
        item.stream_count = Some(1);
        super::download::EngineChoice::SingleStreamPipelined
    } else {
        item.transport_mode = Some("parallel".into());
        item.stream_count = Some(stream_count as i64);
        super::download::EngineChoice::ExperimentalMultiStream {
            stream_count,
            segment_size,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_parallel_upload_transfer(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    local_path: &str,
    remote_temp_path: &str,
    total_size: u64,
) -> Result<bool, String> {
    let (stream_count, segment_size) = match select_upload_engine(transfer_settings, total_size, item) {
        super::download::EngineChoice::SingleStreamPipelined => return Ok(false),
        super::download::EngineChoice::ExperimentalMultiStream { stream_count, segment_size } => (stream_count, segment_size),
    };
    // MCP items skip range-parallel (each worker opens the source by name): single-stream re-checks them.
    if super::mcp_guard::for_transfer(state, &item.id)?.is_some() {
        item.transport_mode = Some("single".into());
        item.stream_count = Some(1);
        return Ok(false);
    }

    if let Some(parent) = remote_parent(&item.remote_path) {
        ssh::with_transfer_sftp(state.as_ref(), profile_id, |sftp| {
            ssh::create_remote_parent_dirs(sftp, &parent)
        })?;
    }

    let local_mtime = fs::metadata(local_path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());

    let mut manifest = load_or_init_range_state(
        state.as_ref(),
        &item.id,
        "up",
        local_path,
        remote_temp_path,
        &item.remote_path,
        total_size,
        segment_size,
        local_mtime,
    )?;
    let state_path = range_state_path(state.as_ref(), &item.id);

    ssh::with_transfer_sftp(state.as_ref(), profile_id, |sftp| {
        let existing_size = sftp
            .stat(Path::new(remote_temp_path))
            .ok()
            .and_then(|stat| stat.size);
        let needs_reset = existing_size != Some(total_size);
        let mut remote_file = open_remote_temp(sftp, remote_temp_path, &item.remote_path, needs_reset)?;
        if total_size > 0 && needs_reset {
            remote_file
                .seek(SeekFrom::Start(total_size - 1))
                .map_err(|e| e.to_string())?;
            remote_file.write_all(&[0]).map_err(|e| e.to_string())?;
            let _ = remote_file.flush();
            let _ = remote_file.fsync();
            manifest.completed_segments.fill(false);
            manifest.updated_at = now_ms();
            save_range_state(&state_path, &manifest)?;
        }
        Ok(())
    })?;

    let durable_done = completed_range_bytes(&manifest);
    item.size = total_size;
    item.done = durable_done.min(total_size);
    item.status = "running".into();
    item.resume_capable = true;
    set_transfer_telemetry(
        item,
        "sftp_range_parallel",
        stream_count,
        request_chunk_size_for_settings(transfer_settings),
        "large_file",
    );
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(
        &state.db_path,
        profile_id,
        item,
        None,
        Some(remote_temp_path),
    );
    emit_transfer(observer.as_ref(), "transfer:state", item);

    let pending_segments = pending_range_segments(&manifest);
    if pending_segments.is_empty() {
        verify_upload_temp(state.as_ref(), item, profile_id, transfer_settings, local_path, remote_temp_path)?;
        ssh::with_transfer_sftp(state.as_ref(), profile_id, |sftp| {
            finalize_upload(sftp, state, item, remote_temp_path, total_size, Some(local_path))
        })?;
        cleanup_range_state(state.as_ref(), &item.id);
        item.done = total_size;
        item.speed = 0;
        if item.status != "skipped" {
            item.status = "completed".into();
        }
        item.updated_at = now_ms();
        let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
        emit_transfer(observer.as_ref(), "transfer:completed", item);
        return Ok(true);
    }

    let request_size = request_chunk_size_for_settings(transfer_settings);
    let (upload_limit_kbps, _) = transfer_limits_for_settings(transfer_settings);
    let shared_window = Arc::clone(&state.global_upload_limiter);
    let work_queue = Arc::new(Mutex::new(pending_segments));
    let manifest = Arc::new(Mutex::new(manifest));
    let progress = Arc::new(AtomicU64::new(durable_done));
    let active_workers = Arc::new(AtomicUsize::new(stream_count));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_reason = Arc::new(Mutex::new(None::<ParallelTransferStop>));
    let mut handles = Vec::new();

    for _ in 0..stream_count {
        let state_for_worker = Arc::clone(state);
        let profile_id = profile_id.to_string();
        let local_path = local_path.to_string();
        let remote_temp_path = remote_temp_path.to_string();
        let transfer_id = item.id.clone();
        let work_queue = Arc::clone(&work_queue);
        let manifest = Arc::clone(&manifest);
        let progress = Arc::clone(&progress);
        let active_workers = Arc::clone(&active_workers);
        let stop_flag = Arc::clone(&stop_flag);
        let stop_reason = Arc::clone(&stop_reason);
        let shared_window = Arc::clone(&shared_window);
        let state_path = state_path.clone();

        handles.push(thread::spawn(move || {
            // Sessions this worker opens belong to the transfer for the stall watchdog.
            let _bound = super::stall_watchdog::bind_thread(&transfer_id);
            loop {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }

                let segment_index = {
                    let mut q = match work_queue.lock() {
                        Ok(g) => g,
                        Err(_) => break,
                    };
                    if q.is_empty() {
                        break;
                    }
                    q.remove(0)
                };

                let (segment_start, segment_end) =
                    range_segment_bounds(segment_index, segment_size, total_size);

                let mut segment_success = false;
                let mut last_err = String::new();

                for attempt in 0..3 {
                    if stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    if attempt > 0 {
                        thread::sleep(Duration::from_millis(150 * (1 << attempt)));
                    }

                    let transfer_result = ssh::with_transfer_sftp(state_for_worker.as_ref(), &profile_id, |sftp| {
                        let mut local_file = fs::File::open(&local_path).map_err(|e| e.to_string())?;
                        local_file
                            .seek(SeekFrom::Start(segment_start))
                            .map_err(|e| e.to_string())?;

                        let mut remote_file = sftp
                            .open_mode(
                                Path::new(&remote_temp_path),
                                // Never made here: it would have holes where the finished parts were.
                                OpenFlags::WRITE,
                                0o644,
                                OpenType::File,
                            )
                            .map_err(|e| e.to_string())?;
                        remote_file
                            .seek(SeekFrom::Start(segment_start))
                            .map_err(|e| e.to_string())?;

                        let mut remaining = segment_end.saturating_sub(segment_start);
                        let mut buffer = vec![0_u8; request_size];

                        while remaining > 0 {
                            if stop_flag.load(Ordering::SeqCst) {
                                return Ok(false);
                            }

                            if let Some((paused, cancelled)) =
                                should_pause_or_cancel(state_for_worker.as_ref(), &transfer_id)
                            {
                                if cancelled {
                                    set_parallel_stop(
                                        &stop_reason,
                                        &stop_flag,
                                        ParallelTransferStop::Cancelled,
                                    );
                                    return Ok(false);
                                }
                                if paused {
                                    set_parallel_stop(
                                        &stop_reason,
                                        &stop_flag,
                                        ParallelTransferStop::Paused,
                                    );
                                    return Ok(false);
                                }
                            }

                            let next_read = buffer.len().min(remaining as usize);
                            let read = local_file
                                .read(&mut buffer[..next_read])
                                .map_err(|e| e.to_string())?;
                            if read == 0 {
                                return Err(SOURCE_SHORTER.into());
                            }

                            sftp_write_all(&mut remote_file, &buffer[..read]).map_err(|e| e.to_string())?;
                            progress.fetch_add(read as u64, Ordering::Relaxed);
                            apply_shared_bandwidth_limit(
                                upload_limit_kbps,
                                &shared_window,
                                read,
                            );
                            remaining = remaining.saturating_sub(read as u64);
                        }

                        remote_file.flush().map_err(|e| e.to_string())?;
                        let _ = remote_file.fsync();
                        Ok(true)
                    });

                    match transfer_result {
                        Ok(true) => {
                            segment_success = true;
                            break;
                        }
                        Ok(false) => {
                            break;
                        }
                        Err(err) if err == SOURCE_SHORTER => {
                            set_parallel_stop(&stop_reason, &stop_flag, ParallelTransferStop::Error(err));
                            break;
                        }
                        Err(err) => {
                            if is_session_capacity_error(&err) {
                                if let Ok(mut q) = work_queue.lock() {
                                    q.push(segment_index);
                                }
                                active_workers.fetch_sub(1, Ordering::SeqCst);
                                return;
                            }
                            last_err = err;
                        }
                    }
                }

                if segment_success {
                    if let Ok(mut manifest_guard) = manifest.lock() {
                        manifest_guard.completed_segments[segment_index] = true;
                        manifest_guard.updated_at = now_ms();
                        let _ = save_range_state(&state_path, &manifest_guard);
                    }
                } else if !stop_flag.load(Ordering::SeqCst) {
                    set_parallel_stop(
                        &stop_reason,
                        &stop_flag,
                        ParallelTransferStop::Error(format!(
                            "Upload range segment {segment_index} failed after 3 attempts: {last_err}"
                        )),
                    );
                    break;
                }
            }

            active_workers.fetch_sub(1, Ordering::SeqCst);
        }));
    }

    let mut speed = Speed::from(item.done);
    let mut last_persist_at = Instant::now();
    let mut last_emit_done = item.done;
    let mut last_emit_at = progress_clock_start();

    while active_workers.load(Ordering::SeqCst) > 0 {
        let current_done = progress.load(Ordering::Relaxed).min(total_size);
        item.done = current_done;

        item.speed = speed.now(item.done);

        if should_emit_progress(last_emit_at, last_emit_done, item.done, total_size) {
            if should_persist_progress(last_persist_at, item.done, total_size) {
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    profile_id,
                    item,
                    None,
                    Some(remote_temp_path),
                );
                last_persist_at = Instant::now();
            }
            emit_transfer(observer.as_ref(), "transfer:progress", item);
            last_emit_done = item.done;
            last_emit_at = Instant::now();
        }

        if stop_flag.load(Ordering::SeqCst) {
            break;
        }

        thread::sleep(Duration::from_millis(120));
    }

    for handle in handles {
        if handle.join().is_err() {
            set_parallel_stop(
                &stop_reason,
                &stop_flag,
                ParallelTransferStop::Error("Parallel upload worker panicked".into()),
            );
        }
    }

    if let Some(reason) = stop_reason.lock().ok().and_then(|guard| guard.clone()) {
        let durable_done = manifest
            .lock()
            .ok()
            .map(|guard| completed_range_bytes(&guard))
            .unwrap_or(0);
        item.done = durable_done.min(total_size);
        item.speed = 0;
        item.updated_at = now_ms();

        match reason {
            ParallelTransferStop::Paused => {
                item.status = "paused".into();
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    profile_id,
                    item,
                    None,
                    Some(remote_temp_path),
                );
                emit_transfer(observer.as_ref(), "transfer:state", item);
                return Ok(true);
            }
            ParallelTransferStop::Cancelled => {
                cleanup_upload_temp(remote_temp_path, profile_id, state.as_ref());
                cleanup_range_state(state.as_ref(), &item.id);
                item.status = "cancelled".into();
                let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
                emit_transfer(observer.as_ref(), "transfer:state", item);
                return Ok(true);
            }
            ParallelTransferStop::Error(err) => {
                if err == SOURCE_SHORTER || err.starts_with("__PERMANENT__:") {
                    return Err(err);
                }
                cleanup_upload_temp(remote_temp_path, profile_id, state.as_ref());
                cleanup_range_state(state.as_ref(), &item.id);
                return Ok(false);
            }
        }
    }

    // Every worker may have ended because the server gave it no channel, with segments left: those parts of the
    // full-size temp are zeros. One stream sends the file instead.
    if !manifest.lock().is_ok_and(|guard| all_segments_done(&guard)) {
        cleanup_upload_temp(remote_temp_path, profile_id, state.as_ref());
        cleanup_range_state(state.as_ref(), &item.id);
        return Ok(false);
    }

    verify_upload_temp(state.as_ref(), item, profile_id, transfer_settings, local_path, remote_temp_path)?;
    ssh::with_transfer_sftp(state.as_ref(), profile_id, |sftp| {
        finalize_upload(sftp, state, item, remote_temp_path, total_size, Some(local_path))
    })?;
    cleanup_range_state(state.as_ref(), &item.id);
    item.done = total_size;
    item.speed = 0;
    if item.status != "skipped" {
        item.status = "completed".into();
    }
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:completed", item);
    Ok(true)
}

/// Checks the unpacked folder against `expected` (files, folders below it, bytes) and moves it to `dst`. An existing folder
/// is merged into: a file that is replaced keeps its permissions. `keep`: a file that is there already stays, and exit
/// code 45 says how many did. The umask gives new folders the permissions of a single upload (0755).
fn tar_finalize_command(src: &str, dst: &str, stage: &str, parent: &str, expected: (u64, u64, u64), keep: bool) -> String {
    let (keep_file, keep_count) = if keep {
        (
            r#"if [ -e "$0/$f" ] || [ -L "$0/$f" ]; then echo >> "$STAGE/.firesend-kept"; continue; fi; "#,
            r#"; if [ -s "$STAGE/.firesend-kept" ]; then echo "FIRESEND_KEPT:$(wc -l < "$STAGE/.firesend-kept")" >&2; exit 45; fi"#,
        )
    } else {
        ("", "")
    };
    format!(
        "set -e; umask g-w,o-w; SRC={src}; DST={dst}; export STAGE={stage}; trap 'cd /; rm -rf -- \"$STAGE\"' EXIT; \
         ACTUAL=$(LC_ALL=C find \"$SRC\" -printf '%y %s\\n' 2>/dev/null | awk 'BEGIN{{f=0;d=0;b=0}} $1==\"f\"{{f++;b+=$2}} $1==\"d\"{{d++}} END{{print f\":\"(d>0?d-1:0)\":\"b}}'); \
         if [ -n \"$ACTUAL\" ] && [ \"$ACTUAL\" != \"{exp_f}:{exp_d}:{exp_b}\" ]; then echo \"VERIFY_MISMATCH:$ACTUAL\" >&2; exit 42; fi; \
         mkdir -p -- {parent}; \
         if [ -e \"$DST\" ]; then \
         if [ ! -d \"$DST\" ]; then echo 'FIRESEND_TARGET_NOT_FOLDER' >&2; exit 43; fi; \
         cd -- \"$SRC\"; \
         find . -type d -exec sh -c 'for d; do mkdir -p -- \"$0/$d\" || exit 1; done' \"$DST\" {{}} +; \
         find . ! -type d -exec sh -c 'for f; do if [ -d \"$0/$f\" ] && [ ! -L \"$0/$f\" ]; then echo \"FIRESEND_TYPE_CONFLICT:$f\" >&2; exit 44; fi; {keep_file}\
         if [ -f \"$0/$f\" ] && [ ! -L \"$f\" ] && m=$(stat -c %a -- \"$0/$f\" 2>/dev/null || stat -f %Lp -- \"$0/$f\" 2>/dev/null); then chmod \"${{m#${{m%???}}}}\" \"$f\" 2>/dev/null || :; fi; mv -f -- \"$f\" \"$0/$f\" || exit 1; done' \"$DST\" {{}} +; \
         else mv -- \"$SRC\" \"$DST\"; fi{keep_count}",
        src = shell_quote_posix(src),
        exp_f = expected.0,
        exp_d = expected.1,
        exp_b = expected.2,
        stage = shell_quote_posix(stage),
        parent = shell_quote_posix(parent),
        dst = shell_quote_posix(dst),
    )
}

/// Starts the error of a folder upload that cannot go as one tar stream: the caller sends it file by file, so one
/// entry costs only itself.
const FILE_BY_FILE: &str = "__FILE_BY_FILE__:";

/// The size of a folder that tar can send as it is. A link would arrive as a link to a path of this PC, and what
/// cannot be read would end the whole stream.
pub(crate) fn plain_tree_stats(root: &Path) -> Result<super::TreeStats, String> {
    if fs::symlink_metadata(root).map_err(|e| e.to_string())?.file_type().is_symlink() {
        return Err(format!("{} is a link", root.display()));
    }
    let mut stats = super::TreeStats::default();
    for entry in walkdir::WalkDir::new(root) {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_type().is_dir() {
            stats.dir_count += 1;
        } else if entry.file_type().is_file() {
            let size = entry.metadata().map_err(|e| e.to_string())?.len();
            stats.file_count += 1;
            stats.total_bytes += size;
            let below = entry.path().strip_prefix(root).map_err(|e| e.to_string())?.to_string_lossy();
            stats.names = stats.names.wrapping_add(name_and_size(&if cfg!(windows) { below.replace('\\', "/") } else { below.into_owned() }, size));
        } else {
            return Err(format!("{} is a link or no file", entry.path().display()));
        }
    }
    Ok(stats)
}

/// Adds up to the same number for the same files, in whatever order they come.
pub(crate) fn name_and_size(below: &str, size: u64) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    (below, size).hash(&mut hasher);
    hasher.finish()
}

const FOLDER_CHANGED: &str = "__PERMANENT__:Files in this folder changed after the comparison, so nothing was sent. Compare again to send them.";

pub(crate) fn run_tar_stream_upload_transfer(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    local_path: &str,
) -> Result<bool, String> {
    if item.batch_kind.as_deref() != Some("folder_upload_tar") {
        return Ok(false);
    }
    if super::mcp_guard::for_transfer(state, &item.id)?.is_some() {
        return Err(super::mcp_guard::TAR_STREAM_REFUSED.into());
    }

    // A sync sends what the user has seen in the comparison, nothing that came into the folder since: also not file by file.
    let compared = item.session_label.as_deref().and_then(|label| label.strip_prefix(super::queue::SYNC_FOLDER)).map(str::to_string);
    let source_root = PathBuf::from(local_path);
    if compared.is_some() && !fs::symlink_metadata(&source_root).is_ok_and(|meta| meta.is_dir()) {
        return Err(FOLDER_CHANGED.into());
    }
    if !source_root.is_dir() {
        return Ok(false);
    }
    let root_name = source_root
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| "Unable to determine batch upload root name".to_string())?
        .to_string();
    let source_parent = source_root
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let source_stats = plain_tree_stats(&source_root)
        .map_err(|err| if compared.is_some() { FOLDER_CHANGED.to_string() } else { format!("{FILE_BY_FILE}{err}") })?;
    if compared.as_ref().is_some_and(|files| *files != source_stats.label() || item.size != source_stats.total_bytes) {
        return Err(FOLDER_CHANGED.into());
    }
    let request_size = request_chunk_size_for_settings(transfer_settings);
    let (upload_limit_kbps, _) = transfer_limits_for_settings(transfer_settings);
    let remote_parent_dir = remote_parent(&item.remote_path).unwrap_or_else(|| "/".into());
    let remote_stage_root = format!("{}.firesend-tar-stage-{}", item.remote_path, item.id);
    let extracted_root = remote_join(&remote_stage_root, &root_name);
    // "-o": as root, tar would keep the owner in the archive. Windows writes every file into it as 0666; a single upload
    // arrives as 0644.
    let close_modes = if cfg!(windows) { format!("; chmod -R go-w -- {}", shell_quote_posix(&remote_stage_root)) } else { String::new() };
    let extract_command = format!(
        "set -e; if command -v tar >/dev/null 2>&1; then TAR_BIN=tar; elif command -v bsdtar >/dev/null 2>&1; then TAR_BIN=bsdtar; else echo 'tar is not installed on the server.' >&2; exit 127; fi; mkdir -p -- {parent}; rm -rf -- {stage}; mkdir -p -- {stage}; \"$TAR_BIN\" -xof - -C {stage}{close_modes}",
        parent = shell_quote_posix(&remote_parent_dir),
        stage = shell_quote_posix(&remote_stage_root),
    );

    let (profile, session) = ssh::open_fresh_session_for_profile(&state.db_path, profile_id)?;
    if !profile.allow_remote_exec {
        return Err(format!("{FILE_BY_FILE}remote commands are off for this connection"));
    }
    let mut channel = session.channel_session().map_err(|e| e.to_string())?;
    channel.exec(&extract_command).map_err(|e| e.to_string())?;
    // The sign-in took its time, and tar takes what is in the folder now.
    if compared.is_some() && plain_tree_stats(&source_root).ok() != Some(source_stats) {
        return Err(FOLDER_CHANGED.into());
    }

    let mut child = hide_process_window(Command::new("tar"))
        .args([
            "-cf",
            "-",
            "-C",
            &source_parent.to_string_lossy(),
            &root_name,
        ])
        .stdout(Stdio::piped())
        // Not read: after any complaint the folder goes file by file, which names the entry itself.
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to start local tar for batch upload: {e}"))?;
    let mut tar_stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Local tar stdout pipe was unavailable".to_string())?;

    item.size = source_stats.total_bytes;
    item.done = 0;
    item.speed = 0;
    item.status = "running".into();
    item.resume_capable = false;
    item.error = None;
    set_transfer_telemetry(item, "ssh_tar_stream", 1, request_size, "metadata_batch");
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:state", item);

    let mut buffer = vec![0_u8; request_size];
    let mut streamed_bytes = 0_u64;
    let mut speed = Speed::from(0_u64);
    let mut last_persist_at = Instant::now();
    let mut last_emit_done = 0_u64;
    let mut last_emit_at = progress_clock_start();
    let mut send_error = None;

    loop {
        // Some((false, false)) is every running transfer: stop only for a real pause or cancel (round 16 F2).
        if let Some((paused, cancelled)) =
            should_pause_or_cancel(state.as_ref(), &item.id).filter(|(paused, cancelled)| *paused || *cancelled)
        {
            let _ = child.kill();
            let _ = child.wait();
            let _ = channel.close();
            let _ = channel.wait_close();
            cleanup_remote_dir_via_exec(state.as_ref(), profile_id, &remote_stage_root);
            item.done = 0;
            item.speed = 0;
            item.updated_at = now_ms();
            if cancelled {
                item.status = "cancelled".into();
                let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
                emit_transfer(observer.as_ref(), "transfer:state", item);
            } else if paused {
                item.status = "paused".into();
                item.error = Some("SSH tar-stream batch upload will restart from the beginning when resumed.".into());
                let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
                emit_transfer(observer.as_ref(), "transfer:state", item);
            }
            return Ok(true);
        }

        let read = tar_stdout.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        if let Err(err) = channel.write_all(&buffer[..read]) {
            // The tar on the server ended early (its exit code says so below), or the connection is gone.
            send_error = Some(err.to_string());
            break;
        }
        streamed_bytes = streamed_bytes.saturating_add(read as u64);
        item.done = streamed_bytes.min(item.size);
        apply_shared_bandwidth_limit(upload_limit_kbps, &state.global_upload_limiter, read);

        item.speed = speed.now(item.done);

        if should_emit_progress(last_emit_at, last_emit_done, item.done, item.size.max(1)) {
            if should_persist_progress(last_persist_at, item.done, item.size.max(1)) {
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
                last_persist_at = Instant::now();
            }
            emit_transfer(observer.as_ref(), "transfer:progress", item);
            last_emit_done = item.done;
            last_emit_at = Instant::now();
        }
    }

    drop(tar_stdout);
    let child_status = child.wait().map_err(|e| e.to_string())?;
    let _ = channel.send_eof();
    let mut remote_stderr = String::new();
    let _ = channel.stderr().read_to_string(&mut remote_stderr);
    let _ = channel.wait_close();
    let remote_exit_code = channel.exit_status().unwrap_or(-1);

    let refused = if remote_exit_code > 0 {
        Some(format!("tar on the server ended with {remote_exit_code}: {}", remote_stderr.trim()))
    } else if let Some(err) = send_error.or_else(|| (remote_exit_code < 0).then(|| "The connection ended before the server confirmed the upload".into())) {
        cleanup_remote_dir_via_exec(state.as_ref(), profile_id, &remote_stage_root);
        return Err(err);
    } else if !child_status.success() {
        Some("a file cannot be read".into())
    } else if plain_tree_stats(&source_root).ok() != Some(source_stats) {
        Some("the folder changed meanwhile".into())
    } else if !super::queue::remote_stats(state, profile_id, crate::sftp_pipeline::SSH_FXP_LSTAT, vec![extracted_root.clone()])
        .is_ok_and(|replies| replies[0].is_ok())
    {
        // A NAS can show SFTP other folders than its commands see: the files would end up somewhere else.
        Some("commands and SFTP see different folders on this server".into())
    } else {
        None
    };
    if let Some(why) = refused {
        cleanup_remote_dir_via_exec(state.as_ref(), profile_id, &remote_stage_root);
        if compared.is_some() && plain_tree_stats(&source_root).ok() != Some(source_stats) {
            return Err(FOLDER_CHANGED.into());
        }
        return Err(format!("{FILE_BY_FILE}{why}"));
    }

    // Before anything is replaced: the setting promises a check of every file, and a folder sent as one archive had none.
    if integrity_verify_enabled(transfer_settings) {
        let wait = hash_wait(state, profile_id, source_stats.total_bytes);
        match verify_remote_tree(state, profile_id, &source_root, &extracted_root, wait) {
            Ok(warning) => item.error = warning,
            Err(err) => {
                cleanup_remote_dir_via_exec(state.as_ref(), profile_id, &remote_stage_root);
                // Anything but a damaged file is a local file that cannot be read.
                return Err(if err.starts_with("__PERMANENT__:") { err } else { format!("{FILE_BY_FILE}{err}") });
            }
        }
    }

    // An existing target folder is merged into, like the per-file upload: files of the same name are replaced
    // (rename on the server), everything else in the target stays. The stage is removed on every exit.
    // dir_count includes the root; the command counts subfolders only.
    let keep = queued_upload_policy(state, &item.id)? == Some(ConflictPolicy::Skip);
    let expected = (source_stats.file_count, source_stats.dir_count.saturating_sub(1), source_stats.total_bytes);
    let finalize_and_verify_command =
        tar_finalize_command(&extracted_root, &item.remote_path, &remote_stage_root, &remote_parent_dir, expected, keep);
    let (of, id) = (Arc::clone(state), item.id.clone());
    let wanted = move || super::lifecycle::still_wanted(&of, &id);
    let merged = remote_exec_if(state.as_ref(), profile_id, &finalize_and_verify_command, wanted.clone());
    if let (Err(_), Err(stopped)) = (&merged, wanted()) {
        cleanup_remote_dir_via_exec(state.as_ref(), profile_id, &remote_stage_root);
        item.done = 0;
        return Err(stopped);
    }
    merged.or_else(|err| {
        if let Some(kept) = err.split("FIRESEND_KEPT:").nth(1) {
            let kept = kept.trim();
            item.error = Some(format!("{kept} file(s) that were on the server by then were kept (upload conflict policy: skip)"));
            return Ok(());
        }
        Err(if err.contains("FIRESEND_TARGET_NOT_FOLDER") {
            format!("__PERMANENT__:The upload target {} exists and is not a folder.", item.remote_path)
        } else if let Some(name) = err.split("FIRESEND_TYPE_CONFLICT:").nth(1) {
            format!("__PERMANENT__:{} is a folder on the server but a file in the upload; nothing was replaced for it.", name.trim())
        } else {
            err
        })
    })?;

    item.done = item.size;
    item.speed = 0;
    item.status = "completed".into();
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:completed", item);
    Ok(true)
}


/// A-1: Single-file exec-stream download via `cat`.
///
/// Streams the remote file over an SSH exec channel, bypassing the sequential
/// SFTP SSH_FXP_READ RTT loop. A dedicated disk-writer thread drains a bounded
/// mpsc channel so network reads are decoupled from disk commit timing (AV
/// scanning, HDD seeks, OneDrive placeholder materialisation).
///
async fn framed_remove_file<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    read_buf: &mut Vec<u8>,
    path: &str,
) -> Result<(), String> {
    framed_remove_file_as(crate::russh_client::next_req_id(), stream, read_buf, path).await
}

/// `framed_remove_file` while answers to other requests may still come: `req_id` must be none of theirs.
async fn framed_remove_file_as<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    req_id: u32,
    stream: &mut S,
    read_buf: &mut Vec<u8>,
    path: &str,
) -> Result<(), String> {
    let mut payload = Vec::new();
    payload.push(sftp_pipeline::SSH_FXP_REMOVE);
    payload.extend_from_slice(&req_id.to_be_bytes());
    sftp_pipeline::encode_string(path, &mut payload);
    sftp_pipeline::write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    // Answers to blocks sent before may come first; leaving at one of those could end the line before this is sent.
    loop {
        read_buf.clear();
        let (kind, id) = sftp_pipeline::read_sftp_frame_zero_copy(stream, read_buf).await?;
        if id == req_id {
            return match status_code(kind, read_buf) {
                Some(sftp_pipeline::SSH_FX_OK | sftp_pipeline::SSH_FX_NO_SUCH_FILE) => Ok(()),
                code => Err(format!("SFTP Remove failed (code {})", code.unwrap_or(sftp_pipeline::SSH_FX_FAILURE))),
            };
        }
    }
}

/// The code of an answer read with `read_sftp_frame_zero_copy`; `None`: it is no status.
fn status_code(kind: u8, frame: &[u8]) -> Option<u32> {
    (kind == sftp_pipeline::SSH_FXP_STATUS).then(|| frame.get(9..13).map_or(sftp_pipeline::SSH_FX_FAILURE, |code| u32::from_be_bytes(code.try_into().unwrap())))
}

const SSH_FXP_EXTENDED: u8 = 200;

/// Sends one request that answers with SSH_FXP_STATUS; Ok(Err((code, message))) is a server refusal.
pub(crate) async fn framed_status_request<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    read_buf: &mut Vec<u8>,
    build: impl FnOnce(u32, &mut Vec<u8>),
) -> Result<Result<(), (u32, String)>, String> {
    let req_id = crate::russh_client::next_req_id();
    let mut payload = Vec::new();
    build(req_id, &mut payload);
    sftp_pipeline::write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    read_buf.clear();
    let (msg_type, resp_id) = sftp_pipeline::read_sftp_frame_zero_copy(stream, read_buf).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on rename: expected {req_id}, got {resp_id}"));
    }
    if msg_type != sftp_pipeline::SSH_FXP_STATUS {
        return Err(format!("Unexpected response to rename: {msg_type}"));
    }
    let code = if read_buf.len() >= 13 {
        u32::from_be_bytes(read_buf[9..13].try_into().unwrap_or([0, 0, 0, 1]))
    } else {
        1
    };
    if code == sftp_pipeline::SSH_FX_OK {
        return Ok(Ok(()));
    }
    let mo = 13usize;
    let mut msg = format!("Rename error {code}");
    if mo + 4 <= read_buf.len() {
        let slen = u32::from_be_bytes(read_buf[mo..mo + 4].try_into().unwrap_or([0; 4])) as usize;
        if mo + 4 + slen <= read_buf.len() {
            msg = String::from_utf8_lossy(&read_buf[mo + 4..mo + 4 + slen]).to_string();
        }
    }
    Ok(Err((code, msg)))
}

pub(crate) async fn framed_rename_once<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    read_buf: &mut Vec<u8>,
    old_path: &str,
    new_path: &str,
) -> Result<Result<(), (u32, String)>, String> {
    framed_status_request(stream, read_buf, |req_id, payload| {
        payload.push(sftp_pipeline::SSH_FXP_RENAME);
        payload.extend_from_slice(&req_id.to_be_bytes());
        sftp_pipeline::encode_string(old_path, payload);
        sftp_pipeline::encode_string(new_path, payload);
    })
    .await
}

/// Moves the uploaded temp onto `new_path` without ever deleting the existing file first:
/// posix-rename@openssh.com replaces atomically; otherwise the old file is moved aside, the temp
/// renamed into place, and the old file restored if that rename fails.
pub(crate) async fn framed_rename_direct<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    read_buf: &mut Vec<u8>,
    old_path: &str,
    new_path: &str,
) -> Result<(), String> {
    // Servers without the extension answer SSH_FX_OP_UNSUPPORTED; fall through to plain rename.
    let posix = framed_status_request(stream, read_buf, |req_id, payload| {
        payload.push(SSH_FXP_EXTENDED);
        payload.extend_from_slice(&req_id.to_be_bytes());
        sftp_pipeline::encode_string("posix-rename@openssh.com", payload);
        sftp_pipeline::encode_string(old_path, payload);
        sftp_pipeline::encode_string(new_path, payload);
    })
    .await?;
    if posix.is_ok() {
        return Ok(());
    }

    let backup = remote_backup_path(old_path, new_path);
    let mut last = (1u32, String::new());
    for attempt in 0..5 {
        match framed_rename_once(stream, read_buf, old_path, new_path).await? {
            Ok(()) => return Ok(()),
            Err(refused) => last = refused,
        }
        // A folder is never moved aside (the temp would take its place): refused, as the ssh2 finalize does.
        if attempt == 0 && framed_is_folder(stream, read_buf, new_path).await? {
            return Err(folder_target_error(new_path));
        }
        // The target exists: move it aside rather than deleting it.
        if framed_rename_once(stream, read_buf, new_path, &backup).await?.is_ok() {
            match framed_rename_once(stream, read_buf, old_path, new_path).await? {
                Ok(()) => {
                    let _ = framed_remove_file(stream, read_buf, &backup).await;
                    return Ok(());
                }
                Err(refused) => {
                    let _ = framed_rename_once(stream, read_buf, &backup, new_path).await;
                    last = refused;
                }
            }
        }

        let (code, msg) = &last;
        if (*code == 3 || *code == 4 || msg.contains("used by another process") || msg.contains("already exists") || msg.contains("Permission denied")) && attempt < 4 {
            tokio::time::sleep(Duration::from_millis(25 * (attempt as u64 + 1))).await;
            continue;
        }
        break;
    }
    Err(format!("SFTP Rename failed (code {}): {}", last.0, last.1))
}

pub(crate) const SOURCE_SHORTER: &str = "The file got shorter while it was being uploaded";

pub fn append_sftp_write_frame_zero_copy(
    batch_buf: &mut Vec<u8>,
    req_id: u32,
    handle: &[u8],
    file: &std::fs::File,
    file_offset: u64,
    max_chunk_len: usize,
    total_size: u64,
) -> Result<(usize, usize), String> {
    // Strictly enforce 248 KiB (253,952 bytes) limit so total SFTP frame (header + payload)
    // never exceeds OpenSSH SFTP_MAX_MSG_LENGTH (256 * 1024 = 262,144 bytes).
    let safe_chunk_len = max_chunk_len.min(248 * 1024);
    let to_read = safe_chunk_len.min((total_size.saturating_sub(file_offset)) as usize);
    if to_read == 0 {
        return Ok((0, 0));
    }

    let handle_len = handle.len();
    let body_len = 1 + 4 + 4 + handle_len + 8 + 4 + to_read;
    let start_pos = batch_buf.len();
    batch_buf.reserve(4 + body_len);

    batch_buf.extend_from_slice(&(body_len as u32).to_be_bytes());
    batch_buf.push(crate::sftp_pipeline::SSH_FXP_WRITE);
    batch_buf.extend_from_slice(&req_id.to_be_bytes());
    batch_buf.extend_from_slice(&(handle_len as u32).to_be_bytes());
    batch_buf.extend_from_slice(handle);
    batch_buf.extend_from_slice(&file_offset.to_be_bytes());
    let data_len_pos = batch_buf.len();
    batch_buf.extend_from_slice(&(to_read as u32).to_be_bytes());

    let payload_start = batch_buf.len();
    batch_buf.resize(payload_start + to_read, 0);

    #[cfg(target_os = "windows")]
    let actual_read = {
        use std::os::windows::fs::FileExt;
        file.seek_read(&mut batch_buf[payload_start..payload_start + to_read], file_offset)
            .map_err(|e| e.to_string())?
    };
    #[cfg(unix)]
    let actual_read = {
        use std::os::unix::fs::FileExt;
        file.read_at(&mut batch_buf[payload_start..payload_start + to_read], file_offset)
            .map_err(|e| e.to_string())?
    };
    #[cfg(not(any(target_os = "windows", unix)))]
    let actual_read = {
        let mut f = file;
        use std::io::{Read, Seek, SeekFrom};
        f.seek(SeekFrom::Start(file_offset)).map_err(|e| e.to_string())?;
        f.read(&mut batch_buf[payload_start..payload_start + to_read]).map_err(|e| e.to_string())?
    };

    if actual_read == 0 {
        batch_buf.truncate(start_pos);
        return Err(SOURCE_SHORTER.into());
    }

    if actual_read < to_read {
        batch_buf.truncate(payload_start + actual_read);
        let actual_body_len = (1 + 4 + 4 + handle_len + 8 + 4 + actual_read) as u32;
        batch_buf[start_pos..start_pos + 4].copy_from_slice(&actual_body_len.to_be_bytes());
        batch_buf[data_len_pos..data_len_pos + 4].copy_from_slice(&(actual_read as u32).to_be_bytes());
    }

    Ok((payload_start, actual_read))
}

pub async fn russh_upload_small_files_pipelined(
    pool: &Arc<crate::state::SessionPool>,
    files: &[(PathBuf, String)],
) -> Result<u64, String> {
    if files.is_empty() {
        return Ok(0);
    }

    let mut stream = crate::russh_client::russh_pool_open_sftp(pool)
        .await
        .map_err(|e| crate::russh_client::pool_error_text("Failed to open pooled SFTP session for small files", &e))?;

    let mut total_bytes_uploaded = 0u64;
    let mut batch_buf = Vec::with_capacity(65536);
    let mut frame_buf = Vec::with_capacity(512);

    const BATCH_SIZE: usize = 64;

    for chunk in files.chunks(BATCH_SIZE) {
        // Stage 1: Burst SSH_FXP_OPEN for all files in chunk
        batch_buf.clear();
        let mut open_reqs = Vec::with_capacity(chunk.len());

        for (local_path, remote_path) in chunk {
            let req_id = crate::russh_client::next_req_id();
            open_reqs.push((req_id, local_path, remote_path));

            let pflags = crate::sftp_pipeline::SSH_FXF_WRITE
                | crate::sftp_pipeline::SSH_FXF_CREAT
                | crate::sftp_pipeline::SSH_FXF_TRUNC;
            let mut pkt = Vec::with_capacity(16 + remote_path.len() + 16);
            pkt.push(crate::sftp_pipeline::SSH_FXP_OPEN);
            pkt.extend_from_slice(&req_id.to_be_bytes());
            crate::sftp_pipeline::encode_string(remote_path, &mut pkt);
            pkt.extend_from_slice(&pflags.to_be_bytes());
            pkt.extend_from_slice(&crate::sftp_pipeline::SSH_FILEXFER_ATTR_PERMISSIONS.to_be_bytes());
            pkt.extend_from_slice(&0o644u32.to_be_bytes());
            let _ = crate::sftp_pipeline::write_sftp_packet_unflushed(&mut batch_buf, &pkt);
        }

        stream.write_all(&batch_buf).await.map_err(|e| format!("Write error on OPEN: {e}"))?;
        stream.flush().await.map_err(|e| format!("Flush error on OPEN: {e}"))?;

        // Read all OPEN responses and collect handles + file data
        let mut file_payloads = Vec::with_capacity(chunk.len());
        for (expected_id, local_path, remote_path) in open_reqs {
            frame_buf.clear();
            let (msg_type, resp_id) =
                crate::sftp_pipeline::read_sftp_frame_zero_copy(&mut stream, &mut frame_buf).await?;
            if resp_id != expected_id {
                return Err(format!("Request ID mismatch on OPEN: expected {expected_id}, got {resp_id}"));
            }
            if msg_type != crate::sftp_pipeline::SSH_FXP_HANDLE {
                let code = if frame_buf.len() >= 13 {
                    u32::from_be_bytes(frame_buf[9..13].try_into().unwrap_or([0, 0, 0, 1]))
                } else {
                    1
                };
                return Err(format!("SFTP Open failed for {remote_path} with code {code}"));
            }
            let mut offset = 9;
            let handle = crate::sftp_pipeline::decode_bytes(&frame_buf, &mut offset)?;
            let data = std::fs::read(local_path).map_err(|e| format!("Failed to read {}: {e}", local_path.display()))?;
            file_payloads.push((handle, data));
        }

        // Stage 2: Speculatively emit SSH_FXP_WRITE + SSH_FXP_CLOSE in the same burst
        batch_buf.clear();
        let mut expected_acks = 0usize;

        for (handle, data) in &file_payloads {
            let write_id = crate::russh_client::next_req_id();
            let close_id = crate::russh_client::next_req_id();

            // Append SSH_FXP_WRITE
            let handle_len = handle.len();
            let data_len = data.len();
            let body_len = 1 + 4 + 4 + handle_len + 8 + 4 + data_len;
            batch_buf.reserve(4 + body_len + 4 + 1 + 4 + 4 + handle_len);

            batch_buf.extend_from_slice(&(body_len as u32).to_be_bytes());
            batch_buf.push(crate::sftp_pipeline::SSH_FXP_WRITE);
            batch_buf.extend_from_slice(&write_id.to_be_bytes());
            batch_buf.extend_from_slice(&(handle_len as u32).to_be_bytes());
            batch_buf.extend_from_slice(handle);
            batch_buf.extend_from_slice(&0u64.to_be_bytes()); // offset = 0
            batch_buf.extend_from_slice(&(data_len as u32).to_be_bytes());
            batch_buf.extend_from_slice(data);

            // Append SSH_FXP_CLOSE
            let close_body_len = 1 + 4 + 4 + handle_len;
            batch_buf.extend_from_slice(&(close_body_len as u32).to_be_bytes());
            batch_buf.push(crate::sftp_pipeline::SSH_FXP_CLOSE);
            batch_buf.extend_from_slice(&close_id.to_be_bytes());
            batch_buf.extend_from_slice(&(handle_len as u32).to_be_bytes());
            batch_buf.extend_from_slice(handle);

            total_bytes_uploaded += data_len as u64;
            expected_acks += 2;
        }

        stream.write_all(&batch_buf).await.map_err(|e| format!("Write error on WRITE+CLOSE: {e}"))?;
        stream.flush().await.map_err(|e| format!("Flush error on WRITE+CLOSE: {e}"))?;

        // Stage 3: Verify all WRITE and CLOSE ACKs
        for _ in 0..expected_acks {
            frame_buf.clear();
            let (msg_type, resp_id) =
                crate::sftp_pipeline::read_sftp_frame_zero_copy(&mut stream, &mut frame_buf).await?;
            if msg_type != crate::sftp_pipeline::SSH_FXP_STATUS {
                return Err(format!("Unexpected response {msg_type} for req {resp_id} in small file pipeline"));
            }
            let code = if frame_buf.len() >= 13 {
                u32::from_be_bytes(frame_buf[9..13].try_into().unwrap_or([0, 0, 0, 1]))
            } else {
                1
            };
            if code != crate::sftp_pipeline::SSH_FX_OK {
                return Err(format!("Small file pipeline operation failed for req {resp_id} with code {code}"));
            }
        }
    }

    Ok(total_bytes_uploaded)
}

/// Where an upload may continue writing its remote temp. Appending is only safe while the local
/// file is the one the temp was started from (same size and mtime, recorded in transfer_resume);
/// otherwise, or when nothing was recorded, the upload starts over at 0 (the caller truncates, and forgets the segments
/// after that: until then they say that the temp has holes).
/// Never past the bytes the server confirmed (`item.done`): a later write may have landed without an earlier one, above
/// all when several connections sent the file (`lanes`).
/// When the server can hash a byte range, the temp's prefix must also hash like the local file's first bytes.
fn checked_resume_offset(
    state: &AppState,
    item: &mut TransferListItem,
    profile_id: &str,
    local_file: &mut fs::File,
    local_meta: &fs::Metadata,
    remote_temp_path: &str,
    existing_size: u64,
) -> u64 {
    // Sent in several segments at once, the temp has its full length and holes.
    let segments = range_state_path(state, &item.id).exists();
    let existing_size = if segments { 0 } else { existing_size.min(item.done) };
    let mtime_ms = local_meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64);
    let stamp = (local_meta.len(), mtime_ms);
    let offset = if existing_size > 0
        && app_db::upload_source_stamp(&state.db_path, &item.id) == Some(stamp)
        && remote_prefix_matches(state, &item.id, profile_id, local_file, remote_temp_path, existing_size)
    {
        existing_size
    } else {
        0
    };
    if offset == 0 {
        item.done = 0;
        let _ = app_db::set_upload_source_stamp(&state.db_path, &item.id, stamp);
    }
    offset
}

/// The SHA-256 of the whole source: hashed while it was sent, or read again after a resume, which sent only the rest.
fn whole_file_digest(sent: Option<Sha256>, local_file: &mut fs::File, total_size: u64) -> Result<String, String> {
    sent.map_or_else(|| hash_local_prefix_sha256(local_file, total_size), |hasher| Ok(hash_hex(hasher)))
}

/// Whether the remote temp's first `len` bytes hash like the local file's (exec `head -c | sha256sum`). Only a real
/// mismatch returns false. No exec, no hash tool or a failed hash keeps the size+mtime decision (true), logged once.
fn remote_prefix_matches(
    state: &AppState,
    transfer_id: &str,
    profile_id: &str,
    local_file: &mut fs::File,
    remote_temp_path: &str,
    len: u64,
) -> bool {
    let hashed = compute_remote_prefix_sha256_via_exec(state, profile_id, remote_temp_path, len)
        .and_then(|remote| hash_local_prefix_sha256(local_file, len).map(|local| remote == local));
    match hashed {
        Ok(true) => true,
        Ok(false) => {
            eprintln!("[UPLOAD_RESUME] {transfer_id}: the remote temp's first {len} bytes differ from the local file; starting over at 0");
            false
        }
        Err(err) => {
            eprintln!("[UPLOAD_RESUME] {transfer_id}: resume prefix not hashed ({err}); resuming on size and mtime");
            true
        }
    }
}

/// After a failed russh upload: keeps the remote temp as its first `acked` bytes (the writes the server confirmed)
/// when they hash like the local file's first bytes (exec `head -c | sha256sum`), and cuts off anything after them.
/// Strict: whatever cannot be hashed or cut returns `false` (the caller then removes the temp).
fn keep_verified_upload_temp(state: &AppState, profile_id: &str, local_path: &Path, remote_temp_path: &str, acked: u64) -> bool {
    if acked == 0 {
        return false;
    }
    let local = fs::File::open(local_path).map_err(|e| e.to_string()).and_then(|mut file| hash_local_prefix_sha256(&mut file, acked));
    let remote = compute_remote_prefix_sha256_via_exec(state, profile_id, remote_temp_path, acked);
    if !matches!((local, remote), (Ok(local), Ok(remote)) if local == remote) {
        return false;
    }
    ssh::with_transfer_sftp(state, profile_id, |sftp| {
        let temp = Path::new(remote_temp_path);
        let cut = ssh2::FileStat { size: Some(acked), uid: None, gid: None, perm: None, atime: None, mtime: None };
        sftp.setstat(temp, cut).map_err(|e| e.to_string())?;
        Ok(sftp.stat(temp).map_err(|e| e.to_string())?.size == Some(acked))
    })
    .unwrap_or(false)
}

/// Connections whose server refuses to change the permissions of a file: there a file has to be made with them.
static NO_MODES: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());

const SSH_FXP_FSETSTAT: u8 = 10;
pub(crate) const SSH_FILEXFER_ATTR_ACMODTIME: u32 = 0x8;

/// Pure-Rust async SFTP upload via pooled russh channel stream.
/// The connection or the channel ended while the file was sent. No write was refused.
pub(crate) const LINE_ENDED: &str = "The connection ended during the upload";

pub(crate) async fn run_russh_sftp_upload(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    local_path: &str,
    remote_temp_path: &str,
) -> Result<bool, String> {
    let local_path_buf = PathBuf::from(local_path);
    let guard = super::mcp_guard::for_transfer(state, &item.id)?;
    let mut local_file = super::mcp_guard::open_upload_source(guard.as_ref(), &local_path_buf)?;
    let local_meta = local_file.metadata().map_err(|e| e.to_string())?;
    let total_size = local_meta.len();

    let pool = crate::ssh::ensure_session_pool(state.as_ref(), profile_id)?;
    let mut stream = crate::sftp_lines::open_for(state, &pool, &item.id, total_size)
        .await
        .map_err(|e| crate::russh_client::pool_error_text("Failed to open pooled SFTP session", &e))?;
    let io = super::stall_watchdog::io_phase(&item.id, true);

    // In one question: what is left of an earlier attempt, the file this one replaces (it keeps its permissions, see
    // `russh_remote_replace`), and the folder. Where the folder is missing, the two files are too.
    let parent = remote_parent(&item.remote_path);
    let paths: Vec<String> = [remote_temp_path.to_string(), item.remote_path.clone()].into_iter().chain(parent.clone()).collect();
    let mut stats = vec![Err((sftp_pipeline::SSH_FX_FAILURE, String::new())); paths.len()];
    let open_packet = |id: u32, flags: u32, mode: u32| {
        let mut packet = vec![sftp_pipeline::SSH_FXP_OPEN];
        packet.extend_from_slice(&id.to_be_bytes());
        sftp_pipeline::encode_string(remote_temp_path, &mut packet);
        packet.extend_from_slice(&flags.to_be_bytes());
        sftp_pipeline::encode_attrs_permissions(mode, &mut packet);
        packet
    };
    let from_start = sftp_pipeline::SSH_FXF_WRITE | sftp_pipeline::SSH_FXF_CREAT | sftp_pipeline::SSH_FXF_TRUNC;
    // A small file from its start: its temp is opened in the same round trip. Where that is refused (no folder yet) it is
    // opened below like any other.
    let small = item.done == 0 && total_size <= crate::sftp_lines::SMALL_FILE;
    let sets_modes = |profile_id: &str| !NO_MODES.lock().is_ok_and(|profiles| profiles.contains(profile_id));
    let first = (small && sets_modes(profile_id)).then(crate::russh_client::next_req_id).map(|id| (0, id, open_packet(id, from_start, 0o644)));
    let (kind, answer) = super::queue::framed_stats_with(&mut stream, first, sftp_pipeline::SSH_FXP_STAT, &paths, &mut stats).await?;
    let mut opened = (kind == sftp_pipeline::SSH_FXP_HANDLE).then(|| sftp_pipeline::decode_bytes(&answer, &mut 5)).transpose()?;
    if let Some(parent) = parent {
        let there = stats.pop().and_then(Result::ok).and_then(|attrs| attrs.permissions).is_some_and(ssh::is_dir_mode);
        if !there {
            let _ = crate::russh_client::russh_create_remote_parent_dirs(&mut stream, &parent).await;
        }
    }
    let keep_mode = stats.pop().and_then(Result::ok).and_then(|attrs| attrs.permissions).filter(|mode| mode & 0o170000 == 0o100000);
    let keep_mode = keep_mode.map(|mode| mode & 0o777);
    // Never wider than the file it replaces, not even while it is empty: who opened it then could read along later.
    if let Some(handle) = opened.take_if(|_| keep_mode.is_some_and(is_private)) {
        sftp_pipeline::close_in_time(&mut stream, crate::russh_client::next_req_id(), &handle).await?;
        crate::russh_client::russh_remote_remove_file(&mut stream, remote_temp_path).await?;
    }
    // It has the permissions of a new file until the old ones are set at the end.
    let mode_owed = opened.is_some() && keep_mode.is_some_and(|mode| mode != 0o644);
    let mut existing_stat = stats.pop().and_then(Result::ok);
    // One of an older version, or from before the file there became private: others may have it open.
    let too_open = |attrs: &sftp_pipeline::SftpAttrs| keep_mode.is_some_and(is_private) && attrs.permissions.is_some_and(|mode| mode & 0o044 & !keep_mode.unwrap_or(0) != 0);
    if opened.is_none() && !small && existing_stat.take_if(|attrs| too_open(attrs)).is_some() {
        crate::russh_client::russh_remote_remove_file(&mut stream, remote_temp_path).await?;
    }
    if item.done > 0 && existing_stat.is_none() {
        item.done = 0;
        item.speed = 0;
        item.error = None;
    }

    let mut existing_size = existing_stat.and_then(|s| s.size).unwrap_or(0);
    if existing_size > total_size {
        let _ = crate::russh_client::russh_remote_remove_file(&mut stream, remote_temp_path).await;
        existing_size = 0;
        item.done = 0;
    }
    drop(io); // the resume prefix hash is not watched
    existing_size = checked_resume_offset(state.as_ref(), item, profile_id, &mut local_file, &local_meta, remote_temp_path, existing_size);
    let io = super::stall_watchdog::io_phase(&item.id, true);
    let give_up = super::stall_watchdog::engine_give_up(state, profile_id);

    let integrity_requested = integrity_verify_enabled(transfer_settings);
    let (upload_limit_kbps, _) = transfer_limits_for_settings(transfer_settings);
    // Several connections write out of order. The server's checksum, or else `lanes::spot_check`, comes before the rename,
    // so a server that cannot do that never leaves a wrong file.
    let lane_count = if guard.is_none() { lanes::count_for(state, profile_id, transfer_settings, upload_limit_kbps, total_size - existing_size) } else { 1 };
    let mut integrity_hasher = if integrity_requested && existing_size == 0 && lane_count == 1 {
        Some(Sha256::new())
    } else {
        None
    };

    // Going on needs the part that is there: a new file would begin with a hole.
    let pflags = if existing_size == 0 { from_start } else { sftp_pipeline::SSH_FXF_WRITE };

    let mut req_id = crate::russh_client::next_req_id();
    let mut handle = if let Some(handle) = opened {
        handle
    } else {
        // 0644 for a new file. Never wider than the file it replaces, but always writable for a resume.
        let open_payload = open_packet(req_id, pflags, keep_mode.map_or(0o644, |mode| mode | 0o600));
        sftp_pipeline::write_sftp_packet_async(&mut stream, &open_payload).await?;
        stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

        let (msg_type, resp_id, body) = sftp_pipeline::read_sftp_packet_async(&mut stream).await?;
        if resp_id != req_id {
            return Err(format!("Request ID mismatch on open: expected {req_id}, got {resp_id}"));
        }
        if msg_type != sftp_pipeline::SSH_FXP_HANDLE {
            let code = if body.len() >= 9 {
                u32::from_be_bytes(body[5..9].try_into().unwrap_or([0, 0, 0, 1]))
            } else {
                1
            };
            return Err(format!("SFTP Open failed with code {code}"));
        }
        sftp_pipeline::decode_bytes(&body, &mut 5)?
    };
    cleanup_range_state(state, &item.id);

    local_file
        .seek(SeekFrom::Start(existing_size))
        .map_err(|e| e.to_string())?;

    item.size = total_size;
    item.done = existing_size;
    item.status = "running".into();
    let scheduler_lane = scheduler_lane_for_transfer(
        &item.direction,
        item.batch_kind.as_deref(),
        total_size,
        transfer_settings,
    );
    set_transfer_telemetry(
        item,
        "russh_sftp_single",
        lane_count,
        request_chunk_size_for_settings(transfer_settings),
        scheduler_lane,
    );
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(
        &state.db_path,
        profile_id,
        item,
        None,
        Some(remote_temp_path),
    );
    emit_transfer(observer.as_ref(), "transfer:state", item);

    let chunk_size = (248 * 1024).min(request_chunk_size_for_settings(transfer_settings).max(128 * 1024));
    let max_window = crate::transfer::types::upload_window(transfer_settings);

    let mut inflight = std::collections::HashMap::new();
    let mut current_offset = existing_size;
    let mut batch_write_buf = Vec::with_capacity(16 * (chunk_size + 64));
    let mut ack_frame_buf = Vec::with_capacity(512);
    let mut speed = Speed::from(item.done);
    let mut last_persist_at = Instant::now();
    let mut last_emit_done = item.done;
    let mut last_emit_at = progress_clock_start();
    let mut upload_err: Option<String> = None;
    let mut user_stopped = false;

    // `arrived`: all the server has, also behind a gap. Only `item.done`, what lies before the first gap, is stored:
    // a later try goes on from there.
    let mut report = |item: &mut TransferListItem, arrived: u64| {
        item.speed = speed.now(arrived);
        if should_emit_progress(last_emit_at, last_emit_done, arrived, total_size) {
            if should_persist_progress(last_persist_at, item.done, total_size) {
                item.updated_at = now_ms();
                app_db::enqueue_transfer_progress_upsert(&state.db_path, profile_id, item, None, Some(remote_temp_path));
                last_persist_at = Instant::now();
            }
            let certain = std::mem::replace(&mut item.done, arrived);
            emit_transfer(observer.as_ref(), "transfer:progress", item);
            item.done = certain;
            last_emit_done = arrived;
            last_emit_at = Instant::now();
        }
    };

    let mut digest = None;
    if lane_count > 1 {
        let source = local_path_buf.clone();
        digest = integrity_requested.then(|| tauri::async_runtime::spawn_blocking(move || {
            let mut source = fs::File::open(source).map_err(|e| e.to_string())?;
            hash_local_prefix_sha256(&mut source, total_size)
        }));
        let taken = Arc::new(Mutex::new(Vec::from_iter(crate::russh_client::russh_pool_connection_of(&pool, &stream))));
        let more = (1..lane_count)
            .map(|_| {
                let (pool, taken, path) = (Arc::clone(&pool), Arc::clone(&taken), remote_temp_path.to_string());
                Box::pin(async move {
                    let mut stream = crate::russh_client::russh_pool_open_apart(&pool, &taken, lane_count).await.ok()?;
                    let handle = sftp_pipeline::sftp_open_remote_file_async(&mut stream, 1, &path, sftp_pipeline::SSH_FXF_WRITE).await.ok()?;
                    Some(lanes::Lane { stream, handle })
                }) as lanes::ComingLane<_>
            })
            .collect();
        let interrupted = {
            let (state, id) = (Arc::clone(state), item.id.clone());
            Arc::new(move || should_pause_or_cancel(&state, &id).is_some_and(|(paused, cancelled)| paused || cancelled))
        };
        let source = local_file.try_clone().map_err(|e| e.to_string())?;
        let sent = lanes::upload(lanes::Lane { stream, handle }, more, existing_size, total_size, source, chunk_size as u32, give_up, interrupted, |confirmed, arrived| {
            item.done = confirmed;
            report(item, arrived);
        })
        .await;
        (item.done, current_offset) = (sent.confirmed, sent.confirmed);
        let mut usable = sent.usable.into_iter();
        let Some(first) = usable.next() else {
            return Err(sent.result.err().unwrap_or_else(|| LINE_ENDED.into()));
        };
        (stream, handle) = (first.stream, first.handle);
        match sent.result {
            // Closed before the rename: Windows servers refuse that while the file is open.
            Ok(()) => {
                let closing: Vec<_> = (1..).zip(usable).map(|(n, mut lane)| tokio::spawn({
                    let pool = Arc::clone(&pool);
                    async move {
                        let closed = sftp_pipeline::sftp_close_remote_handle_async(&mut lane.stream, 2, &lane.handle).await.is_ok();
                        if n >= lanes::START {
                            crate::russh_client::russh_pool_end_connection(&pool, lane.stream).await;
                        } else if closed {
                            crate::russh_client::russh_pool_return_sftp(&pool, lane.stream);
                        }
                    }
                })).collect();
                for closed in closing {
                    let _ = closed.await;
                }
            }
            Err(why) if why == "__INTERRUPTED__" => user_stopped = true,
            Err(why) => {
                if sent.refused {
                    lanes::only_one_at_a_time(profile_id);
                }
                upload_err = Some(why);
            }
        }
    }

    let (mut read_half, mut write_half) = tokio::io::split(&mut stream);
    // The last answer, or the last block sent.
    let mut heard = tokio::time::Instant::now();

    while upload_err.is_none() && !user_stopped && (current_offset < total_size || !inflight.is_empty()) {
        if let Some((paused, cancelled)) = should_pause_or_cancel(state, &item.id) {
            if paused || cancelled {
                user_stopped = true;
                break;
            }
        }

        let can_send = current_offset < total_size && inflight.len() < max_window;

        tokio::select! {
            biased;

            // 1. Drain incoming ACKs immediately with zero delay
            ack_res = tokio::time::timeout_at(
                heard + give_up,
                sftp_pipeline::read_sftp_frame_zero_copy(&mut read_half, &mut ack_frame_buf),
            ), if !inflight.is_empty() => {
                heard = tokio::time::Instant::now();
                match ack_res {
                    Ok(Ok((msg_type, resp_id))) => {
                        if msg_type != sftp_pipeline::SSH_FXP_STATUS {
                            upload_err = Some(format!("Unexpected SFTP packet type {msg_type} (expected SSH_FXP_STATUS)"));
                            break;
                        }
                        let code = if ack_frame_buf.len() >= 13 {
                            u32::from_be_bytes(ack_frame_buf[9..13].try_into().unwrap_or([0, 0, 0, 1]))
                        } else {
                            1
                        };
                        if code != sftp_pipeline::SSH_FX_OK {
                            let err_msg = if ack_frame_buf.len() >= 17 {
                                let slen = u32::from_be_bytes(ack_frame_buf[13..17].try_into().unwrap_or([0; 4])) as usize;
                                if 17 + slen <= ack_frame_buf.len() {
                                    String::from_utf8_lossy(&ack_frame_buf[17..17 + slen]).to_string()
                                } else {
                                    format!("SFTP error code {code}")
                                }
                            } else {
                                format!("SFTP error code {code}")
                            };
                            upload_err = Some(format!("SFTP write failed (req {resp_id}, code {code}): {err_msg}"));
                            break;
                        }
                        if inflight.remove(&resp_id).is_none() {
                            upload_err = Some(format!("Unexpected SFTP answer {resp_id}"));
                            break;
                        }
                        // Answers may come in any order: only what lies before the first open one is certain.
                        item.done = inflight.values().map(|&(offset, _)| offset).min().unwrap_or(current_offset);
                        ack_frame_buf.clear();
                    }
                    Ok(Err(e)) => {
                        upload_err = Some(format!("{LINE_ENDED}: {e}"));
                        ack_frame_buf.clear();
                        break;
                    }
                    Err(_) => {
                        upload_err = Some(format!(
                            "SFTP pipelined upload stalled for more than {}s without progress",
                            give_up.as_secs()
                        ));
                        ack_frame_buf.clear();
                        break;
                    }
                }
            }

            // 2. Dispatch batches up to credit window whenever credits are available
            _ = std::future::ready(()), if can_send => {
                let to_send = if inflight.is_empty() {
                    8.min(max_window)
                } else {
                    (max_window - inflight.len()).min(2)
                };
                batch_write_buf.clear();
                let mut sent_count = 0;
                for _ in 0..to_send {
                    req_id = req_id.wrapping_add(1);
                    let this_req_id = req_id;

                    let (payload_start, actual_read) = append_sftp_write_frame_zero_copy(
                        &mut batch_write_buf,
                        this_req_id,
                        &handle,
                        &local_file,
                        current_offset,
                        chunk_size,
                        total_size,
                    )?;

                    if actual_read == 0 {
                        break;
                    }

                    if let Some(hasher) = integrity_hasher.as_mut() {
                        hasher.update(&batch_write_buf[payload_start..payload_start + actual_read]);
                    }
                    apply_shared_bandwidth_limit(upload_limit_kbps, &state.global_upload_limiter, actual_read);

                    inflight.insert(this_req_id, (current_offset, actual_read));
                    current_offset += actual_read as u64;
                    sent_count += 1;
                }

                if sent_count > 0 {
                    if let Err(e) = write_half.write_all(&batch_write_buf).await {
                        upload_err = Some(format!("{LINE_ENDED}: {e}"));
                        break;
                    }
                    if let Err(e) = write_half.flush().await {
                        upload_err = Some(format!("{LINE_ENDED}: {e}"));
                        break;
                    }
                }
                heard = tokio::time::Instant::now();
            }

            // 3. The window is full: a pause or cancel must not wait for a silent server
            _ = tokio::time::sleep(Duration::from_millis(200)), if !can_send => {}
        }

        report(item, item.done);
    }

    drop(read_half);
    drop(write_half);
    drop(io);
    // All bytes in (or stopped): the close and rename below are network steps that can hang after the last byte, so
    // they get a fresh watched phase (the last progress event disarmed the old one); a stall resets the channel and
    // retries from the kept temp. A pause or cancel holds the watchdog off; the remote hash is not watched.
    let io = super::stall_watchdog::io_phase(&item.id, true);

    if let Some(err) = upload_err {
        req_id = req_id.wrapping_add(1);
        let _ = sftp_pipeline::close_in_time(&mut stream, req_id, &handle).await;
        return Err(err);
    }

    let set_stopped = |item: &mut TransferListItem, cancelled: bool| {
        item.status = if cancelled { "cancelled" } else { "paused" }.into();
        item.updated_at = now_ms();
        let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, Some(remote_temp_path));
        emit_transfer(observer.as_ref(), "transfer:state", item);
    };
    if user_stopped {
        if let Some((paused, cancelled)) = should_pause_or_cancel(state, &item.id) {
            req_id = req_id.wrapping_add(1);
            // The answers of the last blocks come before that of the close, which then counts as an error: remove the temp
            // anyway. A pause may have become a cancel meanwhile.
            let now_cancelled = || cancelled || should_pause_or_cancel(state, &item.id).is_some_and(|(_, cancelled)| cancelled);
            let _ = tokio::time::timeout(Duration::from_secs(10), async {
                let _ = sftp_pipeline::sftp_close_remote_handle_async(&mut stream, req_id, &handle).await;
                // A Windows server deletes no open file, and the close, or the end of the other connections, may still be
                // on its way there: asked once, the part stayed on the server for good.
                for attempt in 1..=20 {
                    if !now_cancelled() {
                        break;
                    }
                    let removed = framed_remove_file_as(req_id.wrapping_add(attempt), &mut stream, &mut Vec::new(), remote_temp_path).await;
                    if !removed.is_err_and(|err| err.starts_with("SFTP Remove failed")) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            })
            .await;
            if paused || cancelled {
                let cancelled = now_cancelled();
                set_stopped(item, cancelled);
                return Ok(false);
            }
        }
    }

    // The file keeps its local time, as on the ssh2 engine: Sync compares times. Sent together with the CLOSE (no extra
    // round trip); a server that refuses it is ignored.
    let mtime = local_meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|age| u32::try_from(age.as_secs()).ok());
    let mut time_req = None;
    if mtime.is_some() || keep_mode.is_some() {
        req_id = req_id.wrapping_add(1);
        let mut payload = vec![SSH_FXP_FSETSTAT];
        payload.extend_from_slice(&req_id.to_be_bytes());
        sftp_pipeline::encode_bytes(&handle, &mut payload);
        let mode_flag = keep_mode.map_or(0, |_| sftp_pipeline::SSH_FILEXFER_ATTR_PERMISSIONS);
        let time_flag = mtime.map_or(0, |_| SSH_FILEXFER_ATTR_ACMODTIME);
        payload.extend_from_slice(&(mode_flag | time_flag).to_be_bytes());
        // The mode, then the access and the modification time.
        for value in [keep_mode, mtime, mtime].into_iter().flatten() {
            payload.extend_from_slice(&value.to_be_bytes());
        }
        sftp_pipeline::write_sftp_packet_async(&mut stream, &payload)
            .await
            .map_err(|e| format!("Set time write error: {e}"))?;
        time_req = Some(req_id);
    }

    req_id = req_id.wrapping_add(1);
    let close_req = req_id;
    let mut close_payload = Vec::new();
    close_payload.push(sftp_pipeline::SSH_FXP_CLOSE);
    close_payload.extend_from_slice(&close_req.to_be_bytes());
    sftp_pipeline::encode_bytes(&handle, &mut close_payload);
    sftp_pipeline::write_sftp_packet_async(&mut stream, &close_payload)
        .await
        .map_err(|e| format!("Close write error: {e}"))?;
    let policy = queued_upload_policy(state, &item.id)?;
    // Whether the name is taken meanwhile, for a small file in the same round trip, unless the server is asked for a
    // checksum before the rename.
    let ask_now = small && policy.is_some() && !(integrity_requested && profile_allows_remote_exec(state, profile_id));
    // Numbered like the other requests of this file: one from the shared counter could be the same as theirs.
    let mut taken_req = ask_now.then(|| close_req.wrapping_add(1));
    if let Some(id) = taken_req {
        let mut payload = vec![sftp_pipeline::SSH_FXP_LSTAT];
        payload.extend_from_slice(&id.to_be_bytes());
        sftp_pipeline::encode_string(&item.remote_path, &mut payload);
        sftp_pipeline::write_sftp_packet_async(&mut stream, &payload).await?;
    }
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let mut ack_frame_buf: Vec<u8> = Vec::with_capacity(512);
    let (mut closed, mut taken, mut mode_set) = (None, None, true);
    while closed.is_none() || time_req.is_some() || taken_req.is_some() {
        ack_frame_buf.clear();
        let (kind, id) = sftp_pipeline::read_sftp_frame_zero_copy(&mut stream, &mut ack_frame_buf)
            .await
            .map_err(|e| format!("Close ACK error: {e}"))?;
        let code = status_code(kind, &ack_frame_buf);
        if time_req.take_if(|asked| *asked == id).is_some() {
            mode_set = code == Some(sftp_pipeline::SSH_FX_OK);
        } else if taken_req.take_if(|asked| *asked == id).is_some() {
            // As `russh_remote_exists`. No answer: it is asked again, which gives the error.
            taken = match (kind, code) {
                (sftp_pipeline::SSH_FXP_ATTRS, _) => Some(true),
                (_, Some(sftp_pipeline::SSH_FX_NO_SUCH_FILE)) => Some(false),
                _ => None,
            };
        } else if id == close_req && code.is_some() {
            closed = code;
        } else {
            return Err(format!("Invalid close response: type {kind}, id {id} (expected {close_req})"));
        }
    }
    let close_code = closed.unwrap_or(1);
    if close_code != sftp_pipeline::SSH_FX_OK {
        return Err(format!("Close remote handle failed with code {close_code}"));
    }
    // Refused together with the time: perhaps alone.
    if mode_owed && !mode_set {
        mode_set = framed_status_request(&mut stream, &mut ack_frame_buf, |id, payload| {
            payload.push(crate::viewer::SSH_FXP_SETSTAT);
            payload.extend_from_slice(&id.to_be_bytes());
            sftp_pipeline::encode_string(remote_temp_path, payload);
            sftp_pipeline::encode_attrs_permissions(keep_mode.unwrap_or(0o644), payload);
        })
        .await?
        .is_ok();
    }
    if mode_owed && !mode_set {
        // A new file can still be made with them: the other engine sends this one, and the next are not opened early.
        if let Ok(mut profiles) = NO_MODES.lock() {
            profiles.insert(profile_id.to_string());
        }
        crate::russh_client::russh_remote_remove_file(&mut stream, remote_temp_path).await?;
        item.done = 0;
        return Err("The server does not set permissions on a file that is there".into());
    }
    drop(io);
    // Hash the temp before it replaces the destination, so a mismatch never touches the user's file.
    let mut proven = false;
    if integrity_requested {
        let local_digest = match digest {
            Some(digest) => digest.await.map_err(|e| e.to_string())??,
            None => whole_file_digest(integrity_hasher, &mut local_file, total_size)?,
        };
        match verify_upload_digest(state.as_ref(), profile_id, remote_temp_path, &local_digest, total_size) {
            Ok(Some(warning)) => item.error = Some(warning),
            Ok(None) => proven = true,
            Err(e) => {
                let _ = framed_remove_file(&mut stream, &mut ack_frame_buf, remote_temp_path).await;
                return Err(e);
            }
        }
    }

    let _io = super::stall_watchdog::io_phase(&item.id, true);
    // What an earlier attempt sent may have come over several connections as well.
    if (lane_count > 1 || existing_size > 0) && !proven {
        let checked = tokio::time::timeout(give_up, lanes::spot_check(&mut stream, remote_temp_path, &mut local_file, total_size, chunk_size as u32, existing_size)).await;
        let checked = checked.unwrap_or_else(|_| Err("The server did not answer in time".into()));
        // A folder one may only write to: one connection after the other sent it, as before there was a check.
        let unreadable = |why: &String| lane_count == 1 && stream.in_step() && !why.starts_with(lanes::DIFFERS);
        if let Some(why) = checked.err().filter(|why| !unreadable(why)) {
            lanes::only_one_at_a_time(profile_id);
            let _ = framed_remove_file(&mut stream, &mut ack_frame_buf, remote_temp_path).await;
            return Err(format!("Checking the upload failed: {why}"));
        }
    }
    // The check can take minutes: a transfer stopped meanwhile leaves the file on the server as it was.
    if let Some((_, cancelled)) = should_pause_or_cancel(state, &item.id).filter(|(paused, cancelled)| *paused || *cancelled) {
        if cancelled {
            let _ = framed_remove_file(&mut stream, &mut ack_frame_buf, remote_temp_path).await;
        }
        set_stopped(item, cancelled);
        return Ok(false);
    }
    match policy {
        // Replaces the destination without deleting it first (see framed_rename_direct).
        None => match framed_rename_direct(&mut stream, &mut ack_frame_buf, remote_temp_path, &item.remote_path).await {
            Err(e) if e == folder_target_error(&item.remote_path) => {
                let _ = framed_remove_file(&mut stream, &mut ack_frame_buf, remote_temp_path).await;
                return Err(format!("__PERMANENT__:{e}"));
            }
            other => other?,
        },
        Some(policy) => framed_finalize_no_clobber(&mut stream, &mut ack_frame_buf, remote_temp_path, item, policy, taken).await?,
    }

    item.done = total_size;
    item.speed = 0;
    if item.status != "skipped" {
        item.status = "completed".into();
    }
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(
        &state.db_path,
        profile_id,
        item,
        None,
        None,
    );
    emit_transfer(observer.as_ref(), "transfer:completed", item);
    crate::russh_client::russh_pool_return_sftp(&pool, stream);
    Ok(true)
}

/// Streams the remote file over an SSH exec channel, bypassing the sequential
/// SFTP SSH_FXP_READ RTT loop. A dedicated disk-writer thread drains a bounded
/// mpsc channel so network reads are decoupled from disk commit timing (AV
/// scanning, HDD seeks, OneDrive placeholder materialisation).
///
/// Returns:
///   Ok(true)  — transfer handled (success, cancel, pause, or permanent error)
///   Ok(false) — exec not applicable; caller falls through to SFTP path
///   Err(msg)  — transient error; caller should retry
pub fn run_upload(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, mut item: TransferListItem, profile_id: String) {
    item.remote_path = normalize_remote_path(&item.remote_path);
    let local_path = match item.local_path.clone() {
        Some(value) => value,
        None => {
            forget_worker(&state, &item.id);
            retry_or_fail(Arc::clone(&observer), state, item, &profile_id, None, None, "Missing local path".into());
            return;
        }
    };
    let remote_temp_path = item
        .remote_temp_path
        .clone()
        .unwrap_or_else(|| format!("{}.firesend-uploading-{}", item.remote_path, item.id));
    let local_path_buf = PathBuf::from(&local_path);
    let transfer_settings = transfer_settings_for_profile(state.as_ref(), &profile_id);

    register_worker(&state, &item.id, &profile_id);

    thread::spawn(move || {
        let _stall_watch = super::stall_watchdog::watch(&state, &item.id, &profile_id);
        let finish = |observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, transfer_id: &str| {
            forget_worker(state, transfer_id);
            maybe_start_next(Arc::clone(observer), Arc::clone(state));
        };

        // MCP items: refused before any engine runs if the source no longer opens inside the roots.
        if let Err(err) = super::mcp_guard::preflight_upload(&state, &item.id, &local_path) {
            if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                item.status = "permanently_failed".into();
                item.error = Some(message.to_string());
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, Some(&remote_temp_path));
                emit_transfer(&observer, "transfer:error", &item);
            } else {
                let temp = Some(remote_temp_path.clone());
                retry_or_fail(Arc::clone(&observer), Arc::clone(&state), item.clone(), &profile_id, None, temp, err);
            }
            finish(&observer, &state, &item.id);
            return;
        }

        // With "skip" or "rename" nothing is ever moved aside: a file at the target is somebody else's.
        if began_before(&item) && matches!(queued_upload_policy(&state, &item.id), Ok(None)) {
            // The size of the try that was interrupted, not of the file as it is now.
            restore_moved_aside_target(&state, &item.id, &profile_id, &remote_temp_path, &item.remote_path, item.size);
        }

        let is_folder_row = item.batch_kind.as_deref() == Some("folder_upload") && Path::new(&local_path).is_dir();
        // A link in an uploaded folder is left out; what became one since is no different.
        if became_a_link(&item) {
            item.status = "permanently_failed".into();
            item.error = Some(LINK_NOW.into());
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None);
            emit_transfer(&observer, "transfer:error", &item);
            finish(&observer, &state, &item.id);
            return;
        }
        if is_folder_row {
            let id = item.id.clone();
            super::queue::scan_again_as_folder(&observer, &state, item);
            finish(&observer, &state, &id);
            return;
        }

        match run_tar_stream_upload_transfer(
            &observer,
            &state,
            &mut item,
            &profile_id,
            &transfer_settings,
            &local_path,
        ) {
            Ok(true) => {
                finish(&observer, &state, &item.id);
                return;
            }
            Ok(false) => {}
            Err(err) if err.starts_with(FILE_BY_FILE) => {
                eprintln!("[TAR_STREAM] {}: {err}", item.id);
                let id = item.id.clone();
                super::queue::scan_again_as_folder(&observer, &state, item);
                finish(&observer, &state, &id);
                return;
            }
            Err(err) => {
                if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                    item.status = "permanently_failed".into();
                    item.error = Some(message.to_string());
                    item.updated_at = now_ms();
                    let _ = app_db::upsert_transfer(
                        &state.db_path,
                        &profile_id,
                        &item,
                        None,
                        Some(&remote_temp_path),
                    );
                    emit_transfer(&observer, "transfer:error", &item);
                } else {
                    retry_or_fail(
                        Arc::clone(&observer),
                        Arc::clone(&state),
                        item.clone(),
                        &profile_id,
                        None,
                        Some(remote_temp_path.clone()),
                        err,
                    );
                }
                finish(&observer, &state, &item.id);
                return;
            }
        }

        // Primary pure-Rust russh upload with circuit-breaker fallback to legacy ssh2
        let use_russh = crate::ssh::should_use_russh(state.as_ref(), &profile_id);
        if use_russh {
            let mut russh_item = item.clone();
            let russh_result = tauri::async_runtime::block_on(super::stall_watchdog::race_russh(
                &item.id,
                run_russh_sftp_upload(
                    &observer,
                    &state,
                    &mut russh_item,
                    &profile_id,
                    &transfer_settings,
                    &local_path,
                    &remote_temp_path,
                ),
            ));

            // Another engine and more tries do not make room: one full disk took 7 tries and two minutes to say "failure".
            let russh_result = russh_result.map_err(|err| {
                match err.starts_with("SFTP write failed").then(|| server_disk_full(state.as_ref(), &profile_id, &remote_temp_path, russh_item.size)).flatten() {
                    Some(message) => {
                        cleanup_upload_temp(&remote_temp_path, &profile_id, state.as_ref());
                        format!("__PERMANENT__:{message}")
                    }
                    None => err,
                }
            });

            if let Err(err) = &russh_result {
                // A lost line, after some progress: the next try reconnects and goes on, as a download does.
                let line_ended = err.starts_with(LINE_ENDED) && russh_item.done > item.done;
                let stopped = super::lifecycle::still_wanted(&state, &item.id).is_err();
                if err == SOURCE_SHORTER || line_ended || stopped || (!err.starts_with("__PERMANENT__:") && super::stall_watchdog::is_stalled(&item.id)) {
                    let temp = Some(remote_temp_path.clone());
                    retry_or_fail(Arc::clone(&observer), Arc::clone(&state), russh_item, &profile_id, None, temp, err.clone());
                    finish(&observer, &state, &item.id);
                    return;
                }
            }

            match russh_result {
                Ok(true) => {
                    item = russh_item;
                    state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                    finish(&observer, &state, &item.id);
                    return;
                }
                Ok(false) => {
                    item = russh_item;
                    finish(&observer, &state, &item.id);
                    return;
                }
                Err(err) => {
                    if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                        item.status = "permanently_failed".into();
                        item.error = Some(message.to_string());
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        emit_transfer(&observer, "transfer:error", &item);
                        finish(&observer, &state, &item.id);
                        return;
                    }

                    // Circuit Breaker: russh encountered recoverable or protocol error.
                    state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                    eprintln!(
                        "[CIRCUIT_BREAKER] russh upload failed for transfer {} ({err}); falling back to legacy ssh2 engine",
                        item.id
                    );
                    // A refused russh write can leave a hole below later writes that landed, so the temp's size proves
                    // nothing: it is kept for the ssh2 resume (checked_resume_offset: size + mtime, prefix hash) only
                    // as the bytes the server confirmed, and only when they hash like the local file's; no hash (no
                    // exec, no tool), a mismatch or a failed cut removes it as before. Without a refused write the temp
                    // of an earlier attempt stays: `checked_resume_offset` takes no more than its confirmed bytes.
                    let refused = err.starts_with("SFTP write failed");
                    if refused || item.done == 0 {
                        if keep_verified_upload_temp(state.as_ref(), &profile_id, &local_path_buf, &remote_temp_path, russh_item.done) {
                            item.done = russh_item.done;
                        } else {
                            cleanup_upload_temp(&remote_temp_path, &profile_id, state.as_ref());
                        }
                    }
                    // Fall through to legacy parallel/single upload below!
                }
            }
        }

        let parallel_result = (|| {
            let total_size = fs::metadata(&local_path_buf).map_err(|e| e.to_string())?.len();
            run_parallel_upload_transfer(
                &observer,
                &state,
                &mut item,
                &profile_id,
                &transfer_settings,
                &local_path,
                &remote_temp_path,
                total_size,
            )
        })();

        match parallel_result {
            Ok(true) => {
                finish(&observer, &state, &item.id);
                return;
            }
            Ok(false) => {}
            Err(err) => {
                if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                    item.status = "permanently_failed".into();
                    item.error = Some(message.to_string());
                    item.updated_at = now_ms();
                    let _ = app_db::upsert_transfer(
                        &state.db_path,
                        &profile_id,
                        &item,
                        None,
                        Some(&remote_temp_path),
                    );
                    emit_transfer(&observer, "transfer:error", &item);
                } else {
                    retry_or_fail(
                        Arc::clone(&observer),
                        Arc::clone(&state),
                        item.clone(),
                        &profile_id,
                        None,
                        Some(remote_temp_path.clone()),
                        err,
                    );
                }
                finish(&observer, &state, &item.id);
                return;
            }
        }

        let result = ssh::with_transfer_sftp_and_session(&state, &profile_id, |sftp, session| {
            let _give_up = super::stall_watchdog::session_give_up(&state, &profile_id, session);
            let io = super::stall_watchdog::io_phase(&item.id, true);
            let guard = super::mcp_guard::for_transfer(&state, &item.id)?;
            let mut local_file = super::mcp_guard::open_upload_source(guard.as_ref(), &local_path_buf)?;
            let local_meta = local_file.metadata().map_err(|e| e.to_string())?;
            let total_size = local_meta.len();
            let existing_stat = sftp.stat(Path::new(&remote_temp_path)).ok();

            if item.batch_kind.as_deref() == Some("folder_upload") && existing_stat.is_none() {
                if let Some(parent) = remote_parent(&item.remote_path) {
                    ssh::create_remote_parent_dirs(sftp, &parent)?;
                }
            } else if let Some(parent) = remote_parent(&item.remote_path) {
                ssh::create_remote_parent_dirs(sftp, &parent)?;
            }
            if item.done > 0 && existing_stat.is_none() {
                item.done = 0;
                item.speed = 0;
                item.error = None;
            }
            let mut existing_size = existing_stat.and_then(|s| s.size).unwrap_or(0);
            if existing_size > total_size {
                let _ = sftp.unlink(Path::new(&remote_temp_path));
                existing_size = 0;
                item.done = 0;
            }
            drop(io); // the resume prefix hash is not watched
            existing_size = checked_resume_offset(state.as_ref(), &mut item, &profile_id, &mut local_file, &local_meta, &remote_temp_path, existing_size);
            let io = super::stall_watchdog::io_phase(&item.id, true);
            let integrity_requested = integrity_verify_enabled(&transfer_settings);
            let mut integrity_hasher = if integrity_requested && existing_size == 0 {
                Some(Sha256::new())
            } else {
                None
            };
            let mut remote_file = open_remote_temp(sftp, &remote_temp_path, &item.remote_path, existing_size == 0)?;
            cleanup_range_state(&state, &item.id);

            local_file
                .seek(SeekFrom::Start(existing_size))
                .map_err(|e| e.to_string())?;
            remote_file
                .seek(SeekFrom::Start(existing_size))
                .map_err(|e| e.to_string())?;

            item.size = total_size;
            item.done = existing_size;
            item.status = "running".into();
            let scheduler_lane = scheduler_lane_for_transfer(
                &item.direction,
                item.batch_kind.as_deref(),
                total_size,
                &transfer_settings,
            );
            set_transfer_telemetry(
                &mut item,
                "sftp_single",
                1,
                request_chunk_size_for_settings(&transfer_settings),
                scheduler_lane,
            );
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(
                &state.db_path,
                &profile_id,
                &item,
                None,
                Some(&remote_temp_path),
            );
            emit_transfer(&observer, "transfer:state", &item);

            let mut chunk_state = build_chunk_state(
                &transfer_settings,
                state.active_transfer_count.load(Ordering::Relaxed),
            );
            let mut buffer = vec![0_u8; chunk_state.current_size];
            let mut speed = Speed::from(item.done);
            let mut last_persist_at = Instant::now();
            let mut last_emit_done = item.done;
            let mut last_emit_at = progress_clock_start();
            let (upload_limit_kbps, _) = transfer_limits_for_settings(&transfer_settings);

            loop {
                if let Some((paused, cancelled)) = should_pause_or_cancel(&state, &item.id) {
                    if cancelled {
                        drop(remote_file); // a Windows server deletes no open file
                        cleanup_upload_temp(&remote_temp_path, &profile_id, &state);
                        item.status = "cancelled".into();
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        emit_transfer(&observer, "transfer:state", &item);
                        return Ok(());
                    }
                    if paused {
                        remote_file
                            .flush()
                            .map_err(|e| format!("Failed to flush paused upload stream: {e}"))?;
                        remote_file
                            .fsync()
                            .map_err(|e| format!("Failed to fsync paused upload stream: {e}"))?;
                        item.status = "paused".into();
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        emit_transfer(&observer, "transfer:state", &item);
                        return Ok(());
                    }
                }

                let read = local_file.read(&mut buffer).map_err(|e| e.to_string())?;
                if read == 0 {
                    if item.done < total_size {
                        return Err(SOURCE_SHORTER.into());
                    }
                    break;
                }
                if let Some(hasher) = integrity_hasher.as_mut() {
                    let h: &mut Sha256 = hasher;
                    h.update(&buffer[..read]);
                }
                sftp_write_all(&mut remote_file, &buffer[..read]).map_err(|e| e.to_string())?;
                apply_shared_bandwidth_limit(upload_limit_kbps, &state.global_upload_limiter, read);
                item.done += read as u64;
                chunk_state.set_max_size(chunk_cap_for_settings(
                    &transfer_settings,
                    state.active_transfer_count.load(Ordering::Relaxed),
                ));
                if chunk_state.record_bytes(read) {
                    chunk_state.ensure_buffer_size(&mut buffer);
                }
                item.speed = speed.now(item.done);
                if should_emit_progress(last_emit_at, last_emit_done, item.done, total_size) {
                    if should_persist_progress(last_persist_at, item.done, total_size) {
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            None,
                            Some(&remote_temp_path),
                        );
                        last_persist_at = Instant::now();
                    }
                    emit_transfer(&observer, "transfer:progress", &item);
                    last_emit_done = item.done;
                    last_emit_at = Instant::now();
                }
            }
            drop(io);
            // All bytes written: fsync, close and the rename are network steps that can hang after the last byte, so
            // they get a fresh watched phase (a stall shuts this session's socket and retries from the kept temp).
            let io = super::stall_watchdog::io_phase(&item.id, true);
            remote_file.flush().map_err(|e| e.to_string())?;
            let _ = remote_file.fsync();
            drop(remote_file); // the CLOSE (its error is ignored, as before; a reset session fails the rename next)
            drop(io); // the remote hash is not watched (it has its own bound)
            // Hash the temp before it replaces the destination, so a mismatch never touches the user's file.
            if integrity_requested {
                let local_digest = whole_file_digest(integrity_hasher, &mut local_file, total_size)?;
                match verify_upload_digest(state.as_ref(), &profile_id, &remote_temp_path, &local_digest, total_size) {
                    Ok(Some(warning)) => item.error = Some(warning),
                    Ok(None) => {}
                    Err(e) => {
                        let _ = sftp.unlink(Path::new(&remote_temp_path));
                        return Err(e);
                    }
                }
            }
            let _io = super::stall_watchdog::io_phase(&item.id, true);
            finalize_upload(sftp, &state, &mut item, &remote_temp_path, total_size, Some(&local_path))?;

            item.done = total_size;
            item.speed = 0;
            if item.status != "skipped" {
                item.status = "completed".into();
            }
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(
                &state.db_path,
                &profile_id,
                &item,
                None,
                None,
            );
            emit_transfer(&observer, "transfer:completed", &item);
            Ok(())
        });

        if let Err(err) = result {
            if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                item.status = "permanently_failed".into();
                item.error = Some(message.to_string());
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    &profile_id,
                    &item,
                    None,
                    Some(&remote_temp_path),
                );
                emit_transfer(&observer, "transfer:error", &item);
            } else {
                retry_or_fail(
                    Arc::clone(&observer),
                    Arc::clone(&state),
                    item.clone(),
                    &profile_id,
                    None,
                    Some(remote_temp_path.clone()),
                    err,
                );
            }
        }

        finish(&observer, &state, &item.id);
    });
}


/// A remote URL source that sent no more than `moved` bytes in the last data-timeout window (`secs`).
fn source_too_slow(moved: u64, secs: u64, where_: &str) -> String {
    if moved == 0 {
        format!("The source URL sent no data for {secs} s{where_}")
    } else {
        format!("The source URL sent only {moved} bytes in the last {secs} s (minimum 1 KiB/s){where_}")
    }
}

pub(crate) fn run_remote_url_upload(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    mut item: TransferListItem,
    profile_id: String,
) {
    // Checked again when the item starts, not only when it was queued: a stored source that does not pass is
    // refused the same way on every attempt, so it ends for good.
    let raw_source_url = match item.remote_source_path.clone() {
        Some(url) if !url.trim().is_empty() => url,
        _ => {
            fail_permanently(observer.as_ref(), &state, &mut item, &profile_id, "Missing remote source URL");
            forget_worker(&state, &item.id);
            return;
        }
    };

    let choices = URL_CHOICES.lock().ok().and_then(|map| map.get(&item.id).cloned()).unwrap_or_default();
    let full_url = validate_and_sanitize_remote_url(&raw_source_url).and_then(|address| match &choices.password {
        Some(password) => address_with_sign_in(&address, None, Some(secrecy::ExposeSecret::expose_secret(password))).map(|(full, ..)| full),
        None => Ok(address),
    });
    let source_url = match full_url {
        Ok(u) => u,
        Err(err) => {
            fail_permanently(observer.as_ref(), &state, &mut item, &profile_id, &format!("Invalid source URL: {err}"));
            forget_worker(&state, &item.id);
            return;
        }
    };

    item.remote_path = normalize_remote_path(&item.remote_path);
    let remote_temp_path = item
        .remote_temp_path
        .clone()
        .unwrap_or_else(|| format!("{}.firesend-url-upload-{}", item.remote_path, item.id));

    let worker = register_worker(&state, &item.id, &profile_id);

    thread::spawn(move || {
        let finish = |observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, transfer_id: &str| {
            forget_worker(state, transfer_id);
            maybe_start_next(Arc::clone(observer), Arc::clone(state));
        };

        if let Err(err) = remote_start_checks(&state, &item, None) {
            fail_at_start(&observer, &state, &mut item, &profile_id, err);
            finish(&observer, &state, &item.id);
            return;
        }
        // The data timeout (`statusTimeoutSecs`) bounds every wait on the source, on the server and here.
        let source_timeout = super::stall_watchdog::timeout_for(&state, &profile_id);
        let source_secs = source_timeout.as_secs().max(1);
        let floor = MIN_SOURCE_BYTES_PER_SEC * source_secs;

        // Determine if server exec should be tried
        // A sign-in never goes to the server: other users there can see the commands that run.
        let signs_in = url::Url::parse(&source_url).is_ok_and(|url| !url.username().is_empty() || url.password().is_some());
        let allow_exec = !signs_in && !choices.through_this_pc && ssh::get_profile_allows_exec(&state, &profile_id);

        // Handle HTTP/HTTPS URLs (Direct Server Exec with fallback to Client Stream Proxy)
        if allow_exec {
            let tool_check: Result<String, String> = ssh::with_transfer_sftp_and_session(&state, &profile_id, |_sftp: &ssh2::Sftp, session: &ssh2::Session| {
                let mut ch = ssh::one_more_channel(session)?;
                ch.exec("command -v curl || command -v wget").map_err(|e| e.to_string())?;
                let mut out = String::new();
                let _ = ch.read_to_string(&mut out);
                let _ = ch.wait_close();
                Ok(out)
            });

            if let Ok(out) = tool_check {
                let use_curl = out.contains("curl");
                let use_wget = !use_curl && out.contains("wget");

                if use_curl || use_wget {
                    item.status = "running".into();
                    item.started_at = now_ms();
                    item.updated_at = now_ms();
                    let _ = app_db::upsert_transfer(
                        &state.db_path,
                        &profile_id,
                        &item,
                        None,
                        Some(&remote_temp_path),
                    );
                    emit_transfer(&observer, "transfer:state", &item);

                    let target_exec_url = if use_wget {
                        // Pre-resolve redirect chain via app-level scheme policy
                        let resolver = reqwest::blocking::Client::builder()
                            .timeout(Duration::from_secs(10))
                            .redirect(safe_http_redirect_policy())
                            .user_agent("FireSend-Desktop/0.2.0 (Windows NT 10.0; Win64; x64)")
                            .build();
                        match resolver.and_then(|c| c.head(&source_url).send()) {
                            Ok(resp) => {
                                let final_str = resp.url().to_string();
                                validate_and_sanitize_remote_url(&final_str).unwrap_or_else(|_| source_url.clone())
                            }
                            Err(_) => source_url.clone(),
                        }
                    } else {
                        source_url.clone()
                    };

                    let exec_cmd = build_remote_url_exec_command(use_curl, &remote_temp_path, &target_exec_url, source_secs);

                    let exec_result: Result<u64, String> = ssh::with_transfer_sftp_and_session(&state, &profile_id, |sftp: &ssh2::Sftp, session: &ssh2::Session| {
                        // Not watched (nothing moves through this connection): its calls give up by themselves.
                        let _give_up = super::stall_watchdog::session_give_up(&state, &profile_id, session);
                        let mut ch = ssh::one_more_channel(session)?;
                        ch.exec(&ssh::ends_with_connection(&exec_cmd)).map_err(|e| e.to_string())?;

                        let mut last_emit = Instant::now();
                        let mut last_done = 0u64;
                        let mut speed = Speed::from(0);
                        // The temp file's growth over each data-timeout window; under the floor ends the fetch.
                        let mut window_start = Instant::now();
                        let mut window_from = 0u64;

                        while !ch.eof() {
                            if let Ok(flags) = worker.lock() {
                                if flags.cancelled {
                                    let _ = ch.close();
                                    let _ = sftp.unlink(Path::new(&remote_temp_path));
                                    return Err("__CANCELLED__:Remote URL upload was cancelled.".into());
                                }
                                if flags.paused {
                                    let _ = ch.close();
                                    let _ = sftp.unlink(Path::new(&remote_temp_path)); // resuming starts again
                                    return Err("__PAUSED__:Remote URL upload was paused.".into());
                                }
                            }

                            let cur_size = match sftp.stat(Path::new(&remote_temp_path)) {
                                Ok(stat) => stat.size.unwrap_or_default(),
                                // Not created yet: the tool has no byte so far.
                                Err(e) if matches!(e.code(), ssh2::ErrorCode::SFTP(2)) => 0,
                                Err(e) => {
                                    let _ = ch.close();
                                    return Err(format!("Remote URL fetch: cannot check its progress: {e}"));
                                }
                            };
                            if window_start.elapsed() >= source_timeout {
                                let moved = cur_size.saturating_sub(window_from);
                                if moved < floor {
                                    let _ = ch.close();
                                    let _ = sftp.unlink(Path::new(&remote_temp_path));
                                    return Err(source_too_slow(moved, source_secs, " (fetched on the server)"));
                                }
                                window_start = Instant::now();
                                window_from = cur_size;
                            }
                            {
                                if cur_size > last_done || last_emit.elapsed() >= Duration::from_millis(200) {
                                    last_done = cur_size;
                                    last_emit = Instant::now();

                                    let total_size = if item.size > 0 { item.size } else { cur_size };
                                    item.done = cur_size;
                                    item.size = total_size;
                                    item.speed = speed.now(cur_size);
                                    emit_transfer(&observer, "transfer:progress", &item);
                                }
                            }

                            thread::sleep(Duration::from_millis(150));
                        }

                        let _ = ch.wait_close();
                        let exit_status = ch.exit_status().map_err(|e| e.to_string())?;
                        // A killed command has no exit code; that reads as 0.
                        let killed = ch.exit_signal().ok().and_then(|signal| signal.exit_signal);
                        if exit_status != 0 || killed.is_some() {
                            let _ = sftp.unlink(Path::new(&remote_temp_path));
                            return Err(killed.map_or_else(|| format!("it ended with code {exit_status}"), |signal| format!("it was ended by SIG{signal}")));
                        }

                        let final_stat = sftp.stat(Path::new(&remote_temp_path)).map_err(|e| e.to_string())?;
                        let final_size = final_stat.size.unwrap_or_default();
                        finalize_remote_upload(sftp, &remote_temp_path, &item.remote_path, final_size, None)?;
                        Ok(final_size)
                    });

                    match exec_result {
                        Ok(final_size) => {
                            item.done = final_size;
                            item.size = final_size;
                            item.speed = 0;
                            item.status = "completed".into();
                            item.completed_at = Some(now_ms());
                            item.updated_at = now_ms();
                            item.error = None;
                            let _ = app_db::upsert_transfer(
                                &state.db_path,
                                &profile_id,
                                &item,
                                None,
                                None,
                            );
                            emit_transfer(&observer, "transfer:completed", &item);
                            finish(&observer, &state, &item.id);
                            return;
                        }
                        Err(err) if err.starts_with("__CANCELLED__:") => {
                            item.status = "cancelled".into();
                            item.updated_at = now_ms();
                            let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None);
                            emit_transfer(&observer, "transfer:state", &item);
                            finish(&observer, &state, &item.id);
                            return;
                        }
                        Err(err) if err.starts_with("__PAUSED__:") => {
                            item.status = "paused".into();
                            item.updated_at = now_ms();
                            let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None);
                            emit_transfer(&observer, "transfer:state", &item);
                            finish(&observer, &state, &item.id);
                            return;
                        }
                        Err(err) => {
                            // If remote server curl failed, fall through to client-side stream proxy
                            eprintln!("[REMOTE_URL] {}: the fetch on the server failed ({err}); streaming it through this app", item.id);
                        }
                    }
                }
            }
        }

        // Client-Side Stream Proxy via reqwest. Watched from here only: the server-side curl/wget path above polls a
        // remote file and has no handle on the data it waits for.
        let _stall_watch = super::stall_watchdog::watch(&state, &item.id, &profile_id);
        let client_stream_result = (|| -> Result<u64, String> {
            // reqwest's blocking `timeout` bounds the wait for the answer and then each read on its own.
            let client = reqwest::blocking::Client::builder()
                .connect_timeout(source_timeout)
                .timeout(source_timeout)
                .redirect(safe_http_redirect_policy())
                .user_agent("FireSend-Desktop/0.2.0 (Windows NT 10.0; Win64; x64)")
                .build()
                .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

            let mut resp = {
                let _source = super::stall_watchdog::source_wait(&item.id);
                client.get(&source_url).send().map_err(|e| {
                    if e.is_timeout() {
                        format!("The source URL did not answer within {source_secs} s")
                    } else {
                        format!("HTTP request failed: {}", e.without_url())
                    }
                })?
            };

            if resp.status().as_u16() == 401 {
                return Err("The address refused the sign-in or needs one (HTTP 401). A password for an address is not kept when FireSend restarts.".into());
            }
            if !resp.status().is_success() {
                return Err(format!("HTTP Error {}: {}", resp.status().as_u16(), resp.status().canonical_reason().unwrap_or("Unknown")));
            }

            let total_size = resp.content_length().unwrap_or(item.size);
            if total_size > 0 {
                item.size = total_size;
            }
            item.status = "running".into();
            item.started_at = now_ms();
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(
                &state.db_path,
                &profile_id,
                &item,
                None,
                Some(&remote_temp_path),
            );
            emit_transfer(&observer, "transfer:state", &item);

            // With no Content-Length the bytes so far are reported as the size.
            ssh::with_transfer_sftp(&state, &profile_id, |sftp| {
                let io = super::stall_watchdog::io_phase(&item.id, total_size > 0);
                let mut remote_file = sftp.create(Path::new(&remote_temp_path)).map_err(|e| e.to_string())?;

                // libssh2 waits for the answers to one write before the next: small ones cost a round trip each.
                const WRITE_AT_ONCE: usize = 4 * 1024 * 1024;
                let limits = transfer_limits_for_settings(&transfer_settings_for_profile(&state, &profile_id));
                let mut buffer = [0u8; 64 * 1024];
                let mut pending = Vec::with_capacity(WRITE_AT_ONCE);
                let mut last_write = Instant::now();
                let stop = || match worker.lock() {
                    Ok(flags) if flags.cancelled => Err("__CANCELLED__:Remote URL upload was cancelled.".to_string()),
                    Ok(flags) if flags.paused => Err("__PAUSED__:Remote URL upload was paused.".to_string()),
                    _ => Ok(()),
                };
                let mut total_transferred = 0u64;
                let mut last_emit = Instant::now();
                let mut speed = Speed::from(0);
                let mut window_start = Instant::now();
                let mut window_bytes = 0u64;

                let mut copy = || -> Result<(), String> {
                    loop {
                        stop()?;
                        let read_started = Instant::now();
                        let read = {
                            let _source = super::stall_watchdog::source_wait(&item.id);
                            resp.read(&mut buffer)
                        };
                        let bytes_read = match read {
                            Ok(n) => n,
                            Err(_) if read_started.elapsed() >= source_timeout => {
                                return Err(format!("The source URL sent no data for {source_secs} s"));
                            }
                            Err(e) => return Err(format!("HTTP stream read error: {e}")),
                        };
                        window_bytes += bytes_read as u64;
                        if bytes_read > 0 && window_start.elapsed() >= source_timeout {
                            if window_bytes < floor {
                                return Err(source_too_slow(window_bytes, source_secs, ""));
                            }
                            window_start = Instant::now();
                            window_bytes = 0;
                        }

                        pending.extend_from_slice(&buffer[..bytes_read]);
                        if bytes_read > 0 && pending.len() + buffer.len() <= WRITE_AT_ONCE && last_write.elapsed() < Duration::from_millis(200) {
                            continue;
                        }
                        let mut written = 0;
                        while written < pending.len() {
                            stop()?;
                            let count = match remote_file.write(&pending[written..]) {
                                Ok(count) => count,
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => 0,
                                Err(e) => return Err(e.to_string()),
                            };
                            if count == 0 {
                                thread::sleep(Duration::from_millis(1));
                                continue;
                            }
                            written += count;
                            total_transferred += count as u64;
                            // It comes through this PC, so both limits count.
                            apply_copy_bandwidth_limit(&state, limits, count);

                            if last_emit.elapsed() >= Duration::from_millis(100) || (total_size > 0 && total_transferred == total_size) {
                                item.speed = speed.now(total_transferred);
                                item.done = total_transferred;
                                item.size = if total_size > 0 { total_size } else { total_transferred };
                                last_emit = Instant::now();
                                emit_transfer(&observer, "transfer:progress", &item);
                            }
                        }
                        pending.clear();
                        last_write = Instant::now();
                        if bytes_read == 0 {
                            return Ok(());
                        }
                    }
                };
                let copied = copy();
                drop(io); // the last byte is in: finalizing is not watched
                drop(remote_file);
                if let Err(err) = copied {
                    if err.starts_with("__CANCELLED__:") || err.starts_with("__PAUSED__:") {
                        let _ = sftp.unlink(Path::new(&remote_temp_path)); // resuming starts again
                    }
                    return Err(err);
                }
                finalize_remote_upload(sftp, &remote_temp_path, &item.remote_path, total_transferred, None)?;
                Ok(total_transferred)
            })
        })();

        if client_stream_result.is_ok() {
            if let Ok(mut map) = URL_CHOICES.lock() {
                map.remove(&item.id);
            }
        }
        match client_stream_result {
            Ok(final_size) => {
                item.done = final_size;
                item.size = final_size;
                item.speed = 0;
                item.status = "completed".into();
                item.completed_at = Some(now_ms());
                item.updated_at = now_ms();
                item.error = None;
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    &profile_id,
                    &item,
                    None,
                    None,
                );
                emit_transfer(&observer, "transfer:completed", &item);
                finish(&observer, &state, &item.id);
            }
            Err(err) if err.starts_with("__CANCELLED__:") => {
                item.status = "cancelled".into();
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None);
                emit_transfer(&observer, "transfer:state", &item);
                finish(&observer, &state, &item.id);
            }
            Err(err) if err.starts_with("__PAUSED__:") => {
                item.status = "paused".into();
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None);
                emit_transfer(&observer, "transfer:state", &item);
                finish(&observer, &state, &item.id);
            }
            Err(err) => {
                retry_or_fail(
                    Arc::clone(&observer),
                    Arc::clone(&state),
                    item.clone(),
                    &profile_id,
                    None,
                    Some(remote_temp_path.clone()),
                    err,
                );
                finish(&observer, &state, &item.id);
            }
        }
    });
}

#[cfg(all(test, unix))]
mod tar_finalize_tests {
    use std::{fs, os::unix::fs::PermissionsExt};

    /// The real command: the live tests' server only imitates it.
    #[test]
    fn a_merged_folder_keeps_the_permissions_of_replaced_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (stage, dst) = (tmp.path().join("stage"), tmp.path().join("it's here"));
        let put = |path: std::path::PathBuf, text: &str, mode: u32| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        };
        put(stage.join("tree/a b"), "new", 0o644);
        put(stage.join("tree/sub/run.sh"), "new", 0o644);
        put(stage.join("tree/sub/first"), "new", 0o640);
        put(dst.join("a b"), "old", 0o600);
        put(dst.join("sub/run.sh"), "old", 0o755);
        put(dst.join("keep"), "theirs", 0o600);
        let text = |path: &std::path::Path| path.to_str().unwrap().to_string();
        let command = super::tar_finalize_command(&text(&stage.join("tree")), &text(&dst), &text(&stage), &text(tmp.path()), (3, 1, 9), false);
        let out = std::process::Command::new("sh").args(["-c", &command]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        for (name, content, mode) in [("a b", "new", 0o600), ("sub/run.sh", "new", 0o755), ("sub/first", "new", 0o640), ("keep", "theirs", 0o600)] {
            let path = dst.join(name);
            assert_eq!((fs::read_to_string(&path).unwrap().as_str(), fs::metadata(&path).unwrap().permissions().mode() & 0o777), (content, mode), "{name}");
        }
        assert!(!stage.exists());

        // `keep`: what is there stays and is counted, the rest arrives.
        for name in ["a b", "sub/run.sh", "sub/second", "later/third"] {
            put(stage.join("tree").join(name), "newer", 0o644);
        }
        let command = super::tar_finalize_command(&text(&stage.join("tree")), &text(&dst), &text(&stage), &text(tmp.path()), (4, 2, 20), true);
        let out = std::process::Command::new("sh").args(["-c", &format!("umask 002; {command}")]).output().unwrap();
        assert_eq!(out.status.code(), Some(45), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stderr).trim().replace(' ', ""), "FIRESEND_KEPT:2");
        for (name, content) in [("a b", "new"), ("sub/run.sh", "new"), ("sub/second", "newer"), ("later/third", "newer"), ("keep", "theirs")] {
            assert_eq!(fs::read_to_string(dst.join(name)).unwrap(), content, "{name}");
        }
        assert_eq!(fs::metadata(dst.join("later")).unwrap().permissions().mode() & 0o777, 0o755);
        assert!(!stage.exists());
    }
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    /// The answer to a block sent before counted as the answer to the removal: the channel could end before it was sent.
    #[tokio::test]
    async fn a_removal_waits_for_its_own_answer() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let status = |id: u32| [&9_u32.to_be_bytes()[..], &[sftp_pipeline::SSH_FXP_STATUS], &id.to_be_bytes(), &0_u32.to_be_bytes()].concat();
        server.write_all(&status(1)).await.unwrap();
        server.write_all(&status(2)).await.unwrap();
        let mut buf = Vec::new();
        let removal = framed_remove_file(&mut client, &mut buf, "/f");
        tokio::pin!(removal);
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut removal).await.is_err(), "it took another answer for its own");
        let mut head = [0; 9];
        server.read_exact(&mut head).await.unwrap();
        server.write_all(&status(u32::from_be_bytes(head[5..].try_into().unwrap()))).await.unwrap();
        removal.await.unwrap();
    }
}
