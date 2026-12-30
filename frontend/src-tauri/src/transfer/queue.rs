use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::app_db;
use crate::models::{
    ApiResponse, DownloadBatchRequest, DownloadRequest, RemoteCopyRequest,
    RemoteRelayRequest, RemoteUrlProbeResponse, RemoteUrlUploadRequest,
    TransferListItem, UploadRequest,
};
use crate::ssh::{self, shell_quote_posix};
use crate::mcp::security::McpLocalRoots;
use crate::state::AppState;
use crate::transfer_observer::TransferObserver;

use super::*;

#[allow(clippy::too_many_arguments)] // flat connection/transfer parameters mirror the callers; a struct adds churn, not clarity
pub(crate) fn queue_item(
    id: String,
    profile_id: String,
    name: String,
    direction: &str,
    local_path: Option<String>,
    remote_path: String,
    remote_source_path: Option<String>,
    source_profile_id: Option<String>,
    batch_id: Option<String>,
    batch_name: Option<String>,
    batch_kind: Option<String>,
    relative_path: Option<String>,
    size: u64,
    attempts: i64,
    status: &str,
) -> TransferListItem {
    let now = now_ms();
    TransferListItem {
        id,
        profile_id,
        name,
        direction: direction.into(),
        status: status.into(),
        local_path,
        remote_path,
        remote_source_path,
        source_profile_id,
        batch_id,
        batch_name,
        batch_kind,
        relative_path,
        local_temp_path: None,
        remote_temp_path: None,
        size,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: size == 0 && !matches!(status, "completed" | "skipped"),
        session_label: None,
        transport_mode: None,
        stream_count: None,
        folder_files: None,
        block_size: None,
        scheduler_lane: None,
        resume_capable: direction != "down_zip",
        error: None,
        attempts,
        started_at: now,
        updated_at: now,
    }
}

/// A download whose remote name is unsafe as a local path: recorded as failed, never queued.
pub(crate) fn rejected_download_item(
    profile_id: &str,
    name: String,
    remote_path: String,
    // Where it goes once a new try works; none for a name this PC cannot keep.
    local_path: Option<String>,
    batch: Option<(&str, &str)>,
    error: String,
) -> TransferListItem {
    let mut item = queue_item(
        Uuid::now_v7().to_string(),
        profile_id.to_string(),
        name,
        "down",
        local_path,
        remote_path,
        None,
        None,
        batch.map(|(id, _)| id.to_string()),
        batch.map(|(_, name)| name.to_string()),
        batch.map(|_| "folder_download".to_string()),
        None,
        0,
        0,
        "permanently_failed",
    );
    item.error = Some(error);
    item
}

/// An entry of a folder upload that cannot be read or has no place on the server: one failed row, the rest goes on.
fn rejected_upload_item(profile_id: &str, name: String, local: &Path, remote: String, (id, batch): (&str, &str), error: String) -> TransferListItem {
    let mut item = rejected_download_item(profile_id, name.clone(), remote, None, Some((id, batch)), error);
    item.direction = "up".into();
    item.local_path = Some(local.to_string_lossy().into_owned());
    item.batch_kind = Some("folder_upload".into());
    item.relative_path = Some(name);
    item
}

pub(crate) fn transfer_identity(
    direction: &str,
    profile_id: &str,
    local_path: Option<&str>,
    remote_path: &str,
    remote_source_path: Option<&str>,
    source_profile_id: Option<&str>,
) -> TransferIdentity {
    TransferIdentity {
        direction: direction.to_string(),
        profile_id: profile_id.to_string(),
        local_path: local_path.map(str::to_string),
        remote_path: normalize_remote_path(remote_path),
        remote_source_path: remote_source_path.map(|p| {
            if p.starts_with("http://") || p.starts_with("https://") || p.starts_with("ftp://") {
                p.to_string()
            } else {
                normalize_remote_path(p)
            }
        }),
        source_profile_id: source_profile_id.map(str::to_string),
    }
}

pub(crate) fn transfer_identity_from_item(item: &TransferListItem) -> TransferIdentity {
    transfer_identity(
        &item.direction,
        &item.profile_id,
        item.local_path.as_deref(),
        &item.remote_path,
        item.remote_source_path.as_deref(),
        item.source_profile_id.as_deref(),
    )
}

pub(crate) fn load_live_transfer_lookup(state: &AppState) -> HashMap<TransferIdentity, TransferListItem> {
    app_db::list_unfinished_transfers(&state.db_path)
        .unwrap_or_default()
        .into_iter()
        .fold(HashMap::new(), |mut lookup, item| {
            lookup
                .entry(transfer_identity_from_item(&item))
                .or_insert(item);
            lookup
        })
}

/// Takes out the files that are queued already. Only with the enqueue lock held: another request may be queueing the same.
fn leave_out_queued(state: &AppState, items: &mut Vec<TransferListItem>) {
    let queued = load_live_transfer_lookup(state);
    items.retain(|item| item.status != "queued" || is_lazy_marker(item) || !queued.contains_key(&transfer_identity_from_item(item)));
}

pub(crate) fn find_live_duplicate_transfer_with_lookup(
    lookup: &HashMap<TransferIdentity, TransferListItem>,
    direction: &str,
    profile_id: &str,
    local_path: Option<&str>,
    remote_path: &str,
    remote_source_path: Option<&str>,
    source_profile_id: Option<&str>,
) -> Option<TransferListItem> {
    lookup
        .get(&transfer_identity(
            direction,
            profile_id,
            local_path,
            remote_path,
            remote_source_path,
            source_profile_id,
        ))
        .cloned()
}

pub(crate) fn find_live_duplicate_transfer(
    state: &AppState,
    direction: &str,
    profile_id: &str,
    local_path: Option<&str>,
    remote_path: &str,
    remote_source_path: Option<&str>,
    source_profile_id: Option<&str>,
) -> Option<TransferListItem> {
    let lookup = load_live_transfer_lookup(state);
    find_live_duplicate_transfer_with_lookup(
        &lookup,
        direction,
        profile_id,
        local_path,
        remote_path,
        remote_source_path,
        source_profile_id,
    )
}

pub(crate) fn acquire_enqueue_lock<'a>(state: &'a AppState) -> Result<std::sync::MutexGuard<'a, ()>, String> {
    state
        .queue_enqueue_lock
        .lock()
        .map_err(|_| "Transfer queue lock poisoned".to_string())
}

pub(crate) fn collect_local_upload_entries(
    source_path: &Path,
    remote_dir: &str,
    batch_id: Option<&str>,
    batch_name: Option<&str>,
    relative_remote_path: String,
    output: &mut Vec<UploadQueueEntry>,
) -> Result<(), String> {
    let metadata = fs::metadata(source_path).map_err(|e| e.to_string())?;
    if metadata.is_dir() {
        let mut had_children = false;
        for child in fs::read_dir(source_path).map_err(|e| e.to_string())? {
            let child = child.map_err(|e| e.to_string())?;
            let child_name = crate::local_fs::utf8_child_name(&child.file_name(), source_path)?;
            let next_relative = archive_join(&relative_remote_path, &child_name);
            had_children = true;
            collect_local_upload_entries(
                &child.path(),
                remote_dir,
                batch_id,
                batch_name,
                next_relative,
                output,
            )?;
        }
        if !had_children {
            output.push(UploadQueueEntry {
                local_path: source_path.to_string_lossy().to_string(),
                remote_path: remote_join(remote_dir, &relative_remote_path),
                name: relative_remote_path.clone(),
                batch_id: batch_id.map(str::to_string),
                batch_name: batch_name.map(str::to_string),
                relative_path: batch_name
                    .and_then(|root| {
                        relative_remote_path
                            .strip_prefix(&format!("{root}/"))
                            .or_else(|| (relative_remote_path == root).then_some(""))
                    })
                    .map(str::to_string),
                size: 0,
                is_directory: true,
            });
        }
        return Ok(());
    }

    let relative_path = batch_name
        .and_then(|root| {
            relative_remote_path
                .strip_prefix(&format!("{root}/"))
                .or_else(|| (relative_remote_path == root).then_some(""))
        })
        .map(str::to_string);

    let display_name = if batch_id.is_some() {
        relative_path
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| relative_remote_path.clone())
    } else {
        source_path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("upload.bin")
            .to_string()
    };

    output.push(UploadQueueEntry {
        local_path: source_path.to_string_lossy().to_string(),
        remote_path: remote_join(remote_dir, &relative_remote_path),
        name: display_name,
        batch_id: batch_id.map(str::to_string),
        batch_name: batch_name.map(str::to_string),
        relative_path,
        size: metadata.len(),
        is_directory: false,
    });
    Ok(())
}

/// Deepest folder level the ZIP walk enters. Only a selected link to a folder is followed (once per real folder) and
/// links inside a folder never are, so a loop cannot happen; this only bounds a real tree that deep.
pub(crate) const ARCHIVE_MAX_DEPTH: usize = 256;

/// What the ZIP walk left out; named in the transfer's completion warning.
#[derive(Debug, Default)]
pub(crate) struct ArchiveSkips {
    pub(crate) folder_links: Vec<String>,
    broken_links: Vec<String>,
    too_deep: Vec<String>,
    /// Folders the server would not list.
    unreadable: Vec<String>,
    /// The folder of each skipped name that is not UTF-8 (a ZIP entry name is UTF-8).
    pub(crate) non_utf8: Vec<String>,
    /// Sockets, FIFOs and devices (archive paths): never opened, a FIFO's open blocks until a writer comes.
    pub(crate) special: Vec<String>,
    /// Selected folders whose real path was already walked through another selected item.
    repeated: Vec<String>,
    /// Real paths of the selected folders walked so far: each is walked once.
    walked: HashSet<PathBuf>,
}

/// The first 10 different paths of a list, and how many more there are.
pub(crate) fn shorten(paths: &[String]) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for path in paths {
        if !unique.contains(&path.as_str()) {
            unique.push(path);
        }
    }
    let shown = unique.iter().take(10).copied().collect::<Vec<_>>().join(", ");
    match unique.len() {
        n if n > 10 => format!("{shown} and {} more", n - 10),
        _ => shown,
    }
}

impl ArchiveSkips {
    /// `files`: the file entries in the archive, for the special-file summary.
    pub(crate) fn warning(&self, files: usize) -> Option<String> {
        use shorten as list;
        let mut parts = Vec::new();
        if !self.folder_links.is_empty() {
            parts.push(format!("Links to folders are not followed: {}.", list(&self.folder_links)));
        }
        if !self.broken_links.is_empty() {
            parts.push(format!("Links with a missing or unreadable target: {}.", list(&self.broken_links)));
        }
        if !self.unreadable.is_empty() {
            parts.push(format!("Folders that could not be read: {}.", list(&self.unreadable)));
        }
        if !self.too_deep.is_empty() {
            parts.push(format!("Folders more than {ARCHIVE_MAX_DEPTH} levels deep were skipped: {}.", list(&self.too_deep)));
        }
        if !self.repeated.is_empty() {
            parts.push(format!("Folders already in the archive through another selected item: {}.", list(&self.repeated)));
        }
        match self.non_utf8.len() {
            0 => {}
            1 => parts.push(format!("1 name that is not UTF-8 was skipped (in {}).", list(&self.non_utf8))),
            n => parts.push(format!("{n} names that are not UTF-8 were skipped (in {}).", list(&self.non_utf8))),
        }
        let count = |n: usize, word: &str| if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") };
        let mut sentences = Vec::new();
        if !self.special.is_empty() {
            let skipped = format!("{}: {}.", count(self.special.len(), "special file"), list(&self.special));
            sentences.push(match files {
                0 => format!("Skipped {skipped}"),
                n => format!("Downloaded {}, skipped {skipped}", count(n, "file")),
            });
        }
        if !parts.is_empty() {
            sentences.push(format!("Some items are not in the archive. {}", parts.join(" ")));
        }
        (!sentences.is_empty()).then(|| sentences.join(" "))
    }
}

/// Walks one selected remote item for "Download as ZIP" (`depth` 0): a folder gets a folder entry (so empty folders are
/// kept), a link to a file is stored as that file (one level, its target's size). A link to a folder is followed only
/// when it is the selected item, and each selected folder only once per real path; a link to a folder inside, a link
/// with no readable target and a socket, FIFO or device (seen by lstat/stat, never opened) are skipped and named.
fn collect_remote_archive_entries(
    lists: &mut FolderLists,
    remote_path: &str,
    archive_path: String,
    depth: usize,
    listed: Option<ssh2::FileStat>,
    output: &mut Vec<ArchiveSourceEntry>,
    skips: &mut ArchiveSkips,
) -> Result<(), String> {
    let sftp = lists.sftp;
    let path = Path::new(remote_path);
    // READDIR says what LSTAT would: one round trip less for each entry.
    let mut stat = match listed.filter(|stat| stat.perm.is_some()) {
        Some(stat) => stat,
        None => sftp.lstat(path).map_err(|e| e.to_string())?,
    };
    if stat.file_type().is_symlink() {
        stat = match sftp.stat(path) {
            Ok(target) if target.is_dir() && depth > 0 => {
                skips.folder_links.push(remote_path.to_string());
                return Ok(());
            }
            Ok(target) => target,
            Err(_) => {
                skips.broken_links.push(remote_path.to_string());
                return Ok(());
            }
        };
    }
    if is_special_file(stat.file_type()) {
        skips.special.push(archive_path);
        return Ok(());
    }
    if stat.is_dir() {
        if depth == 0 {
            // The loop guard for selected folders (links included); without a real path the given one stands in.
            let real = sftp.realpath(path).unwrap_or_else(|_| path.to_path_buf());
            if !skips.walked.insert(real) {
                skips.repeated.push(remote_path.to_string());
                return Ok(());
            }
        }
        if depth >= ARCHIVE_MAX_DEPTH {
            skips.too_deep.push(remote_path.to_string());
            return Ok(());
        }
        let children = match lists.list(remote_path, true) {
            Ok(children) => children,
            Err(err) if ssh::is_transient_sftp_error(&err) => return Err(err),
            Err(_) => {
                skips.unreadable.push(remote_path.to_string());
                return Ok(());
            }
        };
        output.push(ArchiveSourceEntry {
            remote_path: remote_path.to_string(),
            archive_path: archive_path.clone(),
            size: 0,
            is_dir: true,
            mtime: stat.mtime.and_then(|t| i64::try_from(t).ok()),
        });
        for (name, stat) in children {
            if name.contains(sftp_pipeline::is_raw_byte) {
                skips.non_utf8.push(remote_path.to_string());
                continue;
            }
            let child = remote_join(remote_path, &name);
            collect_remote_archive_entries(lists, &child, archive_join(&archive_path, &name), depth + 1, Some(stat), output, skips)?;
        }
        return Ok(());
    }

    output.push(ArchiveSourceEntry {
        remote_path: remote_path.to_string(),
        archive_path,
        size: stat.size.unwrap_or_default(),
        is_dir: false,
        mtime: stat.mtime.and_then(|t| i64::try_from(t).ok()),
    });
    Ok(())
}

/// Sockets, FIFOs, devices and unknown types. No type at all (a server that sends no permissions) reads as a file, as
/// before.
fn is_special_file(kind: ssh2::FileType) -> bool {
    use ssh2::FileType::*;
    matches!(kind, NamedPipe | CharDevice | BlockDevice | Socket) || matches!(kind, Other(bits) if bits != 0)
}

#[allow(dead_code)]
pub(crate) fn analyze_upload_entries(entries: &[UploadQueueEntry]) -> TreeStats {
    entries.iter().fold(TreeStats::default(), |mut stats, entry| {
        if entry.is_directory {
            stats.dir_count += 1;
        } else {
            stats.file_count += 1;
            stats.total_bytes = stats.total_bytes.saturating_add(entry.size);
        }
        let depth = entry
            .relative_path
            .as_deref()
            .map(|value| value.split('/').filter(|segment| !segment.is_empty()).count())
            .unwrap_or(0);
        stats.max_depth = stats.max_depth.max(depth);
        stats
    })
}

pub(crate) fn collect_local_tree_stats(path: &Path, depth: usize) -> Result<TreeStats, String> {
    let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
    if metadata.is_file() {
        return Ok(TreeStats {
            file_count: 1,
            dir_count: 0,
            total_bytes: metadata.len(),
            max_depth: depth,
            names: 0,
        });
    }

    let mut stats = TreeStats {
        file_count: 0,
        dir_count: 1,
        total_bytes: 0,
        max_depth: depth,
        names: 0,
    };
    for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let child_stats = collect_local_tree_stats(&entry.path(), depth + 1)?;
        stats.file_count = stats.file_count.saturating_add(child_stats.file_count);
        stats.dir_count = stats.dir_count.saturating_add(child_stats.dir_count);
        stats.total_bytes = stats.total_bytes.saturating_add(child_stats.total_bytes);
        stats.max_depth = stats.max_depth.max(child_stats.max_depth);
    }
    Ok(stats)
}

pub(crate) fn collect_local_tree_stats_bounded(path: &Path, depth: usize, max_files: u64) -> Result<TreeStats, String> {
    let mut stats = TreeStats {
        file_count: 0,
        dir_count: 0,
        total_bytes: 0,
        max_depth: depth,
        names: 0,
    };
    let mut stack = vec![(path.to_path_buf(), depth)];
    while let Some((curr_path, curr_depth)) = stack.pop() {
        if stats.file_count >= max_files {
            break;
        }
        let metadata = match fs::metadata(&curr_path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if metadata.is_file() {
            stats.file_count = stats.file_count.saturating_add(1);
            stats.total_bytes = stats.total_bytes.saturating_add(metadata.len());
            stats.max_depth = stats.max_depth.max(curr_depth);
        } else if metadata.is_dir() {
            stats.dir_count = stats.dir_count.saturating_add(1);
            stats.max_depth = stats.max_depth.max(curr_depth);
            if let Ok(entries) = fs::read_dir(&curr_path) {
                for entry in entries.flatten() {
                    stack.push((entry.path(), curr_depth + 1));
                    if stats.file_count >= max_files {
                        break;
                    }
                }
            }
        }
    }
    Ok(stats)
}

pub(crate) fn collect_remote_tree_stats(
    sftp: &ssh2::Sftp,
    remote_path: &str,
    depth: usize,
) -> Result<TreeStats, String> {
    let stat = sftp.stat(Path::new(remote_path)).map_err(|e| e.to_string())?;
    if !ssh::is_directory_stat(&stat) {
        return Ok(TreeStats {
            file_count: 1,
            dir_count: 0,
            total_bytes: stat.size.unwrap_or_default(),
            max_depth: depth,
            names: 0,
        });
    }

    let mut stats = TreeStats {
        file_count: 0,
        dir_count: 1,
        total_bytes: 0,
        max_depth: depth,
        names: 0,
    };
    for (name, child_path, _) in ssh::list_children(sftp, remote_path)? {
        let child_stats = collect_remote_tree_stats(sftp, &child_path, depth + 1)?;
        stats.file_count = stats.file_count.saturating_add(child_stats.file_count);
        stats.dir_count = stats.dir_count.saturating_add(child_stats.dir_count);
        stats.total_bytes = stats.total_bytes.saturating_add(child_stats.total_bytes);
        stats.max_depth = stats.max_depth.max(child_stats.max_depth);
    }
    Ok(stats)
}

pub(crate) fn trimmed_batch_relative(batch_name: &str, relative_path: &str) -> Option<String> {
    relative_path
        .strip_prefix(&format!("{batch_name}/"))
        .or_else(|| (relative_path == batch_name).then_some(""))
        .map(str::to_string)
}

/// The upload conflict policy for one file whose target is `remote_path`, at enqueue: `Some(path)` uploads to `path`
/// (the target itself when it is free or the policy is Overwrite/unset; under Rename the first free "name (n).ext"),
/// `None` skips the file (Skip and the target exists). The engine applies Skip/Rename again when it finalizes
/// (`upload::finalize_upload_no_clobber`), for a target that appears after this check.
pub(crate) fn upload_conflict_target(sftp: &ssh2::Sftp, policy: Option<ConflictPolicy>, remote_path: &str) -> Option<String> {
    match policy {
        Some(ConflictPolicy::Skip) if sftp.lstat(Path::new(remote_path)).is_ok() => None,
        Some(ConflictPolicy::Rename) => Some(resolve_available_remote_path(sftp, remote_path)),
        _ => Some(remote_path.to_string()),
    }
}

pub(crate) fn stored_upload_policy(policy: Option<ConflictPolicy>) -> Option<&'static str> {
    match policy {
        Some(ConflictPolicy::Skip) => Some("skip"),
        Some(ConflictPolicy::Rename) => Some("rename"),
        _ => None,
    }
}

/// What this server is set to do with a file that is already there: "skip", "rename" or "overwrite".
pub fn conflict_rule(state: &AppState, profile_id: &str, upload: bool) -> &'static str {
    let settings = transfer_settings_for_profile(state, profile_id);
    let policy = if upload { settings.upload_conflict_policy } else { settings.download_conflict_policy };
    match parse_conflict_policy(policy.as_deref()) {
        Some(ConflictPolicy::Skip) => "skip",
        Some(ConflictPolicy::Rename) => "rename",
        _ => "overwrite",
    }
}

/// `Ok(false)`: a file, or nothing there (some servers call that a failure). Where the server does not let us look it is an
/// error: a guess would send files elsewhere.
pub fn remote_is_folder(state: &AppState, profile_id: &str, path: &str) -> Result<bool, String> {
    folder_or_size(state, profile_id, path).map(|(folder, _)| folder)
}

/// `remote_is_folder`, and the size of a file that is there.
pub fn folder_or_size(state: &AppState, profile_id: &str, path: &str) -> Result<(bool, u64), String> {
    match remote_stats(state, profile_id, sftp_pipeline::SSH_FXP_STAT, vec![path.to_string()])?.remove(0) {
        Ok(stat) => Ok((ssh::is_dir_mode(stat.permissions.unwrap_or(0)), stat.size.unwrap_or(0))),
        Err((3, _)) => Err(format!("{path}: the server does not allow to look there")),
        Err(_) => Ok((false, 0)),
    }
}

/// Makes the folders, parents first, and returns those that are not there afterwards. Only what the server refused to
/// make is looked at: most often it is there already.
pub fn make_remote_folders(state: &AppState, profile_id: &str, mut paths: Vec<String>) -> Result<Vec<String>, String> {
    let depth = |path: &String| path.matches('/').count();
    paths.sort_by_key(depth);
    let mut refused = Vec::new();
    if let Some(remote) = crate::remote::for_profile(state, profile_id)? {
        for level in paths.chunk_by(|a, b| depth(a) == depth(b)) {
            for (path, made) in level.iter().zip(remote.ensure_dirs(level)) {
                match made {
                    Ok(_) => {}
                    Err(crate::remote::RemoteError::Refused(_)) => refused.push(path.clone()),
                    Err(err) => return Err(err.to_string()),
                }
            }
        }
        return Ok(refused);
    }
    for level in paths.chunk_by(|a, b| depth(a) == depth(b)) {
        let made = remote_stats(state, profile_id, sftp_pipeline::SSH_FXP_MKDIR, level.to_vec())?;
        refused.extend(level.iter().zip(made).filter(|(_, reply)| !matches!(reply, Err((sftp_pipeline::SSH_FX_OK, _)))).map(|(path, _)| path.clone()));
    }
    if refused.is_empty() {
        return Ok(refused);
    }
    let there = remote_stats(state, profile_id, sftp_pipeline::SSH_FXP_STAT, refused.clone())?;
    let is_folder = |reply: StatReply| reply.is_ok_and(|stat| ssh::is_dir_mode(stat.permissions.unwrap_or(0)));
    Ok(refused.into_iter().zip(there).filter_map(|(path, reply)| (!is_folder(reply)).then_some(path)).collect())
}

/// An upload started without the queue (CLI `put`): the profile's upload conflict policy is applied to the item the
/// way the queue applies it (`upload_conflict_target`). `Ok(false)`: skip it (Skip, the target exists). Otherwise
/// `item.remote_path` is the target to upload to and, under Skip/Rename, the item is stored with its policy so the
/// engine applies it again at finalize.
pub fn prepare_direct_upload(state: &AppState, profile_id: &str, item: &mut TransferListItem) -> Result<bool, String> {
    let policy = parse_conflict_policy(transfer_settings_for_profile(state, profile_id).upload_conflict_policy.as_deref());
    let Some(stored) = stored_upload_policy(policy) else {
        return Ok(true);
    };
    // Another kind of server: its engine applies the stored rule itself.
    if crate::remote::for_profile(state, profile_id)?.is_some() {
        let row = TransferListItem { status: "running".into(), ..item.clone() };
        app_db::upsert_queued_transfers(&state.db_path, profile_id, &[row], None, Some(stored), false)?;
        return Ok(true);
    }
    let wanted = item.remote_path.clone();
    let asked = ssh::should_use_russh(state, profile_id).then(|| {
        crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, move |mut stream| async move {
            Ok(match policy {
                Some(ConflictPolicy::Rename) => Some(russh_resolve_available_remote_path(&mut stream, &wanted).await?),
                _ => (!crate::russh_client::russh_remote_exists(&mut stream, &wanted).await?).then_some(wanted),
            })
        })
    });
    let target = match asked {
        Some(Ok(target)) => target,
        _ => ssh::with_transfer_sftp(state, profile_id, |sftp| Ok(upload_conflict_target(sftp, policy, &item.remote_path)))?,
    };
    let Some(target) = target else {
        return Ok(false);
    };
    item.remote_path = target;
    // Stored as running: the row is the caller's own transfer, never one for a queue to claim.
    let row = TransferListItem { status: "running".into(), ..item.clone() };
    app_db::upsert_queued_transfers(&state.db_path, profile_id, std::slice::from_ref(&row), None, Some(stored), false)?;
    Ok(true)
}

/// Runs one row now, without the queue: a transfer of the command line, on whatever kind of server.
pub fn run_direct(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, item: TransferListItem) {
    let profile_id = item.profile_id.clone();
    if let Some(remote) = crate::remote::for_profile(&state, &profile_id).transpose() {
        super::other::run(observer, state, item, remote);
    } else if item.direction == "up" {
        run_upload(observer, state, item, profile_id);
    } else {
        let dir = item.local_path.as_deref().and_then(|p| Path::new(p).parent()).unwrap_or(Path::new(".")).to_string_lossy().into_owned();
        run_download(observer, state, item, profile_id, dir);
    }
}

/// What is at each path (`None`: nothing). russh asks for all of them at once; an ssh2 item uses the scan's own channel,
/// because a second session of the same pool may not come while this one is held.
fn stat_all(state: &AppState, profile_id: &str, sftp: &ssh2::Sftp, paths: &[String]) -> Result<Vec<Option<u32>>, String> {
    if paths.len() > 1 && ssh::should_use_russh(state, profile_id) {
        let replies = remote_stats(state, profile_id, sftp_pipeline::SSH_FXP_STAT, paths.to_vec())?;
        return Ok(replies.into_iter().map(|reply| reply.ok().map(|attrs| attrs.permissions.unwrap_or(0))).collect());
    }
    Ok(paths.iter().map(|path| sftp.stat(Path::new(path)).ok().map(|stat| stat.perm.unwrap_or(0))).collect())
}

/// Creates folders whose parent exists: `Ok(true)` new, `Ok(false)` it was there.
fn make_folders(state: &AppState, profile_id: &str, sftp: &ssh2::Sftp, paths: Vec<String>) -> Result<Vec<Result<bool, String>>, String> {
    let mut made: Vec<Result<bool, String>> = if paths.len() > 1 && ssh::should_use_russh(state, profile_id) {
        let replies = remote_stats(state, profile_id, sftp_pipeline::SSH_FXP_MKDIR, paths.clone())?;
        replies
            .into_iter()
            .map(|reply| match reply {
                Err((0, _)) => Ok(true),
                Err((code, text)) => Err(if text.is_empty() { format!("SFTP status {code}") } else { text }),
                Ok(_) => Err("unexpected answer".into()),
            })
            .collect()
    } else {
        paths.iter().map(|path| sftp.mkdir(Path::new(path), 0o755).map(|_| true).map_err(|e| e.to_string())).collect()
    };
    let refused: Vec<usize> = (0..made.len()).filter(|&n| made[n].is_err()).collect();
    let there = stat_all(state, profile_id, sftp, &refused.iter().map(|&n| paths[n].clone()).collect::<Vec<_>>())?;
    for (n, mode) in refused.into_iter().zip(there) {
        if mode.is_some_and(ssh::is_dir_mode) {
            made[n] = Ok(false);
        }
    }
    Ok(made)
}

pub(super) fn check_scan(state: &AppState, id: &str) -> Result<(), String> {
    match should_pause_or_cancel(state, id) {
        Some((false, false)) => Ok(()),
        _ => Err("Folder scan stopped".into()),
    }
}

pub(super) fn flush_lazy_transfer_batch(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    marker: &TransferListItem,
    pending: &mut Vec<TransferListItem>,
    mcp_roots: Option<&McpLocalRoots>,
    policy: Option<ConflictPolicy>,
) -> Result<(), String> {
    if pending.is_empty() {
        return Ok(());
    }

    let _enqueue_guard = acquire_enqueue_lock(state)?;
    check_scan(state, &marker.id)?;
    // Another folder read at the same time may hold the same files. Only then: with a long queue the look takes a while.
    if app_db::other_folder_scans(&state.db_path, &marker.id)? {
        leave_out_queued(state, pending);
    }
    let profile_id = &marker.profile_id;
    let stored_policy = stored_upload_policy(policy);
    let keep_mtime = app_db::transfer_keeps_mtime(&state.db_path, &marker.id);
    if mcp_roots.is_some() || stored_policy.is_some() || keep_mtime {
        app_db::upsert_queued_transfers(&state.db_path, profile_id, pending, mcp_roots, stored_policy, keep_mtime)?;
    } else {
        app_db::upsert_new_transfers(&state.db_path, profile_id, pending)?;
    }
    for item in pending.drain(..) {
        if let Ok(payload) = serde_json::to_value(&item) {
            state.progress_batcher.push(item.id.clone(), payload);
        }
    }
    drop(_enqueue_guard);
    maybe_start_next(Arc::clone(observer), Arc::clone(state));
    Ok(())
}

/// "3 entries were not uploaded: a (link), b (link), c (not a file)", at most five by name.
fn left_out_text(left_out: &[(String, &str)]) -> Option<String> {
    let named: Vec<String> = left_out.iter().take(5).map(|(name, why)| format!("{name} ({why})")).collect();
    let more = if left_out.len() > 5 { ", ..." } else { "" };
    let what = if left_out.len() == 1 { "entry was" } else { "entries were" };
    (!named.is_empty()).then(|| format!("{} {what} not uploaded: {}{more}", left_out.len(), named.join(", ")))
}

pub(super) fn finalize_lazy_marker(
    observer: &dyn TransferObserver,
    state: &Arc<AppState>,
    profile_id: &str,
    mut marker: TransferListItem,
    (queued_count, queued_bytes): (u64, u64),
    left_out: &[(String, &str)],
    result: Result<(), String>,
) {
    let Ok(guard) = acquire_enqueue_lock(state) else { return };
    let Ok(row) = get_transfer(state, &marker.id) else { return };
    if !matches!(row.status.as_str(), "running" | "connecting") {
        return;
    }
    marker.done = queued_bytes;
    marker.size = queued_bytes;
    marker.indeterminate = false;
    marker.updated_at = now_ms();
    let event = if let Some((_, cancelled)) = should_pause_or_cancel(state, &marker.id).filter(|(p, c)| *p || *c) {
        marker.status = if cancelled { "cancelled" } else { "paused" }.into();
        "transfer:state"
    } else if let Err(err) = result {
        marker.status = "permanently_failed".into();
        marker.error = Some(format!("Lazy folder scan failed after queueing {queued_count} item(s): {err}"));
        "transfer:error"
    } else {
        marker.status = "completed".into();
        marker.error = left_out_text(left_out);
        marker.completed_at = Some(marker.updated_at);
        marker.duration_ms = Some((marker.updated_at - marker.started_at).max(0));
        "transfer:completed"
    };
    let stored = app_db::upsert_transfer(&state.db_path, profile_id, &marker, None, None);
    drop(guard);
    if stored.is_ok() {
        emit_transfer(observer, event, &marker);
    }
}

pub(crate) fn is_lazy_marker(item: &TransferListItem) -> bool {
    matches!(item.batch_kind.as_deref(), Some("folder_upload_lazy" | "folder_download_lazy"))
}

/// A folder inside a folder transfer that could not be read the first time: its row becomes a folder row of its own,
/// which is read now.
pub(crate) fn scan_again_as_folder(observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, mut item: TransferListItem) {
    if let Some(name) = item.remote_path.trim_end_matches('/').rsplit('/').next() {
        item.name = name.to_string();
    }
    item.batch_kind = Some(format!("folder_{}load_lazy", item.direction));
    item.batch_id = Some(Uuid::now_v7().to_string());
    item.batch_name = Some(item.name.clone());
    item.relative_path = None;
    item.status = "connecting".into();
    item.done = 0;
    item.speed = 0;
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, &item.profile_id, &item, None, None);
    scan_lazy_folder(observer, state, item);
}

fn lazy_marker(profile_id: &str, name: String, direction: &str, local: String, remote: String) -> TransferListItem {
    let kind = if direction == "up" { "folder_upload_lazy" } else { "folder_download_lazy" };
    queue_item(
        Uuid::now_v7().to_string(), profile_id.into(), name.clone(), direction, Some(local), remote,
        None, None, Some(Uuid::now_v7().to_string()), Some(name), Some(kind.into()), None, 0, 0, "queued",
    )
}

pub(crate) fn run_lazy_folder(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, marker: TransferListItem) {
    thread::spawn(move || {
        let id = marker.id.clone();
        scan_lazy_folder(&observer, &state, marker);
        forget_worker(&state, &id);
        maybe_start_next(observer, state);
    });
}

pub(crate) fn scan_lazy_folder(observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, mut marker: TransferListItem) {
    let profile_id = marker.profile_id.clone();
    let id = marker.id.clone();
    if let Err(err) = check_scan(state, &id) {
        finalize_lazy_marker(observer.as_ref(), state, &profile_id, marker, (0, 0), &[], Err(err));
        return;
    }
    let mut queued_count = 0_u64;
    let mut queued_bytes = 0_u64;
    let mut left_out: Vec<(String, &str)> = Vec::new();
    let mut pending = Vec::with_capacity(LAZY_TRANSFER_BATCH_SIZE);
    let mut last_flush = Instant::now().checked_sub(LAZY_TRANSFER_BATCH_INTERVAL).unwrap_or_else(Instant::now);
    let result = ssh::with_transfer_sftp(state, &profile_id, |sftp| {
        if app_db::bulk_set_transfer_status(&state.db_path, Some(std::slice::from_ref(&id)), &["connecting"], "running")? != 1 {
            return Ok(());
        }
        marker.status = "running".into();
        set_transfer_telemetry(&mut marker, "lazy_manifest", 1, 0, "metadata_stream");
        emit_transfer(observer.as_ref(), "transfer:state", &marker);
        check_scan(state, &id)?;
        let batch_id = marker.batch_id.clone().ok_or("Missing folder batch")?;
        let batch_name = marker.name.clone();
        let local = PathBuf::from(marker.local_path.as_deref().ok_or("Missing folder path")?);
        let policy = queued_upload_policy(state, &id)?;
        let mcp_roots = app_db::get_transfer_mcp_roots(&state.db_path, &id)?;
        let skip_zero_byte_files = transfer_settings_for_profile(state, &profile_id).skip_zero_byte_files == Some(true);
        let mut lookup = load_live_transfer_lookup(state);
        // A completed child is no longer live, and Rename may have changed its destination.
        let stored = app_db::with_read_conn(&state.db_path, |conn| {
            let mut stmt = conn.prepare(
                "SELECT CASE WHEN direction = 'up' THEN local_path ELSE remote_path END FROM transfer_queue
                 WHERE batch_id = ?1 AND id <> ?2 AND status <> 'cancelled'",
            ).map_err(|e| e.to_string())?;
            let rows = stmt.query_map(rusqlite::params![batch_id, id], |row| {
                let path = row.get::<_, String>(0)?;
                Ok(if marker.direction == "up" { path } else { normalize_remote_path(&path) })
            }).map_err(|e| e.to_string())?;
            rows.collect::<Result<HashSet<_>, _>>().map_err(|e| e.to_string())
        })?;
        let flush = |pending: &mut Vec<TransferListItem>| flush_lazy_transfer_batch(observer, state, &marker, pending, mcp_roots.as_ref(), policy);
        if marker.direction == "up" {
            let remote_dir = remote_parent(&marker.remote_path).ok_or("Missing upload parent")?;
            let remote_root = remote_join(&remote_dir, &batch_name);
            // Creates every folder on the way, this one included.
            ssh::create_remote_parent_dirs(sftp, &remote_root)?;
            // A folder is on the stack only once it exists on the server; `true`: this scan made it, so it is empty.
            let mut stack = vec![(local, batch_name.clone(), false)];

            while let Some((folder, relative_folder, new)) = stack.pop() {
                check_scan(state, &id)?;
                // MCP folder upload: each folder is re-checked before it is listed (each file again at the engine).
                if let Some(roots) = &mcp_roots {
                    roots.guard().check(&folder)?;
                }
                let failed = |local: &Path, relative: &str, error: String| {
                    let name = trimmed_batch_relative(&batch_name, relative).unwrap_or_default();
                    rejected_upload_item(&profile_id, name, local, remote_join(&remote_dir, relative), (&batch_id, &batch_name), error)
                };
                let mut names = Vec::new();
                let listed = fs::read_dir(&folder).and_then(|entries| {
                    for entry in entries {
                        names.push(entry?.file_name());
                    }
                    Ok(())
                });
                if let Err(err) = listed {
                    if relative_folder == batch_name {
                        return Err(format!("Cannot list {}: {err}", folder.display()));
                    }
                    // One such entry must not cost the rest of the folder; what was listed before it is still sent.
                    if !stored.contains(folder.to_string_lossy().as_ref()) {
                        pending.push(failed(&folder, &relative_folder, format!("Cannot list this folder: {err}")));
                    }
                } else if names.is_empty() && !stored.contains(folder.to_string_lossy().as_ref()) {
                    let relative_path = trimmed_batch_relative(&batch_name, &relative_folder);
                    let item = queue_item(
                        Uuid::now_v7().to_string(),
                        profile_id.clone(),
                        relative_path.clone().filter(|value| !value.is_empty()).unwrap_or_else(|| relative_folder.clone()),
                        "up",
                        Some(folder.to_string_lossy().to_string()),
                        remote_join(&remote_dir, &relative_folder),
                        None,
                        None,
                        Some(batch_id.clone()),
                        Some(batch_name.clone()),
                        Some("folder_upload".into()),
                        relative_path,
                        0,
                        0,
                        "completed",
                    );
                    pending.push(item);
                }

                names.sort();
                let (mut files, mut folders) = (Vec::new(), Vec::new());
                for name in names {
                    let path = folder.join(&name);
                    let found = crate::local_fs::utf8_child_name(&name, &folder)
                        .and_then(|name| fs::symlink_metadata(&path).map(|m| (name, m)).map_err(|e| e.to_string()));
                    let relative = archive_join(&relative_folder, &name.to_string_lossy());
                    match found {
                        Err(err) if !stored.contains(path.to_string_lossy().as_ref()) => pending.push(failed(&path, &relative, err)),
                        Err(_) => {}
                        // A link can lead outside the upload root.
                        Ok((_, meta)) if meta.file_type().is_symlink() => left_out.push((relative, "link")),
                        Ok((_, meta)) if meta.is_dir() => folders.push((path, relative)),
                        // Reading a pipe or a socket (Linux) never ends.
                        Ok((_, meta)) if !meta.is_file() => left_out.push((relative, "not a file")),
                        Ok((_, meta)) if skip_zero_byte_files && meta.len() == 0 => {}
                        Ok(_) if stored.contains(path.to_string_lossy().as_ref()) => {}
                        Ok((_, meta)) => files.push((path, relative, meta.len())),
                    }
                }

                let mut targets: Vec<String> = files.iter().map(|(_, relative, _)| remote_join(&remote_dir, relative)).collect();
                let check = !new && matches!(policy, Some(ConflictPolicy::Skip | ConflictPolicy::Rename));
                let taken = if check { stat_all(state, &profile_id, sftp, &targets)? } else { Vec::new() };
                let mut target_free: Vec<bool> = taken.iter().map(Option::is_none).collect();
                target_free.resize(files.len(), true);
                for ((path, relative, size), (target, free)) in files.into_iter().zip(targets.iter_mut().zip(target_free)) {
                    if !free {
                        if policy == Some(ConflictPolicy::Skip) {
                            continue;
                        }
                        *target = resolve_available_remote_path(sftp, target);
                    }
                    let local_path = path.to_string_lossy();
                    if find_live_duplicate_transfer_with_lookup(&lookup, "up", &profile_id, Some(&local_path), target, None, None).is_some() {
                        continue;
                    }
                    let relative_path = trimmed_batch_relative(&batch_name, &relative);
                    let item = queue_item(
                        Uuid::now_v7().to_string(),
                        profile_id.clone(),
                        relative_path.clone().filter(|value| !value.is_empty()).unwrap_or(relative),
                        "up",
                        Some(local_path.to_string()),
                        target.clone(),
                        None,
                        None,
                        Some(batch_id.clone()),
                        Some(batch_name.clone()),
                        Some("folder_upload".into()),
                        relative_path,
                        size,
                        0,
                        "queued",
                    );
                    lookup.insert(transfer_identity_from_item(&item), item.clone());
                    queued_count = queued_count.saturating_add(1);
                    queued_bytes = queued_bytes.saturating_add(item.size);
                    pending.push(item);

                    if pending.len() >= LAZY_TRANSFER_BATCH_SIZE || last_flush.elapsed() >= LAZY_TRANSFER_BATCH_INTERVAL {
                        flush(&mut pending)?;
                        last_flush = Instant::now();
                    }
                }

                check_scan(state, &id)?;
                let made = make_folders(state, &profile_id, sftp, folders.iter().map(|(_, relative)| remote_join(&remote_dir, relative)).collect())?;
                let mut next = Vec::new();
                for ((path, relative), made) in folders.into_iter().zip(made) {
                    match made {
                        Ok(new) => next.push((path, relative, new)),
                        Err(err) if !stored.contains(path.to_string_lossy().as_ref()) => {
                            pending.push(failed(&path, &relative, format!("Could not create the folder on the server: {err}")));
                        }
                        Err(_) => {}
                    }
                }
                stack.extend(next.into_iter().rev());
            }
        } else {
            let local_root = local.parent().ok_or("Missing download parent")?;
            let mut lists = FolderLists::new(state, &profile_id, sftp, &marker.remote_path);
            // With each entry whether a link leads to it, and the real folders it lies in, shared by a folder's entries
            // (see `ssh::enter_folder`).
            type Found = (String, PathBuf, Option<ssh2::FileStat>, bool, Arc<Vec<String>>);
            let mut stack: Vec<Found> =
                vec![(marker.remote_path.clone(), PathBuf::from(local.file_name().ok_or("Missing folder name")?), None, true, Arc::default())];

            while let Some((remote_path, relative_local_path, listed, below_root, above)) = stack.pop() {
                check_scan(state, &id)?;
                let listed = listed_plain_entry(listed);
                let plain = listed.is_some();
                let is_root = above.is_empty();
                let below_root = below_root && (plain || is_root);
                // One entry that cannot be downloaded must not cost the rest of the folder; a second scan does not list it again.
                let reject = |pending: &mut Vec<TransferListItem>, error: String| {
                    if !stored.contains(&normalize_remote_path(&remote_path)) {
                        let name = trimmed_batch_relative(&batch_name, &normalize_remote_path(&relative_local_path.to_string_lossy()));
                        let local = local_root.join(&relative_local_path).to_string_lossy().into_owned();
                        pending.push(rejected_download_item(&profile_id, name.unwrap_or_default(), remote_path.clone(), Some(local), Some((&batch_id, &batch_name)), error));
                    }
                };
                let stat = match listed {
                    Some(stat) => Some(stat),
                    None if is_root => Some(sftp.stat(Path::new(&remote_path)).map_err(|e| e.to_string())?),
                    None => match ssh::stat_found(sftp, &remote_path) {
                        Ok(stat) => stat,
                        Err(err) => {
                            reject(&mut pending, err);
                            continue;
                        }
                    },
                };
                let mode = stat.as_ref().and_then(|stat| stat.perm).unwrap_or(0);
                let inside = if ssh::is_dir_mode(mode) { ssh::enter_folder(sftp, &remote_path, plain, &above) } else { None };
                let refused = match &stat {
                    None => Some(ssh::LINK_TO_NOTHING),
                    Some(_) if ssh::is_special_mode(mode) => Some(ssh::SPECIAL_FILE),
                    Some(_) if ssh::is_dir_mode(mode) && inside.is_none() => Some(ssh::LINK_LOOP),
                    Some(_) => None,
                };
                let (Some(stat), None) = (stat, refused) else {
                    reject(&mut pending, refused.unwrap_or_default().to_string());
                    continue;
                };
                if let Some(inside) = inside {
                    let inside = Arc::new(inside);
                    let full_local_dir = local_root.join(&relative_local_path);
                    let made = match &mcp_roots {
                        Some(roots) => roots.guard().create_dir_all(&full_local_dir),
                        None => fs::create_dir_all(&full_local_dir).map_err(|e| e.to_string()),
                    };
                    match made {
                        Ok(()) => {}
                        Err(err) if is_root => return Err(err),
                        Err(err) => {
                            reject(&mut pending, format!("Cannot create this folder: {err}"));
                            continue;
                        }
                    }
                    check_scan(state, &id)?;
                    let children = match lists.list(&remote_path, below_root) {
                        Ok(children) => children,
                        Err(err) if is_root => return Err(err),
                        Err(err) => {
                            reject(&mut pending, format!("Cannot list this folder: {err}"));
                            continue;
                        }
                    };
                    let had_children = !children.is_empty();
                    let mut taken = std::collections::HashSet::new();
                    let mut next = Vec::new();
                    for (name, child_stat) in children {
                        match local_name_for_remote(&name) {
                            Ok(safe) => next.push((
                                remote_join(&remote_path, &name),
                                relative_local_path.join(local_sibling_name(safe, &mut taken)),
                                Some(child_stat),
                                below_root,
                                Arc::clone(&inside),
                            )),
                            Err(err) => pending.push(rejected_download_item(
                                &profile_id,
                                name.clone(),
                                remote_join(&remote_path, &name),
                                None,
                                Some((&batch_id, &batch_name)),
                                err,
                            )),
                        }
                    }
                    stack.extend(next.into_iter().rev());
                    if !had_children && !stored.contains(&normalize_remote_path(&remote_path)) {
                        let relative_path = normalize_remote_path(&relative_local_path.to_string_lossy());
                        let trimmed_relative_path = trimmed_batch_relative(&batch_name, &relative_path);
                        let item = queue_item(
                            Uuid::now_v7().to_string(),
                            profile_id.clone(),
                            trimmed_relative_path
                                .clone()
                                .filter(|value| !value.is_empty())
                                .unwrap_or_else(|| relative_path.clone()),
                            "down",
                            Some(full_local_dir.to_string_lossy().to_string()),
                            remote_path,
                            None,
                            None,
                            Some(batch_id.clone()),
                            Some(batch_name.clone()),
                            Some("folder_download".into()),
                            trimmed_relative_path,
                            0,
                            0,
                            "completed",
                        );
                        pending.push(item);
                    }
                    continue;
                }

                // Only a size the server reported as 0; a missing size is not skipped.
                if stored.contains(&normalize_remote_path(&remote_path)) || (skip_zero_byte_files && stat.size == Some(0)) {
                    continue;
                }
                let relative_path = normalize_remote_path(&relative_local_path.to_string_lossy());
                let trimmed_relative_path = trimmed_batch_relative(&batch_name, &relative_path);
                let mut final_local_path = local_root.join(&relative_local_path).to_string_lossy().to_string();
                if Path::new(&final_local_path).exists() {
                    match policy {
                        Some(ConflictPolicy::Overwrite) | None => {}
                        Some(ConflictPolicy::Skip) => continue,
                        Some(ConflictPolicy::Rename) => {
                            final_local_path = resolve_available_local_path(&final_local_path);
                        }
                    }
                }

                if find_live_duplicate_transfer_with_lookup(
                    &lookup,
                    "down",
                    &profile_id,
                    Some(&final_local_path),
                    &remote_path,
                    None,
                    None,
                )
                .is_some()
                {
                    continue;
                }

                let item = queue_item(
                    Uuid::now_v7().to_string(),
                    profile_id.clone(),
                    trimmed_relative_path
                        .clone()
                        .filter(|value| !value.is_empty())
                        .unwrap_or_else(|| relative_path.clone()),
                    "down",
                    Some(final_local_path),
                    remote_path,
                    None,
                    None,
                    Some(batch_id.clone()),
                    Some(batch_name.clone()),
                    Some("folder_download".into()),
                    trimmed_relative_path,
                    stat.size.unwrap_or_default(),
                    0,
                    "queued",
                );
                lookup.insert(transfer_identity_from_item(&item), item.clone());
                queued_count = queued_count.saturating_add(1);
                queued_bytes = queued_bytes.saturating_add(item.size);
                pending.push(item);

                if pending.len() >= LAZY_TRANSFER_BATCH_SIZE || last_flush.elapsed() >= LAZY_TRANSFER_BATCH_INTERVAL {
                    flush(&mut pending)?;
                    last_flush = Instant::now();
                }
            }
        }
        flush(&mut pending)
    });
    finalize_lazy_marker(observer.as_ref(), state, &profile_id, marker, (queued_count, queued_bytes), &left_out, result);
}

fn real_copy_destination(sftp: &ssh2::Sftp, dest: &str) -> Result<String, String> {
    let mut parent = dest.to_string();
    let mut missing = Vec::new();
    loop {
        match sftp.lstat(Path::new(&parent)) {
            Ok(_) => break,
            Err(err) if matches!(err.code(), ssh2::ErrorCode::SFTP(2 | 10)) && parent != "/" && parent != "." => {
                let name = remote_basename(&parent);
                if name == ".." {
                    return Err(format!("Cannot resolve the destination {dest}"));
                }
                missing.push(name);
                parent = remote_parent(&parent).unwrap_or_else(|| ".".into());
            }
            Err(err) => return Err(format!("Cannot check {parent}: {err}")),
        }
    }
    let real = sftp.realpath(Path::new(&parent)).map_err(|e| e.to_string())?;
    Ok(missing.iter().rev().fold(real.to_string_lossy().into_owned(), |dir, name| remote_join(&dir, name)))
}

/// What a copy of server files and folders consists of, in the order found: a folder comes before what is in it.
struct CopyWalk<'a> {
    state: &'a Arc<AppState>,
    profile_id: &'a str,
    sftp: &'a ssh2::Sftp,
    dest_root: &'a str,
    files: Vec<RemoteCrossCopyQueueEntry>,
    folders: Vec<String>,
}

impl CopyWalk<'_> {
    /// One selected item; one that cannot be read ends the whole copy before anything is written, what is in it does not.
    /// `listed`: what LSTAT said about it.
    fn add_selected(&mut self, remote_path: &str, listed: &ssh2::FileStat) -> Result<(), String> {
        let name = remote_basename(remote_path);
        let stat = match listed_plain_entry(Some(listed.clone())) {
            Some(stat) => stat,
            None => self.sftp.stat(Path::new(remote_path)).map_err(|e| format!("{remote_path}: {e}"))?,
        };
        let batch = ssh::is_directory_stat(&stat).then(|| (Uuid::now_v7().to_string(), name.clone()));
        let (state, profile_id, sftp) = (self.state, self.profile_id, self.sftp);
        self.add(&mut FolderLists::new(state, profile_id, sftp, remote_path), remote_path, name, Ok(Some(stat)), false, true, batch.as_ref(), &[])
    }

    /// `stat` follows links; `plain`: the listing said it is no link. `above`: see `ssh::enter_folder`.
    #[allow(clippy::too_many_arguments)] // one call from outside, the others are its own recursion
    fn add(
        &mut self,
        lists: &mut FolderLists,
        remote_path: &str,
        relative: String,
        stat: Result<Option<ssh2::FileStat>, String>,
        plain: bool,
        below_root: bool,
        batch: Option<&(String, String)>,
        above: &[String],
    ) -> Result<(), String> {
        let below_root = below_root && (plain || above.is_empty());
        let (stat, error) = stat.map_or_else(|err| (None, Some(err)), |stat| (stat, None));
        let mode = stat.as_ref().and_then(|stat| stat.perm).unwrap_or(0);
        let mut error = match &stat {
            None => error.or_else(|| Some(ssh::LINK_TO_NOTHING.into())),
            Some(_) => ssh::is_special_mode(mode).then(|| ssh::SPECIAL_FILE.into()),
        };
        if ssh::is_dir_mode(mode) {
            match ssh::enter_folder(self.sftp, remote_path, plain, above) {
                None => error = Some(ssh::LINK_LOOP.into()),
                Some(inside) => match lists.list(remote_path, below_root) {
                    Err(err) if above.is_empty() => return Err(err),
                    Err(err) => error = Some(format!("Cannot list this folder: {err}")),
                    Ok(children) => {
                        self.folders.push(remote_join(self.dest_root, &relative));
                        for (name, listed) in children {
                            let child = remote_join(remote_path, &ssh::listed_remote_path(&name)?);
                            let listed = listed_plain_entry(Some(listed));
                            let plain = listed.is_some();
                            let stat = if plain { Ok(listed) } else { ssh::stat_found(self.sftp, &child) };
                            self.add(lists, &child, format!("{relative}/{name}"), stat, plain, below_root, batch, &inside)?;
                        }
                        return Ok(());
                    }
                },
            }
        }
        let relative_path = batch.and_then(|(_, root)| trimmed_batch_relative(root, &relative));
        self.files.push(RemoteCrossCopyQueueEntry {
            source_remote_path: remote_path.to_string(),
            dest_remote_path: remote_join(self.dest_root, &relative),
            name: relative_path.clone().filter(|path| !path.is_empty()).unwrap_or(relative),
            batch_id: batch.map(|(id, _)| id.clone()),
            batch_name: batch.map(|(_, name)| name.clone()),
            relative_path,
            size: stat.and_then(|stat| stat.size).unwrap_or_default(),
            error,
        });
        Ok(())
    }

    /// Creates the folders on the target (`profile_id`'s server), level by level, all of a level at once.
    fn create_folders(&self, profile_id: &str, target: &ssh2::Sftp) -> Result<(), String> {
        ssh::create_remote_parent_dirs(target, self.dest_root)?;
        let mut levels: std::collections::BTreeMap<usize, Vec<String>> = Default::default();
        for folder in &self.folders {
            levels.entry(folder.matches('/').count()).or_default().push(folder.clone());
        }
        for folders in levels.into_values() {
            for (folder, made) in folders.iter().zip(make_folders(self.state, profile_id, target, folders.clone())?) {
                made.map_err(|err| format!("Could not create the folder {folder}: {err}"))?;
            }
        }
        Ok(())
    }
}

/// Queues the files of a copy together: one look at the queue for copies already in it, one write.
fn queue_copies(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    direction: &str,
    profile_id: &str,
    source_profile_id: Option<&str>,
    entries: Vec<RemoteCrossCopyQueueEntry>,
    mcp_roots: Option<&McpLocalRoots>,
) -> ApiResponse<Vec<TransferListItem>> {
    let mut created = Vec::with_capacity(entries.len());
    {
        let _enqueue_guard = match acquire_enqueue_lock(state.as_ref()) {
            Ok(guard) => guard,
            Err(err) => return ApiResponse::err(err),
        };
        let mut live: HashSet<_> = load_live_transfer_lookup(&state).into_keys().collect();
        for entry in entries {
            let kind = entry.batch_id.is_some().then(|| format!("folder_{direction}"));
            let mut item = queue_item(
                Uuid::now_v7().to_string(),
                profile_id.to_string(),
                entry.name,
                direction,
                None,
                entry.dest_remote_path,
                Some(entry.source_remote_path),
                source_profile_id.map(str::to_string),
                entry.batch_id,
                entry.batch_name,
                kind,
                entry.relative_path,
                entry.size,
                0,
                if entry.error.is_some() { "permanently_failed" } else { "queued" },
            );
            item.error = entry.error;
            if live.insert(transfer_identity_from_item(&item)) {
                created.push(item);
            }
        }
        if let Err(err) = app_db::upsert_transfers_batch_with_mcp_roots(&state.db_path, profile_id, &created, mcp_roots) {
            return ApiResponse::err(err);
        }
    }
    for item in &created {
        emit_transfer(observer.as_ref(), "transfer:state", item);
    }
    maybe_start_next(observer, state);
    ApiResponse::ok(created)
}

pub(crate) fn dest_inside_remote_sources(dest_dir: &str, sources: &[String]) -> bool {
    let normalized_dest = normalize_remote_path(dest_dir).trim_end_matches('/').to_lowercase();
    if normalized_dest.is_empty() {
        return false;
    }
    for src in sources {
        let root = normalize_remote_path(src).trim_end_matches('/').to_lowercase();
        if root.is_empty() {
            continue;
        }
        if normalized_dest == root || normalized_dest.starts_with(&format!("{root}/")) {
            return true;
        }
    }
    false
}

pub(crate) fn assert_relay_target_profile(state: &AppState, dest_profile_id: &str) -> Result<(), String> {
    let resp = ssh::active_secondary_connection(state);
    if !resp.ok {
        return Err(resp.error.unwrap_or_else(|| "No relay connection".into()));
    }
    let info = resp
        .data
        .ok_or_else(|| "Relay connection is missing profile details.".to_string())?;
    if info.profile_id != dest_profile_id {
        return Err(
            "The active relay connection does not match the requested destination profile.".into(),
        );
    }
    Ok(())
}

pub fn enqueue_uploads(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, request: UploadRequest) -> ApiResponse<Vec<TransferListItem>> {
    let profile_id = match active_profile_id(&state) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    enqueue_uploads_for_profile(observer, state, &profile_id, request)
}

pub fn enqueue_uploads_for_profile(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    profile_id: &str,
    request: UploadRequest,
) -> ApiResponse<Vec<TransferListItem>> {
    enqueue_uploads_with_mcp_roots(observer, state, profile_id, request, None)
}

pub(crate) fn below_folder(path: &str, folder: &str) -> bool {
    folder.is_empty() || path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

/// `session_label` of a folder a sync sends as one stream, followed by what says which files it had (`TreeStats::label`).
pub(crate) const SYNC_FOLDER: &str = "sync-folder:";

/// For a sync: queues folders of many small files that are all new as one stream each and returns those folders (relative,
/// "" for the root) with whether they were queued now: `false` for one that is in the queue already. One upload per file costs about ten round trips, a stream costs them once. `files`: relative path
/// and size of every new file. A folder with anything else in it (a link, a file that is not new) is not taken.
pub(crate) fn enqueue_new_folders(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    profile_id: &str,
    local_root: &Path,
    remote_root: &str,
    files: &[(&str, u64)],
) -> Result<Vec<(String, bool)>, String> {
    // A stream starts again from its first byte when the line breaks, so it is for small files only; there it also saves most.
    const SMALL_ON_AVERAGE: u64 = 256 * 1024;
    // Each stream is a login of its own.
    const STREAMS: usize = 4;
    let settings = transfer_settings_for_profile(state.as_ref(), profile_id);
    let mut taken: Vec<(String, bool)> = Vec::new();
    if crate::remote::for_profile(state, profile_id)?.is_some() {
        return Ok(taken);
    }
    if files.len() as u64 <= TAR_FAST_PATH_FILE_THRESHOLD
        || settings.skip_zero_byte_files == Some(true)
        || !local_tar_available()
        || !profile_allows_remote_exec(state.as_ref(), profile_id)
    {
        return Ok(taken);
    }
    let mut below: HashMap<&str, super::TreeStats> = HashMap::new();
    for (path, size) in files {
        for (folder, name) in std::iter::once(("", *path)).chain(path.match_indices('/').map(|(i, _)| (&path[..i], &path[i + 1..]))) {
            let stats = below.entry(folder).or_default();
            stats.file_count += 1;
            stats.total_bytes += size;
            stats.names = stats.names.wrapping_add(super::upload::name_and_size(name, *size));
        }
    }
    let mut folders: Vec<_> = below
        .into_iter()
        .filter(|(_, stats)| stats.file_count > TAR_FAST_PATH_FILE_THRESHOLD && stats.total_bytes / stats.file_count <= SMALL_ON_AVERAGE)
        .collect();
    folders.sort_by_key(|(folder, stats)| (std::cmp::Reverse(stats.file_count), folder.len()));

    for (folder, wanted) in folders {
        if taken.len() == STREAMS {
            break;
        }
        if taken.iter().any(|(t, _)| below_folder(folder, t)) {
            continue;
        }
        let local = if folder.is_empty() { local_root.to_path_buf() } else { local_root.join(folder) };
        let remote = if folder.is_empty() { remote_root.trim_end_matches('/').to_string() } else { remote_join(remote_root, folder) };
        let name = remote.rsplit('/').next().unwrap_or_default().to_string();
        let only_new = plain_tree_stats(&local).is_ok_and(|stats| (stats.label(), stats.total_bytes) == (wanted.label(), wanted.total_bytes));
        if name.is_empty() || !remote.starts_with('/') || local.file_name().and_then(|n| n.to_str()).is_none() || !only_new {
            continue;
        }
        if !remote_tar_available(state.as_ref(), profile_id) {
            break;
        }
        let local = local.to_string_lossy().into_owned();
        let guard = acquire_enqueue_lock(state.as_ref())?;
        let new = find_live_duplicate_transfer(state.as_ref(), "up", profile_id, Some(&local), &remote, None, None).is_none();
        if new {
            let kind = Some("folder_upload_tar".into());
            let id = Uuid::now_v7().to_string();
            let mut item =
                queue_item(id, profile_id.into(), name, "up", Some(local), remote, None, None, None, None, kind, None, wanted.total_bytes, 0, "queued");
            item.resume_capable = false;
            item.session_label = Some(format!("{SYNC_FOLDER}{}", wanted.label()));
            set_transfer_telemetry(&mut item, "ssh_tar_stream", 1, request_chunk_size_for_settings(&settings), "metadata_batch");
            // "skip": a file that appears on the server before the stream has arrived is kept, as with single files.
            app_db::upsert_queued_transfers(&state.db_path, profile_id, std::slice::from_ref(&item), None, Some("skip"), false)?;
            emit_transfer(observer.as_ref(), "transfer:state", &item);
        }
        drop(guard);
        taken.push((folder.to_string(), new));
    }
    if taken.iter().any(|(_, new)| *new) {
        maybe_start_next(Arc::clone(observer), Arc::clone(state));
    }
    Ok(taken)
}

/// `mcp_roots`: the MCP folder limits, for uploads queued by an MCP tool. They are stored with every item (folder
/// children included) and re-checked at the engine (`transfer::mcp_guard`); such uploads never take tar-stream.
pub fn enqueue_uploads_with_mcp_roots(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    profile_id: &str,
    request: UploadRequest,
    mcp_roots: Option<McpLocalRoots>,
) -> ApiResponse<Vec<TransferListItem>> {
    enqueue_checked_uploads(observer, state, profile_id, request, mcp_roots, false)
}

/// `names_free`: a sync has just looked, so the uploads themselves look once more and nobody in between.
pub(crate) fn enqueue_checked_uploads(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    profile_id: &str,
    request: UploadRequest,
    mcp_roots: Option<McpLocalRoots>,
    names_free: bool,
) -> ApiResponse<Vec<TransferListItem>> {
    let profile_id = profile_id.to_string();
    let profile_settings = transfer_settings_for_profile(state.as_ref(), &profile_id);
    let upload_policy = parse_conflict_policy(request.conflict_policy.as_deref())
        .or_else(|| parse_conflict_policy(profile_settings.upload_conflict_policy.as_deref()));
    if let Err(err) = request.local_paths.iter().try_for_each(|p| crate::local_fs::refuse_lossy_path(p)) {
        return ApiResponse::err(err);
    }
    if let Err(err) = ssh::listed_remote_path(&request.remote_dir) {
        return ApiResponse::err(err);
    }
    let mut created = Vec::new();
    let mut all_expanded = Vec::new();
    let mut to_insert = Vec::new();
    let rel_paths = request.relative_paths.as_ref();
    for (idx, local_path) in request.local_paths.into_iter().enumerate() {
        let normalized_local_path = normalize_windows_local_input(&local_path);
        let path = PathBuf::from(&normalized_local_path);
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("upload")
            .to_string();
        if path.is_dir() {
            let batch_name = name;
            let final_remote_root = remote_join(&request.remote_dir, &batch_name);

            // Tar fast path is ONLY checked for large folder batches (> 500 files) when remote exec is allowed.
            // Single files and small/medium directories NEVER probe remote exec during enqueue.
            let eligible_for_tar = mcp_roots.is_none()
                && (upload_policy.is_none() || matches!(upload_policy, Some(ConflictPolicy::Overwrite)))
                && local_tar_available()
                && profile_allows_remote_exec(state.as_ref(), &profile_id);

            if eligible_for_tar {
                if let Ok(quick_stats) = collect_local_tree_stats_bounded(&path, 0, 35) {
                    if quick_stats.file_count > TAR_FAST_PATH_FILE_THRESHOLD && remote_tar_available(state.as_ref(), &profile_id) {
                        let _enqueue_guard = match acquire_enqueue_lock(state.as_ref()) {
                            Ok(guard) => guard,
                            Err(err) => return ApiResponse::err(err),
                        };
                        if find_live_duplicate_transfer(
                            state.as_ref(),
                            "up",
                            &profile_id,
                            Some(&normalized_local_path),
                            &final_remote_root,
                            None,
                            None,
                        )
                        .is_none()
                        {
                            let mut item = queue_item(
                                Uuid::now_v7().to_string(),
                                profile_id.clone(),
                                batch_name.clone(),
                                "up",
                                Some(normalized_local_path.clone()),
                                final_remote_root,
                                None,
                                None,
                                None,
                                None,
                                Some("folder_upload_tar".into()),
                                None,
                                quick_stats.total_bytes,
                                0,
                                "queued",
                            );
                            item.resume_capable = false;
                            set_transfer_telemetry(
                                &mut item,
                                "ssh_tar_stream",
                                1,
                                request_chunk_size_for_settings(&profile_settings),
                                "metadata_batch",
                            );
                            if let Err(err) = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None) {
                                return ApiResponse::err(err);
                            }
                            drop(_enqueue_guard);
                            emit_transfer(observer.as_ref(), "transfer:state", &item);
                            created.push(item);
                        }
                        continue;
                    }
                }
            }

            to_insert.push(lazy_marker(&profile_id, batch_name, "up", normalized_local_path, final_remote_root));
            continue;
        }

        if let Some(rel) = rel_paths.and_then(|r| r.get(idx)) {
            let rel_norm = normalize_remote_path(rel);
            let remote_file = remote_join(&request.remote_dir, &rel_norm);
            let metadata_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            all_expanded.push(UploadQueueEntry {
                local_path: normalized_local_path,
                remote_path: remote_file,
                name: rel_norm.clone(),
                batch_id: None,
                batch_name: None,
                relative_path: Some(rel_norm),
                size: metadata_len,
                is_directory: false,
            });
        } else if let Err(err) = collect_local_upload_entries(
            &path,
            &request.remote_dir,
            None,
            None,
            name,
            &mut all_expanded,
        ) {
            return ApiResponse::err(err);
        }
    }

    let stored_policy = stored_upload_policy(upload_policy);
    if stored_policy.is_some() && !names_free && all_expanded.iter().any(|entry| !entry.is_directory) {
        // Skip/Rename: the same check as a folder upload, before the files are queued.
        let targets: Vec<String> = all_expanded.iter().filter(|e| !e.is_directory).map(|e| e.remote_path.clone()).collect();
        let checked = remote_stats(&state, &profile_id, sftp_pipeline::SSH_FXP_LSTAT, targets.clone()).and_then(|replies| {
            let free = |reply: &StatReply| matches!(reply, Err((sftp_pipeline::SSH_FX_NO_SUCH_FILE, _)));
            // Under Skip a file is left out here only when its name is surely taken; the upload looks again and names it.
            let skip = upload_policy == Some(ConflictPolicy::Skip);
            let taken: std::collections::HashSet<String> =
                targets.into_iter().zip(replies).filter_map(|(path, reply)| if skip { reply.is_ok() } else { !free(&reply) }.then_some(path)).collect();
            if skip {
                all_expanded.retain(|entry| entry.is_directory || !taken.contains(&entry.remote_path));
            // The other kinds of server look for a free name themselves, right before they send.
            } else if !taken.is_empty() && crate::remote::for_profile(&state, &profile_id)?.is_none() {
                ssh::with_transfer_sftp(state.as_ref(), &profile_id, |sftp| {
                    for entry in all_expanded.iter_mut().filter(|e| !e.is_directory && taken.contains(&e.remote_path)) {
                        entry.remote_path = resolve_available_remote_path(sftp, &entry.remote_path);
                    }
                    Ok(())
                })?;
            }
            Ok(())
        });
        if let Err(err) = checked {
            return ApiResponse::err(format!("Could not check the upload targets on the server: {err}"));
        }
    }

    if !all_expanded.is_empty() || !to_insert.is_empty() {
        let mut live_lookup = HashMap::new();

        for entry in all_expanded {
            if entry.is_directory {
                let item = queue_item(
                    Uuid::now_v7().to_string(),
                    profile_id.clone(),
                    entry.name,
                    "up",
                    Some(entry.local_path),
                    entry.remote_path,
                    None,
                    None,
                    entry.batch_id,
                    entry.batch_name,
                    Some("folder_upload".into()),
                    entry.relative_path,
                    0,
                    0,
                    "completed",
                );
                if let Err(err) = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None) {
                    return ApiResponse::err(err);
                }
                emit_transfer(observer.as_ref(), "transfer:completed", &item);
                created.push(item);
                continue;
            }

            if profile_settings.skip_zero_byte_files == Some(true) && entry.size == 0 {
                continue;
            }
            if find_live_duplicate_transfer_with_lookup(
                &live_lookup,
                "up",
                &profile_id,
                Some(&entry.local_path),
                &entry.remote_path,
                None,
                None,
            )
            .is_some() {
                continue;
            }

            let item = queue_item(
                Uuid::now_v7().to_string(),
                profile_id.clone(),
                entry.name,
                "up",
                Some(entry.local_path),
                entry.remote_path,
                None,
                None,
                entry.batch_id,
                entry.batch_name,
                None,
                entry.relative_path,
                entry.size,
                0,
                "queued",
            );
            live_lookup.insert(transfer_identity_from_item(&item), item.clone());
            to_insert.push(item);
        }

        if !to_insert.is_empty() {
            let _enqueue_guard = match acquire_enqueue_lock(state.as_ref()) {
                Ok(guard) => guard,
                Err(err) => return ApiResponse::err(err),
            };
            leave_out_queued(&state, &mut to_insert);
            if let Err(err) = app_db::upsert_queued_transfers(&state.db_path, &profile_id, &to_insert, mcp_roots.as_ref(), stored_policy, false) {
                return ApiResponse::err(err);
            }
            drop(_enqueue_guard);

            let emit_limit = 50.min(to_insert.len());
            for item in &to_insert[..emit_limit] {
                emit_transfer(observer.as_ref(), "transfer:state", item);
            }
            created.extend(to_insert);
        }
    }
    maybe_start_next(observer, state);
    ApiResponse::ok(created)
}

pub fn enqueue_download_batch(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    request: DownloadBatchRequest,
) -> ApiResponse<Vec<TransferListItem>> {
    let profile_id = match active_profile_id(&state) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    enqueue_download_batch_for_profile(observer, state, &profile_id, request)
}

pub fn enqueue_download_batch_for_profile(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    profile_id: &str,
    request: DownloadBatchRequest,
) -> ApiResponse<Vec<TransferListItem>> {
    enqueue_download_batch_with_mcp_roots(observer, state, profile_id, request, None)
}

/// `mcp_roots`: the MCP folder limits, for downloads queued by an MCP tool. The destination folder is created
/// through the guard, the roots are stored with every item and re-checked at the engine (`transfer::mcp_guard`);
/// such downloads never take tar-stream.
pub fn enqueue_download_batch_with_mcp_roots(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    profile_id: &str,
    request: DownloadBatchRequest,
    mcp_roots: Option<McpLocalRoots>,
) -> ApiResponse<Vec<TransferListItem>> {
    let keep_mtime = transfer_settings_for_profile(&state, profile_id).preserve_timestamps == Some(true);
    enqueue_downloads(observer, state, profile_id, request, mcp_roots, keep_mtime, None)
}

/// Sync downloads: the files take the server's times, or the next scan would report every one of them as changed.
/// `sizes`: what the sync's own check found for each path.
pub fn enqueue_sync_downloads(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    profile_id: &str,
    request: DownloadBatchRequest,
    mcp_roots: Option<McpLocalRoots>,
    sizes: Vec<Option<u64>>,
) -> ApiResponse<Vec<TransferListItem>> {
    enqueue_downloads(observer, state, profile_id, request, mcp_roots, true, Some(sizes))
}

type Listing = Result<Vec<(String, ssh2::FileStat)>, String>;
type ReadAhead = std::sync::mpsc::Receiver<(String, Listing)>;

fn file_stat(attrs: &sftp_pipeline::SftpAttrs) -> ssh2::FileStat {
    ssh2::FileStat { size: attrs.size, uid: None, gid: None, perm: attrs.permissions, atime: None, mtime: attrs.mtime.map(u64::from) }
}

/// The folders below `root` for a scan that goes through them one by one: on russh the whole tree is read ahead, 32
/// folders at a time, because each folder costs about four round trips. Starts at the first folder asked for, so a file
/// costs nothing.
struct FolderLists<'a> {
    sftp: &'a ssh2::Sftp,
    start: Option<Box<dyn FnOnce() -> Option<ReadAhead> + 'a>>,
    ahead: Option<ReadAhead>,
    ready: HashMap<String, Listing>,
}

impl<'a> FolderLists<'a> {
    fn new(state: &'a Arc<AppState>, profile_id: &'a str, sftp: &'a ssh2::Sftp, root: &'a str) -> Self {
        let start = move || ssh::should_use_russh(state, profile_id).then(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            let (state, profile_id, root) = (Arc::clone(state), profile_id.to_string(), root.to_string());
            thread::spawn(move || {
                let walked = crate::russh_client::with_russh_transfer_sftp_sync(&state, &profile_id, move |mut stream| async move {
                    let open: std::sync::Mutex<HashMap<String, Vec<(String, ssh2::FileStat)>>> = Default::default();
                    let gone = std::sync::atomic::AtomicBool::new(false);
                    let result = crate::russh_client::russh_walk_tree_folders(
                        &mut *stream,
                        &root,
                        |entry, attrs| {
                            let stat = file_stat(attrs);
                            let folder = entry.path.strip_suffix(&entry.name).unwrap_or(&entry.path);
                            let folder = if folder == "/" { folder } else { folder.trim_end_matches('/') };
                            open.lock().unwrap().entry(folder.to_string()).or_default().push((entry.name.clone(), stat));
                            // The scan ended: nobody wants the rest.
                            if gone.load(Ordering::Relaxed) { crate::russh_client::Visit::Stop } else { crate::russh_client::Visit::Skip }
                        },
                        |folder, error| {
                            let mut found = open.lock().unwrap().remove(folder).unwrap_or_default();
                            found.sort_by(|left, right| left.0.cmp(&right.0));
                            let listing = error.map_or(Ok(found), |error| Err(error.to_string()));
                            gone.store(tx.send((folder.to_string(), listing)).is_err(), Ordering::Relaxed);
                        },
                    ).await;
                    if result.is_err() {
                        stream.discard();
                    }
                    result.map(drop)
                });
                if let Err(err) = walked {
                    eprintln!("[LAZY_SCAN] reading ahead ended ({err}); the rest is listed folder by folder");
                }
            });
            rx
        });
        Self { sftp, start: Some(Box::new(start)), ahead: None, ready: HashMap::new() }
    }

    /// What is in `folder`, by name. `below_root`: reached from the root without following a link, so the walk has it.
    fn list(&mut self, folder: &str, below_root: bool) -> Listing {
        if let Some(start) = self.start.take() {
            self.ahead = start();
        }
        while let Some(ahead) = self.ahead.as_ref().filter(|_| below_root) {
            if let Some(listing) = self.ready.remove(folder) {
                return listing;
            }
            // The walk has no time limit of its own; ssh2, which takes over, has one.
            match ahead.recv_timeout(Duration::from_secs(60)) {
                Ok((folder, listing)) => drop(self.ready.insert(folder, listing)),
                Err(_) => self.ahead = None,
            }
        }
        if let Some(listing) = self.ready.remove(folder).filter(|_| below_root) {
            return listing;
        }
        // ssh2 joins with `\` on Windows, so file_name() would split a name containing `\`: take what follows the folder.
        let mut found: Vec<(String, ssh2::FileStat)> = ssh::read_dir(self.sftp, Path::new(folder))
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter_map(|(path, stat)| {
                let name = path.to_string_lossy();
                let name = name.strip_prefix(folder)?;
                let name = name.strip_prefix(['/', '\\']).unwrap_or(name);
                (!matches!(name, "" | "." | "..")).then(|| (name.to_string(), stat))
            })
            .collect();
        found.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(found)
    }
}

/// The selected items as the server calls them, with what LSTAT says about each; one that is not there ends the job.
fn selected_items(state: &AppState, profile_id: &str, paths: &[String]) -> Result<Vec<(String, ssh2::FileStat)>, String> {
    let paths = paths.iter().map(|path| ssh::listed_remote_path(path)).collect::<Result<Vec<_>, _>>()?;
    let replies = remote_stats(state, profile_id, sftp_pipeline::SSH_FXP_LSTAT, paths.clone())?;
    paths.into_iter().zip(replies).map(|(path, reply)| match reply {
        Ok(attrs) => Ok((path, file_stat(&attrs))),
        Err((code, text)) => Err(format!("{path}: {}", if text.is_empty() { format!("the server refused it (code {code})") } else { text })),
    }).collect()
}

/// What the server says about one path: its attributes, or its SFTP status code and text.
pub(crate) type StatReply = Result<sftp_pipeline::SftpAttrs, (u32, String)>;

fn stat_batch(op: u8, paths: &[String]) -> Result<(Vec<u8>, HashMap<u32, usize>), String> {
    let mut packets = Vec::new();
    let mut ids = HashMap::new();
    for (index, path) in paths.iter().enumerate() {
        let id = crate::russh_client::next_req_id();
        ids.insert(id, index);
        let mut packet = vec![op];
        packet.extend_from_slice(&id.to_be_bytes());
        sftp_pipeline::encode_string(path, &mut packet);
        if op == sftp_pipeline::SSH_FXP_MKDIR {
            // SSH_FILEXFER_ATTR_PERMISSIONS and the mode, as the ssh2 engine sends it.
            packet.extend_from_slice(&4_u32.to_be_bytes());
            packet.extend_from_slice(&0o755_u32.to_be_bytes());
        }
        sftp_pipeline::write_sftp_packet_unflushed(&mut packets, &packet)?;
    }
    Ok((packets, ids))
}

fn stat_reply(
    ids: &mut HashMap<u32, usize>,
    replies: &mut [StatReply],
    (kind, id, body): (u8, u32, Vec<u8>),
) -> Result<(), String> {
    let index = ids.remove(&id).ok_or("Unexpected SFTP STAT reply id")?;
    replies[index] = if kind == sftp_pipeline::SSH_FXP_ATTRS {
        Ok(sftp_pipeline::decode_attrs(&body, &mut 5)?)
    } else {
        let code = body.get(5..9).map_or(sftp_pipeline::SSH_FX_FAILURE, |b| u32::from_be_bytes(b.try_into().unwrap()));
        Err((code, sftp_pipeline::decode_string(&body, &mut 9).unwrap_or_default()))
    };
    Ok(())
}

/// `op` (SSH_FXP_STAT or SSH_FXP_LSTAT) for a few paths in one round trip on an open russh channel.
pub(crate) async fn framed_stats<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    op: u8,
    paths: &[String],
    out: &mut [StatReply],
) -> Result<(), String> {
    framed_stats_with(stream, None, op, paths, out).await.map(drop)
}

/// `framed_stats` with one more request in the same round trip, sent after the first `at` questions: `more` is `at`, its
/// id and its packet, and its answer comes back as type and body.
pub(crate) async fn framed_stats_with<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    more: Option<(usize, u32, Vec<u8>)>,
    op: u8,
    paths: &[String],
    out: &mut [StatReply],
) -> Result<(u8, Vec<u8>), String> {
    use tokio::io::AsyncWriteExt;
    let (before, after) = paths.split_at(more.as_ref().map_or(0, |(at, ..)| *at));
    let (mut packets, mut ids) = stat_batch(op, before)?;
    if let Some((_, _, packet)) = &more {
        sftp_pipeline::write_sftp_packet_unflushed(&mut packets, packet)?;
    }
    let (questions, later) = stat_batch(op, after)?;
    packets.extend_from_slice(&questions);
    ids.extend(later.into_iter().map(|(id, index)| (id, index + before.len())));
    let mut asked = more.map(|(_, id, _)| id);
    stream.write_all(&packets).await.map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    let mut answer = Default::default();
    while !ids.is_empty() || asked.is_some() {
        let (kind, id, body) = sftp_pipeline::read_sftp_packet_framed(stream, &mut buf).await?;
        if asked.take_if(|asked| *asked == id).is_some() {
            answer = (kind, body);
        } else {
            stat_reply(&mut ids, out, (kind, id, body))?;
        }
    }
    Ok(answer)
}

/// `op` (SSH_FXP_STAT, SSH_FXP_LSTAT, or SSH_FXP_MKDIR, answered with status 0 when made) for every path, 2,048 requests in flight: each batch is a
/// round trip. An error is the connection's, never a path's.
pub(crate) fn remote_stats(state: &AppState, profile_id: &str, op: u8, paths: Vec<String>) -> Result<Vec<StatReply>, String> {
    const WINDOW: usize = 2048;
    if let Some(remote) = crate::remote::for_profile(state, profile_id)? {
        return super::other::stats(state, &remote, op, &paths);
    }
    let mut stats: Vec<StatReply> = vec![Err((sftp_pipeline::SSH_FX_FAILURE, String::new())); paths.len()];
    if ssh::should_use_russh(state, profile_id) {
        let (paths, mut stats) = (paths.clone(), stats.clone());
        let found = crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, move |mut stream| async move {
            let result = async {
                for (chunk, out) in paths.chunks(WINDOW).zip(stats.chunks_mut(WINDOW)) {
                    framed_stats(&mut stream, op, chunk, out).await?;
                }
                Ok(stats)
            }.await;
            if result.is_err() {
                stream.discard();
            }
            result
        });
        match found {
            Ok(replies) => return Ok(replies),
            Err(err) => eprintln!("[CIRCUIT_BREAKER] russh stat batch failed ({err}); falling back to legacy ssh2 engine"),
        }
    }
    ssh::with_transfer_sftp_and_session(state, profile_id, |sftp, session| {
        // A server allowing only one channel already has the pool's SFTP channel open.
        let mut channel = if paths.len() > 1 { ssh::one_more_channel(session).ok() } else { None };
        if let Some(channel) = channel.as_mut() {
            channel.subsystem("sftp").map_err(|e| e.to_string())?;
            sftp_pipeline::sftp_init_subsystem(channel)?;
            for (chunk, out) in paths.chunks(WINDOW).zip(stats.chunks_mut(WINDOW)) {
                let (packets, mut ids) = stat_batch(op, chunk)?;
                channel.write_all(&packets).map_err(|e| e.to_string())?;
                while !ids.is_empty() {
                    stat_reply(&mut ids, out, sftp_pipeline::read_sftp_packet(channel)?)?;
                }
            }
        } else {
            for (path, out) in paths.iter().zip(&mut stats) {
                if op == sftp_pipeline::SSH_FXP_MKDIR {
                    *out = Err(sftp.mkdir(Path::new(path), 0o755).map_or_else(|e| (sftp_pipeline::SSH_FX_FAILURE, e.to_string()), |_| (0, String::new())));
                    continue;
                }
                let link = op == sftp_pipeline::SSH_FXP_LSTAT;
                *out = match if link { sftp.lstat(Path::new(path)) } else { sftp.stat(Path::new(path)) } {
                    Ok(stat) => Ok(sftp_pipeline::SftpAttrs {
                        size: stat.size,
                        uid: stat.uid,
                        gid: stat.gid,
                        permissions: stat.perm,
                        atime: stat.atime.map(|t| t as u32),
                        mtime: stat.mtime.map(|t| t as u32),
                    }),
                    Err(err) => match err.code() {
                        ssh2::ErrorCode::SFTP(code) => Err((code as u32, err.message().into())),
                        _ => return Err(err.to_string()),
                    },
                };
            }
        }
        Ok(stats)
    })
}

fn enqueue_downloads(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    profile_id: &str,
    request: DownloadBatchRequest,
    mcp_roots: Option<McpLocalRoots>,
    keep_mtime: bool,
    // A sync has just asked for them.
    sizes: Option<Vec<Option<u64>>>,
) -> ApiResponse<Vec<TransferListItem>> {
    if let Err(err) = crate::local_fs::refuse_lossy_path(&request.local_dir) {
        return ApiResponse::err(err);
    }
    let profile_id = profile_id.to_string();
    let local_root = PathBuf::from(&request.local_dir);
    let created_root = match &mcp_roots {
        Some(roots) => roots.guard().create_dir_all(&local_root),
        None => fs::create_dir_all(&local_root).map_err(|e| e.to_string()),
    };
    if let Err(err) = created_root {
        return ApiResponse::err(err);
    }

    let profile_settings = transfer_settings_for_profile(state.as_ref(), &profile_id);
    let download_policy = parse_conflict_policy(request.conflict_policy.as_deref())
        .or_else(|| parse_conflict_policy(profile_settings.download_conflict_policy.as_deref()));
    // Local `tar -xf` writes server-chosen member names unchecked, so on Windows folders
    // take the per-entry path where every name goes through local_name_for_remote.
    let can_use_tar_fast_path = !cfg!(windows)
        && mcp_roots.is_none()
        && request.remote_paths.len() == 1
        && request.files_only != Some(true)
        && local_tar_available()
        // It compares only the number of files and bytes.
        && !super::integrity_verify_enabled(&profile_settings)
        // russh has no tar download (run_tar_stream_download_transfer): such an item could only fail.
        && !ssh::should_use_russh(state.as_ref(), &profile_id)
        && profile_allows_remote_exec(state.as_ref(), &profile_id);

    if can_use_tar_fast_path && remote_tar_available(state.as_ref(), &profile_id) {
        let normalized = normalize_remote_path(&request.remote_paths[0]);
        let name = remote_basename(&normalized);
        let remote_stats = match ssh::with_transfer_sftp(&state, &profile_id, |sftp| {
            let root_stat = sftp.stat(Path::new(&normalized)).map_err(|e| e.to_string())?;
            if !ssh::is_directory_stat(&root_stat) {
                return Err("not-a-directory".into());
            }
            collect_remote_tree_stats(sftp, &normalized, 0)
        }) {
            Ok(value) => Some(value),
            Err(err) if err == "not-a-directory" => None,
            Err(err) => return ApiResponse::err(err),
        };

        if let Some(remote_stats) = remote_stats {
            if tar_fast_path_eligible(
                remote_stats.file_count,
                remote_stats.total_bytes,
                remote_stats.max_depth,
            ) {
                let mut final_local_path = local_root.join(&name).to_string_lossy().to_string();
                if Path::new(&final_local_path).exists() {
                    match download_policy {
                        Some(ConflictPolicy::Rename) => {
                            final_local_path = resolve_available_local_path(&final_local_path);
                        }
                        Some(ConflictPolicy::Overwrite | ConflictPolicy::Skip) | None => {}
                    }
                }

                let use_fast_path = !Path::new(&final_local_path).exists()
                    || matches!(download_policy, Some(ConflictPolicy::Rename));
                if use_fast_path {
                    let _enqueue_guard = match acquire_enqueue_lock(state.as_ref()) {
                        Ok(guard) => guard,
                        Err(err) => return ApiResponse::err(err),
                    };
                    if let Some(existing) = find_live_duplicate_transfer(
                        state.as_ref(),
                        "down",
                        &profile_id,
                        Some(&final_local_path),
                        &normalized,
                        None,
                        None,
                    ) {
                        return ApiResponse::ok(vec![existing]);
                    }

                    let mut item = queue_item(
                        Uuid::now_v7().to_string(),
                        profile_id.clone(),
                        name,
                        "down",
                        Some(final_local_path),
                        normalized,
                        None,
                        None,
                        None,
                        None,
                        Some("folder_download_tar".into()),
                        None,
                        remote_stats.total_bytes,
                        0,
                        "queued",
                    );
                    item.resume_capable = false;
                    set_transfer_telemetry(
                        &mut item,
                        "ssh_tar_stream",
                        1,
                        request_chunk_size_for_settings(&profile_settings),
                        "metadata_batch",
                    );
                    if let Err(err) = app_db::upsert_queued_transfers(&state.db_path, &profile_id, std::slice::from_ref(&item), None, None, keep_mtime) {
                        return ApiResponse::err(err);
                    }
                    drop(_enqueue_guard);
                    emit_transfer(observer.as_ref(), "transfer:state", &item);
                    maybe_start_next(observer, state);
                    return ApiResponse::ok(vec![item]);
                }
            }
        }
    }

    let paths = request.remote_paths.clone();
    let files_only = request.files_only == Some(true);
    // Small files come together only over SFTP and when their sizes are known (`ahead`), so many files are asked about all the same.
    let together = paths.len() >= super::ahead::MIN_FILES && matches!(crate::remote::for_profile(&state, &profile_id), Ok(None));
    let stats = if let Some(sizes) = sizes {
        sizes.into_iter().chain(std::iter::repeat(None)).take(paths.len()).map(|size| (false, size)).collect()
    } else if paths.is_empty() || files_only && !together {
        vec![(false, None); paths.len()]
    } else {
        match remote_stats(&state, &profile_id, sftp_pipeline::SSH_FXP_STAT, paths.clone()) {
            Ok(replies) if files_only => replies.into_iter().map(|reply| (false, reply.ok().and_then(|a| a.size))).collect(),
            Err(_) if files_only => vec![(false, None); paths.len()],
            // A refused STAT is queued as a file: it then fails by itself with the server's reason, and the rest goes on.
            Ok(replies) => replies
                .into_iter()
                .map(|reply| reply.map_or((false, None), |a| (a.permissions.is_some_and(ssh::is_dir_mode), a.size)))
                .collect(),
            Err(err) => return ApiResponse::err(err),
        }
    };

    let mut live_lookup = HashMap::new();
    let mut to_insert = Vec::new();

    let rel_paths = request.relative_paths.as_ref();
    let mut taken_by_parent: HashMap<String, std::collections::HashSet<String>> = HashMap::new();
    for (idx, (normalized, (is_directory, size))) in paths.into_iter().zip(stats).enumerate() {
        let name = remote_basename(&normalized);
        let rel = rel_paths.and_then(|r| r.get(idx)).filter(|_| !is_directory);
        if let Err(err) = ssh::listed_remote_path(&normalized) {
            to_insert.push(rejected_download_item(&profile_id, normalized.clone(), normalized, None, None, err));
            continue;
        }
        let name = if rel.is_some() {
            name
        } else {
            match local_name_for_remote(&name) {
                Ok(safe) => local_sibling_name(safe, taken_by_parent.entry(String::new()).or_default()),
                Err(err) => {
                    to_insert.push(rejected_download_item(&profile_id, name, normalized, None, None, err));
                    continue;
                }
            }
        };
        if is_directory {
            let mut folder_local_root = local_root.clone();
            let mut folder_name = name.clone();
            let final_local_path = local_root.join(&name).to_string_lossy().to_string();
            if Path::new(&final_local_path).exists() {
                match download_policy {
                    Some(ConflictPolicy::Rename) => {
                        let resolved = PathBuf::from(resolve_available_local_path(&final_local_path));
                        folder_name = resolved
                            .file_name()
                            .and_then(|value| value.to_str())
                            .unwrap_or(&name)
                            .to_string();
                        folder_local_root = resolved
                            .parent()
                            .map(Path::to_path_buf)
                            .unwrap_or_else(|| local_root.clone());
                    }
                    // Skip: the scan leaves out the files that are there, not the folder with what is missing in it.
                    Some(ConflictPolicy::Overwrite | ConflictPolicy::Skip) | None => {}
                }
            }

            let local = folder_local_root.join(&folder_name).to_string_lossy().into_owned();
            to_insert.push(lazy_marker(&profile_id, folder_name, "down", local, normalized));
            continue;
        }

        let (entry_name, entry_local_path, relative_path) = if let Some(rel) = rel {
            let rel_norm = normalize_remote_path(rel);
            let mut local_rel = match local_relative_path_for_remote(rel) {
                Ok(path) => path,
                Err(err) => {
                    to_insert.push(rejected_download_item(&profile_id, rel_norm, normalized, None, None, err));
                    continue;
                }
            };
            if let Some(file_name) = local_rel.file_name().map(|n| n.to_string_lossy().to_string()) {
                let parent_key = local_rel.parent().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
                local_rel.set_file_name(local_sibling_name(file_name, taken_by_parent.entry(parent_key).or_default()));
            }
            let target_local = local_root.join(local_rel);
            (rel_norm.clone(), target_local.to_string_lossy().to_string(), Some(rel_norm))
        } else {
            (name.clone(), local_root.join(&name).to_string_lossy().to_string(), None)
        };

        let mut entry = DownloadQueueEntry {
            remote_path: normalized,
            local_path: entry_local_path,
            name: entry_name,
            batch_id: None,
            batch_name: None,
            relative_path,
            size: size.unwrap_or(0),
            is_directory: false,
        };

        if let Some(policy) = download_policy {
            if policy != ConflictPolicy::Overwrite {
                let local_exists = Path::new(&entry.local_path).exists();
                if local_exists {
                    match policy {
                        ConflictPolicy::Overwrite => {}
                        ConflictPolicy::Skip => continue,
                        ConflictPolicy::Rename => {
                            entry.local_path = resolve_available_local_path(&entry.local_path);
                        }
                    }
                }
            }
        }

        if profile_settings.skip_zero_byte_files == Some(true) && size == Some(0) {
            continue;
        }
        if find_live_duplicate_transfer_with_lookup(
            &live_lookup,
            "down",
            &profile_id,
            Some(&entry.local_path),
            &entry.remote_path,
            None,
            None,
        )
        .is_some() {
            continue;
        }

        let item = queue_item(
            Uuid::now_v7().to_string(),
            profile_id.clone(),
            entry.name,
            "down",
            Some(entry.local_path),
            entry.remote_path,
            None,
            None,
            None,
            None,
            None,
            None,
            entry.size,
            0,
            "queued",
        );
        live_lookup.insert(transfer_identity_from_item(&item), item.clone());
        to_insert.push(item);
    }

    if !to_insert.is_empty() {
        let _enqueue_guard = match acquire_enqueue_lock(state.as_ref()) {
            Ok(guard) => guard,
            Err(err) => return ApiResponse::err(err),
        };
        leave_out_queued(&state, &mut to_insert);
        if let Err(err) = app_db::upsert_queued_transfers(
            &state.db_path, &profile_id, &to_insert, mcp_roots.as_ref(), stored_upload_policy(download_policy), keep_mtime,
        ) {
            return ApiResponse::err(err);
        }
        drop(_enqueue_guard);

        let emit_limit = 50.min(to_insert.len());
        for item in &to_insert[..emit_limit] {
            emit_transfer(observer.as_ref(), "transfer:state", item);
        }
    }

    maybe_start_next(observer, state);
    ApiResponse::ok(to_insert)
}

pub fn enqueue_download(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, request: DownloadRequest) -> ApiResponse<TransferListItem> {
    if let Err(err) = crate::local_fs::refuse_lossy_path(&request.local_dir) {
        return ApiResponse::err(err);
    }
    let profile_id = match active_profile_id(&state) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    let normalized_remote_path = match ssh::listed_remote_path(&request.remote_path) {
        Ok(path) => path,
        Err(err) => return ApiResponse::err(err),
    };
    let name = match local_name_for_remote(&remote_basename(&normalized_remote_path)) {
        Ok(name) => name,
        Err(err) => return ApiResponse::err(err),
    };
    let download_policy = parse_conflict_policy(request.conflict_policy.as_deref())
        .or_else(|| parse_conflict_policy(transfer_settings_for_profile(state.as_ref(), &profile_id).download_conflict_policy.as_deref()));

    let mut final_local_path = Path::new(&request.local_dir)
        .join(&name)
        .to_string_lossy()
        .to_string();
    if Path::new(&final_local_path).exists() {
        match download_policy {
            Some(ConflictPolicy::Overwrite) | None => {}
            Some(ConflictPolicy::Skip) => {
                return ApiResponse::err("Download skipped by conflict policy (destination already exists).");
            }
            Some(ConflictPolicy::Rename) => {
                final_local_path = resolve_available_local_path(&final_local_path);
            }
        }
    }
    let size = 0u64;
    let _enqueue_guard = match acquire_enqueue_lock(state.as_ref()) {
        Ok(guard) => guard,
        Err(err) => return ApiResponse::err(err),
    };
    if let Some(existing) = find_live_duplicate_transfer(
        state.as_ref(),
        "down",
        &profile_id,
        Some(&final_local_path),
        &normalized_remote_path,
        None,
        None,
    ) {
        return ApiResponse::ok(existing);
    }
    let item = queue_item(
        Uuid::now_v7().to_string(),
        profile_id.clone(),
        name,
        "down",
        Some(final_local_path),
        normalized_remote_path,
        None,
        None,
        None,
        None,
        None,
        None,
        size,
        0,
        "queued",
    );
    if let Err(err) = app_db::upsert_queued_transfers(
        &state.db_path, &profile_id, std::slice::from_ref(&item), None, stored_upload_policy(download_policy),
        transfer_settings_for_profile(&state, &profile_id).preserve_timestamps == Some(true),
    ) {
        return ApiResponse::err(err);
    }
    drop(_enqueue_guard);
    emit_transfer(observer.as_ref(), "transfer:state", &item);
    maybe_start_next(observer, state);
    ApiResponse::ok(item)
}

pub fn enqueue_download_zip(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    request: DownloadArchiveRequest,
) -> ApiResponse<TransferListItem> {
    let profile_id = match active_profile_id(&state) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };

    if let Err(err) = crate::local_fs::refuse_lossy_path(&request.local_dir) {
        return ApiResponse::err(err);
    }
    let archive_name = match local_name_for_remote(&ensure_zip_name(&request.archive_name)) {
        Ok(name) => name,
        Err(err) => return ApiResponse::err(err),
    };
    let final_local_path = Path::new(&request.local_dir)
        .join(&archive_name)
        .to_string_lossy()
        .to_string();

    let selected = match selected_items(&state, &profile_id, &request.remote_paths) {
        Ok(selected) => selected,
        Err(err) => return ApiResponse::err(err),
    };
    let manifest = match ssh::with_transfer_sftp(&state, &profile_id, |sftp| {
        let mut entries = Vec::new();
        let mut skips = ArchiveSkips::default();
        for (path, stat) in &selected {
            let mut lists = FolderLists::new(&state, &profile_id, sftp, path);
            collect_remote_archive_entries(&mut lists, path, remote_basename(path), 0, Some(stat.clone()), &mut entries, &mut skips)?;
        }
        let warning = skips.warning(entries.iter().filter(|entry| !entry.is_dir).count());
        if entries.is_empty() {
            let mut refused = "Nothing to archive from the selected remote items.".to_string();
            if let Some(warning) = &warning {
                refused = format!("{refused} {warning}");
            }
            return Err(refused);
        }
        let total_size = entries.iter().map(|entry| entry.size).sum::<u64>();
        let manifest = encode_archive_manifest(&entries, warning.as_deref())?;
        Ok((manifest, total_size))
    }) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };

    let _enqueue_guard = match acquire_enqueue_lock(state.as_ref()) {
        Ok(guard) => guard,
        Err(err) => return ApiResponse::err(err),
    };
    if let Some(existing) = find_live_duplicate_transfer(
        state.as_ref(),
        "down_zip",
        &profile_id,
        Some(&final_local_path),
        &manifest.0,
        None,
        None,
    ) {
        return ApiResponse::ok(existing);
    }

    let item = queue_item(
        Uuid::now_v7().to_string(),
        profile_id.clone(),
        archive_name,
        "down_zip",
        Some(final_local_path),
        manifest.0,
        None,
        None,
        None,
        None,
        None,
        None,
        manifest.1,
        0,
        "queued",
    );
    if let Err(err) = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None) {
        return ApiResponse::err(err);
    }
    drop(_enqueue_guard);
    emit_transfer(observer.as_ref(), "transfer:state", &item);
    maybe_start_next(observer, state);
    ApiResponse::ok(item)
}

pub fn enqueue_remote_copy(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    request: RemoteCopyRequest,
) -> ApiResponse<Vec<TransferListItem>> {
    let profile_id = match active_profile_id(&state) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    if request.remote_paths.is_empty() {
        return ApiResponse::<Vec<TransferListItem>>::err("Select at least one remote item to copy.");
    }
    let dest_dir = match ssh::listed_remote_path(&request.remote_dest_dir) {
        Ok(dir) => dir,
        Err(err) => return ApiResponse::err(err),
    };
    let selected = match selected_items(&state, &profile_id, &request.remote_paths) {
        Ok(selected) => selected,
        Err(err) => return ApiResponse::err(err),
    };
    let expanded = match ssh::with_transfer_sftp(&state, &profile_id, |sftp| {
        let real_dest = real_copy_destination(sftp, &dest_dir)?;
        let mut walk = CopyWalk { state: &state, profile_id: &profile_id, sftp, dest_root: &dest_dir, files: Vec::new(), folders: Vec::new() };
        let real_path = |path: &str| sftp.realpath(Path::new(path)).map(|real| real.to_string_lossy().into_owned()).map_err(|e| format!("{path}: {e}"));
        // A plain file's real path is its folder's and its name: the folder is asked for once, not each file.
        let is_file = |stat: &ssh2::FileStat| listed_plain_entry(Some(stat.clone())).is_some_and(|stat| stat.is_file());
        let mut real_folders: HashMap<String, String> = HashMap::new();
        let (mut files, mut folders) = (HashSet::new(), Vec::new());
        for (path, stat) in &selected {
            match remote_parent(path).filter(|_| is_file(stat)) {
                Some(parent) => {
                    if !real_folders.contains_key(&parent) {
                        real_folders.insert(parent.clone(), real_path(&parent)?);
                    }
                    files.insert(remote_join(&real_folders[&parent], &remote_basename(path)).to_lowercase());
                }
                None => folders.push(real_path(path)?),
            }
        }
        let outside = "Choose a destination folder outside the items you are copying.";
        if folders.iter().any(|s| s == "/") || dest_inside_remote_sources(&real_dest, &folders) {
            return Err(outside.into());
        }
        for (path, stat) in &selected {
            let name = remote_basename(path);
            let output = if is_file(stat) { remote_join(&real_dest, &name) } else { real_copy_destination(sftp, &remote_join(&dest_dir, &name))? };
            if files.contains(&output.to_lowercase()) || dest_inside_remote_sources(&output, &folders) {
                return Err(outside.into());
            }
            walk.add_selected(path, stat)?;
        }
        walk.create_folders(&profile_id, sftp)?;
        Ok(walk.files)
    }) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };

    queue_copies(observer, state, "remote_copy", &profile_id, None, expanded, None)
}

pub fn enqueue_remote_relay(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    request: RemoteRelayRequest,
) -> ApiResponse<Vec<TransferListItem>> {
    let src_profile_id = match active_profile_id(&state) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    if let Err(err) = assert_relay_target_profile(&state, &request.dest_profile_id) {
        return ApiResponse::err(err);
    }
    let response = enqueue_remote_relay_for_profiles(observer, Arc::clone(&state), &src_profile_id, request, None);
    if !response.ok {
        ssh::check_relay_sessions(&state);
    }
    response
}

/// For a caller that names both connections (MCP): the relay runs on each profile's own pool, so it needs no GUI
/// relay session. `mcp_roots` (queued by an MCP tool) is stored with each item, which marks it for the MCP checks
/// the relay runs again when it starts (`mcp_guard::preflight_remote`).
pub(crate) fn enqueue_remote_relay_for_profiles(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    src_profile_id: &str,
    request: RemoteRelayRequest,
    mcp_roots: Option<&crate::mcp::security::McpLocalRoots>,
) -> ApiResponse<Vec<TransferListItem>> {
    let src_profile_id = src_profile_id.to_string();
    if src_profile_id == request.dest_profile_id {
        return ApiResponse::<Vec<TransferListItem>>::err(
            "Relay source and destination must be different servers.",
        );
    }
    if request.remote_paths.is_empty() {
        return ApiResponse::<Vec<TransferListItem>>::err("Select at least one remote item to relay.");
    }
    let dest_dir = match ssh::listed_remote_path(&request.remote_dest_dir) {
        Ok(dir) => dir,
        Err(err) => return ApiResponse::err(err),
    };

    let selected = match selected_items(&state, &src_profile_id, &request.remote_paths) {
        Ok(selected) => selected,
        Err(err) => return ApiResponse::err(err),
    };
    let expanded = match ssh::with_two_transfer_sftps(
        &state,
        &src_profile_id,
        &request.dest_profile_id,
        |sftp_src, sftp_dst| {
            let mut walk = CopyWalk { state: &state, profile_id: &src_profile_id, sftp: sftp_src, dest_root: &dest_dir, files: Vec::new(), folders: Vec::new() };
            for (path, stat) in &selected {
                walk.add_selected(path, stat)?;
            }
            walk.create_folders(&request.dest_profile_id, sftp_dst)?;
            Ok(walk.files)
        },
    ) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };

    queue_copies(observer, state, "remote_relay", &request.dest_profile_id, Some(&src_profile_id), expanded, mcp_roots)
}

pub fn validate_and_sanitize_remote_url(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("URL cannot be empty".to_string());
    }

    // Immediately reject control characters, newlines, carriage returns, or null bytes on raw input
    if raw.chars().any(|c| c.is_control() || c == '\0' || c == '\n' || c == '\r') {
        return Err("URL contains invalid control characters or newlines".to_string());
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL cannot be empty".to_string());
    }

    let parsed = match url::Url::parse(trimmed) {
        Ok(u) => u,
        Err(e) => return Err(format!("Invalid URL syntax: {e}")),
    };

    // Strictly whitelist schemes: http and https
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(format!("Unsupported URL protocol \"{scheme}://\". Only HTTP and HTTPS URLs are allowed."));
    }

    if parsed.host_str().is_none() || parsed.host_str().unwrap().trim().is_empty() {
        return Err("URL must contain a valid domain or host".to_string());
    }

    Ok(parsed.to_string())
}

pub fn sanitize_remote_url_filename(raw: &str) -> String {
    // 1. Extract basename if any path separators present
    let raw_base = raw.replace('\\', "/");
    let base = raw_base.split('/').rfind(|s| !s.is_empty()).unwrap_or(raw);

    // 2. Filter out control characters, null bytes, shell metacharacters, and path separators
    let mut cleaned: String = base
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | ';' | '&' | '`' | '$' | '{' | '}' | '\n' | '\r' | '\t'))
        .collect();

    // 3. Repeatedly trim leading whitespace, dashes, and dots to eliminate option/flag injection
    loop {
        let trimmed_start = cleaned.trim_start();
        if trimmed_start.starts_with('-') || trimmed_start.starts_with('.') {
            cleaned = trimmed_start[1..].to_string();
        } else if trimmed_start.len() != cleaned.len() {
            cleaned = trimmed_start.to_string();
        } else {
            break;
        }
    }

    let final_trimmed = cleaned.trim();
    if final_trimmed.is_empty() || final_trimmed == "." || final_trimmed == ".." {
        "downloaded_file.bin".to_string()
    } else if final_trimmed.len() > 200 {
        // Byte 200 may be inside a letter; the ending stays, it says what the file is.
        let ending = final_trimmed.rfind('.').map_or("", |at| &final_trimmed[at..]);
        let ending = if ending.len() <= 20 { ending } else { "" };
        let mut end = 200 - ending.len();
        while !final_trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}{ending}", &final_trimmed[..end])
    } else {
        final_trimmed.to_string()
    }
}

/// What was chosen for an address and is not in its queue row, because the row is stored.
/// shortcut: gone after a restart (the source then answers 401, and the error says so); needs the keyring to last longer.
#[derive(Clone, Default)]
pub(crate) struct UrlChoices {
    pub password: Option<secrecy::SecretString>,
    pub through_this_pc: bool,
}

/// The sign-in for an address leaves the memory with its transfer.
pub(crate) fn forget_removed_addresses(state: &AppState) {
    if let Ok(mut choices) = URL_CHOICES.lock() {
        choices.retain(|id, _| !matches!(app_db::get_transfer(&state.db_path, id), Ok(None)));
    }
}

pub(crate) static URL_CHOICES: std::sync::LazyLock<std::sync::Mutex<HashMap<String, UrlChoices>>> = std::sync::LazyLock::new(Default::default);

/// The text behind %20 and the like.
fn percent_decoded(text: &str) -> String {
    let one_name = text.replace('+', "%2B").replace('&', "%26").replace('=', "%3D");
    url::form_urlencoded::parse(one_name.as_bytes()).next().map(|(name, _)| name.into_owned()).unwrap_or_default()
}

/// The address with the sign-in in it, the one to store (without the password), and the password.
pub(crate) fn address_with_sign_in(address: &str, user: Option<&str>, password: Option<&str>) -> Result<(String, String, Option<secrecy::SecretString>), String> {
    let mut url = url::Url::parse(address).map_err(|e| format!("Invalid URL syntax: {e}"))?;
    let no_sign_in = |()| "This address cannot have a sign-in.".to_string();
    if let Some(user) = user.filter(|user| !user.is_empty()) {
        url.set_username(&user.replace('%', "%25")).map_err(no_sign_in)?; // `url` leaves a % as it is
    }
    if let Some(password) = password.filter(|password| !password.is_empty()) {
        url.set_password(Some(&password.replace('%', "%25"))).map_err(no_sign_in)?;
    }
    let full = url.to_string();
    let password = url.password().map(percent_decoded);
    url.set_password(None).map_err(no_sign_in)?;
    Ok((full, url.to_string(), password.map(Into::into)))
}

/// The file name in a Content-Disposition header.
fn disposition_filename(header: &str) -> Option<String> {
    let value_of = |key: &str| {
        let at = header.to_ascii_lowercase().find(key)? + key.len();
        let rest = header[at..].trim_start();
        Some(match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().unwrap_or_default(),
            None => rest.split(';').next().unwrap_or_default().trim(),
        })
    };
    // filename*=UTF-8''na%C3%AFve.txt
    let extended = value_of("filename*=").and_then(|value| value.rsplit_once('\'')).map(|(_, name)| percent_decoded(name));
    extended.or_else(|| value_of("filename=").map(str::to_string)).filter(|name| !name.is_empty())
}

pub fn safe_http_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            attempt.error("too many redirects (max 10)")
        } else {
            let is_valid = attempt.url().scheme() == "http" || attempt.url().scheme() == "https";
            if is_valid {
                attempt.follow()
            } else {
                attempt.error("disallowed redirect scheme (only http/https allowed)")
            }
        }
    })
}

/// The fetch on the server. `timeout_secs` (the data timeout, `statusTimeoutSecs`): curl gives up when the source
/// does not connect or sends under 1 KiB/s for that long, wget when it does not connect or sends nothing for that long.
/// `--fail`: without it curl saves the page of an HTTP error as the file and calls that a success. Nothing may be
/// printed: libssh2 does not report the end of a command that left something unread.
pub fn build_remote_url_exec_command(use_curl: bool, remote_temp_path: &str, source_url: &str, timeout_secs: u64) -> String {
    let remote_temp_quoted = shell_quote_posix(remote_temp_path);
    let url_quoted = shell_quote_posix(source_url);
    if use_curl {
        format!(
            "curl --connect-timeout {timeout_secs} --speed-limit {MIN_SOURCE_BYTES_PER_SEC} --speed-time {timeout_secs} --fail -s -L --proto =http,https --proto-default https --proto-redir =http,https --output {} -- {} 2>/dev/null",
            remote_temp_quoted, url_quoted
        )
    } else {
        format!(
            "wget --connect-timeout={timeout_secs} --read-timeout={timeout_secs} -q --max-redirect=0 --output-document={} -- {} 2>/dev/null",
            remote_temp_quoted, url_quoted
        )
    }
}

/// The slowest a remote URL source may send, averaged over the data timeout, before the fetch gives up.
/// shortcut: a fixed floor (1 KiB/s); make it a setting if someone needs to fetch from a slower source.
pub(crate) const MIN_SOURCE_BYTES_PER_SEC: u64 = 1024;

pub fn probe_remote_url(url_str: &str) -> ApiResponse<RemoteUrlProbeResponse> {
    let validated_url = match validate_and_sanitize_remote_url(url_str) {
        Ok(u) => u,
        Err(err) => return ApiResponse::err(err),
    };

    let parsed = match url::Url::parse(&validated_url) {
        Ok(u) => u,
        Err(e) => return ApiResponse::err(format!("Invalid URL: {e}")),
    };

    let filename = parsed
        .path_segments()
        .and_then(|mut segs| segs.next_back())
        .filter(|s| !s.is_empty())
        .map(|name| sanitize_remote_url_filename(&percent_decoded(name)))
        .unwrap_or_else(|| "downloaded_file.bin".to_string());

    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .redirect(safe_http_redirect_policy())
        .user_agent("FireSend-Desktop/0.2.0 (Windows NT 10.0; Win64; x64)")
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return ApiResponse::ok(RemoteUrlProbeResponse {
                url: validated_url,
                filename,
                total_size: None,
                mime_type: None,
                accept_ranges: false,
            });
        }
    };

    let mut total_size = None;
    let mut mime_type = None;
    let mut accept_ranges = false;
    let mut resolved_filename = filename;

    if let Ok(resp) = client.head(&validated_url).send() {
        if resp.status().is_success() || resp.status().is_redirection() {
            total_size = resp.content_length();
            mime_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .map(|s| s.to_string());

            if let Some(ar) = resp.headers().get(reqwest::header::ACCEPT_RANGES) {
                if let Ok(val) = ar.to_str() {
                    accept_ranges = val.to_lowercase().contains("bytes");
                }
            }

            if let Some(cd) = resp.headers().get(reqwest::header::CONTENT_DISPOSITION) {
                if let Some(name) = disposition_filename(&String::from_utf8_lossy(cd.as_bytes())) {
                    let sanitized = sanitize_remote_url_filename(&name);
                    if !sanitized.is_empty() && sanitized != "downloaded_file.bin" {
                        resolved_filename = sanitized;
                    }
                }
            }
        }
    }

    ApiResponse::ok(RemoteUrlProbeResponse {
        url: validated_url,
        filename: resolved_filename,
        total_size,
        mime_type,
        accept_ranges,
    })
}

pub fn enqueue_remote_url(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    request: RemoteUrlUploadRequest,
) -> ApiResponse<TransferListItem> {
    let profile_id = match active_profile_id(&state) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    enqueue_remote_url_for_profile(observer, state, &profile_id, request, None)
}

/// MCP names the connection explicitly even when only one pool is open.
pub(crate) fn enqueue_remote_url_for_profile(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    profile_id: &str,
    request: RemoteUrlUploadRequest,
    mcp_roots: Option<&crate::mcp::security::McpLocalRoots>,
) -> ApiResponse<TransferListItem> {
    let profile_id = profile_id.to_string();

    let raw_url = request.url.trim();
    let validated_url = match validate_and_sanitize_remote_url(raw_url) {
        Ok(u) => u,
        Err(err) => return ApiResponse::err(err),
    };

    let sign_in = address_with_sign_in(&validated_url, request.http_auth_username.as_deref(), request.http_auth_password.as_deref());
    let (full_url, stored_url, password) = match sign_in {
        Ok(parts) => parts,
        Err(err) => return ApiResponse::err(err),
    };

    let probed = probe_remote_url(&full_url);
    let raw_filename = request
        .filename
        .filter(|s| !s.trim().is_empty())
        .or_else(|| probed.data.as_ref().map(|d| d.filename.clone()))
        .unwrap_or_else(|| "downloaded_file.bin".to_string());

    let sanitized_filename = sanitize_remote_url_filename(&raw_filename);
    let remote_dir = match ssh::listed_remote_path(&request.remote_dir) {
        Ok(dir) => dir,
        Err(err) => return ApiResponse::err(err),
    };
    let dest_remote_path = format!("{remote_dir}/{sanitized_filename}");
    let total_size = probed.data.as_ref().and_then(|d| d.total_size).unwrap_or(0);

    let _enqueue_guard = match acquire_enqueue_lock(state.as_ref()) {
        Ok(guard) => guard,
        Err(err) => return ApiResponse::err(err),
    };

    if find_live_duplicate_transfer(
        state.as_ref(),
        "remote_url",
        &profile_id,
        None,
        &dest_remote_path,
        Some(&stored_url),
        None,
    )
    .is_some()
    {
        return ApiResponse::err("This remote URL upload is already queued or active.");
    }

    let item = queue_item(
        Uuid::now_v7().to_string(),
        profile_id.clone(),
        sanitized_filename,
        "remote_url",
        None,
        dest_remote_path,
        Some(stored_url),
        None,
        None,
        None,
        None,
        None,
        total_size,
        0,
        "queued",
    );

    if let Err(err) = app_db::upsert_transfers_batch_with_mcp_roots(&state.db_path, &profile_id, std::slice::from_ref(&item), mcp_roots) {
        return ApiResponse::err(err);
    }
    let through_this_pc = request.prefer_server_exec == Some(false);
    if through_this_pc || password.is_some() {
        if let Ok(mut choices) = URL_CHOICES.lock() {
            choices.insert(item.id.clone(), UrlChoices { password, through_this_pc });
        }
    }
    drop(_enqueue_guard);
    emit_transfer(observer.as_ref(), "transfer:state", &item);

    maybe_start_next(observer, state);
    ApiResponse::ok(item)
}

#[cfg(test)]
mod address_tests {
    use super::*;

    #[test]
    fn the_name_of_a_file_behind_an_address() {
        for (header, name) in [
            ("attachment; filename=\"a b.zip\"; size=3", Some("a b.zip")),
            ("attachment; filename=plain.txt; size=3", Some("plain.txt")),
            ("attachment; filename=\"x.txt\"; filename*=UTF-8''na%C3%AFve%20x.txt", Some("na\u{ef}ve x.txt")),
            ("inline", None),
        ] {
            assert_eq!(disposition_filename(header).as_deref(), name, "{header}");
        }
        assert_eq!(percent_decoded("a%20b+c&d=e.txt"), "a b+c&d=e.txt");
        // 200 bytes end inside a letter here: this crashed.
        let long = sanitize_remote_url_filename(&format!("a{}.zip", "\u{e9}".repeat(150)));
        assert!(long.len() <= 200 && long.starts_with("a\u{e9}") && long.ends_with("\u{e9}.zip"), "{long}");
    }

    #[test]
    fn a_password_is_not_in_the_stored_address() {
        use secrecy::ExposeSecret;
        for (address, user, password) in [("https://x.test/a", Some("me"), Some("p@ss w%41")), ("https://me:p%40ss%20w%2541@x.test/a", None, None)] {
            let (full, stored, secret) = address_with_sign_in(address, user, password).unwrap();
            assert_eq!(stored, "https://me@x.test/a");
            assert_eq!(secret.unwrap().expose_secret(), "p@ss w%41");
            assert_eq!(full, "https://me:p%40ss%20w%2541@x.test/a");
        }
        assert!(address_with_sign_in("https://x.test/a", None, None).unwrap().2.is_none());
    }
}

#[cfg(test)]
mod skip_zero_byte_tests {
    use super::*;
    use crate::transfer_observer::MockTransferObserver;

    #[test]
    fn upload_batch_skips_empty_files_only_when_asked() {
        let dir = crate::test_dir::tempdir().unwrap();
        let empty = dir.path().join("empty.txt");
        let full = dir.path().join("full.txt");
        fs::write(&empty, b"").unwrap();
        fs::write(&full, b"x").unwrap();
        let enqueue = |skip: Option<bool>, db: &str| {
            let state = crate::mcp::create_headless_app_state(dir.path().join(db));
            state.default_transfer_settings.lock().unwrap().skip_zero_byte_files = skip;
            let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
            let request = UploadRequest {
                local_paths: vec![empty.to_string_lossy().to_string(), full.to_string_lossy().to_string()],
                remote_dir: "/srv".into(),
                conflict_policy: None,
                relative_paths: None,
            };
            let response = enqueue_uploads_for_profile(observer, Arc::clone(&state), "p-missing", request);
            // The queued uploads start (and fail) on their own threads: stop them before `dir` is deleted.
            crate::test_dir::stop_transfers(&state, 1);
            let mut names: Vec<String> = response.data.unwrap().into_iter().map(|item| item.name).collect();
            names.sort();
            names
        };

        assert_eq!(enqueue(Some(true), "skip.sqlite"), vec!["full.txt"]);
        assert_eq!(enqueue(None, "keep.sqlite"), vec!["empty.txt", "full.txt"]);
    }
}

/// The readdir attributes of a folder entry, when they can stand in for a `stat` of it: a plain file or folder
/// (readdir reports links as links, so a link, an entry without a type or the walk root still gets its own `stat`,
/// which follows links as before). Saves one round trip per entry in the folder download walk.
fn listed_plain_entry(listed: Option<ssh2::FileStat>) -> Option<ssh2::FileStat> {
    listed.filter(|stat| stat.perm.is_some() && (stat.file_type().is_dir() || stat.file_type().is_file()))
}

#[cfg(test)]
mod listed_entry_tests {
    use super::listed_plain_entry;

    fn stat(perm: Option<u32>) -> ssh2::FileStat {
        ssh2::FileStat { size: Some(5), uid: None, gid: None, perm, atime: None, mtime: None }
    }

    #[test]
    fn only_plain_files_and_folders_skip_their_stat() {
        assert!(listed_plain_entry(Some(stat(Some(0o100644)))).is_some(), "file");
        assert!(listed_plain_entry(Some(stat(Some(0o040755)))).is_some(), "folder");
        assert!(listed_plain_entry(Some(stat(Some(0o120777)))).is_none(), "link: stat follows it");
        assert!(listed_plain_entry(Some(stat(None))).is_none(), "no type");
        assert!(listed_plain_entry(None).is_none(), "walk root");
    }
}
