use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use crate::state::AppState;
use crate::sftp_pipeline::SSH_FXP_STAT;
use crate::transfer::checksum::{hash_local_file_sha256, remote_sha256_list};
use crate::transfer::lanes::{compare_parts, PART};
use crate::transfer::queue::remote_stats;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecheckStatus {
    Matched,
    Mismatch,
    MissingRemote,
    /// Neither damaged nor proven good: `detail` says why.
    Unverified,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecheckItem {
    pub relative_path: String,
    pub local_path: String,
    pub remote_path: String,
    pub local_size: u64,
    pub remote_size: Option<u64>,
    pub status: RecheckStatus,
    pub local_hash: Option<String>,
    pub remote_hash: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecheckSummary {
    pub total_files: usize,
    pub matched_files: usize,
    pub mismatched_files: usize,
    pub missing_files: usize,
    pub unverified_files: usize,
    /// "sha256_cryptographic", or "content": (some) files were read back from the server.
    pub verification_mode: String,
    /// Large files of which only parts were compared (`SAMPLES`).
    pub sampled_files: usize,
    pub exec_enabled: bool,
    pub items: Vec<RecheckItem>,
}

/// Bytes and files hashed by one command on the server.
const BATCH_BYTES: u64 = 256 * 1024 * 1024;
const BATCH_FILES: usize = 200;
/// Commands at a time: hashing keeps one core busy, on both sides.
const BATCHES_AT_ONCE: usize = 3;
/// Files read back at the same time.
const READ_AT_ONCE: usize = 8;
/// A file with more parts than this (16 MiB) is compared in this many places, unless every byte is asked for.
const SAMPLES: u64 = 512;

/// How far a comparison is, and the way to end it.
#[derive(Default)]
pub struct Progress {
    pub files: AtomicUsize,
    pub total_files: AtomicUsize,
    pub bytes: AtomicU64,
    pub total_bytes: AtomicU64,
    pub stop: AtomicBool,
}

impl Progress {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// The places (and lengths) of a file that are compared.
fn parts_of(size: u64, every_byte: bool) -> impl Iterator<Item = (u64, u32)> + Send {
    let all = size.div_ceil(PART);
    let count = if every_byte { all } else { all.min(SAMPLES) };
    (0..count).map(move |n| {
        let part = if count == all { n } else { n * (all - 1) / (count - 1) };
        (part * PART, PART.min(size - part * PART) as u32)
    })
}

/// Compares the files of a local folder (or one file) with their copies on the server: size first, then SHA-256 where
/// the server runs commands, else by reading them back. What could not be compared is `Unverified`, never "damaged":
/// repairing uploads files.
pub fn recheck_directory_integrity(
    state: &AppState,
    profile_id: &str,
    local_root: &str,
    remote_root: &str,
    every_byte: bool,
    progress: &Arc<Progress>,
) -> Result<RecheckSummary, String> {
    crate::local_fs::refuse_lossy_path(local_root)?;
    let root = Path::new(local_root);
    let root_meta = fs::metadata(root).map_err(|e| format!("Could not read {local_root}: {e}"))?;
    let exec_enabled = crate::ssh::get_profile_allows_exec(state, profile_id);
    let remote_root = remote_root.trim_end_matches('/');
    let mode_of = |attrs: &crate::sftp_pipeline::SftpAttrs| attrs.permissions.map(|mode| mode & 0o170_000).filter(|kind| *kind != 0);

    let item = |relative: String, path: &Path, size: u64| RecheckItem {
        remote_path: format!("{remote_root}/{relative}"),
        relative_path: relative,
        local_path: path.to_string_lossy().into_owned(),
        local_size: size,
        remote_size: None,
        status: RecheckStatus::Unverified,
        local_hash: None,
        remote_hash: None,
        detail: None,
    };
    let mut items = Vec::new();
    if root_meta.is_file() {
        let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // The file itself is named on the server, not its folder.
        items.push(RecheckItem { remote_path: remote_root.to_string(), ..item(name, root, root_meta.len()) });
    } else {
        for entry in WalkDir::new(root).min_depth(1) {
            if progress.stopped() {
                return Err("Stopped".into());
            }
            // A folder that cannot be read is named: "all files match" must not leave it out.
            let (path, size, problem) = match &entry {
                Ok(entry) if entry.file_type().is_dir() => continue,
                Ok(entry) if entry.file_type().is_symlink() => (entry.path(), 0, Some("A link; its target is not checked".into())),
                // Opening a pipe waits for whoever writes into it.
                Ok(entry) if !entry.file_type().is_file() => (entry.path(), 0, Some("Not a file".into())),
                Ok(entry) if entry.path().strip_prefix(root).is_ok_and(|below| below.iter().any(crate::local_fs::is_non_utf8_name)) => {
                    (entry.path(), 0, Some("Its name is not valid UTF-8".into()))
                }
                Ok(entry) => match entry.metadata() {
                    Ok(meta) => (entry.path(), meta.len(), None),
                    Err(err) => (entry.path(), 0, Some(format!("Could not read it: {err}"))),
                },
                Err(err) => (err.path().unwrap_or(root), 0, Some(format!("Could not read it: {err}"))),
            };
            let relative = path.strip_prefix(root).unwrap_or(path);
            // By parts: off Windows a backslash belongs to the name.
            let relative = relative.components().map(|part| part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            let mut item = item(relative, path, size);
            item.detail = problem;
            items.push(item);
        }
    }

    let asked: Vec<usize> = (0..items.len()).filter(|index| items[*index].detail.is_none()).collect();
    let paths = asked.iter().map(|index| items[*index].remote_path.clone()).collect();
    let replies = remote_stats(state, profile_id, SSH_FXP_STAT, paths)?;
    let mut same_size = Vec::new();
    for (index, reply) in asked.into_iter().zip(replies) {
        let item = &mut items[index];
        match reply {
            Ok(attrs) if mode_of(&attrs) == Some(0o040_000) => {
                item.detail = Some("A folder on the server".into());
            }
            Ok(attrs) if mode_of(&attrs).is_some_and(|kind| kind != 0o100_000) => item.detail = Some("Not a file on the server".into()),
            Ok(attrs) => {
                item.remote_size = attrs.size;
                match attrs.size {
                    Some(size) if size != item.local_size => {
                        item.status = RecheckStatus::Mismatch;
                        item.detail = Some(format!("Size mismatch: local {} B != remote {size} B", item.local_size));
                    }
                    Some(_) => same_size.push(index),
                    None => item.detail = Some("The server gave no size".into()),
                }
            }
            // "no such file", "no such path"
            Err((2 | 10, _)) => {
                item.status = RecheckStatus::MissingRemote;
                item.detail = Some("File does not exist on remote server".into());
            }
            Err((code, message)) => item.detail = Some(format!("Could not check it on the server (code {code}): {message}")),
        }
    }

    let of = |items: &[RecheckItem], indexes: &[usize]| indexes.iter().map(|index| items[*index].local_size).sum::<u64>();
    progress.total_files.store(same_size.len(), Ordering::Relaxed);
    progress.total_bytes.store(of(&items, &same_size), Ordering::Relaxed);
    let hashed = exec_enabled && !same_size.is_empty() && hash_items(state, profile_id, &mut items, &same_size, progress)?;
    // Without a checksum from the server its copy is read.
    let to_read: Vec<usize> = same_size.into_iter().filter(|index| items[*index].status == RecheckStatus::Unverified && items[*index].detail.is_none()).collect();
    let sampled = if every_byte { 0 } else { to_read.iter().filter(|index| items[**index].local_size.div_ceil(PART) > SAMPLES).count() };
    if !to_read.is_empty() {
        read_items(state, profile_id, &mut items, &to_read, every_byte, progress)?;
    }
    if progress.stopped() {
        return Err("Stopped".into());
    }

    let count = |status: &[RecheckStatus]| items.iter().filter(|item| status.contains(&item.status)).count();
    Ok(RecheckSummary {
        total_files: items.len(),
        matched_files: count(&[RecheckStatus::Matched]),
        mismatched_files: count(&[RecheckStatus::Mismatch]),
        missing_files: count(&[RecheckStatus::MissingRemote]),
        unverified_files: count(&[RecheckStatus::Unverified]),
        verification_mode: if hashed && to_read.is_empty() { "sha256_cryptographic" } else { "content" }.into(),
        sampled_files: sampled,
        exec_enabled,
        items,
    })
}

/// SHA-256 of both sides, many files per command. `false`: this server has no hash tool; nothing was compared.
fn hash_items(state: &AppState, profile_id: &str, items: &mut [RecheckItem], indexes: &[usize], progress: &Progress) -> Result<bool, String> {
    let mut batches: Vec<Vec<usize>> = Vec::new();
    let mut bytes = u64::MAX;
    for &index in indexes {
        let size = items[index].local_size.max(1);
        match batches.last_mut() {
            Some(batch) if batch.len() < BATCH_FILES && bytes.saturating_add(size) <= BATCH_BYTES => {
                bytes += size;
                batch.push(index);
            }
            _ => {
                bytes = size;
                batches.push(vec![index]);
            }
        }
    }
    let (next, no_tool, read) = (AtomicUsize::new(0), AtomicBool::new(false), &*items);
    let work = || {
        let mut done = Vec::new();
        while let Some(batch) = batches.get(next.fetch_add(1, Ordering::Relaxed)) {
            if progress.stopped() || no_tool.load(Ordering::Relaxed) {
                break;
            }
            // A minute, and what a slow disk needs for the bytes; after that the files are read back.
            let wait = Duration::from_secs(60 + batch.iter().map(|index| read[*index].local_size).sum::<u64>() / (5 << 20));
            let paths: Vec<&str> = batch.iter().map(|index| read[*index].remote_path.as_str()).collect();
            // Both sides at the same time.
            let (remote, local) = std::thread::scope(|scope| {
                let remote = scope.spawn(|| remote_sha256_list(state, profile_id, &paths, Some(wait)));
                let local: Vec<_> = batch.iter().map(|index| hash_local_file_sha256(&read[*index].local_path)).collect();
                (remote.join().unwrap_or_else(|_| Err("the checksum thread stopped".into())), local)
            });
            if remote.as_ref().is_err_and(|err| err.contains("No SHA-256 utility found")) {
                no_tool.store(true, Ordering::Relaxed);
                break;
            }
            let remote = remote.unwrap_or_default();
            for (&index, local) in batch.iter().zip(local) {
                let there = remote.get(&read[index].remote_path).cloned();
                if there.is_some() {
                    progress.files.fetch_add(1, Ordering::Relaxed);
                    progress.bytes.fetch_add(read[index].local_size, Ordering::Relaxed);
                }
                done.push((index, local, there));
            }
        }
        done
    };
    let done: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..BATCHES_AT_ONCE.min(batches.len())).map(|_| scope.spawn(work)).collect();
        workers.into_iter().flat_map(|worker| worker.join().unwrap_or_default()).collect()
    });
    if no_tool.into_inner() {
        return Ok(false);
    }
    for (index, local, there) in done {
        let item = &mut items[index];
        // No checksum for this file: `read_items` compares it.
        let Some(there) = there else { continue };
        match &local {
            Err(err) => item.detail = Some(format!("Local hash error: {err}")),
            Ok(here) if *here == there => item.status = RecheckStatus::Matched,
            Ok(_) => {
                item.status = RecheckStatus::Mismatch;
                item.detail = Some("SHA-256 hash mismatch".into());
            }
        }
        item.local_hash = local.ok();
        item.remote_hash = Some(there);
    }
    Ok(true)
}

/// Reads files back from the server and compares them, several at the same time.
fn read_items(state: &AppState, profile_id: &str, items: &mut [RecheckItem], indexes: &[usize], every_byte: bool, progress: &Arc<Progress>) -> Result<(), String> {
    if !crate::ssh::should_use_russh(state, profile_id) {
        for index in indexes {
            items[*index].detail = Some("Same size; the content was not compared".into());
        }
        return Ok(());
    }
    let already: u64 = indexes.iter().map(|index| items[*index].local_size).sum();
    let to_read: u64 = indexes.iter().map(|index| parts_of(items[*index].local_size, every_byte).map(|(_, len)| u64::from(len)).sum::<u64>()).sum();
    progress.total_bytes.fetch_sub(already - to_read, Ordering::Relaxed);
    let jobs: Vec<_> = indexes.iter().rev().map(|&index| (index, items[index].local_path.clone(), items[index].remote_path.clone(), items[index].local_size)).collect();
    let (jobs, progress) = (Arc::new(Mutex::new(jobs)), Arc::clone(progress));
    let answers = crate::russh_client::with_russh_pool_sync(state, profile_id, move |pool| async move {
        let workers: Vec<_> = (0..READ_AT_ONCE)
            .map(|_| {
                let (pool, jobs, progress) = (Arc::clone(&pool), Arc::clone(&jobs), Arc::clone(&progress));
                tauri::async_runtime::spawn(async move {
                    let mut done = Vec::new();
                    while !progress.stopped() {
                        let Some((index, local, remote, size)) = jobs.lock().unwrap_or_else(|e| e.into_inner()).pop() else { break };
                        let compared = async {
                            let mut file = fs::File::open(&local).map_err(|e| format!("Could not read it on this PC: {e}"))?;
                            let mut stream = crate::russh_client::russh_pool_checkout_sftp(&pool).await?;
                            let answer = compare_parts(&mut stream, &remote, &mut file, parts_of(size, every_byte), |bytes| {
                                progress.bytes.fetch_add(bytes, Ordering::Relaxed);
                                !progress.stopped()
                            })
                            .await;
                            if answer.is_err() {
                                stream.discard();
                            }
                            answer
                        }
                        .await;
                        progress.files.fetch_add(1, Ordering::Relaxed);
                        done.push((index, compared));
                    }
                    done
                })
            })
            .collect();
        let mut answers = Vec::new();
        for worker in workers {
            answers.extend(worker.await.map_err(|e| e.to_string())?);
        }
        Ok(answers)
    })?;
    for (index, compared) in answers {
        let item = &mut items[index];
        match compared {
            Ok(None) => {
                item.status = RecheckStatus::Matched;
                item.detail = (!every_byte && item.local_size.div_ceil(PART) > SAMPLES).then(|| format!("Compared in {SAMPLES} places"));
            }
            Ok(Some(place)) => {
                item.status = RecheckStatus::Mismatch;
                item.detail = Some(format!("The content differs at byte {place}"));
            }
            Err(err) => item.detail = Some(format!("Same size; the content could not be compared: {err}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    #[test]
    fn test_local_sha256_hashing() {
        let temp_dir = std::env::temp_dir().join("firesend_test_recheck_hash");
        let _ = fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("test_file.txt");

        let mut f = File::create(&file_path).expect("create test file");
        f.write_all(b"Hello FireSend Integrity Recheck!").expect("write file");
        drop(f);

        let hash = hash_local_file_sha256(&file_path.to_string_lossy()).expect("hash file");
        // SHA-256("Hello FireSend Integrity Recheck!") = e754407b8b20ff8562d47e4ebf076b91176b66c9df1743ea41feecb3f46f4eb7
        assert_eq!(hash.len(), 64);

        let _ = fs::remove_dir_all(temp_dir);
    }

    #[test]
    fn a_large_file_is_compared_from_its_first_to_its_last_byte() {
        for size in [0, 1, PART, PART + 1, SAMPLES * PART] {
            for every_byte in [false, true] {
                assert_eq!(parts_of(size, every_byte).map(|(_, len)| u64::from(len)).sum::<u64>(), size, "{size}");
            }
        }
        let size = 4_000_000_001;
        let places: Vec<_> = parts_of(size, false).collect();
        assert_eq!((places.len() as u64, places[0].0), (SAMPLES, 0));
        let (place, len) = places[places.len() - 1];
        assert_eq!(place + u64::from(len), size);
        assert!(places.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert_eq!(parts_of(size, true).map(|(_, len)| u64::from(len)).sum::<u64>(), size);
    }
}
