use uuid::Uuid;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

use serde::{Deserialize, Serialize};

use crate::{
    app_db,
    models::TransferListItem,
    state::AppState,
};

#[allow(dead_code)]
pub(crate) const DEFAULT_CHUNK_SIZE: usize = 16 * 1024 * 1024;  // 16 MiB — large buffer saturates high-BW links
pub(crate) const MIN_CHUNK_SIZE: usize = 512 * 1024;
pub(crate) const MAX_CHUNK_SIZE: usize = 128 * 1024 * 1024;
pub(crate) const RELAY_HARD_CHUNK_CAP: usize = 16 * 1024 * 1024;
pub(crate) const RELAY_GLOBAL_BUFFER_CAP: usize = 96 * 1024 * 1024;
pub(crate) const PROGRESS_FLUSH_INTERVAL: Duration = Duration::from_millis(450);
pub(crate) const THROUGHPUT_SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
// These thresholds previously sat inside the user's observed swing band
// (8MB/s bursts → chunk doubled → IO spike → 500KB/s dip → chunk halved →
// repeat). Raising FAST and SLOW out of that band, softening the steps, and
// requiring two consecutive slow samples to shrink eliminates the sawtooth.
pub(crate) const FAST_THROUGHPUT_BYTES_PER_SEC: u64 = 12 * 1024 * 1024;  // grow chunk only above 12MB/s
pub(crate) const SLOW_THROUGHPUT_BYTES_PER_SEC: u64 = 1500 * 1024;  // shrink chunk only below 1.5MB/s
pub(crate) const VERY_SLOW_THROUGHPUT_BYTES_PER_SEC: u64 = 192 * 1024;  // hard drop only below 192KB/s (lossy links)
pub(crate) const SLOW_SHRINK_STREAK: u8 = 2;  // consecutive slow samples required before shrinking
pub(crate) const PROGRESS_EMIT_MIN_BYTES: u64 = 512 * 1024;
/// No transfer emits progress more often than this (10 Hz), whatever the byte rules say; the final frame always goes.
pub(crate) const PROGRESS_EMIT_MIN_INTERVAL: Duration = Duration::from_millis(100);
pub(crate) const PROGRESS_EMIT_MIN_PERCENT: f64 = 0.0075;
// DB persistence is decoupled from UI progress emission. The UI stream is
// already coalesced by ProgressBatcher (100ms), so it can fire often; but every
// progress tick previously also hit SQLite (app_db::upsert_transfer) under the
// app-wide DB lock — at 8MB/s that's a write every ~64ms, contending with the
// transfer-list reads and stalling both the worker thread and the UI. Persist
// at most this often per transfer; terminal states (completed/error/cancelled)
// still write immediately.
pub(crate) const PROGRESS_PERSIST_INTERVAL: Duration = Duration::from_millis(1000);
pub(crate) const LOCAL_FINALIZE_RETRY_ATTEMPTS: usize = 8;
pub(crate) const LOCAL_FINALIZE_RETRY_BASE_DELAY_MS: u64 = 90;
pub(crate) const TAR_FAST_PATH_FILE_THRESHOLD: u64 = 32;
pub(crate) const TAR_FAST_PATH_BYTES_THRESHOLD: u64 = 1024 * 1024;
pub(crate) const AUTOTUNE_SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
pub(crate) const LAZY_TRANSFER_BATCH_SIZE: usize = 128;
pub(crate) const LAZY_TRANSFER_BATCH_INTERVAL: Duration = Duration::from_millis(350);

#[cfg(target_os = "windows")]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(target_os = "windows")]
pub(crate) fn hide_process_window(command: Command) -> Command {
    let mut command = command;
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn hide_process_window(command: Command) -> Command {
    command
}

#[cfg(target_os = "windows")]
pub(crate) fn normalize_windows_local_input(raw: &str) -> String {
    let value = raw.trim();
    if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{}", rest);
    }
    if let Some(rest) = value.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    if let Some(rest) = value.strip_prefix(r"\?\UNC\") {
        return format!(r"\\{}", rest);
    }
    if let Some(rest) = value.strip_prefix(r"\?\") {
        return rest.to_string();
    }
    value.to_string()
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn normalize_windows_local_input(raw: &str) -> String {
    raw.trim().to_string()
}

#[derive(Debug, Clone)]
pub(crate) struct UploadQueueEntry {
    pub(crate) local_path: String,
    pub(crate) remote_path: String,
    pub(crate) name: String,
    pub(crate) batch_id: Option<String>,
    pub(crate) batch_name: Option<String>,
    pub(crate) relative_path: Option<String>,
    pub(crate) size: u64,
    pub(crate) is_directory: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct DownloadQueueEntry {
    pub(crate) remote_path: String,
    pub(crate) local_path: String,
    pub(crate) name: String,
    pub(crate) batch_id: Option<String>,
    pub(crate) batch_name: Option<String>,
    pub(crate) relative_path: Option<String>,
    pub(crate) size: u64,
    pub(crate) is_directory: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct RemoteCrossCopyQueueEntry {
    pub(crate) source_remote_path: String,
    pub(crate) dest_remote_path: String,
    pub(crate) name: String,
    pub(crate) batch_id: Option<String>,
    pub(crate) batch_name: Option<String>,
    pub(crate) relative_path: Option<String>,
    pub(crate) size: u64,
    /// Why it cannot be copied: listed as failed, never started.
    pub(crate) error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ArchiveSourceEntry {
    pub(crate) remote_path: String,
    pub(crate) archive_path: String,
    pub(crate) size: u64,
    /// A folder entry (nothing to read). Absent in rows queued before folders were kept.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) is_dir: bool,
    /// Absent in rows queued before round 54.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mtime: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct TreeStats {
    pub(crate) file_count: u64,
    pub(crate) dir_count: u64,
    pub(crate) total_bytes: u64,
    pub(crate) max_depth: usize,
    /// Of `plain_tree_stats`: the sum of `name_and_size` of every file.
    pub(crate) names: u64,
}

impl TreeStats {
    /// What the row of a folder that a sync sends as one stream says about its files.
    pub(crate) fn label(&self) -> String {
        format!("{}:{:x}", self.file_count, self.names)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RangeTransferState {
    pub version: u8,
    pub transfer_id: String,
    pub direction: String,
    pub source_path: String,
    pub temp_path: String,
    pub final_path: String,
    pub size: u64,
    pub segment_size: u64,
    pub completed_segments: Vec<bool>,
    pub updated_at: i64,
    #[serde(default)]
    pub remote_mtime: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) enum ParallelTransferStop {
    Paused,
    Cancelled,
    Error(String),
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub(crate) struct TransferIdentity {
    pub(crate) direction: String,
    pub(crate) profile_id: String,
    pub(crate) local_path: Option<String>,
    pub(crate) remote_path: String,
    pub(crate) remote_source_path: Option<String>,
    pub(crate) source_profile_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConflictPolicy {
    Overwrite,
    Rename,
    Skip,
}

pub(crate) fn parse_conflict_policy(value: Option<&str>) -> Option<ConflictPolicy> {
    match value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("overwrite") => Some(ConflictPolicy::Overwrite),
        Some("rename") => Some(ConflictPolicy::Rename),
        Some("skip") => Some(ConflictPolicy::Skip),
        _ => None,
    }
}

pub(crate) struct AdaptiveChunkState {
    pub(crate) current_size: usize,
    pub(crate) max_size: usize,
    pub(crate) sample_started_at: Instant,
    pub(crate) sample_bytes: u64,
    /// Consecutive slow-sample count. Used for hysteresis: a single dip no
    /// longer shrinks the chunk (the previous behavior caused oscillation).
    pub(crate) slow_streak: u8,
}

impl AdaptiveChunkState {
    pub(crate) fn new(initial_size: usize, max_size: usize) -> Self {
        let clamped_max = max_size.max(MIN_CHUNK_SIZE);
        Self {
            current_size: initial_size.clamp(MIN_CHUNK_SIZE, clamped_max),
            max_size: clamped_max,
            sample_started_at: Instant::now(),
            sample_bytes: 0,
            slow_streak: 0,
        }
    }

    pub(crate) fn set_max_size(&mut self, next_max_size: usize) {
        self.max_size = next_max_size.max(MIN_CHUNK_SIZE);
        if self.current_size > self.max_size {
            self.current_size = self.max_size;
        }
    }

    pub(crate) fn record_bytes(&mut self, bytes: usize) -> bool {
        self.sample_bytes = self.sample_bytes.saturating_add(bytes as u64);
        if self.sample_started_at.elapsed() < THROUGHPUT_SAMPLE_INTERVAL {
            return false;
        }

        let elapsed = self.sample_started_at.elapsed().as_secs_f64().max(0.001);
        let throughput = (self.sample_bytes as f64 / elapsed) as u64;
        let mut next_size = self.current_size;

        if throughput <= VERY_SLOW_THROUGHPUT_BYTES_PER_SEC && self.current_size > MIN_CHUNK_SIZE {
            // On lossy/slow links, drop aggressively to avoid wasting memory and retries.
            // This bypasses the streak requirement — a truly lossy link must shed load now.
            next_size = (self.current_size / 4).max(MIN_CHUNK_SIZE);
            self.slow_streak = 0;
        } else if throughput > FAST_THROUGHPUT_BYTES_PER_SEC && self.current_size < self.max_size {
            // Fast link: grow gently (×1.5 instead of ×2) to avoid an IO spike that
            // would itself trigger the next sample to read as slow.
            next_size = ((self.current_size as f64 * 1.5) as usize)
                .max(self.current_size + 1)
                .min(self.max_size);
            self.slow_streak = 0;
        } else if throughput < SLOW_THROUGHPUT_BYTES_PER_SEC && self.current_size > MIN_CHUNK_SIZE {
            // Hysteresis: only shrink after several consecutive slow samples.
            self.slow_streak = self.slow_streak.saturating_add(1);
            if self.slow_streak >= SLOW_SHRINK_STREAK {
                next_size = ((self.current_size as f64 / 1.5) as usize).max(MIN_CHUNK_SIZE);
                self.slow_streak = 0;
            }
        } else {
            // Healthy band — reset the streak so a later dip must re-accumulate.
            self.slow_streak = 0;
        }

        self.sample_started_at = Instant::now();
        self.sample_bytes = 0;

        if next_size != self.current_size {
            self.current_size = next_size;
            return true;
        }
        false
    }

    pub(crate) fn ensure_buffer_size(&self, buffer: &mut Vec<u8>) {
        if buffer.len() != self.current_size {
            buffer.resize(self.current_size, 0);
        }
    }
}

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub(crate) fn default_settings_snapshot(state: &AppState) -> crate::models::TransferSettings {
    state
        .default_transfer_settings
        .lock()
        .ok()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

pub fn range_state_path(state: &AppState, transfer_id: &str) -> PathBuf {
    state
        .db_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("range-transfer-state")
        .join(format!("{transfer_id}.json"))
}

pub fn save_range_state(path: &Path, manifest: &RangeTransferState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let bytes = serde_json::to_vec(manifest).map_err(|e| e.to_string())?;
    let temp_path = path.with_extension("json.tmp");
    fs::write(&temp_path, bytes).map_err(|e| e.to_string())?;
    fs::rename(&temp_path, path).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn load_range_state(path: &Path) -> Option<RangeTransferState> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<RangeTransferState>(&bytes).ok())
}

pub fn cleanup_range_state(state: &AppState, transfer_id: &str) {
    let _ = fs::remove_file(range_state_path(state, transfer_id));
}

pub(crate) fn transfer_setting_usize(value: Option<i64>, fallback: usize, min: usize, max: usize) -> usize {
    value
        .unwrap_or(fallback as i64)
        .clamp(min as i64, max as i64) as usize
}

pub(crate) fn dynamic_chunk_cap(active_transfer_count: usize) -> usize {
    match active_transfer_count {
        0..=2 => MAX_CHUNK_SIZE,
        3..=6 => 64 * 1024 * 1024,
        7..=16 => 32 * 1024 * 1024,
        _ => 16 * 1024 * 1024,
    }
}

pub(crate) const DEFAULT_SFTP_REQUEST_CHUNK_SIZE: usize = 248 * 1024;
pub(crate) const MAX_SFTP_REQUEST_CHUNK_KIB: usize = 248;

pub(crate) fn request_chunk_size_for_settings(settings: &crate::models::TransferSettings) -> usize {
    transfer_setting_usize(
        settings.sftp_request_kib,
        MAX_SFTP_REQUEST_CHUNK_KIB,
        32,
        MAX_SFTP_REQUEST_CHUNK_KIB,
    ) * 1024
}

pub(crate) fn pipeline_depth_for_settings(settings: &crate::models::TransferSettings) -> usize {
    transfer_setting_usize(settings.pipeline_depth, 256, 1, 512)
}

/// The russh download's request window (`sftp_pipeline.rs`): the pipeline depth held to 64-512.
pub(crate) fn download_window(settings: &crate::models::TransferSettings) -> usize {
    pipeline_depth_for_settings(settings).clamp(64, 512)
}

/// The russh upload's request window (`upload.rs`): the pipeline depth held to 16-64.
pub(crate) fn upload_window(settings: &crate::models::TransferSettings) -> usize {
    pipeline_depth_for_settings(settings).clamp(16, 64)
}

pub(crate) fn large_file_parallel_threshold_bytes(settings: &crate::models::TransferSettings) -> u64 {
    transfer_setting_usize(
        settings.large_file_parallel_threshold_mb,
        16,
        0,
        16 * 1024,
    ) as u64
        * 1024
        * 1024
}

pub(crate) fn large_file_streams_for_settings(settings: &crate::models::TransferSettings) -> usize {
    // 2 streams default: reliably overcomes single-stream WAN window limits without triggering sshd MaxStartups
    transfer_setting_usize(settings.large_file_streams, 2, 1, 8)
}

pub(crate) fn range_segment_size_for_settings(_settings: &crate::models::TransferSettings) -> u64 {
    // Fixed 16 MiB per segment: 50MB -> 3 streams, 100MB -> 6, 300MB -> 18+
    // Smaller than 24MB = more segments = more parallel SFTP connections used
    16 * 1024 * 1024
}

pub fn range_segment_count(total_size: u64, segment_size: u64) -> usize {
    if total_size == 0 || segment_size == 0 {
        return 0;
    }
    total_size.div_ceil(segment_size) as usize
}

pub fn range_segment_bounds(index: usize, segment_size: u64, total_size: u64) -> (u64, u64) {
    let start = segment_size.saturating_mul(index as u64);
    let end = (start + segment_size).min(total_size);
    (start, end)
}

pub fn completed_range_bytes(manifest: &RangeTransferState) -> u64 {
    manifest
        .completed_segments
        .iter()
        .enumerate()
        .filter(|(_, complete)| **complete)
        .map(|(index, _)| {
            let (start, end) = range_segment_bounds(index, manifest.segment_size, manifest.size);
            end.saturating_sub(start)
        })
        .sum()
}

pub(crate) fn all_segments_done(manifest: &RangeTransferState) -> bool {
    manifest.completed_segments.iter().all(|&done| done)
}

pub fn is_session_capacity_error(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("channel init failure")
        || e.contains("channel request denied")
        || e.contains("failed to request sftp subsystem")
        || e.contains("session refused")
        || e.contains("maxsessions")
        || e.contains("maxstartups")
        || e.contains("unable to open channel")
        || e.contains("channel open failure")
        || e.contains("too many open")
}

#[allow(clippy::too_many_arguments)]
pub fn range_state_matches(
    manifest: &RangeTransferState,
    direction: &str,
    transfer_id: &str,
    source_path: &str,
    temp_path: &str,
    final_path: &str,
    total_size: u64,
    segment_size: u64,
    remote_mtime: Option<u64>,
) -> bool {
    let mtime_matches = match (manifest.remote_mtime, remote_mtime) {
        // 0 or none: nobody told a time, so a file of the same size may be another one.
        (Some(saved), Some(current)) => saved == current && current != 0,
        _ => false,
    };
    manifest.version == 1
        && manifest.direction == direction
        && manifest.transfer_id == transfer_id
        && manifest.source_path == source_path
        && manifest.temp_path == temp_path
        && manifest.final_path == final_path
        && manifest.size == total_size
        && manifest.segment_size == segment_size
        && manifest.completed_segments.len() == range_segment_count(total_size, segment_size)
        && mtime_matches
}

#[allow(clippy::too_many_arguments)]
pub fn load_or_init_range_state(
    state: &AppState,
    transfer_id: &str,
    direction: &str,
    source_path: &str,
    temp_path: &str,
    final_path: &str,
    total_size: u64,
    segment_size: u64,
    remote_mtime: Option<u64>,
) -> Result<RangeTransferState, String> {
    let path = range_state_path(state, transfer_id);
    if path.exists() {
        if let Some(mut existing) = load_range_state(&path) {
            if range_state_matches(
                &existing,
                direction,
                transfer_id,
                source_path,
                temp_path,
                final_path,
                total_size,
                segment_size,
                remote_mtime,
            ) {
                if direction == "down" && !fs::metadata(temp_path).is_ok_and(|m| m.len() >= total_size) {
                    existing.completed_segments.fill(false);
                    save_range_state(&path, &existing)?;
                }
                return Ok(existing);
            } else {
                // Remote size/mtime changed or state mismatch: clean up stale state
                let _ = fs::remove_file(&path);
            }
        } else {
            // Corrupt state file (malformed JSON): clean up and restart fresh without crashing
            let _ = fs::remove_file(&path);
        }
    }

    let manifest = RangeTransferState {
        version: 1,
        transfer_id: transfer_id.to_string(),
        direction: direction.to_string(),
        source_path: source_path.to_string(),
        temp_path: temp_path.to_string(),
        final_path: final_path.to_string(),
        size: total_size,
        segment_size,
        completed_segments: vec![false; range_segment_count(total_size, segment_size)],
        updated_at: now_ms(),
        remote_mtime,
    };
    save_range_state(&path, &manifest)?;
    Ok(manifest)
}

pub fn pending_range_segments(manifest: &RangeTransferState) -> Vec<usize> {
    manifest
        .completed_segments
        .iter()
        .enumerate()
        .filter_map(|(index, complete)| (!complete).then_some(index))
        .collect()
}

pub fn range_parallel_stream_count(
    settings: &crate::models::TransferSettings,
    total_size: u64,
    segment_size: u64,
) -> usize {
    if total_size < large_file_parallel_threshold_bytes(settings) {
        return 1;
    }
    let configured_streams = large_file_streams_for_settings(settings);
    let pool_size = transfer_setting_usize(settings.session_pool_size, 64, 1, 128);
    // Hard cap workers at min(setting, 8) as per specification
    let max_streams = configured_streams.min(pool_size).clamp(1, 8);
    let segment_count = range_segment_count(total_size, segment_size).max(1);
    max_streams.min(segment_count)
}

pub(crate) fn set_parallel_stop(
    stop_reason: &Arc<Mutex<Option<ParallelTransferStop>>>,
    stop_flag: &Arc<AtomicBool>,
    reason: ParallelTransferStop,
) {
    stop_flag.store(true, Ordering::SeqCst);
    if let Ok(mut guard) = stop_reason.lock() {
        if guard.is_none() {
            *guard = Some(reason);
        }
    }
}

pub(crate) fn chunk_cap_for_settings(
    settings: &crate::models::TransferSettings,
    active_transfer_count: usize,
) -> usize {
    let request_chunk_size = request_chunk_size_for_settings(settings);
    let pipeline_cap = request_chunk_size
        .saturating_mul(pipeline_depth_for_settings(settings))
        .clamp(MIN_CHUNK_SIZE, MAX_CHUNK_SIZE);
    dynamic_chunk_cap(active_transfer_count).min(pipeline_cap)
}

pub(crate) fn build_chunk_state(
    settings: &crate::models::TransferSettings,
    active_transfer_count: usize,
) -> AdaptiveChunkState {
    let max_size = chunk_cap_for_settings(settings, active_transfer_count);
    let initial_size = request_chunk_size_for_settings(settings).min(max_size);
    AdaptiveChunkState::new(initial_size, max_size)
}

pub(crate) fn active_relay_count(state: &AppState) -> usize {
    app_db::count_active_relays(&state.db_path).unwrap_or(1).max(1)
}

pub(crate) fn relay_chunk_cap(state: &AppState) -> usize {
    let relays = active_relay_count(state);
    let per_relay_budget = RELAY_GLOBAL_BUFFER_CAP / relays;
    per_relay_budget.clamp(MIN_CHUNK_SIZE, RELAY_HARD_CHUNK_CAP)
}

pub(crate) fn build_relay_chunk_state(
    settings: &crate::models::TransferSettings,
    state: &AppState,
) -> AdaptiveChunkState {
    let max_size = relay_chunk_cap(state).min(chunk_cap_for_settings(settings, active_relay_count(state)));
    let initial_size = request_chunk_size_for_settings(settings).min(max_size);
    AdaptiveChunkState::new(initial_size, max_size)
}


pub(crate) use crate::ssh::normalize_remote_path;

pub(crate) fn remote_join(dir: &str, name: &str) -> String {
    let base = normalize_remote_path(dir).trim_end_matches('/').to_string();
    if base.is_empty() {
        return format!("/{name}");
    }
    if base == "/" {
        return format!("/{name}");
    }
    format!("{base}/{name}")
}

pub(crate) fn remote_parent(path: &str) -> Option<String> {
    let normalized = normalize_remote_path(path);
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        return None;
    }
    match trimmed.rfind('/') {
        Some(0) => Some("/".into()),
        Some(index) => Some(trimmed[..index].to_string()),
        None => None,
    }
}

pub(crate) fn remote_basename(path: &str) -> String {
    let normalized = normalize_remote_path(path);
    normalized
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|value| !value.is_empty())
        .unwrap_or("download.bin")
        .to_string()
}

/// Map one remote name to a local file name Windows cannot reinterpret.
/// Rejects separators, drive/stream colons and `.`/`..`; renames reserved device
/// names and trailing dots/spaces (which Windows would alias) with a `_` suffix.
/// Windows only (through `local_name_for_remote`): elsewhere these names are kept, and a FAT/exFAT/NTFS mount that
/// refuses one fails the create with its own OS error (see `download::local_create_error`), never a rename.
pub(crate) fn windows_safe_local_name(name: &str) -> Result<String, String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':']) {
        return Err(format!(
            "Remote name {name:?} cannot be saved on Windows (path separator, drive or stream syntax)."
        ));
    }
    let mut safe = name.to_string();
    let stem = name[..name.find('.').unwrap_or(name.len())].trim_end_matches(' ');
    if is_windows_reserved_stem(stem) {
        safe.insert(stem.len(), '_');
    }
    if safe.ends_with(['.', ' ']) {
        safe.push('_');
    }
    Ok(safe)
}

/// Windows device names, which stay reserved with any extension (`stem` = text before the first dot).
fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && matches!(&upper[3..], "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
}

/// A persisted local download path is trusted only if every component is a plain name
/// that local_name_for_remote leaves unchanged (rows may predate or bypass these checks).
pub(crate) fn check_persisted_local_path(path: &str) -> Result<(), String> {
    use std::path::Component;
    for component in Path::new(path).components() {
        let safe = match component {
            Component::Prefix(_) | Component::RootDir => true,
            Component::CurDir | Component::ParentDir => false,
            Component::Normal(part) => {
                let part = part.to_string_lossy();
                local_name_for_remote(&part).is_ok_and(|checked| checked == part)
            }
        };
        if !safe {
            return Err(format!("Stored local path {path:?} is not a safe download destination."));
        }
    }
    Ok(())
}

/// Rename `name` (" (n)" style) until no sibling already in `taken` matches it ignoring case.
// shortcut: Unicode lowercase approximates NTFS case folding; an over-match only adds a rename.
pub(crate) fn dedupe_case_insensitive(name: String, taken: &mut std::collections::HashSet<String>) -> String {
    let mut candidate = name.clone();
    let mut attempt = 1;
    while !taken.insert(candidate.to_lowercase()) {
        candidate = conflict_renamed_name(&name, attempt);
        attempt += 1;
    }
    candidate
}

/// Remote name → local file name. Traversal is rejected everywhere; the Windows
/// rules (separators, drive/stream colons, reserved names) apply only on Windows.
/// A byte that is no UTF-8 is read as Latin-1, the most common old encoding of server names.
pub fn local_name_for_remote(name: &str) -> Result<String, String> {
    let name: String = name
        .chars()
        .map(|c| match crate::sftp_pipeline::raw_byte(c) {
            Some(byte @ 0xA0..) => char::from(byte),
            Some(_) => '_',
            None => c,
        })
        .collect();
    let name = name.as_str();
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err(format!("Remote name {name:?} is not a safe local file name."));
    }
    if cfg!(windows) {
        windows_safe_local_name(name)
    } else {
        Ok(name.to_string())
    }
}

/// Sibling dedupe for a case-insensitive file system (Windows only).
pub(crate) fn local_sibling_name(name: String, taken: &mut std::collections::HashSet<String>) -> String {
    if cfg!(windows) {
        dedupe_case_insensitive(name, taken)
    } else {
        name
    }
}

/// `/`-separated remote-relative path → local relative path, every component checked.
pub(crate) fn local_relative_path_for_remote(rel: &str) -> Result<PathBuf, String> {
    rel.split('/')
        .filter(|part| !part.is_empty())
        .map(local_name_for_remote)
        .collect()
}

pub(crate) fn remote_depth(path: &str) -> usize {
    normalize_remote_path(path)
        .split('/')
        .filter(|segment| !segment.is_empty())
        .count()
}

pub(crate) fn scheduler_lane_for_transfer(
    direction: &str,
    batch_kind: Option<&str>,
    total_size: u64,
    settings: &crate::models::TransferSettings,
) -> &'static str {
    if matches!(
        batch_kind,
        Some("folder_upload_tar") | Some("folder_download_tar")
    ) {
        return "metadata_batch";
    }
    if matches!(direction, "remote_copy" | "remote_relay") {
        return if total_size >= large_file_parallel_threshold_bytes(settings) {
            "large_file"
        } else {
            "small_file"
        };
    }
    if total_size >= large_file_parallel_threshold_bytes(settings) {
        "large_file"
    } else {
        "small_file"
    }
}

pub(crate) fn set_transfer_telemetry(
    item: &mut TransferListItem,
    transport_mode: impl Into<String>,
    stream_count: usize,
    block_size: usize,
    scheduler_lane: impl Into<String>,
) {
    item.transport_mode = Some(transport_mode.into());
    item.stream_count = Some(stream_count.max(1) as i64);
    item.block_size = Some(block_size.max(1) as i64);
    item.scheduler_lane = Some(scheduler_lane.into());
}

pub(crate) fn profile_record(state: &AppState, profile_id: &str) -> Option<crate::models::ProfileRecord> {
    app_db::get_profile(&state.db_path, profile_id).ok().flatten()
}

pub(crate) fn profile_allows_remote_exec(state: &AppState, profile_id: &str) -> bool {
    crate::ssh::get_profile_allows_exec(state, profile_id)
}

pub(crate) fn tar_fast_path_eligible(file_count: u64, total_bytes: u64, max_depth: usize) -> bool {
    file_count > TAR_FAST_PATH_FILE_THRESHOLD
        || (total_bytes > TAR_FAST_PATH_BYTES_THRESHOLD && max_depth > 3)
}

pub(crate) fn split_name_and_extension(name: &str) -> (String, String) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return ("item".into(), "".into());
    }
    if let Some(index) = trimmed.rfind('.') {
        if index > 0 && index < trimmed.len() - 1 {
            return (trimmed[..index].to_string(), trimmed[index..].to_string());
        }
    }
    (trimmed.to_string(), "".into())
}

pub(crate) fn conflict_renamed_name(original_name: &str, attempt: usize) -> String {
    let (base, ext) = split_name_and_extension(original_name);
    format!("{base} ({attempt}){ext}")
}

pub(crate) fn resolve_available_local_path(base_path: &str) -> String {
    if !Path::new(base_path).exists() {
        return base_path.to_string();
    }
    let parent = Path::new(base_path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let original_name = Path::new(base_path)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("download.bin");
    for attempt in 1..10_000 {
        let candidate_name = conflict_renamed_name(original_name, attempt);
        let candidate = parent.join(candidate_name);
        if !candidate.exists() {
            return candidate.to_string_lossy().to_string();
        }
    }
    format!("{base_path}.{}", Uuid::new_v4())
}

/// As `russh_remote_exists`: links count, and a refused question is an error.
pub(crate) fn remote_path_exists(sftp: &ssh2::Sftp, path: &str) -> Result<bool, String> {
    match sftp.lstat(Path::new(path)) {
        Ok(_) => Ok(true),
        Err(err) if err.code() == ssh2::ErrorCode::SFTP(crate::sftp_pipeline::SSH_FX_NO_SUCH_FILE as i32) => Ok(false),
        Err(err) => Err(format!("The server does not say whether {path} is there: {err}")),
    }
}

/// A name nobody could ask about is given back too: the upload asks again before it takes the name, and says so.
pub(crate) fn resolve_available_remote_path(sftp: &ssh2::Sftp, base_path: &str) -> String {
    if remote_path_exists(sftp, base_path) != Ok(true) {
        return base_path.to_string();
    }
    let normalized = normalize_remote_path(base_path);
    let parent = remote_parent(&normalized).unwrap_or_else(|| "/".into());
    let name = remote_basename(&normalized);
    for attempt in 1..10_000 {
        let candidate_name = conflict_renamed_name(&name, attempt);
        let candidate_path = remote_join(&parent, &candidate_name);
        if remote_path_exists(sftp, &candidate_path) != Ok(true) {
            return candidate_path;
        }
    }
    remote_join(&parent, &format!("{}-{}", name, Uuid::new_v4()))
}

pub(crate) async fn russh_resolve_available_remote_path(
    stream: &mut crate::russh_client::RusshSftpStream,
    base_path: &str,
) -> Result<String, String> {
    if !crate::russh_client::russh_remote_exists(stream, base_path).await? {
        return Ok(base_path.to_string());
    }
    let normalized = normalize_remote_path(base_path);
    let parent = remote_parent(&normalized).unwrap_or_else(|| "/".into());
    let name = remote_basename(&normalized);
    for attempt in 1..10_000 {
        let candidate_name = conflict_renamed_name(&name, attempt);
        let candidate_path = remote_join(&parent, &candidate_name);
        if !crate::russh_client::russh_remote_exists(stream, &candidate_path).await? {
            return Ok(candidate_path);
        }
    }
    Ok(remote_join(&parent, &format!("{}-{}", name, Uuid::new_v4())))
}

pub(crate) fn transfer_settings_for_profile(state: &AppState, profile_id: &str) -> crate::models::TransferSettings {
    let defaults = default_settings_snapshot(state);
    let profile_settings = app_db::get_profile(&state.db_path, profile_id)
        .ok()
        .flatten()
        .map(|profile| profile.transfer_settings)
        .unwrap_or_default();

    crate::models::TransferSettings {
        max_parallel_files: profile_settings.max_parallel_files.or(defaults.max_parallel_files),
        max_parallel_downloads: profile_settings.max_parallel_downloads.or(defaults.max_parallel_downloads),
        max_parallel_uploads: profile_settings.max_parallel_uploads.or(defaults.max_parallel_uploads),
        session_pool_size: profile_settings.session_pool_size.or(defaults.session_pool_size),
        max_connections_per_server: profile_settings.max_connections_per_server.or(defaults.max_connections_per_server),
        keepalive_interval_secs: profile_settings.keepalive_interval_secs.or(defaults.keepalive_interval_secs),
        connect_timeout_secs: profile_settings.connect_timeout_secs.or(defaults.connect_timeout_secs),
        status_timeout_secs: profile_settings.status_timeout_secs.or(defaults.status_timeout_secs),
        sftp_request_kib: profile_settings.sftp_request_kib.or(defaults.sftp_request_kib),
        pipeline_depth: profile_settings.pipeline_depth.or(defaults.pipeline_depth),
        large_file_parallel_threshold_mb: profile_settings
            .large_file_parallel_threshold_mb
            .or(defaults.large_file_parallel_threshold_mb),
        large_file_streams: profile_settings.large_file_streams.or(defaults.large_file_streams),
        tcp_buffer_size_kb: profile_settings.tcp_buffer_size_kb.or(defaults.tcp_buffer_size_kb),
        retry_cap: profile_settings.retry_cap.or(defaults.retry_cap),
        retry_backoff_ms: profile_settings.retry_backoff_ms.or(defaults.retry_backoff_ms),
        max_retry_delay_secs: profile_settings.max_retry_delay_secs.or(defaults.max_retry_delay_secs),
        resume_on_restart: profile_settings.resume_on_restart.or(defaults.resume_on_restart),
        upload_bandwidth_limit_kbps: profile_settings
            .upload_bandwidth_limit_kbps
            .or(defaults.upload_bandwidth_limit_kbps),
        download_bandwidth_limit_kbps: profile_settings
            .download_bandwidth_limit_kbps
            .or(defaults.download_bandwidth_limit_kbps),
        alt_rate_limits_enabled: profile_settings.alt_rate_limits_enabled.or(defaults.alt_rate_limits_enabled),
        alt_upload_bandwidth_limit_kbps: profile_settings.alt_upload_bandwidth_limit_kbps.or(defaults.alt_upload_bandwidth_limit_kbps),
        alt_download_bandwidth_limit_kbps: profile_settings.alt_download_bandwidth_limit_kbps.or(defaults.alt_download_bandwidth_limit_kbps),
        alt_rate_schedule_from: profile_settings.alt_rate_schedule_from.or(defaults.alt_rate_schedule_from),
        alt_rate_schedule_to: profile_settings.alt_rate_schedule_to.or(defaults.alt_rate_schedule_to),
        alt_rate_schedule_days: profile_settings.alt_rate_schedule_days.or(defaults.alt_rate_schedule_days),
        default_download_dir: profile_settings.default_download_dir.or(defaults.default_download_dir),
        preserve_temp_files_on_failure: profile_settings
            .preserve_temp_files_on_failure
            .or(defaults.preserve_temp_files_on_failure),
        show_hidden_files: profile_settings.show_hidden_files.or(defaults.show_hidden_files),
        upload_conflict_policy: profile_settings.upload_conflict_policy.or(defaults.upload_conflict_policy),
        download_conflict_policy: profile_settings.download_conflict_policy.or(defaults.download_conflict_policy),
        case_sensitive_collision_check: profile_settings.case_sensitive_collision_check.or(defaults.case_sensitive_collision_check),
        sanitize_windows_filenames: profile_settings.sanitize_windows_filenames.or(defaults.sanitize_windows_filenames),
        exclude_file_masks: profile_settings.exclude_file_masks.or(defaults.exclude_file_masks),
        include_file_masks: profile_settings.include_file_masks.or(defaults.include_file_masks),
        skip_zero_byte_files: profile_settings.skip_zero_byte_files.or(defaults.skip_zero_byte_files),
        mask_match_case_sensitive: profile_settings.mask_match_case_sensitive.or(defaults.mask_match_case_sensitive),
        preserve_timestamps: profile_settings.preserve_timestamps.or(defaults.preserve_timestamps),
        preserve_permissions: profile_settings.preserve_permissions.or(defaults.preserve_permissions),
        preserve_owner_group: profile_settings.preserve_owner_group.or(defaults.preserve_owner_group),
        calculate_directory_sizes_before_transfer: profile_settings.calculate_directory_sizes_before_transfer.or(defaults.calculate_directory_sizes_before_transfer),
        integrity_verify_sha256: profile_settings.integrity_verify_sha256.or(defaults.integrity_verify_sha256),
        quick_verify_size_mtime_first: profile_settings.quick_verify_size_mtime_first.or(defaults.quick_verify_size_mtime_first),
        fail_fast_on_hash_mismatch: profile_settings.fail_fast_on_hash_mismatch.or(defaults.fail_fast_on_hash_mismatch),
        auto_clear_completed: profile_settings.auto_clear_completed.or(defaults.auto_clear_completed),
        tcp_keepalive_time_secs: profile_settings.tcp_keepalive_time_secs.or(defaults.tcp_keepalive_time_secs),
        rate_limit_lan_peers: profile_settings.rate_limit_lan_peers.or(defaults.rate_limit_lan_peers),
        sftp_posix_rename_enabled: profile_settings.sftp_posix_rename_enabled.or(defaults.sftp_posix_rename_enabled),
        sftp_fsync_before_close: profile_settings.sftp_fsync_before_close.or(defaults.sftp_fsync_before_close),
        temp_download_directory: profile_settings.temp_download_directory.or(defaults.temp_download_directory),
        temp_download_file_extension: profile_settings.temp_download_file_extension.or(defaults.temp_download_file_extension),
        text_transfer_mode_newline: profile_settings.text_transfer_mode_newline.or(defaults.text_transfer_mode_newline),
        text_transfer_encoding: profile_settings.text_transfer_encoding.or(defaults.text_transfer_encoding),
        text_transfer_extensions: profile_settings.text_transfer_extensions.or(defaults.text_transfer_extensions),
        pause_on_metered_network: profile_settings.pause_on_metered_network.or(defaults.pause_on_metered_network),
        pause_on_battery_power: profile_settings.pause_on_battery_power.or(defaults.pause_on_battery_power),
        pause_on_cpu_threshold: profile_settings.pause_on_cpu_threshold.or(defaults.pause_on_cpu_threshold),
        sync_mode_policy: profile_settings.sync_mode_policy.or(defaults.sync_mode_policy),
        sync_delete_extraneous_files: profile_settings.sync_delete_extraneous_files.or(defaults.sync_delete_extraneous_files),
        sync_comparison_criteria: profile_settings.sync_comparison_criteria.or(defaults.sync_comparison_criteria),
        sync_preserve_symlinks: profile_settings.sync_preserve_symlinks.or(defaults.sync_preserve_symlinks),
        enable_experimental_multistream: profile_settings
            .enable_experimental_multistream
            .or(defaults.enable_experimental_multistream),
        sent_keys: None,
    }
}

#[cfg(test)]
mod windows_local_name_tests {
    use super::{dedupe_case_insensitive, local_name_for_remote, local_relative_path_for_remote, windows_safe_local_name};
    use std::collections::HashSet;

    #[test]
    fn rejects_traversal_on_every_platform() {
        for name in ["..", ".", "", "a/b", "../x", "a\0b"] {
            assert!(local_name_for_remote(name).is_err(), "expected rejection for {name:?}");
        }
        assert!(local_relative_path_for_remote("dir/../../x").is_err());
        assert_eq!(local_name_for_remote("file.txt").unwrap(), "file.txt");
        assert!(local_relative_path_for_remote("dir/sub/file.txt").is_ok());
    }

    #[test]
    fn rejects_traversal_drive_and_ads() {
        for name in [r"..\..\x.exe", r"C:\x", "a:b", "C:", "a/b", "..", ".", ""] {
            assert!(windows_safe_local_name(name).is_err(), "expected rejection for {name:?}");
        }
    }

    #[test]
    fn renames_reserved_device_names() {
        assert_eq!(windows_safe_local_name("CON").unwrap(), "CON_");
        assert_eq!(windows_safe_local_name("nul").unwrap(), "nul_");
        assert_eq!(windows_safe_local_name("COM1").unwrap(), "COM1_");
        assert_eq!(windows_safe_local_name("con.txt").unwrap(), "con_.txt");
        assert_eq!(windows_safe_local_name("NUL.tar.gz").unwrap(), "NUL_.tar.gz");
    }

    #[test]
    fn renames_complete_reserved_set() {
        let cases = [
            ("PRN", "PRN_"), ("AUX", "AUX_"), ("COM9", "COM9_"), ("LPT1", "LPT1_"), ("LPT9.log", "LPT9_.log"),
            ("COM¹", "COM¹_"), ("com².txt", "com²_.txt"), ("LPT³", "LPT³_"), ("lpt¹.log", "lpt¹_.log"),
            ("CONIN$", "CONIN$_"), ("conout$.txt", "conout$_.txt"),
            ("CON.", "CON_._"), ("CON ", "CON_ _"), ("NUL .txt", "NUL_ .txt"), ("aux.tar.gz.", "aux_.tar.gz._"),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|(name, expected)| {
                let got = windows_safe_local_name(name);
                (got.as_deref() != Ok(*expected)).then(|| format!("{name:?} -> {got:?}, expected {expected:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "reserved names not renamed:\n{}", wrong.join("\n"));
    }

    #[test]
    fn persisted_path_check_accepts_normal_destinations() {
        let dl = std::env::temp_dir().join("dl");
        for path in [dl.join("report (1).pdf"), dl.join("report.pdf.firesend-part-0b9c"), dl.join("sub").join("CON_")] {
            assert!(super::check_persisted_local_path(&path.to_string_lossy()).is_ok(), "{path:?}");
        }
        assert!(super::check_persisted_local_path(&dl.join("..").join("x").to_string_lossy()).is_err());
    }

    #[test]
    fn renames_trailing_dot_and_space() {
        assert_eq!(windows_safe_local_name("report.").unwrap(), "report._");
        assert_eq!(windows_safe_local_name("report ").unwrap(), "report _");
        assert_eq!(windows_safe_local_name("...").unwrap(), "..._");
    }

    #[test]
    fn leaves_normal_names_unchanged() {
        for name in ["file.txt", "archive.tar.gz", ".bashrc", "My Photo (1).JPG", "日本語.txt", "CONFIG", "console.log", "COM10"] {
            assert_eq!(windows_safe_local_name(name).unwrap(), name);
        }
    }

    /// Off Windows only traversal, `/` and NUL are refused; Windows-only syntax stays as it is (no silent rename).
    #[cfg(not(windows))]
    #[test]
    fn local_names_keep_windows_syntax_off_windows() {
        for name in [r"a\b", "a:b", "C:", "CON", "nul.txt", "COM1", "LPT¹.log", "report.", "report ", "...", "x:stream"] {
            assert_eq!(local_name_for_remote(name).unwrap(), name, "{name:?} must be kept as is");
        }
        assert_eq!(
            local_relative_path_for_remote(r"dir\x/CON").unwrap(),
            std::path::PathBuf::from(r"dir\x").join("CON")
        );
        for name in ["", ".", "..", "a/b", "a\0b"] {
            assert!(local_name_for_remote(name).is_err(), "expected rejection for {name:?}");
        }
        assert!(super::check_persisted_local_path("/home/u/dl/CON.").is_ok());
        assert!(super::check_persisted_local_path("/home/u/dl/../x").is_err());
    }

    /// On Windows `local_name_for_remote` applies `windows_safe_local_name` unchanged.
    #[cfg(windows)]
    #[test]
    fn local_names_follow_windows_rules_on_windows() {
        for name in [r"a\b", "a:b", "C:", "x:stream", "a\0b"] {
            assert!(local_name_for_remote(name).is_err(), "expected rejection for {name:?}");
        }
        for (name, expected) in [("CON", "CON_"), ("nul.txt", "nul_.txt"), ("report.", "report._"), ("report ", "report _")] {
            assert_eq!(local_name_for_remote(name).unwrap(), expected);
        }
        assert!(super::check_persisted_local_path(r"C:\dl\CON").is_err(), "a stored reserved name is not trusted");
        assert!(super::check_persisted_local_path(r"C:\dl\CON_").is_ok());
    }

    #[test]
    fn renames_case_colliding_siblings() {
        let mut taken = HashSet::new();
        assert_eq!(dedupe_case_insensitive("Readme.md".into(), &mut taken), "Readme.md");
        assert_eq!(dedupe_case_insensitive("README.md".into(), &mut taken), "README (1).md");
        assert_eq!(dedupe_case_insensitive("readme.MD".into(), &mut taken), "readme (2).MD");
        assert_eq!(dedupe_case_insensitive("other.md".into(), &mut taken), "other.md");
    }
}

/// Visible transfer settings reach the engine's sizing functions (settings registry `proof`).
#[cfg(test)]
mod settings_effect_tests {
    use super::*;
    use crate::models::TransferSettings;

    fn depth(value: Option<i64>) -> TransferSettings {
        TransferSettings { pipeline_depth: value, ..TransferSettings::default() }
    }

    #[test]
    fn pipeline_depth_sets_the_download_and_upload_windows_within_their_clamps() {
        // (setting, russh download window 64-512, russh upload window 16-64)
        for (value, download, upload) in [
            (None, 256, 64),
            (Some(1), 64, 16),
            (Some(16), 64, 16),
            (Some(32), 64, 32),
            (Some(48), 64, 48),
            (Some(128), 128, 64),
            (Some(4096), 512, 64),
        ] {
            assert_eq!(download_window(&depth(value)), download, "download window for {value:?}");
            assert_eq!(upload_window(&depth(value)), upload, "upload window for {value:?}");
        }
    }

    #[test]
    fn sftp_request_kib_sets_the_request_size_within_32_to_248_kib() {
        for (value, kib) in [(Some(64), 64), (Some(4096), 248), (None, 248), (Some(16), 32)] {
            let settings = TransferSettings { sftp_request_kib: value, ..TransferSettings::default() };
            assert_eq!(request_chunk_size_for_settings(&settings), kib * 1024, "sftp_request_kib {value:?}");
        }
    }

    #[test]
    fn large_file_threshold_streams_and_pool_size_set_the_parallel_stream_count() {
        const MIB: u64 = 1024 * 1024;
        let settings = |threshold_mb: i64, streams: i64, pool: i64| TransferSettings {
            large_file_parallel_threshold_mb: Some(threshold_mb),
            large_file_streams: Some(streams),
            session_pool_size: Some(pool),
            ..TransferSettings::default()
        };
        // 1 GiB in 16 MiB segments: 64 segments, so the segment count never caps these cases.
        let (size, segment) = (1024 * MIB, 16 * MIB);
        assert_eq!(range_parallel_stream_count(&settings(2048, 3, 32), size, segment), 1, "below the threshold");
        assert_eq!(range_parallel_stream_count(&settings(8, 3, 32), size, segment), 3, "streams 3");
        assert_eq!(range_parallel_stream_count(&settings(8, 6, 2), size, segment), 2, "streams 6, pool 2");
        assert_eq!(range_parallel_stream_count(&settings(8, 16, 32), size, segment), 8, "streams above 8");
    }
}
