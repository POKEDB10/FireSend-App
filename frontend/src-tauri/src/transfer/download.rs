use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use zip2::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

use crate::app_db;
use crate::models::TransferListItem;
use crate::sftp_pipeline;
use crate::ssh::{self, shell_quote_posix};
use crate::state::AppState;
use crate::transfer_observer::TransferObserver;

use super::*;

pub(crate) fn local_tar_available() -> bool {
    hide_process_window(Command::new("tar"))
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}


pub(crate) fn cleanup_local_dir(path: &Path) {
    let _ = fs::remove_dir_all(path);
}

pub(crate) fn finalize_download_directory(temp_extracted_root: &Path, final_local_path: &Path) -> Result<(), String> {
    if let Some(parent) = final_local_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if final_local_path.exists() {
        return Err(format!(
            "Local destination already exists before finalizing batch download: {}",
            final_local_path.to_string_lossy()
        ));
    }
    fs::rename(temp_extracted_root, final_local_path).map_err(|e| e.to_string())
}

pub fn preallocate_file_zero_stall(file: &std::fs::File, total_size: u64) -> Result<(), String> {
    if total_size == 0 {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::io::AsRawHandle;
        let handle = file.as_raw_handle();
        const FSCTL_SET_SPARSE: u32 = 0x000900C4;
        const FILE_END_OF_FILE_INFO: i32 = 6;
        #[repr(C)]
        struct FileEndOfFileInfo {
            end_of_file: i64,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn SetFileInformationByHandle(
                hFile: *mut std::ffi::c_void,
                FileInformationClass: i32,
                lpFileInformation: *const std::ffi::c_void,
                dwBufferSize: u32,
            ) -> i32;
            fn SetFileValidData(hFile: *mut std::ffi::c_void, ValidDataLength: i64) -> i32;
            fn DeviceIoControl(
                hDevice: *mut std::ffi::c_void,
                dwIoControlCode: u32,
                lpInBuffer: *const std::ffi::c_void,
                nInBufferSize: u32,
                lpOutBuffer: *mut std::ffi::c_void,
                nOutBufferSize: u32,
                lpBytesReturned: *mut u32,
                lpOverlapped: *mut std::ffi::c_void,
            ) -> i32;
        }
        // SAFETY: File handle is valid; parameters match Win32 API contracts.
        unsafe {
            // Mark sparse FIRST so extending EOF or writing out-of-order NEVER triggers
            // a 1.5s-8.0s synchronous NTFS VDL zero-fill stall for non-admin users!
            let mut bytes_returned: u32 = 0;
            let _ = DeviceIoControl(
                handle as *mut _,
                FSCTL_SET_SPARSE,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut bytes_returned,
                std::ptr::null_mut(),
            );
            let eof_info = FileEndOfFileInfo {
                end_of_file: total_size as i64,
            };
            if SetFileInformationByHandle(
                handle as *mut _,
                FILE_END_OF_FILE_INFO,
                &eof_info as *const _ as *const _,
                std::mem::size_of::<FileEndOfFileInfo>() as u32,
            ) == 0
            {
                return file.set_len(total_size).map_err(|e| e.to_string());
            }
            let _ = SetFileValidData(handle as *mut _, total_size as i64);
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: libc::fallocate called on open file descriptor with standard parameters.
        let rc = unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, total_size as libc::off_t) };
        if rc == 0 {
            return Ok(());
        }
        file.set_len(total_size).map_err(|e| e.to_string())
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        file.set_len(total_size).map_err(|e| e.to_string())
    }
}

pub use super::work_stealer::{ALIGN_64K, MIN_STEAL_SPLIT_BYTES, StripeWorkStealer, WorkerLeaseState};



pub(crate) fn is_transient_local_finalize_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    ) || matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

pub(crate) fn local_finalize_retry_delay(attempt: usize) -> Duration {
    Duration::from_millis(
        LOCAL_FINALIZE_RETRY_BASE_DELAY_MS.saturating_mul((attempt as u64).saturating_add(1)),
    )
}

pub(crate) fn finalize_local_temp_file_with_retry(
    local_temp_path: &str,
    final_local_path: &str,
    expected_size: u64,
    missing_temp_message: &str,
    size_mismatch_message: &str,
    finalize_failure_prefix: &str,
    before_replace: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    for attempt in 0..LOCAL_FINALIZE_RETRY_ATTEMPTS {
        match fs::metadata(local_temp_path) {
            Ok(metadata) => {
                if !metadata.is_file() || metadata.len() != expected_size {
                    return Err(size_mismatch_message.into());
                }
            }
            Err(temp_error) => {
                if attempt > 0 && local_file_matches(final_local_path, expected_size) {
                    return Ok(());
                }
                return Err(format!("{missing_temp_message}: {temp_error}"));
            }
        }

        if fs::metadata(final_local_path).is_ok_and(|existing| !existing.is_file()) {
            return Err(format!(
                "Local destination already exists as a directory: {final_local_path}"
            ));
        }

        // fs::rename replaces an existing file (MoveFileExW REPLACE_EXISTING on Windows), so the
        // user's old file stays in place until the new one takes its name.
        let mut copied_from_temp = false;
        before_replace()?;
        match fs::rename(local_temp_path, final_local_path) {
            Ok(_) => {}
            Err(rename_error) => {
                let temp_exists = Path::new(local_temp_path).exists();
                // Copying over an existing file truncates it first, so only copy into a free name.
                if temp_exists && !Path::new(final_local_path).exists() {
                    before_replace()?;
                    match fs::copy(local_temp_path, final_local_path) {
                        Ok(_) => {
                            copied_from_temp = true;
                        }
                        Err(copy_error) => {
                            if attempt + 1 < LOCAL_FINALIZE_RETRY_ATTEMPTS
                                && (is_transient_local_finalize_error(&rename_error)
                                    || is_transient_local_finalize_error(&copy_error))
                            {
                                thread::sleep(local_finalize_retry_delay(attempt));
                                continue;
                            }
                            return Err(format!(
                                "{finalize_failure_prefix} (rename failed: {rename_error}; copy fallback failed: {copy_error})"
                            ));
                        }
                    }
                } else if !temp_exists && local_file_matches(final_local_path, expected_size) {
                    return Ok(());
                } else if attempt + 1 < LOCAL_FINALIZE_RETRY_ATTEMPTS
                    && is_transient_local_finalize_error(&rename_error)
                {
                    thread::sleep(local_finalize_retry_delay(attempt));
                    continue;
                } else {
                    return Err(format!("{finalize_failure_prefix}: {rename_error}"));
                }
            }
        }

        if local_file_matches(final_local_path, expected_size) {
            if copied_from_temp {
                let _ = fs::remove_file(local_temp_path);
            }
            return Ok(());
        }

        if attempt + 1 < LOCAL_FINALIZE_RETRY_ATTEMPTS {
            thread::sleep(local_finalize_retry_delay(attempt));
            continue;
        }
    }

    Err(size_mismatch_message.into())
}

/// `{final}.firesend-part-{id}`, or `{final}.{id}{ext}` with the user's tempDownloadFileExtension (e.g. ".fsdownload").
/// The id stays in the name so a stale temp file from another transfer is never resumed into this one. An extension
/// that is not `.` plus 1-31 of `[A-Za-z0-9._-]` (or ends in `.`, which Windows strips) falls back to the default.
pub(crate) fn download_temp_path(final_local_path: &str, transfer_id: &str, extension: Option<&str>) -> String {
    let valid = |ext: &&str| {
        (2..=32).contains(&ext.len())
            && ext.starts_with('.')
            && !ext.ends_with('.')
            && ext[1..].chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match extension.map(str::trim).filter(valid) {
        Some(ext) => format!("{final_local_path}.{transfer_id}{ext}"),
        None => format!("{final_local_path}.firesend-part-{transfer_id}"),
    }
}

pub fn sidecar_meta_path(local_temp_path: &str) -> String {
    format!("{local_temp_path}.meta")
}

pub fn read_resume_sidecar(meta_path: &str) -> Option<(u64, u64)> {
    let content = fs::read_to_string(meta_path).ok()?;
    let parts: Vec<&str> = content.trim().split(':').collect();
    if parts.len() == 2 {
        let size = parts[0].parse::<u64>().ok()?;
        let mtime = parts[1].parse::<u64>().ok()?;
        Some((size, mtime))
    } else {
        None
    }
}

pub fn write_resume_sidecar(meta_path: &str, size: u64, mtime: u64) -> Result<(), std::io::Error> {
    fs::write(meta_path, format!("{size}:{mtime}"))
}

pub fn finalize_download_file(local_temp_path: &str, final_local_path: &str, expected_size: u64) -> Result<(), String> {
    let res = finalize_local_temp_file_with_retry(
        local_temp_path,
        final_local_path,
        expected_size,
        "Downloaded temp file is missing before finalize",
        "Downloaded file size does not match remote file size",
        "Failed to finalize download",
        || Ok(()),
    );
    if res.is_ok() {
        let _ = fs::remove_file(sidecar_meta_path(local_temp_path));
    }
    res
}

/// The server's file time for a download that keeps it (sync); `None` for the others and when it is not known.
pub(crate) fn kept_mtime(state: &AppState, transfer_id: &str, remote_mtime: Option<u64>) -> Option<u64> {
    remote_mtime.filter(|mtime| *mtime > 0 && app_db::transfer_keeps_mtime(&state.db_path, transfer_id))
}

/// Before the rename, so the file never appears under its name with another time. Best effort: the data is complete.
pub(crate) fn set_temp_mtime(local_temp_path: &str, mtime: Option<u64>) {
    if let Some(mtime) = mtime {
        let times = fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(mtime));
        let set = OpenOptions::new().write(true).open(local_temp_path).and_then(|file| file.set_times(times));
        if let Err(err) = set {
            eprintln!("[DOWNLOAD] the server's file time could not be kept: {err}");
        }
    }
}

pub fn cleanup_download_temp(local_temp: &str) {
    let _ = fs::remove_file(local_temp);
    let _ = fs::remove_file(sidecar_meta_path(local_temp));
}

/// Off Windows, a local create the file system refuses because of the name (`ENAMETOOLONG`: one name is at most
/// 255 bytes; `EINVAL`: a FAT/exFAT/NTFS mount refuses `:`, `\`, `?`, a trailing dot and so on) fails for good,
/// with the path in the text: a retry cannot help and FireSend never renames the file to fit. `None` otherwise
/// (and always on Windows), so the caller keeps its own text.
pub(crate) fn refused_local_name(path: &str, error: &io::Error) -> Option<String> {
    #[cfg(unix)]
    {
        if matches!(error.raw_os_error(), Some(libc::ENAMETOOLONG | libc::EINVAL)) {
            return Some(format!(
                "__PERMANENT__:The local file system refuses the name '{path}': {error}. \
                 FireSend does not rename files to fit; pick another folder or rename the file on the server."
            ));
        }
    }
    let _ = (path, error);
    None
}

/// `refused_local_name`, or the plain OS error text the engines always used.
pub(crate) fn local_create_error(path: &str, error: io::Error) -> String {
    refused_local_name(path, &error).unwrap_or_else(|| error.to_string())
}

pub(crate) fn archive_join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

pub(crate) fn ensure_zip_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        "firesend-download.zip".into()
    } else if trimmed.to_ascii_lowercase().ends_with(".zip") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.zip")
    }
}

/// Zip64 starts 8 MiB below 4 GiB: Deflate can make incompressible data slightly larger (zlib's bound is about
/// 0.03 %), and zip2 refuses an entry whose data passes 4 GiB without it.
pub(crate) const ZIP64_FROM: u64 = u32::MAX as u64 - (8 << 20);

/// Options for one file entry in a ZIP download. Zip64 only where the size needs it, so other archives stay readable
/// by unzip tools without Zip64 support.
pub(crate) fn archive_entry_options(size: u64, mtime: Option<i64>) -> SimpleFileOptions {
    SimpleFileOptions::default()
        .last_modified_time(crate::archive::zip_time(mtime))
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644)
        .large_file(size >= ZIP64_FROM)
}

/// zip2's refusal of an entry that passed 4 GiB without Zip64: the file grew after its size was read at queue time.
fn zip_write_error(remote_path: &str, error: io::Error) -> String {
    if error.to_string().contains("Large file option has not been set") {
        format!("{remote_path} grew past 4 GiB after the ZIP download was queued; queue the ZIP download again.")
    } else {
        error.to_string()
    }
}

/// The queued manifest: a JSON array of entries, or `{"entries": [...], "warning": "..."}` when the walk left
/// something out (rows queued before the warning existed are always the array).
pub(crate) fn encode_archive_manifest(entries: &[ArchiveSourceEntry], warning: Option<&str>) -> Result<String, String> {
    match warning {
        None => serde_json::to_string(entries),
        Some(warning) => serde_json::to_string(&serde_json::json!({ "entries": entries, "warning": warning })),
    }
    .map_err(|e| e.to_string())
}

pub(crate) fn decode_archive_manifest(raw: &str) -> Result<(Vec<ArchiveSourceEntry>, Option<String>), String> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Manifest {
        Entries(Vec<ArchiveSourceEntry>),
        WithWarning { entries: Vec<ArchiveSourceEntry>, warning: String },
    }
    match serde_json::from_str(raw).map_err(|e| e.to_string())? {
        Manifest::Entries(entries) => Ok((entries, None)),
        Manifest::WithWarning { entries, warning } => Ok((entries, Some(warning))),
    }
}

/// Reads a finished ZIP back before it is saved: the entry count, and each entry's name and uncompressed size must be
/// what was written, its local header must parse and its data must end before the central directory. Nothing is
/// inflated again: the data was just written through zip2's CRC, and a second pass would double the time of a
/// large archive; a cut or overwritten end, header or directory is what this catches.
pub(crate) fn check_written_archive(path: &Path, written: &[(String, u64)]) -> Result<(), String> {
    // Permanent: a retry would download everything again for an archive this machine just failed to write (D6).
    let bad = |detail: String| format!("__PERMANENT__:The ZIP archive did not read back correctly ({detail}); it was not saved.");
    let file = fs::File::open(path).map_err(|e| bad(e.to_string()))?;
    let mut archive = zip2::ZipArchive::new(io::BufReader::new(file)).map_err(|e| bad(e.to_string()))?;
    if archive.len() != written.len() {
        return Err(bad(format!("{} entries, {} written", archive.len(), written.len())));
    }
    let directory_start = archive.central_directory_start();
    for (index, (name, size)) in written.iter().enumerate() {
        let entry = archive.by_index_raw(index).map_err(|e| bad(format!("{name}: {e}")))?;
        let read_name = entry.name().ok();
        // data_start is set once the local header has parsed; None counts as a bad header.
        let data_end = entry.data_start().map(|start| start + entry.compressed_size());
        if read_name.as_deref() != Some(name.as_str())
            || entry.size() != *size
            || data_end.is_none_or(|end| end > directory_start)
        {
            return Err(bad(format!("entry {index} is {read_name:?} of {} bytes, {name:?} of {size} bytes written", entry.size())));
        }
    }
    Ok(())
}





#[allow(clippy::too_many_arguments)]
fn download_range_sequential(
    state: &AppState,
    profile_id: &str,
    remote_path: &str,
    local_temp_path: &str,
    segment_start: u64,
    segment_end: u64,
    request_size: usize,
    download_limit_kbps: Option<u64>,
    shared_window: &Arc<Mutex<(Instant, u64)>>,
    progress: &AtomicU64,
    stop_flag: &AtomicBool,
    transfer_id: &str,
    observer: Option<&Arc<dyn TransferObserver>>,
    t_start: Instant,
) -> Result<bool, String> {
    ssh::with_transfer_sftp_and_session(state, profile_id, |sftp, session| {
        session.set_timeout(60_000);
        if let Some(obs) = observer {
            obs.on_phase("connect", t_start.elapsed());
        }
        let mut remote_file = sftp.open(Path::new(remote_path)).map_err(|e| e.to_string())?;
        if let Some(obs) = observer {
            obs.on_phase("sftp_open", t_start.elapsed());
        }
        remote_file
            .seek(SeekFrom::Start(segment_start))
            .map_err(|e| e.to_string())?;

        let mut local_file = OpenOptions::new()
            .write(true)
            .read(true)
            .open(local_temp_path)
            .map_err(|e| e.to_string())?;
        local_file
            .seek(SeekFrom::Start(segment_start))
            .map_err(|e| e.to_string())?;

        let mut remaining = segment_end.saturating_sub(segment_start);
        let bounded_request_size = request_size.clamp(32 * 1024, 248 * 1024);
        let mut buffer = vec![0_u8; bounded_request_size];
        let mut first_read_recorded = false;
        let mut bytes_written = 0_u64;

        while remaining > 0 {
            if stop_flag.load(Ordering::SeqCst) {
                progress.fetch_sub(bytes_written, Ordering::SeqCst);
                return Ok(false);
            }

            if let Some((paused, cancelled)) = should_pause_or_cancel(state, transfer_id) {
                if paused || cancelled {
                    progress.fetch_sub(bytes_written, Ordering::SeqCst);
                    return Ok(false);
                }
            }

            let next_read = buffer.len().min(remaining as usize);
            let read = match remote_file.read(&mut buffer[..next_read]) {
                Ok(0) => {
                    progress.fetch_sub(bytes_written, Ordering::SeqCst);
                    return Err("Unexpected EOF during range download".into());
                }
                Ok(n) => n,
                Err(e) => {
                    progress.fetch_sub(bytes_written, Ordering::SeqCst);
                    return Err(e.to_string());
                }
            };

            if !first_read_recorded {
                if let Some(obs) = observer {
                    obs.on_phase("first_read_reply", t_start.elapsed());
                }
                first_read_recorded = true;
            }

            if let Err(e) = local_file.write_all(&buffer[..read]) {
                progress.fetch_sub(bytes_written, Ordering::SeqCst);
                return Err(e.to_string());
            }
            bytes_written += read as u64;
            progress.fetch_add(read as u64, Ordering::Relaxed);
            apply_shared_bandwidth_limit(download_limit_kbps, shared_window, read);
            remaining = remaining.saturating_sub(read as u64);
        }

        if let Err(e) = local_file.flush() {
            progress.fetch_sub(bytes_written, Ordering::SeqCst);
            return Err(e.to_string());
        }
        Ok(true)
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineChoice {
    SingleStreamPipelined,
    ExperimentalMultiStream { stream_count: usize, segment_size: u64 },
}

pub fn select_download_engine(
    settings: &crate::models::TransferSettings,
    file_size: u64,
    exec_disabled: bool,
    item: &mut TransferListItem,
) -> EngineChoice {
    if item.transport_mode.as_deref() == Some("single") || item.stream_count == Some(1) {
        return EngineChoice::SingleStreamPipelined;
    }
    if !settings.enable_experimental_multistream.unwrap_or(false) {
        item.transport_mode = Some("single".into());
        item.stream_count = Some(1);
        return EngineChoice::SingleStreamPipelined;
    }

    let segment_size = range_segment_size_for_settings(settings);
    let stream_count = if exec_disabled {
        const EXEC_DISABLED_MIN_BYTES: u64 = 256 * 1024; // 256 KiB floor
        if file_size < EXEC_DISABLED_MIN_BYTES {
            item.transport_mode = Some("single".into());
            item.stream_count = Some(1);
            return EngineChoice::SingleStreamPipelined;
        }
        let max_streams = large_file_streams_for_settings(settings)
            .min(transfer_setting_usize(settings.session_pool_size, 64, 1, 128))
            .clamp(1, 8);
        let segment_count = range_segment_count(file_size, segment_size).max(1);
        max_streams.min(segment_count).max(2)
    } else {
        range_parallel_stream_count(settings, file_size, segment_size)
    };

    if stream_count < 2 {
        item.transport_mode = Some("single".into());
        item.stream_count = Some(1);
        EngineChoice::SingleStreamPipelined
    } else {
        item.transport_mode = Some("parallel".into());
        item.stream_count = Some(stream_count as i64);
        EngineChoice::ExperimentalMultiStream {
            stream_count,
            segment_size,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_parallel_download_transfer(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    final_local_path: &str,
    local_temp_path: &str,
    total_size: u64,
    remote_mtime: Option<u64>,
    exec_disabled: bool,
) -> Result<bool, String> {
    let (stream_count, segment_size) = match select_download_engine(transfer_settings, total_size, exec_disabled, item) {
        EngineChoice::SingleStreamPipelined => return Ok(false),
        EngineChoice::ExperimentalMultiStream { stream_count, segment_size } => (stream_count, segment_size),
    };
    // MCP items skip range-parallel (each range worker opens the temp by name): single-stream re-checks them.
    if super::mcp_guard::for_transfer(state, &item.id)?.is_some() {
        return Ok(false);
    }

    let t_start = Instant::now();

    ssh::ensure_local_parent(Path::new(final_local_path))?;
    let manifest = load_or_init_range_state(
        state.as_ref(),
        &item.id,
        "down",
        &item.remote_path,
        local_temp_path,
        final_local_path,
        total_size,
        segment_size,
        remote_mtime,
    )?;
    let local_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(local_temp_path)
        .map_err(|e| local_create_error(local_temp_path, e))?;
    preallocate_file_zero_stall(&local_file, total_size)?;
    drop(local_file);
    let state_path = range_state_path(state.as_ref(), &item.id);
    let durable_done = completed_range_bytes(&manifest);

    item.local_path = Some(final_local_path.to_string());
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
        Some(local_temp_path),
        None,
    );
    emit_transfer(observer.as_ref(), "transfer:state", item);
    let pending_segments = pending_range_segments(&manifest);
    if pending_segments.is_empty() {
        if integrity_verify_enabled(transfer_settings) {
            let local_digest = hash_local_file_sha256(local_temp_path)?;
            match verify_download_integrity(
                state.as_ref(),
                profile_id,
                transfer_settings,
                &item.remote_path,
                &local_digest,
                item.size,
            ) {
                Ok(Some(warning)) => item.error = Some(warning),
                Ok(None) => {}
                Err(e) => {
                    cleanup_download_temp(local_temp_path);
                    cleanup_range_state(state.as_ref(), &item.id);
                    return Err(e);
                }
            }
        }
        super::mcp_guard::finish_download(state, item, None, local_temp_path, final_local_path, total_size, remote_mtime)?;
        cleanup_range_state(state.as_ref(), &item.id);
        item.done = total_size;
        item.speed = 0;
        item.updated_at = now_ms();
        let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
        emit_transfer(observer.as_ref(), "transfer:completed", item);
        return Ok(true);
    }

    let request_size = request_chunk_size_for_settings(transfer_settings);
    let (_, download_limit_kbps) = transfer_limits_for_settings(transfer_settings);
    let shared_window = Arc::clone(&state.global_download_limiter);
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
        let remote_path = item.remote_path.clone();
        let local_temp_path = local_temp_path.to_string();
        let transfer_id = item.id.clone();
        let work_queue = Arc::clone(&work_queue);
        let manifest = Arc::clone(&manifest);
        let progress = Arc::clone(&progress);
        let active_workers = Arc::clone(&active_workers);
        let stop_flag = Arc::clone(&stop_flag);
        let stop_reason = Arc::clone(&stop_reason);
        let shared_window = Arc::clone(&shared_window);
        let state_path = state_path.clone();
        let observer_for_worker = Arc::clone(observer);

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

                    let res = download_range_sequential(
                        state_for_worker.as_ref(),
                        &profile_id,
                        &remote_path,
                        &local_temp_path,
                        segment_start,
                        segment_end,
                        request_size,
                        download_limit_kbps,
                        &shared_window,
                        &progress,
                        &stop_flag,
                        &transfer_id,
                        Some(&observer_for_worker),
                        t_start,
                    );

                    match res {
                        Ok(true) => {
                            segment_success = true;
                            break;
                        }
                        Ok(false) => {
                            // Stopped by the user (or by another worker): kept for the resume, not a failed segment.
                            match should_pause_or_cancel(state_for_worker.as_ref(), &transfer_id) {
                                Some((_, true)) => set_parallel_stop(&stop_reason, &stop_flag, ParallelTransferStop::Cancelled),
                                Some((true, _)) => set_parallel_stop(&stop_reason, &stop_flag, ParallelTransferStop::Paused),
                                _ => {}
                            }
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
                        let total_segs = manifest_guard.completed_segments.len();
                        if segment_index % 16 == 0 || segment_index + 1 == total_segs {
                            let _ = save_range_state(&state_path, &manifest_guard);
                        }
                    }
                } else if !stop_flag.load(Ordering::SeqCst) {
                    if let Ok(manifest_guard) = manifest.lock() {
                        let _ = save_range_state(&state_path, &manifest_guard);
                    }
                    set_parallel_stop(
                        &stop_reason,
                        &stop_flag,
                        ParallelTransferStop::Error(format!(
                            "Range segment {segment_index} failed after 3 attempts: {last_err}"
                        )),
                    );
                    break;
                }
            }

            if let Ok(manifest_guard) = manifest.lock() {
                let _ = save_range_state(&state_path, &manifest_guard);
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
                    Some(local_temp_path),
                    None,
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
                ParallelTransferStop::Error("Parallel download worker panicked".into()),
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
                    Some(local_temp_path),
                    None,
                );
                emit_transfer(observer.as_ref(), "transfer:state", item);
                return Ok(true);
            }
            ParallelTransferStop::Cancelled => {
                cleanup_download_temp(local_temp_path);
                cleanup_range_state(state.as_ref(), &item.id);
                item.status = "cancelled".into();
                let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
                emit_transfer(observer.as_ref(), "transfer:state", item);
                return Ok(true);
            }
            ParallelTransferStop::Error(err) => {
                if err.starts_with("__PERMANENT__:") {
                    return Err(err);
                }
                cleanup_download_temp(local_temp_path);
                cleanup_range_state(state.as_ref(), &item.id);
                return Ok(false);
            }
        }
    }

    // Verify all segments completed in manifest
    if !manifest.lock().is_ok_and(|guard| all_segments_done(&guard)) {
        cleanup_download_temp(local_temp_path);
        cleanup_range_state(state.as_ref(), &item.id);
        return Ok(false);
    }

    // Unconditional byte-count check — independent of SHA-256 setting, never skippable.
    // The file is pre-allocated with set_len(total_size); a truncated segment write leaves
    // zeros in the gap so finalize's disk-size check cannot detect the truncation.
    // Comparing progress (bytes received over the network) against total_size closes this.
    {
        let received = progress.load(Ordering::SeqCst);
        if received != total_size && total_size > 0 {
            cleanup_download_temp(local_temp_path);
            cleanup_range_state(state.as_ref(), &item.id);
            return Err(format!(
                "__PERMANENT__:Parallel-segment download size mismatch: received {received} bytes, \
                 expected {total_size} bytes"
            ));
        }
    }

    observer.on_phase("last_read", t_start.elapsed());

    if integrity_verify_enabled(transfer_settings) {
        let local_digest = hash_local_file_sha256(local_temp_path)?;
        match verify_download_integrity(
            state.as_ref(),
            profile_id,
            transfer_settings,
            &item.remote_path,
            &local_digest,
            item.size,
        ) {
            Ok(Some(warning)) => item.error = Some(warning),
            Ok(None) => {}
            Err(e) => {
                cleanup_download_temp(local_temp_path);
                cleanup_range_state(state.as_ref(), &item.id);
                return Err(e);
            }
        }
    }
    observer.on_phase("hash", t_start.elapsed());

    super::mcp_guard::finish_download(state, item, None, local_temp_path, final_local_path, total_size, remote_mtime)?;
    observer.on_phase("rename", t_start.elapsed());
    cleanup_range_state(state.as_ref(), &item.id);
    item.done = total_size;
    item.speed = 0;
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:completed", item);
    Ok(true)
}


/// A size the server does not tell is not 0: the empty file would take the place of the one on this PC.
pub(super) fn known_size(size: Option<u64>) -> Result<u64, String> {
    size.ok_or_else(|| "__PERMANENT__:The server does not say how big this file is, so FireSend could not tell whether all of it arrived.".into())
}

const FOLDER_AS_FILE: &str = "__PERMANENT__:Directory downloads must be expanded into files before they are queued.";

/// `entry_type` of a stat that follows links.
fn check_is_file(entry_type: &str) -> Result<(), String> {
    match entry_type {
        "d" => Err(FOLDER_AS_FILE.into()),
        "s" => Err(format!("__PERMANENT__:{}", ssh::SPECIAL_FILE)),
        _ => Ok(()),
    }
}

pub(crate) fn run_exec_stream_download_transfer(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    final_local_path: &str,
    local_temp_path: &str,
) -> Result<bool, String> {
    // If russh is enabled for this profile, skip libssh2 exec-stream entirely and use pure-Rust pipelined SFTP!
    if crate::ssh::should_use_russh(state.as_ref(), profile_id) {
        return Ok(false);
    }

    // Only handle plain single-file downloads (not folder-batch variants).
    if item.batch_kind.as_deref().is_some_and(|k| !k.is_empty()) {
        return Ok(false);
    }

    // Check exec permission without opening a session yet.
    if !ssh::get_profile_allows_exec(state.as_ref(), profile_id) {
        return Ok(false);
    }

    // MCP items skip exec-stream (it removes and creates the temp by name): the SFTP engines re-check them.
    if super::mcp_guard::for_transfer(state, &item.id)?.is_some() {
        return Ok(false);
    }

    // Stat via SFTP to get file size for progress and directory guard.
    let (total_size, remote_mtime) = ssh::with_transfer_sftp(state.as_ref(), profile_id, |sftp| {
        let _io = super::stall_watchdog::io_phase(&item.id, true);
        let remote_stat = sftp
            .stat(Path::new(&item.remote_path))
            .map_err(|e| e.to_string())?;
        check_is_file(&ssh::file_type_from_stat(&remote_stat))?;
        Ok((known_size(remote_stat.size)?, remote_stat.mtime))
    })?;

    // Exec-stream cannot resume; discard any partial temp file.
    let _ = fs::remove_file(local_temp_path);

    let quoted_path = shell_quote_posix(&item.remote_path);
    let exec_command = format!("cat -- {quoted_path}");

    let (profile, session) =
        ssh::open_fresh_session_for_profile(&state.db_path, profile_id)?;
    if !profile.allow_remote_exec {
        return Ok(false); // flag changed between cache read and session open
    }

    let mut channel = match session.channel_session() {
        Ok(ch) => ch,
        Err(_) => return Ok(false), // server refuses channel; fall through to SFTP
    };
    match channel.exec(&exec_command) {
        Ok(()) => {}
        Err(_) => {
            // Any exec failure (including Session(-22), administratively prohibited, permission denied, etc.)
            // means remote exec is unavailable or restricted on this server. Fall through to SFTP.
            return Ok(false);
        }
    }
    // From here a failure is an error (retried), never a fall-through, so a stall before the first byte can count.
    let io = super::stall_watchdog::io_phase(&item.id, true);

    ssh::ensure_local_parent(Path::new(final_local_path))?;
    let local_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(local_temp_path)
        .map_err(|e| refused_local_name(local_temp_path, &e).unwrap_or_else(|| format!("Failed to open download temp file: {e}")))?;

    // ── Disk-writer thread ────────────────────────────────────────────────────
    // 64-slot bounded channel ≈ 16 MiB in-flight at 256 KiB/chunk.
    // Backpressure: disk stalls block net_tx.send() rather than growing memory.
    let (net_tx, net_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(64);
    let (done_tx, done_rx) = std::sync::mpsc::channel::<Result<(u64, String), String>>();
    let fsync_before_close = crate::sftp_pipeline::fsync_before_close(transfer_settings);

    thread::spawn(move || {
        let result: Result<(u64, String), String> = (|| {
            let mut hasher = Sha256::new();
            let mut written: u64 = 0;
            let mut f = local_file;
            for chunk in net_rx {
                hasher.update(&chunk);
                f.write_all(&chunk).map_err(|e| e.to_string())?;
                written += chunk.len() as u64;
            }
            f.flush().map_err(|e| e.to_string())?;
            if fsync_before_close {
                crate::sftp_pipeline::fsync_download(&f).map_err(|e| e.to_string())?;
            }
            Ok((written, hash_hex(hasher)))
        })();
        let _ = done_tx.send(result); // always fires — never use ? past this point
    });

    // ── Progress setup ────────────────────────────────────────────────────────
    item.local_path = Some(final_local_path.to_string());
    item.size = total_size;
    item.done = 0;
    item.status = "running".into();
    item.resume_capable = false;
    let request_size = request_chunk_size_for_settings(transfer_settings);
    let (_, download_limit_kbps) = transfer_limits_for_settings(transfer_settings);
    set_transfer_telemetry(item, "exec_stream", 1, request_size, "exec_cat");
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, Some(local_temp_path), None);
    emit_transfer(observer.as_ref(), "transfer:state", item);

    let mut buffer = vec![0_u8; request_size];
    let mut speed = Speed::from(0_u64);
    let mut last_persist_at = Instant::now();
    let mut last_emit_done = 0_u64;
    let mut last_emit_at = progress_clock_start();

    // ── Network-receive loop ──────────────────────────────────────────────────
    let net_result: Result<(), String> = (|| {
        loop {
            if let Some((_, cancelled)) =
                should_pause_or_cancel(state.as_ref(), &item.id).filter(|(paused, cancelled)| *paused || *cancelled)
            {
                return Err(if cancelled {
                    "__CANCEL__".into()
                } else {
                    "__PAUSE__".into()
                });
            }

            let read = channel.read(&mut buffer).map_err(|e| e.to_string())?;
            if read == 0 {
                break;
            }

            net_tx
                .send(buffer[..read].to_vec())
                .map_err(|_| "Disk-writer thread exited prematurely".to_string())?;

            apply_shared_bandwidth_limit(
                download_limit_kbps,
                &state.global_download_limiter,
                read,
            );
            item.done = (item.done + read as u64).min(total_size);

            item.speed = speed.now(item.done);
            if should_emit_progress(
                last_emit_at,
                last_emit_done,
                item.done,
                total_size.max(1),
            ) {
                if should_persist_progress(last_persist_at, item.done, total_size.max(1)) {
                    item.updated_at = now_ms();
                    let _ = app_db::upsert_transfer(
                        &state.db_path,
                        profile_id,
                        item,
                        Some(local_temp_path),
                        None,
                    );
                    last_persist_at = Instant::now();
                }
                emit_transfer(observer.as_ref(), "transfer:progress", item);
                last_emit_done = item.done;
                last_emit_at = Instant::now();
            }
        }
        Ok(())
    })();
    drop(io);

    drop(net_tx); // signals disk-writer that no more data is coming

    // Collect exec-channel stderr and exit code regardless of net_result.
    let mut remote_stderr = String::new();
    let _ = channel.stderr().read_to_string(&mut remote_stderr);
    let _ = channel.wait_close();
    let exit_code = channel.exit_status().unwrap_or(-1);

    // Handle cancel / pause — drain writer thread then record state.
    let net_err_str = net_result.as_ref().err().map(|s| s.as_str());
    if matches!(net_err_str, Some("__CANCEL__") | Some("__PAUSE__")) {
        let _ = done_rx.recv();
        let _ = fs::remove_file(local_temp_path);
        if matches!(net_err_str, Some("__CANCEL__")) {
            item.status = "cancelled".into();
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
            emit_transfer(observer.as_ref(), "transfer:state", item);
        } else {
            item.status = "paused".into();
            item.error = Some(
                "Exec-stream download will restart from the beginning when resumed.".into(),
            );
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
            emit_transfer(observer.as_ref(), "transfer:state", item);
        }
        return Ok(true);
    }

    // Propagate transient network-receive errors.
    if let Err(e) = net_result {
        let _ = done_rx.recv();
        let _ = fs::remove_file(local_temp_path);
        return Err(e);
    }

    // Classify non-zero exit codes.
    if exit_code != 0 {
        let _ = done_rx.recv();
        let _ = fs::remove_file(local_temp_path);
        let stderr_msg = remote_stderr.trim().to_string();
        // `cat` always says why it failed on stderr. A silent non-zero exit means it never ran: an SFTP-only server
        // (ForceCommand internal-sftp prints "This service allows sftp connections only." to stdout and exits 1).
        // Fall through to SFTP like a refused exec instead of retrying the same command.
        if stderr_msg.is_empty() {
            eprintln!("[EXEC_STREAM] remote cat exited {exit_code} without an error message; using SFTP");
            item.done = 0;
            return Ok(false);
        }
        let lower = stderr_msg.to_lowercase();
        let permanent = exit_code == 127
            || lower.contains("no such file")
            || lower.contains("permission denied")
            || lower.contains("not found");
        let display = if stderr_msg.is_empty() {
            format!("Remote cat exited with code {exit_code}")
        } else {
            stderr_msg
        };
        return Err(if permanent {
            format!("__PERMANENT__:{display}")
        } else {
            display
        });
    }

    // Wait for disk-writer to complete flush + sync_all.
    let (written, local_digest) = match done_rx.recv() {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            let _ = fs::remove_file(local_temp_path);
            return Err(format!("Disk-writer error: {e}"));
        }
        Err(_) => {
            let _ = fs::remove_file(local_temp_path);
            return Err("Disk-writer thread panicked or disconnected".to_string());
        }
    };

    if written != total_size && total_size > 0 {
        let _ = fs::remove_file(local_temp_path);
        return Err(format!(
            "Exec-stream size mismatch (received {written} bytes, expected {total_size})"
        ));
    }

    // C-1: SHA-256 integrity check — compare local digest against remote via exec.
    if integrity_verify_enabled(transfer_settings) {
        match verify_download_integrity(
            state.as_ref(),
            profile_id,
            transfer_settings,
            &item.remote_path,
            &local_digest,
            item.size,
        ) {
            Ok(Some(warning)) => item.error = Some(warning),
            Ok(None) => {}
            Err(e) => {
                let _ = fs::remove_file(local_temp_path);
                return Err(e);
            }
        }
    }

    super::mcp_guard::finish_download(state, item, None, local_temp_path, final_local_path, total_size, remote_mtime)?;

    item.done = total_size;
    item.speed = 0;
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:completed", item);
    Ok(true)
}

pub(crate) fn run_tar_stream_download_transfer(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    local_path: &str,
) -> Result<bool, String> {
    if item.batch_kind.as_deref() != Some("folder_download_tar") {
        return Ok(false);
    }
    if super::mcp_guard::for_transfer(state, &item.id)?.is_some() {
        return Err(super::mcp_guard::TAR_STREAM_REFUSED.into());
    }

    if crate::ssh::should_use_russh(state.as_ref(), profile_id) {
        return Ok(false);
    }

    let final_local_path = PathBuf::from(local_path);
    let remote_root_name = remote_basename(&item.remote_path);
    let remote_parent_dir = remote_parent(&item.remote_path).unwrap_or_else(|| "/".into());
    let remote_stats = ssh::with_transfer_sftp(state.as_ref(), profile_id, |sftp| {
        collect_remote_tree_stats(sftp, &item.remote_path, 0)
    })?;
    let request_size = request_chunk_size_for_settings(transfer_settings);
    let (_, download_limit_kbps) = transfer_limits_for_settings(transfer_settings);
    let staging_parent = final_local_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let local_stage_root = staging_parent.join(format!(".firesend-tar-stage-{}", item.id));
    cleanup_local_dir(&local_stage_root);
    fs::create_dir_all(&local_stage_root).map_err(|e| e.to_string())?;
    let extract_root = local_stage_root.join(&remote_root_name);
    let tar_command = format!(
        "set -e; if command -v tar >/dev/null 2>&1; then TAR_BIN=tar; elif command -v bsdtar >/dev/null 2>&1; then TAR_BIN=bsdtar; else echo 'tar is not installed on the server.' >&2; exit 127; fi; cd -- {parent}; \"$TAR_BIN\" -cf - -- {name}",
        parent = shell_quote_posix(&remote_parent_dir),
        name = shell_quote_posix(&remote_root_name),
    );

    let (profile, session) = ssh::open_fresh_session_for_profile(&state.db_path, profile_id)?;
    if !profile.allow_remote_exec {
        cleanup_local_dir(&local_stage_root);
        return Err("__PERMANENT__:Remote exec is disabled for this profile; enable it to use SSH tar-stream downloads.".into());
    }
    let mut channel = match session.channel_session() {
        Ok(ch) => ch,
        Err(_) => {
            cleanup_local_dir(&local_stage_root);
            return Ok(false);
        }
    };
    if channel.exec(&tar_command).is_err() {
        cleanup_local_dir(&local_stage_root);
        return Ok(false);
    }

    let mut child = hide_process_window(Command::new("tar"))
        // Without "m" the files keep the server's dates.
        .args([if app_db::transfer_keeps_mtime(&state.db_path, &item.id) { "-xf" } else { "-xmf" }, "-", "-C", &local_stage_root.to_string_lossy()])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to start local tar for batch download: {e}"))?;
    let mut tar_stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Local tar stdin pipe was unavailable".to_string())?;
    let mut tar_stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Local tar stderr pipe was unavailable".to_string())?;

    item.size = remote_stats.total_bytes;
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

    loop {
        // Some((false, false)) is every running transfer: stop only for a real pause or cancel (round 16 F2).
        if let Some((paused, cancelled)) =
            should_pause_or_cancel(state.as_ref(), &item.id).filter(|(paused, cancelled)| *paused || *cancelled)
        {
            let _ = child.kill();
            let _ = child.wait();
            let _ = channel.close();
            let _ = channel.wait_close();
            cleanup_local_dir(&local_stage_root);
            item.done = 0;
            item.speed = 0;
            item.updated_at = now_ms();
            if cancelled {
                item.status = "cancelled".into();
                let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
                emit_transfer(observer.as_ref(), "transfer:state", item);
            } else if paused {
                item.status = "paused".into();
                item.error = Some("SSH tar-stream batch download will restart from the beginning when resumed.".into());
                let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
                emit_transfer(observer.as_ref(), "transfer:state", item);
            }
            return Ok(true);
        }

        let read = channel.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        tar_stdin.write_all(&buffer[..read]).map_err(|e| e.to_string())?;
        streamed_bytes = streamed_bytes.saturating_add(read as u64);
        item.done = streamed_bytes.min(item.size);
        apply_shared_bandwidth_limit(download_limit_kbps, &state.global_download_limiter, read);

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

    drop(tar_stdin);
    let child_status = child.wait().map_err(|e| e.to_string())?;
    let mut local_stderr = String::new();
    let _ = tar_stderr.read_to_string(&mut local_stderr);
    let mut remote_stderr = String::new();
    let _ = channel.stderr().read_to_string(&mut remote_stderr);
    let _ = channel.wait_close();
    let remote_exit_code = channel.exit_status().unwrap_or(-1);

    if !child_status.success() {
        cleanup_local_dir(&local_stage_root);
        return Err(if local_stderr.trim().is_empty() {
            "Local tar failed while extracting batch download.".into()
        } else {
            local_stderr.trim().to_string()
        });
    }
    if remote_exit_code != 0 {
        cleanup_local_dir(&local_stage_root);
        return Err(if remote_exit_code == 127 {
            "__PERMANENT__:The server does not have tar available for SSH batch streaming.".into()
        } else if remote_stderr.trim().is_empty() {
            format!("Remote tar archive stream failed with exit code {remote_exit_code}")
        } else {
            remote_stderr.trim().to_string()
        });
    }

    let local_stats = collect_local_tree_stats(&extract_root, 0)?;
    if local_stats.file_count != remote_stats.file_count
        || local_stats.dir_count != remote_stats.dir_count
        || local_stats.total_bytes != remote_stats.total_bytes
    {
        cleanup_local_dir(&local_stage_root);
        return Err(format!(
            "__PERMANENT__:SSH tar-stream download verification mismatch (files {} != {}, dirs {} != {}, bytes {} != {}).",
            local_stats.file_count,
            remote_stats.file_count,
            local_stats.dir_count,
            remote_stats.dir_count,
            local_stats.total_bytes,
            remote_stats.total_bytes
        ));
    }

    finalize_download_directory(&extract_root, &final_local_path)?;
    cleanup_local_dir(&local_stage_root);

    item.done = item.size;
    item.speed = 0;
    item.status = "completed".into();
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, None, None);
    emit_transfer(observer.as_ref(), "transfer:completed", item);
    Ok(true)
}


pub fn run_download(observer: Arc<dyn TransferObserver>, state: Arc<AppState>, mut item: TransferListItem, profile_id: String, local_dir: String) {
    let local_path = ssh::listed_remote_path(&item.remote_path).and_then(|remote| match item.local_path.clone() {
        Some(path) => Ok(path),
        None => local_name_for_remote(&remote_basename(&remote)).map(|name| Path::new(&local_dir).join(name).to_string_lossy().to_string()),
    });
    let final_local_path = match local_path {
        Ok(path) => path,
        Err(err) => {
            item.status = "permanently_failed".into();
            item.error = Some(err);
            item.updated_at = now_ms();
            let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None);
            emit_transfer(observer.as_ref(), "transfer:error", &item);
            forget_worker(&state, &item.id);
            return;
        }
    };
    let transfer_settings = transfer_settings_for_profile(state.as_ref(), &profile_id);
    let local_temp_path = item.local_temp_path.clone().unwrap_or_else(|| {
        download_temp_path(&final_local_path, &item.id, transfer_settings.temp_download_file_extension.as_deref())
    });

    register_worker(&state, &item.id, &profile_id);

    thread::spawn(move || {
        let _stall_watch = super::stall_watchdog::watch(&state, &item.id, &profile_id);
        let finish = |observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, transfer_id: &str| {
            forget_worker(state, transfer_id);
            maybe_start_next(Arc::clone(observer), Arc::clone(state));
        };

        // MCP items: refused before any engine runs if the local paths no longer lead inside the roots.
        if let Err(err) = super::mcp_guard::preflight_download(&state, &item.id, &final_local_path, &local_temp_path) {
            if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                item.status = "permanently_failed".into();
                item.error = Some(message.to_string());
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, Some(&local_temp_path), None);
                emit_transfer(&observer, "transfer:error", &item);
            } else {
                let temp = Some(local_temp_path.clone());
                retry_or_fail(Arc::clone(&observer), Arc::clone(&state), item.clone(), &profile_id, temp, None, err);
            }
            finish(&observer, &state, &item.id);
            return;
        }

        let profile_uses_russh = crate::ssh::should_use_russh(state.as_ref(), &profile_id);

        if !profile_uses_russh {
            // A-1: Try exec-stream first (no RTT tax, disk-writer thread) for legacy ssh2 profiles.
            // Falls through to SFTP path when exec is disabled or unavailable on this server.
            match run_exec_stream_download_transfer(
                &observer,
                &state,
                &mut item,
                &profile_id,
                &transfer_settings,
                &final_local_path,
                &local_temp_path,
            ) {
                Ok(true) => {
                    finish(&observer, &state, &item.id);
                    return;
                }
                Ok(false) => {} // exec not available — fall through
                Err(err) => {
                    if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                        item.status = "permanently_failed".into();
                        item.error = Some(message.to_string());
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            Some(&local_temp_path),
                            None,
                        );
                        emit_transfer(&observer, "transfer:error", &item);
                    } else {
                        retry_or_fail(
                            Arc::clone(&observer),
                            Arc::clone(&state),
                            item.clone(),
                            &profile_id,
                            Some(local_temp_path.clone()),
                            None,
                            err,
                        );
                    }
                    finish(&observer, &state, &item.id);
                    return;
                }
            }

            match run_tar_stream_download_transfer(
                &observer,
                &state,
                &mut item,
                &profile_id,
                &transfer_settings,
                &final_local_path,
            ) {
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
                            Some(&local_temp_path),
                            None,
                        );
                        emit_transfer(&observer, "transfer:error", &item);
                    } else {
                        retry_or_fail(
                            Arc::clone(&observer),
                            Arc::clone(&state),
                            item.clone(),
                            &profile_id,
                            Some(local_temp_path.clone()),
                            None,
                            err,
                        );
                    }
                    finish(&observer, &state, &item.id);
                    return;
                }
            }
        }

        let use_russh = profile_uses_russh;
        let ahead = if use_russh { super::ahead::take(&state, &item, &profile_id, &transfer_settings, &local_temp_path) } else { None };
        if let Some(file) = ahead {
            // Anything but a file in place goes on below, the usual way.
            match super::ahead::save(&file, &observer, &state, &mut item, &profile_id, &transfer_settings, &final_local_path, &local_temp_path) {
                Ok(true) => {
                    state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                    finish(&observer, &state, &item.id);
                    return;
                }
                Ok(false) => {}
                Err(err) => eprintln!("[FETCH_AHEAD] {}: {err}; fetching it again", item.id),
            }
        }
        let mut opened = None;
        let (remote_size_result, remote_mtime) = if use_russh {
            // Raced like the engines: a stalled stat is reset, and its channel is closed, not pooled again.
            tauri::async_runtime::block_on(super::stall_watchdog::race_russh(&item.id, async {
                let pool = ssh::ensure_session_pool(&state, &profile_id)?;
                let mut stream = crate::sftp_lines::open_for(&state, &pool, &item.id, item.size)
                    .await
                    .map_err(|e| crate::russh_client::pool_error_text("Failed to open pooled SFTP session", &e))?;
                let _io = super::stall_watchdog::io_phase(&item.id, true);
                observer.on_phase("connect", Duration::from_millis(0));
                // A small file is opened in the same round trip. Its size says that it is one: a pipe has none. After a
                // failure it is looked at first: a pipe may have taken its place, and opening one never ends.
                if item.attempts == 0 && (1..=crate::sftp_lines::SMALL_FILE).contains(&item.size) {
                    let (attrs, handle) = sftp_pipeline::stat_and_open(&mut stream, &item.remote_path).await?;
                    check_is_file(crate::russh_client::type_of_mode(attrs.permissions))?;
                    let size = known_size(attrs.size)?;
                    match handle {
                        // It grew since it was queued: `open_for` gives it a channel of its own and a whole place in the queue.
                        Some(handle) if size > crate::sftp_lines::SMALL_FILE => {
                            if sftp_pipeline::close_in_time(&mut stream, crate::russh_client::next_req_id(), &handle).await.is_ok() {
                                crate::russh_client::russh_pool_return_sftp(&pool, stream);
                            }
                        }
                        handle => opened = handle.map(|handle| (stream, handle)),
                    }
                    return Ok((size, Some(attrs.mtime.map_or(0, u64::from))));
                }
                let attrs = crate::russh_client::russh_remote_attrs(&mut stream, &item.remote_path).await;
                crate::russh_client::russh_pool_return_sftp(&pool, stream);
                let attrs = attrs?;
                check_is_file(crate::russh_client::type_of_mode(attrs.permissions))?;
                Ok((known_size(attrs.size)?, Some(attrs.mtime.map_or(0, u64::from))))
            }))
            .or_else(|err| {
                // After a reset the attempt ends here (retry_or_fail below), not on the ssh2 stack.
                if super::stall_watchdog::is_stalled(&item.id) || super::lifecycle::still_wanted(&state, &item.id).is_err() {
                    return Err(err);
                }
                ssh::with_transfer_sftp(&state, &profile_id, |sftp| {
                    let _io = super::stall_watchdog::io_phase(&item.id, true);
                    observer.on_phase("connect", Duration::from_millis(0));
                    let remote_stat = sftp.stat(Path::new(&item.remote_path)).map_err(|e| e.to_string())?;
                    check_is_file(&ssh::file_type_from_stat(&remote_stat))?;
                    Ok((known_size(remote_stat.size)?, remote_stat.mtime))
                })
            })
            .map(|(sz, mt)| (Ok(sz), mt))
            .unwrap_or_else(|e| (Err(e), None))
        } else {
            let desired_streams = item
                .stream_count
                .map(|c| c.clamp(1, 8) as usize)
                .unwrap_or(1);
            let mut prewarm_handles = Vec::new();
            for _ in 1..desired_streams {
                let st = Arc::clone(&state);
                let pid = profile_id.clone();
                prewarm_handles.push(thread::spawn(move || {
                    let _ = ssh::with_transfer_sftp(&st, &pid, |_| Ok(()));
                }));
            }
            let res = ssh::with_transfer_sftp(&state, &profile_id, |sftp| {
                let _io = super::stall_watchdog::io_phase(&item.id, true);
                observer.on_phase("connect", Duration::from_millis(0));
                let remote_stat = sftp.stat(Path::new(&item.remote_path)).map_err(|e| e.to_string())?;
                check_is_file(&ssh::file_type_from_stat(&remote_stat))?;
                Ok((known_size(remote_stat.size)?, remote_stat.mtime))
            })
            .map(|(sz, mt)| (Ok(sz), mt))
            .unwrap_or_else(|e| (Err(e), None));
            for h in prewarm_handles {
                let _ = h.join();
            }
            res
        };

        // "Retry" of a folder that could not be read before. A link back to a folder it lies in stays an error.
        if item.batch_kind.as_deref() == Some("folder_download") && remote_size_result.as_ref().is_err_and(|err| err.starts_with(FOLDER_AS_FILE)) {
            let above = item.remote_path.trim_end_matches('/').rsplit_once('/').map_or("/", |(parent, _)| parent).to_string();
            let real = ssh::with_transfer_sftp(&state, &profile_id, |sftp| {
                let real = |path: &str| sftp.realpath(Path::new(path)).map(|real| real.to_string_lossy().into_owned()).map_err(|e| e.to_string());
                Ok((real(&item.remote_path)?, real(&above)?))
            });
            if real.is_ok_and(|(real, above)| !ssh::leads_back(&real, &[above])) {
                let id = item.id.clone();
                super::queue::scan_again_as_folder(&observer, &state, item);
                finish(&observer, &state, &id);
                return;
            }
        }
        match remote_size_result {
            Ok(total_size) => {
                // Tier 1: True windowed async SFTP read pipelining on russh (guaranteed high-throughput default)
                let use_russh = crate::ssh::should_use_russh(state.as_ref(), &profile_id);
                if use_russh {
                    let transfer_id = item.id.clone();
                    // A stall reset drops the engine future (and its channel); the error goes to retry_or_fail below.
                    let russh_result = tauri::async_runtime::block_on(super::stall_watchdog::race_russh(
                        &transfer_id,
                        sftp_pipeline::run_russh_sftp_pipelined_download(
                            &observer,
                            &state,
                            &mut item,
                            &profile_id,
                            &transfer_settings,
                            &final_local_path,
                            &local_temp_path,
                            total_size,
                            remote_mtime,
                            opened.take(),
                        ),
                    ));

                    match russh_result {
                        Ok(true) => {
                            state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                            finish(&observer, &state, &item.id);
                            return;
                        }
                        Ok(false) => {
                            return;
                        }
                        Err(err) => {
                            let err_str = err.as_str();
                            if let Some(message) = err_str.strip_prefix("__PERMANENT__:") {
                                cleanup_download_temp(&local_temp_path);
                                item.status = "permanently_failed".into();
                                item.error = Some(message.to_string());
                                item.updated_at = now_ms();
                                let _ = app_db::upsert_transfer(
                                    &state.db_path,
                                    &profile_id,
                                    &item,
                                    Some(&local_temp_path),
                                    None,
                                );
                                emit_transfer(&observer, "transfer:error", &item);
                                finish(&observer, &state, &item.id);
                                return;
                            }

                            if err_str.starts_with("__FALLBACK__:") {
                                // Circuit Breaker: russh encountered structural/protocol incompatibility.
                                state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                                eprintln!(
                                    "[CIRCUIT_BREAKER] russh engine unsupported for transfer {} ({err}); falling back to legacy ssh2 engine",
                                    item.id
                                );
                                // Preserve local_temp_path for resume across engine fallback!
                                // Fall through to legacy parallel/single download below!
                            } else {
                                // Recoverable runtime failure (connection drop, stall > 15s, etc.):
                                // Preserve partial progress in local_temp_path and delegate to retry policy
                                retry_or_fail(
                                    Arc::clone(&observer),
                                    Arc::clone(&state),
                                    item.clone(),
                                    &profile_id,
                                    Some(local_temp_path.clone()),
                                    None,
                                    err,
                                );
                                finish(&observer, &state, &item.id);
                                return;
                            }
                        }
                    }
                }

                match run_parallel_download_transfer(
                    &observer,
                    &state,
                    &mut item,
                    &profile_id,
                    &transfer_settings,
                    &final_local_path,
                    &local_temp_path,
                    total_size,
                    remote_mtime,
                    !ssh::get_profile_allows_exec(state.as_ref(), &profile_id),
                ) {
                    Ok(true) => {
                        finish(&observer, &state, &item.id);
                        return;
                    }
                    Ok(false) => {
                        item.transport_mode = Some("single".into());
                        item.stream_count = Some(1);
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
                                Some(&local_temp_path),
                                None,
                            );
                            emit_transfer(&observer, "transfer:error", &item);
                            finish(&observer, &state, &item.id);
                            return;
                        } else {
                            eprintln!("Range parallel download failed ({err}); falling back to single-stream pipelining");
                            cleanup_download_temp(&local_temp_path);
                            cleanup_range_state(state.as_ref(), &item.id);
                            item.done = 0;
                            item.transport_mode = Some("single".into());
                            item.stream_count = Some(1);
                        }
                    }
                }

                // Fallback / legacy ssh2 pipelined download:
                match sftp_pipeline::run_sftp_pipelined_download(
                    observer.as_ref(),
                    &state,
                    &mut item,
                    &profile_id,
                    &transfer_settings,
                    &final_local_path,
                    &local_temp_path,
                    total_size,
                    remote_mtime,
                ) {
                    Ok(true) => {
                        finish(&observer, &state, &item.id);
                        return;
                    }
                    Ok(false) => {}
                    Err(err) => {
                        let err_str: &str = &err;
                        if let Some(message) = err_str.strip_prefix("__PERMANENT__:") {
                            cleanup_download_temp(&local_temp_path);
                            item.status = "permanently_failed".into();
                            item.error = Some(message.to_string());
                            item.updated_at = now_ms();
                            let _ = app_db::upsert_transfer(
                                &state.db_path,
                                &profile_id,
                                &item,
                                Some(&local_temp_path),
                                None,
                            );
                            emit_transfer(&observer, "transfer:error", &item);
                            finish(&observer, &state, &item.id);
                            return;
                        } else if !super::stall_watchdog::is_stalled(&item.id)
                            && (err_str.starts_with("__FALLBACK__:")
                                || err_str.contains("SSH_FX_OP_UNSUPPORTED")
                                || err_str.contains("Channel init failure")
                                || err_str.contains("Failed to request SFTP subsystem"))
                        {
                            // (A channel the watchdog reset is a stall, retried below with the temp kept.)
                            // Hard fallback to single-stream SFTP (Tier 5) on structural/protocol incompatibility.
                            // Crucial (Audit 1.1): Wipe any partial pipelined artifacts so single-stream
                            // starts cleanly from byte 0 with full stream hashing enabled.
                            eprintln!("[TRANSFER] Pipelined SFTP read unsupported or channel init failed, cleaning up temp file and falling back to single-stream: {}", err);
                            cleanup_download_temp(&local_temp_path);
                        } else {
                            // Recoverable runtime failure (connection drop, stall > 15s, etc.):
                            // Preserve partial progress in local_temp_path and delegate to retry policy
                            retry_or_fail(
                                Arc::clone(&observer),
                                Arc::clone(&state),
                                item.clone(),
                                &profile_id,
                                Some(local_temp_path.clone()),
                                None,
                                err,
                            );
                            finish(&observer, &state, &item.id);
                            return;
                        }
                    }
                }
            }
            Err(err) => {
                let lower = err.to_lowercase();
                let is_perm = err.starts_with("__PERMANENT__:")
                    || lower.contains("no such file")
                    || lower.contains("permission denied")
                    || lower.contains("not found");
                if is_perm {
                    let message = err.strip_prefix("__PERMANENT__:").unwrap_or(&err);
                    cleanup_download_temp(&local_temp_path);
                    item.status = "permanently_failed".into();
                    item.error = Some(message.to_string());
                    item.updated_at = now_ms();
                    let _ = app_db::upsert_transfer(
                        &state.db_path,
                        &profile_id,
                        &item,
                        Some(&local_temp_path),
                        None,
                    );
                    emit_transfer(&observer, "transfer:error", &item);
                } else {
                    retry_or_fail(
                        Arc::clone(&observer),
                        Arc::clone(&state),
                        item.clone(),
                        &profile_id,
                        Some(local_temp_path.clone()),
                        None,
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
            super::mcp_guard::prepare_download_temp(guard.as_ref(), &final_local_path, &local_temp_path)?;
            let remote_stat = sftp.stat(Path::new(&item.remote_path)).map_err(|e| e.to_string())?;
            check_is_file(&ssh::file_type_from_stat(&remote_stat))?;
            let total_size = known_size(remote_stat.size)?;

            super::mcp_guard::recheck_download_temp(guard.as_ref(), &local_temp_path)?;
            let mut existing_size = fs::metadata(&local_temp_path).map(|m| m.len()).unwrap_or(0);
            if existing_size > total_size {
                cleanup_download_temp(&local_temp_path);
                existing_size = 0;
            }
            let integrity_requested = integrity_verify_enabled(&transfer_settings);
            let mut stream_hasher = if integrity_requested && existing_size == 0 {
                Some(Sha256::new())
            } else {
                None
            };
            let mut local_file = super::mcp_guard::open_download_temp(guard.as_ref(), &local_temp_path)?;
            local_file
                .seek(SeekFrom::Start(existing_size))
                .map_err(|e| e.to_string())?;
            let mut remote_file = sftp.open(Path::new(&item.remote_path)).map_err(|e| e.to_string())?;
            remote_file
                .seek(SeekFrom::Start(existing_size))
                .map_err(|e| e.to_string())?;

            item.local_path = Some(final_local_path.clone());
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
                Some(&local_temp_path),
                None,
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
            let (_, download_limit_kbps) = transfer_limits_for_settings(&transfer_settings);

            loop {
                if let Some((paused, cancelled)) = should_pause_or_cancel(&state, &item.id) {
                    if cancelled {
                        cleanup_download_temp(&local_temp_path);
                        item.status = "cancelled".into();
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            Some(&local_temp_path),
                            None,
                        );
                        emit_transfer(&observer, "transfer:state", &item);
                        return Ok(());
                    }
                    if paused {
                        item.status = "paused".into();
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            &profile_id,
                            &item,
                            Some(&local_temp_path),
                            None,
                        );
                        emit_transfer(&observer, "transfer:state", &item);
                        return Ok(());
                    }
                }

                let read = remote_file.read(&mut buffer).map_err(|e| e.to_string())?;
                if read == 0 {
                    break;
                }
                if let Some(hasher) = stream_hasher.as_mut() {
                    let h: &mut Sha256 = hasher;
                    h.update(&buffer[..read]);
                }
                local_file
                    .write_all(&buffer[..read])
                    .map_err(|e| e.to_string())?;
                apply_shared_bandwidth_limit(download_limit_kbps, &state.global_download_limiter, read);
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
                            Some(&local_temp_path),
                            None,
                        );
                        last_persist_at = Instant::now();
                    }
                    emit_transfer(&observer, "transfer:progress", &item);
                    last_emit_done = item.done;
                    last_emit_at = Instant::now();
                }
            }
            drop(io); // all bytes in: the local flush, hashing and finalizing are not watched

            local_file.flush().map_err(|e| e.to_string())?;
            if crate::sftp_pipeline::fsync_before_close(&transfer_settings) {
                crate::sftp_pipeline::fsync_download(&local_file).map_err(|e| e.to_string())?;
            }
            drop(local_file);
            drop(remote_file);

            // Unconditional byte-count check — independent of SHA-256 setting, never skippable.
            // item.done tracks cumulative bytes received; total_size from sftp.stat().
            // A mismatch indicates a truncated transfer and must be treated as permanent.
            {
                let received = item.done - existing_size; // exclude resume offset
                if received != total_size.saturating_sub(existing_size) && total_size > 0 {
                    let _ = std::fs::remove_file(&local_temp_path);
                    return Err(format!(
                        "__PERMANENT__:Sequential download size mismatch: received {received} bytes, \
                         expected {} bytes",
                        total_size.saturating_sub(existing_size)
                    ));
                }
            }

            // C-1 fix: finalize the stream hasher and compare against remote.
            // If the stream hasher was not active (e.g. resumption), hash the completed local temp file from disk.
            if integrity_requested {
                let local_digest = if let Some(hasher) = stream_hasher.take() {
                    hash_hex(hasher)
                } else {
                    hash_local_file_sha256(&local_temp_path)?
                };
                match verify_download_integrity(
                    &state,
                    &profile_id,
                    &transfer_settings,
                    &item.remote_path,
                    &local_digest,
                    item.size,
                ) {
                    Ok(Some(warning)) => item.error = Some(warning),
                    Ok(None) => {}
                    Err(e) => {
                        let _ = std::fs::remove_file(&local_temp_path);
                        return Err(e);
                    }
                }
            }

            super::mcp_guard::finish_download(
                &state, &mut item, guard.as_ref(), &local_temp_path, &final_local_path, total_size, remote_stat.mtime,
            )?;

            item.done = total_size;
            item.speed = 0;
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
            let lower = err.to_lowercase();
            let is_perm = err.starts_with("__PERMANENT__:")
                || lower.contains("no such file")
                || lower.contains("permission denied")
                || lower.contains("not found");
            if is_perm {
                cleanup_download_temp(&local_temp_path);
                let message = err.strip_prefix("__PERMANENT__:").unwrap_or(&err);
                item.status = "permanently_failed".into();
                item.error = Some(message.to_string());
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(
                    &state.db_path,
                    &profile_id,
                    &item,
                    Some(&local_temp_path),
                    None,
                );
                emit_transfer(&observer, "transfer:error", &item);
            } else {
                retry_or_fail(
                    Arc::clone(&observer),
                    Arc::clone(&state),
                    item.clone(),
                    &profile_id,
                    Some(local_temp_path.clone()),
                    None,
                    err,
                );
            }
        }

        finish(&observer, &state, &item.id);
    });
}

/// Test hook: a ZIP download whose archive name is listed loses the last 10 bytes of its finished temp, as a
/// failing disk or writer would leave it.
#[cfg(test)]
pub(crate) static TRUNCATE_FINISHED_ZIP: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Where the bytes of a ZIP entry come from: the older engine reads one file after the other.
enum ZipSource {
    Ssh2(ssh2::File),
    Ahead(crate::archive::RemotePieces, Option<(u64, Vec<u8>)>),
}

/// The next piece of what is read ahead; looks every 250 ms whether the transfer is to stop.
fn next_piece<T>(from: &mut tokio::sync::mpsc::Receiver<T>, stop: &dyn Fn() -> Result<(), String>) -> Result<Option<T>, String> {
    tauri::async_runtime::block_on(async {
        loop {
            match tokio::time::timeout(Duration::from_millis(250), from.recv()).await {
                Ok(piece) => return Ok(piece),
                Err(_) => stop()?,
            }
        }
    })
}

pub(crate) fn run_download_zip(
    observer: Arc<dyn TransferObserver>,
    state: Arc<AppState>,
    mut item: TransferListItem,
    profile_id: String,
    local_dir: String,
) {
    let archive_name = item.name.clone();
    let final_local_path = Path::new(&local_dir)
        .join(&archive_name)
        .to_string_lossy()
        .to_string();
    let local_temp_path = item
        .local_temp_path
        .clone()
        .unwrap_or_else(|| format!("{final_local_path}.firesend-zip-part-{}", item.id));
    let transfer_settings = transfer_settings_for_profile(state.as_ref(), &profile_id);

    register_worker(&state, &item.id, &profile_id);

    thread::spawn(move || {
        let finish = |observer: &Arc<dyn TransferObserver>, state: &Arc<AppState>, transfer_id: &str| {
            forget_worker(state, transfer_id);
            maybe_start_next(Arc::clone(observer), Arc::clone(state));
        };

        let _stall_watch = super::stall_watchdog::watch(&state, &item.id, &profile_id);
        let id = item.id.clone();
        let check_stop = || {
            if should_pause_or_cancel(&state, &id).is_some_and(|(paused, cancelled)| paused || cancelled) {
                return Err("__INTERRUPTED__".to_string());
            }
            Ok(())
        };
        let result = ssh::with_transfer_sftp(&state, &profile_id, |sftp| {
            let io = super::stall_watchdog::io_phase(&item.id, true);
            ssh::ensure_local_parent(Path::new(&final_local_path))?;
            let (manifest, warning) = decode_archive_manifest(&item.remote_path)?;

            check_stop()?;
            cleanup_download_temp(&local_temp_path);
            item.done = 0;
            item.local_path = Some(final_local_path.clone());
            item.status = "running".into();
            set_transfer_telemetry(&mut item, "sftp_zip_archive", 1, request_chunk_size_for_settings(&transfer_settings), "metadata_batch");
            item.updated_at = now_ms();
            app_db::upsert_transfer(
                &state.db_path,
                &profile_id,
                &item,
                Some(&local_temp_path),
                None,
            )?;
            emit_transfer(&observer, "transfer:state", &item);

            let local_file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&local_temp_path)
                .map_err(|e| local_create_error(&local_temp_path, e))?;
            let mut zip = ZipWriter::new(local_file);

            let mut chunk_state = build_chunk_state(
                &transfer_settings,
                state.active_transfer_count.load(Ordering::Relaxed),
            );
            let mut buffer = vec![0_u8; chunk_state.current_size];
            let mut speed = Speed::from(item.done);
            let mut last_persist_at = Instant::now();
            let mut last_emit_done = item.done;
            let mut last_emit_at = progress_clock_start();
            let (_, download_limit_kbps) = transfer_limits_for_settings(&transfer_settings);

            // (name, uncompressed bytes) of every entry, for the read-back check.
            let mut written: Vec<(String, u64)> = Vec::with_capacity(manifest.len());
            let mut ahead = ssh::should_use_russh(&state, &profile_id).then(|| {
                let files = manifest.iter().filter(|entry| !entry.is_dir).map(|entry| entry.remote_path.clone()).collect();
                crate::archive::read_ahead(&state, &profile_id, files)
            });
            let stop = || {
                check_stop()?;
                if super::stall_watchdog::is_stalled(&id) { Err("The connection gave no data.".to_string()) } else { Ok(()) }
            };
            item.size = manifest.iter().map(|entry| entry.size).sum();
            // Files the server would not open: they must not cost the rest of the archive.
            let mut unreadable: Vec<String> = Vec::new();
            for entry in manifest {
                check_stop()?;
                let name = entry.archive_path.replace('\\', "/");
                if entry.is_dir {
                    let name = if name.ends_with('/') { name } else { format!("{name}/") };
                    zip.add_directory(name.as_str(), SimpleFileOptions::default().unix_permissions(0o755).last_modified_time(crate::archive::zip_time(entry.mtime)))
                        .map_err(|e| e.to_string())?;
                    written.push((name, 0));
                    continue;
                }
                let opened = match &mut ahead {
                    None => match sftp.open(Path::new(&entry.remote_path)) {
                        Ok(file) => Ok(ZipSource::Ssh2(file)),
                        Err(err) if matches!(err.code(), ssh2::ErrorCode::SFTP(2 | 3)) => Err(()),
                        Err(err) => return Err(err.to_string()),
                    },
                    Some(files) => {
                        let mut pieces = next_piece(files, &stop)?.ok_or("Reading the files ended early.")?;
                        match next_piece(&mut pieces, &stop)?.ok_or("Reading a file ended early.")? {
                            Ok(first) => Ok(ZipSource::Ahead(pieces, Some(first))),
                            Err(err) if err.contains("(code 2)") || err.contains("(code 3)") || err == crate::russh_client::NO_SIZE => Err(()),
                            Err(err) => return Err(err),
                        }
                    }
                };
                let Ok(mut source) = opened else {
                    unreadable.push(entry.remote_path);
                    item.size = item.size.saturating_sub(entry.size);
                    continue;
                };
                zip.start_file(name.as_str(), archive_entry_options(entry.size, entry.mtime))
                    .map_err(|e| e.to_string())?;
                let mut entry_bytes = 0_u64;

                loop {
                    check_stop()?;
                    // A file that grows meanwhile (a log) goes in as listed; 0 can also mean the server gave no size.
                    let left = if entry.size == 0 { u64::MAX } else { entry.size - entry_bytes };
                    let piece;
                    let data: &[u8] = match &mut source {
                        _ if left == 0 => &[],
                        ZipSource::Ssh2(file) => {
                            let want = left.min(buffer.len() as u64) as usize;
                            let read = file.read(&mut buffer[..want]).map_err(|e| e.to_string())?;
                            &buffer[..read]
                        }
                        ZipSource::Ahead(pieces, first) => {
                            piece = match first.take() {
                                Some((_, data)) => data,
                                None => next_piece(pieces, &stop)?.transpose()?.map(|(_, data)| data).unwrap_or_default(),
                            };
                            &piece[..left.min(piece.len() as u64) as usize]
                        }
                    };
                    let read = data.len();
                    check_stop()?;
                    if read == 0 {
                        break;
                    }

                    zip.write_all(data).map_err(|e| zip_write_error(&entry.remote_path, e))?;
                    entry_bytes += read as u64;
                    apply_shared_bandwidth_limit(download_limit_kbps, &state.global_download_limiter, read);
                    item.done += read as u64;
                    chunk_state.set_max_size(chunk_cap_for_settings(
                        &transfer_settings,
                        state.active_transfer_count.load(Ordering::Relaxed),
                    ));
                    if chunk_state.record_bytes(read) {
                        chunk_state.ensure_buffer_size(&mut buffer);
                    }

                    item.speed = speed.now(item.done);
                    if should_emit_progress(last_emit_at, last_emit_done, item.done, item.size) {
                        if should_persist_progress(last_persist_at, item.done, item.size) {
                            item.updated_at = now_ms();
                            app_db::upsert_transfer(
                                &state.db_path,
                                &profile_id,
                                &item,
                                Some(&local_temp_path),
                                None,
                            )?;
                            last_persist_at = Instant::now();
                        }
                        emit_transfer(&observer, "transfer:progress", &item);
                        last_emit_done = item.done;
                        last_emit_at = Instant::now();
                    }
                }
                if entry_bytes < entry.size {
                    return Err(format!("__PERMANENT__:{} got shorter while archiving: expected {}, read {entry_bytes} bytes", entry.remote_path, entry.size));
                }
                written.push((name, entry_bytes));
            }

            drop(io); // every entry read: writing the archive out and finalizing are not watched
            let warning = if unreadable.is_empty() {
                warning
            } else if written.iter().all(|(name, _)| name.ends_with('/')) {
                return Err(format!("__PERMANENT__:The server would not open any of the files: {}", shorten(&unreadable)));
            } else {
                let left_out = format!("Files that could not be read are not in the archive: {}.", shorten(&unreadable));
                Some(warning.map_or(left_out.clone(), |warning| format!("{warning} {left_out}")))
            };
            let mut finished_file = zip.finish().map_err(|e| e.to_string())?;
            finished_file.flush().map_err(|e| e.to_string())?;
            if crate::sftp_pipeline::fsync_before_close(&transfer_settings) {
                crate::sftp_pipeline::fsync_download(&finished_file).map_err(|e| e.to_string())?;
            }
            drop(finished_file);
            #[cfg(test)]
            if TRUNCATE_FINISHED_ZIP.lock().unwrap().contains(&item.name) {
                let cut = OpenOptions::new().write(true).open(&local_temp_path).unwrap();
                cut.set_len(cut.metadata().unwrap().len() - 10).unwrap();
            }
            check_stop()?;
            check_written_archive(Path::new(&local_temp_path), &written)?;
            let archive_size = fs::metadata(&local_temp_path)
                .map_err(|e| format!("Archive temp file is missing before finalize: {e}"))?
                .len();
            finalize_local_temp_file_with_retry(
                &local_temp_path,
                &final_local_path,
                archive_size,
                "Archive temp file is missing before finalize",
                "Archive download size does not match finalized file size",
                "Failed to finalize archive download",
                || {
                    check_stop()?;
                    if matches!(get_transfer(&state, &id)?.status.as_str(), "paused" | "cancelled") {
                        return Err("__INTERRUPTED__".into());
                    }
                    Ok(())
                },
            )?;

            item.done = item.size;
            item.speed = 0;
            item.error = warning; // what the walk left out, if anything
            item.status = "completed".into();
            item.updated_at = now_ms();
            app_db::upsert_transfer(
                &state.db_path,
                &profile_id,
                &item,
                None,
                None,
            )?;
            emit_transfer(&observer, "transfer:completed", &item);
            Ok(())
        });

        if let Err(err) = result {
            cleanup_download_temp(&local_temp_path);
            let stored = get_transfer(&state, &id).ok();
            let (paused, cancelled) = should_pause_or_cancel(&state, &id).unwrap_or_default();
            let status = stored.as_ref().map(|row| row.status.as_str());
            if paused || cancelled || matches!(status, Some("paused" | "cancelled")) {
                item.done = 0;
                item.speed = 0;
                item.status = if cancelled || status == Some("cancelled") { "cancelled" } else { "paused" }.into();
                item.error = (item.status == "paused").then(|| "Archive download will restart from the beginning when resumed.".into());
                item.updated_at = now_ms();
                if app_db::upsert_transfer(&state.db_path, &profile_id, &item, None, None).is_ok() {
                    emit_transfer(&observer, "transfer:state", &item);
                }
            } else if let Some(message) = err.strip_prefix("__PERMANENT__:") {
                item.status = "permanently_failed".into();
                item.error = Some(message.to_string());
                item.speed = 0;
                item.updated_at = now_ms();
                let _ = app_db::upsert_transfer(&state.db_path, &profile_id, &item, Some(&local_temp_path), None);
                emit_transfer(&observer, "transfer:error", &item);
            } else {
                retry_or_fail(
                    Arc::clone(&observer),
                    Arc::clone(&state),
                    item.clone(),
                    &profile_id,
                    Some(local_temp_path.clone()),
                    None,
                    err,
                );
            }
        }

        finish(&observer, &state, &item.id);
    });
}


#[cfg(test)]
mod finalize_tests {
    use super::finalize_download_file;
    use std::fs;

    #[test]
    fn finalize_replaces_existing_file() {
        let dir = crate::test_dir::tempdir().unwrap();
        let final_path = dir.path().join("report.pdf");
        let temp_path = dir.path().join("report.pdf.firesend-part-1");
        fs::write(&final_path, b"old version").unwrap();
        fs::write(&temp_path, b"new version!").unwrap();
        finalize_download_file(temp_path.to_str().unwrap(), final_path.to_str().unwrap(), 12).unwrap();
        assert_eq!(fs::read(&final_path).unwrap(), b"new version!");
        assert!(!temp_path.exists());
    }

    /// The temp is held open with no sharing, so the rename and the copy fallback both fail.
    /// The old remove-then-rename finalize deleted the user's file before failing here.
    #[cfg(windows)]
    #[test]
    fn failing_rename_leaves_existing_file_intact() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = crate::test_dir::tempdir().unwrap();
        let final_path = dir.path().join("report.pdf");
        let temp_path = dir.path().join("report.pdf.firesend-part-1");
        fs::write(&final_path, b"old version").unwrap();
        fs::write(&temp_path, b"new version!").unwrap();
        let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&temp_path).unwrap();
        let result = finalize_download_file(temp_path.to_str().unwrap(), final_path.to_str().unwrap(), 12);
        drop(lock);
        assert!(result.is_err(), "finalize must fail while the temp is locked");
        assert_eq!(fs::read(&final_path).unwrap(), b"old version");
        assert_eq!(fs::read(&temp_path).unwrap(), b"new version!");
    }
}

#[cfg(test)]
mod temp_extension_tests {
    use super::download_temp_path;

    #[test]
    fn temp_download_file_extension_names_the_part_file() {
        assert_eq!(download_temp_path("C:/dl/a.bin", "id1", None), "C:/dl/a.bin.firesend-part-id1");
        assert_eq!(download_temp_path("C:/dl/a.bin", "id1", Some(".fsdownload")), "C:/dl/a.bin.id1.fsdownload");
        assert_eq!(download_temp_path("C:/dl/a.bin", "id1", Some(" .part ")), "C:/dl/a.bin.id1.part");
        for bad in ["", ".", "part", ".a/b", ".a\\b", ".a:b", ".x.", ".a b", ".abcdefghijklmnopqrstuvwxyz0123456"] {
            assert_eq!(download_temp_path("a.bin", "id1", Some(bad)), "a.bin.firesend-part-id1", "{bad:?}");
        }
    }
}

#[cfg(test)]
mod local_name_error_tests {
    use super::local_create_error;
    use std::fs::OpenOptions;

    /// 255 bytes is the Linux limit for one name: 255 works, 256 fails for good with the name in the text.
    #[cfg(unix)]
    #[test]
    fn a_name_over_255_bytes_fails_for_good_with_its_name() {
        let dir = crate::test_dir::tempdir().unwrap();
        let create = |p: &std::path::Path| OpenOptions::new().create(true).truncate(false).write(true).open(p);
        create(&dir.path().join("é".repeat(127) + "a")).expect("255 bytes is allowed");
        let long = dir.path().join("é".repeat(128));
        let shown = long.to_string_lossy().into_owned();
        let err = create(&long).map_err(|e| local_create_error(&shown, e)).unwrap_err();
        assert!(err.starts_with("__PERMANENT__:") && err.contains(&shown) && err.contains("os error 36"), "{err}");
        assert!(err.contains("does not rename"), "{err}");
        let err = crate::ssh::ensure_local_parent(&long.join("f.txt")).unwrap_err();
        assert!(err.starts_with("__PERMANENT__:") && err.contains(&shown), "a folder name too: {err}");
        // Other errors keep the plain OS text (and stay retryable).
        let err = create(&dir.path().join("missing").join("f")).map_err(|e| local_create_error("x", e)).unwrap_err();
        assert!(!err.starts_with("__PERMANENT__:") && !err.contains("refuses"), "{err}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_keeps_the_plain_os_text() {
        let err = std::io::Error::from_raw_os_error(123); // ERROR_INVALID_NAME
        assert_eq!(local_create_error(r"C:\x\a?b", err), std::io::Error::from_raw_os_error(123).to_string());
    }
}
