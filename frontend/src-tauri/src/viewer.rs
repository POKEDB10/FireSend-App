use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
};

use uuid::Uuid;

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use tauri::State;
use std::sync::Arc;

use crate::{
    sftp_pipeline::{
        run_russh_pipelined_stream_download, sftp_close_remote_handle_async, sftp_open_remote_file_async,
        AsyncDiskWriter, FileDiskWriter, PipelinedDownloadOptions, SSH_FXF_READ,
    },
    models::{
        ApiResponse, ViewerCleanupTempRequest, ViewerMaterializeTempPayload,
        ViewerMaterializeTempRequest, ViewerOpenPayload, ViewerOpenRequest, ViewerReadRangePayload,
        ViewerReadRangeRequest, ViewerSaveRequest,
    },
    state::AppState,
};

const LARGE_FILE_THRESHOLD: u64 = 100 * 1024 * 1024;
const MAX_RANGE_READ: u64 = 32 * 1024 * 1024;
static VIEWER_CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

use crate::remote::app as other;
use crate::ssh::active_profile_id;

/// The server a job of several steps works with, `id|user@host:port`: asked once, so a switch of the active server or a
/// change of the saved connection cannot send its later steps somewhere else.
pub(crate) fn pinned_profile(state: &AppState, requested: Option<&str>, again: &str) -> Result<String, String> {
    let id = remote_profile(state, requested, again)?;
    let pools = state.session_pools.lock().map_err(|_| "Session pool state unavailable".to_string())?;
    let server = pools.get(&id).map(|pool| format!("|{}", server_name(&pool.profile)));
    drop(pools);
    Ok(id + &server.unwrap_or_default())
}

/// Where a connection leads; `localhost` behind two jump hosts is two servers.
pub(crate) fn server_name(profile: &crate::models::ProfileRecord) -> String {
    let via = profile.proxy_jump.as_deref().map(str::trim).filter(|jump| !jump.is_empty()).map(|jump| format!(" via {jump}"));
    format!("{}@{}:{}{}", profile.username, profile.host, profile.port, via.unwrap_or_default())
}

/// The server a viewer call goes to. `requested` is the tab's `profileId`: exactly that server, and only while it is
/// connected (its pool is up); never another one. With `|` and its `server_name` behind the id also only while the connection
/// leads there: a saved connection can be changed while its files are open. None: the active connection.
pub(crate) fn remote_profile(state: &AppState, requested: Option<&str>, again: &str) -> Result<String, String> {
    let Some(requested) = requested else { return active_profile_id(state) };
    let (id, server) = requested.split_once('|').map_or((requested, None), |(id, server)| (id, Some(server)));
    let connected = state
        .session_pools
        .lock()
        .map_err(|_| "Session pool state unavailable".to_string())?
        .get(id)
        .filter(|pool| !pool.shutdown.load(std::sync::atomic::Ordering::SeqCst))
        .map(|pool| server_name(&pool.profile))
        .or_else(|| other::connected_address(id));
    if let Some(now) = connected {
        return match server {
            Some(server) if server != now => Err(format!(
                "This file is from {server}, but the connection now leads to {now}. Open the file again from the server's list."
            )),
            _ => Ok(id.to_string()),
        };
    }
    let name = crate::app_db::get_profile(&state.db_path, id)
        .ok()
        .flatten()
        .map(|profile| profile.name)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "This server".into());
    Err(format!("{name} is not connected; reconnect and {again} again."))
}

pub fn init_viewer_cache_dir(path: PathBuf) {
    let _ = VIEWER_CACHE_DIR.set(path);
}

fn temp_root() -> PathBuf {
    VIEWER_CACHE_DIR.get().cloned().unwrap_or_else(|| {
        dirs::data_local_dir()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
            .join("FireSendDesktop")
            .join("viewer_cache")
    })
}

pub(crate) fn ensure_temp_root() -> Result<PathBuf, String> {
    let root = temp_root();
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    Ok(root)
}

/// Lets the `asset:` protocol serve the files directly inside the viewer temp root and nothing else: the config scope
/// is empty, so every other path, a subfolder of the root and (on unix) a dot file get 403.
pub fn allow_temp_root_for_assets<R: tauri::Runtime, M: tauri::Manager<R>>(manager: &M) -> Result<(), String> {
    allow_dir_for_assets(manager, &ensure_temp_root()?)
}

fn allow_dir_for_assets<R: tauri::Runtime, M: tauri::Manager<R>>(manager: &M, root: &Path) -> Result<(), String> {
    manager
        .asset_protocol_scope()
        .allow_directory(root, false)
        .map_err(|e| format!("Viewer temp folder not allowed for the asset protocol: {e}"))
}

fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("file")
        .to_string()
}

/// The last part of `path` as a name that is safe for a local file.
pub(crate) fn safe_local_name(path: &str) -> String {
    crate::transfer::types::local_name_for_remote(&file_name(path)).unwrap_or_else(|_| "file".into())
}

fn temp_target_name(temp_id: &str, path: &str) -> String {
    format!("{temp_id}-{}", safe_local_name(path))
}

fn archive_kind(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".jar")
        || lower.ends_with(".tar")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".tbz2")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".txz")
        || lower.ends_with(".tar.zst")
        || lower.ends_with(".tzst")
        || lower.ends_with(".7z")
        || lower.ends_with(".rar")
        || lower.ends_with(".gz")
        || lower.ends_with(".bz2")
        || lower.ends_with(".xz")
}

fn looks_text(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    if bytes.contains(&0) {
        return false;
    }
    std::str::from_utf8(bytes).is_ok()
        || bytes
            .iter()
            .filter(|byte| byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r' | b'\t' | 0x0c))
            .count()
            < bytes.len().saturating_div(20).max(4)
}

fn detect_mime(path: &str, sample: &[u8]) -> String {
    if let Some(kind) = infer::get(sample) {
        return kind.mime_type().to_string();
    }
    mime_guess::from_path(path)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_string()
}

fn classify_viewer(path: &str, mime: &str, sample: &[u8]) -> (String, bool) {
    let ext = extension(path);
    if archive_kind(path) {
        return ("archive".into(), true);
    }
    if matches!(ext.as_str(), "md" | "markdown") {
        return ("markdown".into(), false);
    }
    if matches!(ext.as_str(), "html" | "htm") {
        return ("html".into(), false);
    }
    // mime_guess maps ts/mts to MPEG transport stream video; TypeScript source is text (a real stream is binary).
    if matches!(ext.as_str(), "ts" | "mts" | "cts" | "tsx") && looks_text(sample) {
        return ("text".into(), false);
    }
    if ext == "pdf" || mime == "application/pdf" {
        return ("pdf".into(), true);
    }
    if mime.starts_with("image/") {
        return ("image".into(), true);
    }
    if mime.starts_with("video/") {
        return ("video".into(), true);
    }
    if mime.starts_with("audio/") {
        return ("audio".into(), true);
    }
    if ext == "docx" || ext == "doc" || mime.contains("wordprocessingml") {
        return ("docx".into(), true);
    }
    if matches!(ext.as_str(), "xlsx" | "xls" | "csv") || mime.contains("spreadsheetml") {
        return ("spreadsheet".into(), ext != "csv");
    }
    if ext == "pptx" || ext == "ppt" || mime.contains("presentationml") {
        return ("pptx".into(), true);
    }
    if matches!(ext.as_str(), "odt" | "ods" | "odp") {
        return ("office-open".into(), true);
    }
    if mime.starts_with("text/") || looks_text(sample) {
        return ("text".into(), false);
    }
    ("hex".into(), true)
}

pub(crate) fn unix_secs(time: std::io::Result<std::time::SystemTime>) -> Option<u64> {
    time.ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|since| since.as_secs())
}

/// Size, modification time (Unix seconds) and the first 8 KiB.
type Sample = (u64, Option<u64>, Vec<u8>);

fn read_local_sample(path: &Path) -> Result<Sample, String> {
    let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(format!("{}: {}", path.display(), crate::ssh::SPECIAL_FILE));
    }
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut sample = vec![0u8; 8192.min(metadata.len() as usize)];
    let read = file.read(&mut sample).map_err(|e| e.to_string())?;
    sample.truncate(read);
    Ok((metadata.len(), unix_secs(metadata.modified()), sample))
}

/// Opening a pipe waits for its other end, a device never ends, and saving would put a normal file in its place.
fn refuse_special_file(path: &str, stat: &crate::models::RemoteStat) -> Result<(), String> {
    if stat.entry_type == "s" {
        return Err(format!("{path}: {}", crate::ssh::SPECIAL_FILE));
    }
    Ok(())
}

fn read_remote_sample(state: &AppState, path: &str, profile: Option<&str>) -> Result<Sample, String> {
    let profile_id = remote_profile(state, profile, "try")?;
    if let Some(remote) = other::connected(&state.db_path, &profile_id) {
        return other::read_part(&*remote?, path, 0, 8192).map_err(|e| e.to_string());
    }
    let path_owned = path.to_string();
    crate::russh_client::with_russh_transfer_sftp_sync(state, &profile_id, move |mut stream| async move {
        let stat = crate::russh_client::russh_remote_file_stat(&mut stream, &path_owned).await?;
        refuse_special_file(&path_owned, &stat)?;
        let size = stat.size;
        let mtime = u64::try_from(stat.mtime).ok();
        let mut req_id = crate::russh_client::next_req_id();
        let handle = crate::sftp_pipeline::sftp_open_remote_file_async(
            &mut stream,
            req_id,
            &path_owned,
            crate::sftp_pipeline::SSH_FXF_READ,
        ).await?;

        let sample_len = (8192u64).min(size) as u32;
        req_id = req_id.wrapping_add(1);
        let sample = if sample_len > 0 {
            crate::sftp_pipeline::sftp_read_remote_chunk_async(
                &mut stream,
                req_id,
                &handle,
                0,
                sample_len,
            ).await
        } else {
            Ok(Vec::new())
        };

        req_id = req_id.wrapping_add(1);
        let closed = crate::sftp_pipeline::sftp_close_remote_handle_async(&mut stream, req_id, &handle).await;
        // With its file still open the channel must not go to somebody else.
        if sample.is_err() || closed.is_err() {
            stream.discard();
        }
        Ok((size, mtime, sample?))
    })
}

pub fn open(state: &AppState, request: ViewerOpenRequest) -> ApiResponse<ViewerOpenPayload> {
    let result = match request.source.as_str() {
        "local" => read_local_sample(Path::new(&request.path)),
        "remote" => read_remote_sample(state, &request.path, request.profile_id.as_deref()),
        _ => Err("Viewer source must be remote or local.".into()),
    };
    match result {
        Ok((size, mtime, sample)) => {
            let mime = detect_mime(&request.path, &sample);
            let (viewer_kind, binary) = classify_viewer(&request.path, &mime, &sample);
            ApiResponse::ok(ViewerOpenPayload {
                source: request.source,
                path: request.path.clone(),
                name: file_name(&request.path),
                extension: extension(&request.path),
                mime,
                viewer_kind,
                size,
                mtime,
                large: size > LARGE_FILE_THRESHOLD,
                binary,
                content: (!binary && sample.len() as u64 == size).then_some(sample),
            })
        }
        Err(err) => ApiResponse::err(err),
    }
}

fn read_local_range(path: &Path, offset: u64, length: u64) -> Result<ViewerReadRangePayload, String> {
    let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    let bytes = read_up_to(file, length.min(MAX_RANGE_READ)).map_err(|e| e.to_string())?;
    Ok(ViewerReadRangePayload {
        path: path.to_string_lossy().to_string(),
        offset,
        total_size: metadata.len(),
        eof: offset.saturating_add(bytes.len() as u64) >= metadata.len(),
        bytes,
    })
}

/// Reads until `length` bytes or EOF: one `read` may return fewer bytes than asked.
fn read_up_to(reader: impl Read, length: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(length).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Download engine defaults (64 KiB READs, 128 in flight); the viewer has no transfer settings or rate limit.
fn viewer_pipeline_options() -> PipelinedDownloadOptions {
    PipelinedDownloadOptions {
        chunk_size: 64 * 1024,
        min_window: 128,
        max_window: 128,
        max_buffered_chunks: 2048,
        compute_hash: false,
        ..Default::default()
    }
}

/// Opens `path`, reads `[offset, end)` with pipelined READs on that one handle (a short reply is re-requested from
/// where it stopped) into `writer`, in offset order, and closes the handle. Fewer bytes only when the server reports EOF.
async fn pipelined_remote_read<S, W>(stream: &mut S, path: &str, offset: u64, end: u64, writer: W) -> Result<u64, String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    W: AsyncDiskWriter + Send + 'static,
{
    let handle = sftp_open_remote_file_async(stream, crate::russh_client::next_req_id(), path, SSH_FXF_READ).await?;
    let read = read_handle(stream, &handle, offset, end, writer).await?;
    let _ = sftp_close_remote_handle_async(stream, crate::russh_client::next_req_id(), &handle).await;
    Ok(read)
}

async fn read_handle<S, W>(stream: &mut S, handle: &[u8], offset: u64, end: u64, writer: W) -> Result<u64, String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    W: AsyncDiskWriter + Send + 'static,
{
    let read = run_russh_pipelined_stream_download(
        stream,
        handle,
        offset,
        end,
        writer,
        viewer_pipeline_options(),
        None,
        Arc::new(|| false),
        None,
    )
    .await?;
    Ok(read.total_bytes_committed)
}

/// Collects the engine's in-order chunks in memory.
struct VecWriter {
    next: u64,
    buf: Arc<std::sync::Mutex<Vec<u8>>>,
}

#[async_trait::async_trait]
impl AsyncDiskWriter for VecWriter {
    async fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<(), String> {
        if offset != self.next {
            return Err(format!("Viewer read out of order at offset {offset}"));
        }
        self.buf.lock().map_err(|_| "Viewer read buffer unavailable".to_string())?.extend_from_slice(data);
        self.next += data.len() as u64;
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), String> {
        Ok(())
    }

    async fn sync_all(&mut self) -> Result<(), String> {
        Ok(())
    }
}

pub(crate) async fn read_handle_bytes<S>(stream: &mut S, handle: &[u8], offset: u64, length: u64) -> Result<Vec<u8>, String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    let buf = Arc::new(std::sync::Mutex::new(Vec::with_capacity(length as usize)));
    let writer = VecWriter { next: offset, buf: Arc::clone(&buf) };
    read_handle(stream, handle, offset, offset.saturating_add(length), writer).await?;
    let bytes = std::mem::take(&mut *buf.lock().map_err(|_| "Viewer read buffer unavailable".to_string())?);
    Ok(bytes)
}

async fn read_remote_bytes<S>(stream: &mut S, path: &str, offset: u64, length: u64) -> Result<Vec<u8>, String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    let handle = sftp_open_remote_file_async(stream, crate::russh_client::next_req_id(), path, SSH_FXF_READ).await?;
    let bytes = read_handle_bytes(stream, &handle, offset, length).await?;
    let _ = sftp_close_remote_handle_async(stream, crate::russh_client::next_req_id(), &handle).await;
    Ok(bytes)
}

fn read_remote_range(
    state: &AppState,
    path: &str,
    offset: u64,
    length: u64,
    profile: Option<&str>,
) -> Result<ViewerReadRangePayload, String> {
    let profile_id = remote_profile(state, profile, "try")?;
    if let Some(remote) = other::connected(&state.db_path, &profile_id) {
        let want = length.min(MAX_RANGE_READ);
        let (total_size, _, bytes) = other::read_part(&*remote?, path, offset, want).map_err(|e| e.to_string())?;
        return Ok(ViewerReadRangePayload { path: path.into(), offset, total_size, eof: offset.saturating_add(bytes.len() as u64) >= total_size, bytes });
    }
    let path_owned = path.to_string();
    crate::russh_client::with_russh_transfer_sftp_sync(state, &profile_id, move |mut stream| async move {
        let stat = crate::russh_client::russh_remote_file_stat(&mut stream, &path_owned).await?;
        refuse_special_file(&path_owned, &stat)?;
        let total_size = stat.size;
        let want = length.min(MAX_RANGE_READ).min(total_size.saturating_sub(offset));
        let read = read_remote_bytes(&mut stream, &path_owned, offset, want).await;
        if read.is_err() {
            stream.discard();
        }
        let bytes = read?;
        Ok(ViewerReadRangePayload {
            path: path_owned,
            offset,
            total_size,
            eof: (bytes.len() as u64) < want || offset.saturating_add(bytes.len() as u64) >= total_size,
            bytes,
        })
    })
}

fn read_range_payload(state: &AppState, request: &ViewerReadRangeRequest) -> Result<ViewerReadRangePayload, String> {
    match request.source.as_str() {
        "local" => read_local_range(Path::new(&request.path), request.offset, request.length),
        "remote" => read_remote_range(state, &request.path, request.offset, request.length, request.profile_id.as_deref()),
        _ => Err("Viewer source must be remote or local.".into()),
    }
}

pub fn read_range(state: &AppState, request: ViewerReadRangeRequest) -> ApiResponse<ViewerReadRangePayload> {
    match read_range_payload(state, &request) {
        Ok(payload) => ApiResponse::ok(payload),
        Err(err) => ApiResponse::err(err),
    }
}

/// Body of `viewer_read_range_bin`: the total file size as 8 bytes little-endian, then the bytes read from
/// `request.offset` (exactly `min(length, 32 MiB, size - offset)` unless the file ended sooner).
pub fn read_range_bin(state: &AppState, request: ViewerReadRangeRequest) -> Result<Vec<u8>, String> {
    let payload = read_range_payload(state, &request)?;
    let mut body = Vec::with_capacity(8 + payload.bytes.len());
    body.extend_from_slice(&payload.total_size.to_le_bytes());
    body.extend_from_slice(&payload.bytes);
    Ok(body)
}

/// A file on this PC is used where it is, whatever its size; no temp id: there is nothing to clean up. The page may
/// read a picture, film or sound from there, this one file only.
fn local_in_place<R: tauri::Runtime, M: tauri::Manager<R>>(manager: &M, path: &str) -> Result<(String, PathBuf, u64), String> {
    let path = crate::commands::normalize_windows_path_for_ui(crate::commands::validate_local_open_path(path)?);
    let path = PathBuf::from(path);
    let size = fs::metadata(&path).map_err(|e| e.to_string())?.len();
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    if ["image", "video", "audio"].contains(&mime.type_().as_str()) {
        manager.asset_protocol_scope().allow_file(&path).map_err(|e| e.to_string())?;
    }
    Ok((String::new(), path, size))
}

fn copy_to_temp_from_remote(state: &AppState, path: &str, profile: Option<&str>) -> Result<(String, PathBuf, u64), String> {
    let profile_id = remote_profile(state, profile, "try")?;
    let root = ensure_temp_root()?;
    let temp_id = Uuid::new_v4().to_string();
    let target = root.join(temp_target_name(&temp_id, path));
    download_to(state, &profile_id, path, &target)?;
    let size = fs::metadata(&target).map_err(|e| e.to_string())?.len();
    Ok((temp_id, target, size))
}

/// Copies the server file `path` into the new local file `target`; answers the server's size and mtime (Unix
/// seconds) at the time of the copy. On any error the partial file is removed.
pub(crate) fn download_to(state: &AppState, profile_id: &str, path: &str, target: &Path) -> Result<(u64, Option<u64>), String> {
    if let Some(remote) = other::connected(&state.db_path, profile_id) {
        return other::copy_to(&*remote?, path, target).map_err(|e| e.to_string()).inspect(|_| mark_from_internet(target));
    }
    let path_owned = path.to_string();
    let target_owned = target.to_path_buf();
    crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, move |mut stream| async move {
        let stat = crate::russh_client::russh_remote_file_stat(&mut stream, &path_owned).await?;
        if stat.entry_type == "d" {
            return Err(format!("{path_owned} is a folder on the server."));
        }
        refuse_special_file(&path_owned, &stat)?;
        let copied = copy_remote_to_file(&mut stream, &path_owned, stat.size, &target_owned).await;
        if copied.is_err() {
            stream.discard();
        }
        copied.map(|()| (stat.size, u64::try_from(stat.mtime).ok()))
    })
    .inspect(|_| mark_from_internet(target))
}

/// Windows: marks a copy of a server file as from the internet (Zone.Identifier, ZoneId=3), so Office and other apps
/// open it in Protected View. A failure is logged only.
fn mark_from_internet(target: &Path) {
    #[cfg(target_os = "windows")]
    {
        let mut zone = target.as_os_str().to_os_string();
        zone.push(":Zone.Identifier");
        if let Err(err) = fs::write(&zone, b"[ZoneTransfer]\r\nZoneId=3\r\n") {
            eprintln!("[VIEWER] could not mark the copy as from the internet: {err}");
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = target;
}

/// Copies `path` into the new temp file `target` with pipelined reads; on any error the partial file is removed.
async fn copy_remote_to_file<S>(stream: &mut S, path: &str, total_size: u64, target: &Path) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    let result = match File::create(target) {
        Ok(file) => pipelined_remote_read(stream, path, 0, total_size, FileDiskWriter::new(file)).await.and_then(|read| {
            if read == total_size { Ok(()) } else { Err(format!("Unexpected EOF reading {path}: {read} of {total_size} bytes")) }
        }),
        Err(err) => Err(err.to_string()),
    };
    if result.is_err() {
        let _ = fs::remove_file(target);
    }
    result
}

pub fn materialize_temp<R: tauri::Runtime, M: tauri::Manager<R>>(
    manager: &M,
    state: &AppState,
    request: ViewerMaterializeTempRequest,
) -> ApiResponse<ViewerMaterializeTempPayload> {
    let result = match request.source.as_str() {
        "local" => local_in_place(manager, &request.path),
        "remote" => copy_to_temp_from_remote(state, &request.path, request.profile_id.as_deref()),
        _ => Err("Viewer source must be remote or local.".into()),
    };
    match result {
        Ok((temp_id, path, size)) => {
            let sample = File::open(&path)
                .and_then(|file| {
                    let mut buf = Vec::new();
                    file.take(8192).read_to_end(&mut buf)?;
                    Ok(buf)
                })
                .unwrap_or_default();
            ApiResponse::ok(ViewerMaterializeTempPayload {
                temp_id,
                path: path.to_string_lossy().to_string(),
                size,
                mime: detect_mime(&request.path, &sample),
            })
        }
        Err(err) => ApiResponse::err(err),
    }
}

pub(crate) const CHANGED_ON_SERVER: &str = "REMOTE_CHANGED: Changed on the server since you opened it.";
const CHANGED_ON_DISK: &str = "REMOTE_CHANGED: Changed on disk since you opened it.";

/// True when the open gave an expected mtime and/or size and the file now (`(mtime, size)`, None = gone) differs.
pub(crate) fn changed_since_open(expected_mtime: Option<u64>, expected_size: Option<u64>, now: Option<(u64, u64)>) -> bool {
    if expected_mtime.is_none() && expected_size.is_none() {
        return false;
    }
    let Some((mtime, size)) = now else { return true };
    expected_mtime.is_some_and(|expected| expected != mtime) || expected_size.is_some_and(|expected| expected != size)
}

fn check_unchanged(request: &ViewerSaveRequest, now: Option<(u64, u64)>, refusal: &str) -> Result<(), String> {
    if request.force == Some(true) {
        eprintln!("[VIEWER] save with force: the changed-since-open check was skipped on request");
        return Ok(());
    }
    if changed_since_open(request.expected_mtime, request.expected_size, now) {
        return Err(refusal.into());
    }
    Ok(())
}

pub fn save(state: &AppState, request: ViewerSaveRequest) -> ApiResponse<serde_json::Value> {
    let result = match request.source.as_str() {
        "local" => save_local_through_links(&request),
        "remote" => remote_profile(state, request.profile_id.as_deref(), "save").and_then(|profile_id| {
            let data = std::io::Cursor::new(request.content.clone().into_bytes());
            let check = request.clone();
            let unchanged = (request.force != Some(true)).then_some(move |now| check_unchanged(&check, now, CHANGED_ON_SERVER));
            save_remote_file(state, &profile_id, &request.path, data, unchanged)
        }),
        _ => Err("Viewer source must be remote or local.".into()),
    };
    match result {
        Ok(data) => ApiResponse::ok(data),
        Err(err) => ApiResponse::err(err),
    }
}

/// Through a link the file it leads to is saved: the rename in `save_local` would replace the link and leave that file as
/// it was. A link that leads nowhere is an error.
fn save_local_through_links(request: &ViewerSaveRequest) -> Result<serde_json::Value, String> {
    if !fs::symlink_metadata(&request.path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return save_local(request);
    }
    let real = fs::canonicalize(&request.path).map_err(|e| format!("{}: the link leads nowhere ({e}); nothing was saved.", request.path))?;
    let real = crate::commands::normalize_windows_path_for_ui(real);
    let mut answer = save_local(&ViewerSaveRequest { path: real, ..request.clone() })?;
    answer["path"] = request.path.clone().into();
    Ok(answer)
}

/// Writes a new file next to the target, syncs it, gives it the original's permissions and renames it over the
/// target, so a failure at any point leaves the original as it was.
fn save_local(request: &ViewerSaveRequest) -> Result<serde_json::Value, String> {
    let target = Path::new(&request.path);
    let existing = match fs::metadata(target) {
        Ok(meta) => Some(meta),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.to_string()),
    };
    check_unchanged(
        request,
        existing.as_ref().map(|meta| (unix_secs(meta.modified()).unwrap_or_default(), meta.len())),
        CHANGED_ON_DISK,
    )?;
    if existing.as_ref().is_some_and(|meta| meta.is_file()) {
        // A file the user may not write (read-only attribute, mode, owner) stays refused, as the in-place write was.
        if let Err(err) = fs::OpenOptions::new().write(true).open(target) {
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                return Err(format!("{} is read-only; it was not changed.", file_name(&request.path)));
            }
        }
    }

    let temp = PathBuf::from(format!("{}.firesend-edit-{}", request.path, Uuid::new_v4().simple()));
    let written = (|| -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(meta) = &existing {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            // Nobody may read along while a private file is saved.
            options.mode(meta.permissions().mode() & 0o777);
        }
        let mut file = options.open(&temp)?;
        file.write_all(request.content.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        if let Some(meta) = existing.as_ref().filter(|meta| meta.is_file()) {
            fs::set_permissions(&temp, meta.permissions())?;
        }
        Ok(())
    })();
    let finalized = written.map_err(|e| e.to_string()).and_then(|()| {
        crate::transfer::download::finalize_local_temp_file_with_retry(
            &temp.to_string_lossy(),
            &request.path,
            request.content.len() as u64,
            "The saved copy disappeared before it replaced the file",
            "The saved copy does not have the expected size",
            "Could not replace the file",
            || {
                if request.force == Some(true) {
                    return Ok(());
                }
                let now = match fs::metadata(target) {
                    Ok(meta) => Some((unix_secs(meta.modified()).unwrap_or_default(), meta.len())),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                    Err(err) => return Err(err.to_string()),
                };
                check_unchanged(request, now, CHANGED_ON_DISK)
            },
        )
    });
    if let Err(err) = finalized {
        match fs::remove_file(&temp) {
            Err(remove) if remove.kind() != std::io::ErrorKind::NotFound => {
                eprintln!("[VIEWER] could not remove the save temp file: {remove}")
            }
            _ => {}
        }
        return Err(err);
    }
    let now = fs::metadata(target).ok();
    Ok(serde_json::json!({
        "path": request.path,
        "size": now.as_ref().map_or(request.content.len() as u64, |meta| meta.len()),
        "mtime": now.and_then(|meta| unix_secs(meta.modified())),
    }))
}

/// Replaces the server file `path` with everything `data` yields, through a temp next to it (see `save_remote`).
/// `unchanged` gets the file's current `(mtime, size)` (None = no such file) and refuses the save with an error.
/// Answers `{ path, size, mtime }` of the new file.
pub(crate) fn save_remote_file<R, C>(
    state: &AppState,
    profile_id: &str,
    path: &str,
    mut data: R,
    unchanged: Option<C>,
) -> Result<serde_json::Value, String>
where
    R: Read + Send + 'static,
    C: Fn(Option<(u64, u64)>) -> Result<(), String> + Send + 'static,
{
    if let Some(remote) = other::connected(&state.db_path, profile_id) {
        // shortcut: the edited file is held in memory, stream it once people edit files of several hundred MiB
        let mut content = Vec::new();
        data.read_to_end(&mut content).map_err(|e| e.to_string())?;
        return other::save(&*remote?, path, &content, |now| unchanged.as_ref().map_or(Ok(()), |check| check(now)));
    }
    let path = path.to_string();
    crate::russh_client::with_russh_transfer_sftp_sync(state, profile_id, move |mut stream| async move {
        let asked = path;
        let path = match save_target(&mut stream, &asked).await {
            Ok(path) => path,
            Err(err) => {
                stream.discard();
                return Err(err);
            }
        };
        let temp = format!("{path}.firesend-edit-tmp-{}", Uuid::new_v4().simple());
        let mut result = save_remote(&mut stream, &path, &mut data, unchanged, &temp).await;
        if let Ok(answer) = &mut result {
            answer["path"] = asked.into();
        }
        if result.is_err() {
            // Only our own uniquely named temp is removed; the target is never touched on a failure.
            match crate::russh_client::russh_remote_remove_file(&mut stream, &temp).await {
                Err(err) if !err.contains("(code 2)") => {
                    eprintln!("[VIEWER] could not remove the save temp file on the server: {err}")
                }
                _ => {}
            }
            stream.discard();
        }
        result
    })
}

/// The file a save goes to: for a link the file it leads to (renaming over the link would replace the link and leave that
/// file as it was), else `path` itself. A link that leads nowhere is refused.
pub(crate) async fn save_target(stream: &mut crate::russh_client::RusshSftpStream, path: &str) -> Result<String, String> {
    let attrs = crate::transfer::upload::framed_lstat(stream, &mut Vec::new(), path).await?;
    if !attrs.is_some_and(|attrs| attrs.permissions.unwrap_or(0) & 0o170000 == 0o120000) {
        return Ok(path.to_string());
    }
    let target = crate::russh_client::russh_remote_realpath(stream, path).await?;
    match crate::transfer::upload::framed_lstat(stream, &mut Vec::new(), &target).await? {
        Some(attrs) if attrs.permissions.unwrap_or(0) & 0o170000 != 0o120000 => Ok(target),
        _ => Err(format!("{path} is a link to a file that is not there; nothing was saved.")),
    }
}

/// Writes the data to `temp` on the server and renames it over the target the way uploads finalize
/// (posix-rename, else move the old file aside and put it back on failure). Never removes the target.
pub(crate) async fn save_remote(
    stream: &mut crate::russh_client::RusshSftpStream,
    path: &str,
    data: &mut (dyn Read + Send),
    unchanged: Option<impl Fn(Option<(u64, u64)>) -> Result<(), String>>,
    temp: &str,
) -> Result<serde_json::Value, String> {
    use crate::russh_client::{next_req_id, russh_remote_stat};
    use crate::sftp_pipeline::{SSH_FXF_CREAT, SSH_FXF_EXCL, SSH_FXF_WRITE};
    let stamp = |stat: &crate::models::RemoteStat| (u64::try_from(stat.mtime).unwrap_or_default(), stat.size);
    let existing = match russh_remote_stat(stream, path).await {
        Ok(stat) if stat.entry_type == "d" => return Err(format!("{path} is a folder on the server; nothing was saved.")),
        Ok(stat) => {
            refuse_special_file(path, &stat)?;
            Some(stat)
        }
        Err(err) if err.contains("(code 2)") => None,
        Err(err) => return Err(err),
    };
    if let Some(check) = &unchanged {
        check(existing.as_ref().map(stamp))?;
    }
    let mode = existing.as_ref().and_then(|stat| stat.permissions);

    // Created no wider than the original (the server's umask can only narrow it); SETSTAT then sets it exactly.
    let mut open = vec![crate::sftp_pipeline::SSH_FXP_OPEN];
    let open_id = next_req_id();
    open.extend_from_slice(&open_id.to_be_bytes());
    crate::sftp_pipeline::encode_string(temp, &mut open);
    open.extend_from_slice(&(SSH_FXF_CREAT | SSH_FXF_WRITE | SSH_FXF_EXCL).to_be_bytes());
    match mode {
        Some(mode) => crate::sftp_pipeline::encode_attrs_permissions(mode & 0o777, &mut open),
        None => open.extend_from_slice(&0u32.to_be_bytes()),
    }
    let handle = open_handle(stream, open_id, &open).await?;

    let written = crate::sftp_pipeline::sftp_write_remote_all_async(stream, &handle, data).await;
    // A refused CLOSE may mean the data never reached the disk.
    let closed = sftp_close_remote_handle_async(stream, next_req_id(), &handle).await;
    let written = written?;
    closed?;

    if let Some(mode) = mode {
        let refused = crate::transfer::upload::framed_status_request(stream, &mut Vec::new(), |id, payload| {
            payload.push(SSH_FXP_SETSTAT);
            payload.extend_from_slice(&id.to_be_bytes());
            crate::sftp_pipeline::encode_string(temp, payload);
            crate::sftp_pipeline::encode_attrs_permissions(mode, payload);
        })
        .await?;
        if let Err((code, message)) = refused {
            eprintln!("[VIEWER] the server refused to copy the file mode ({code}: {message}); kept the narrower mode");
        }
    }

    if let Some(check) = unchanged {
        match russh_remote_stat(stream, path).await {
            Ok(stat) => check(Some(stamp(&stat)))?,
            Err(err) if err.contains("(code 2)") => check(None)?,
            Err(err) => return Err(err),
        }
    }
    crate::transfer::upload::framed_rename_direct(stream, &mut Vec::new(), temp, path).await?;
    let now = russh_remote_stat(stream, path).await.ok();
    Ok(serde_json::json!({
        "path": path,
        "size": now.as_ref().map_or(written, |stat| stat.size),
        "mtime": now.and_then(|stat| u64::try_from(stat.mtime).ok()),
    }))
}

pub(crate) const SSH_FXP_SETSTAT: u8 = 9;

/// Sends a prepared SSH_FXP_OPEN and returns the handle.
async fn open_handle(stream: &mut crate::russh_client::RusshSftpStream, id: u32, open: &[u8]) -> Result<Vec<u8>, String> {
    use crate::sftp_pipeline::{decode_bytes, decode_string, read_sftp_packet_async, write_sftp_packet_async};
    use tokio::io::AsyncWriteExt;
    write_sftp_packet_async(stream, open).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;
    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != id {
        return Err(format!("Request ID mismatch on open: expected {id}, got {resp_id}"));
    }
    let mut at = 5;
    if msg_type == crate::sftp_pipeline::SSH_FXP_HANDLE {
        return decode_bytes(&body, &mut at);
    }
    let code = body.get(5..9).map_or(4, |code| u32::from_be_bytes(code.try_into().unwrap_or([0, 0, 0, 4])));
    at += 4;
    let message = decode_string(&body, &mut at).unwrap_or_default();
    Err(format!("SFTP Open failed (code {code}): {message}"))
}

pub(crate) fn safe_temp_path(path: &Path) -> Result<PathBuf, String> {
    let root = ensure_temp_root()?.canonicalize().map_err(|e| e.to_string())?;
    let canonical = path.canonicalize().map_err(|e| e.to_string())?;
    if canonical.starts_with(&root) {
        Ok(canonical)
    } else {
        Err("Refusing to remove a file outside the viewer temp directory.".into())
    }
}

pub fn cleanup_temp(request: ViewerCleanupTempRequest) -> ApiResponse<serde_json::Value> {
    if let Some(path) = request.path {
        match safe_temp_path(Path::new(&path)).and_then(|safe| fs::remove_file(safe).map_err(|e| e.to_string())) {
            Ok(_) => return ApiResponse::ok(serde_json::json!({ "removed": true })),
            Err(err) => return ApiResponse::err(err),
        }
    }
    if let Some(temp_id) = request.temp_id {
        let root = match ensure_temp_root() {
            Ok(value) => value,
            Err(err) => return ApiResponse::err(err),
        };
        let prefix = format!("{temp_id}-");
        let mut removed = 0;
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with(&prefix) && fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        return ApiResponse::ok(serde_json::json!({ "removed": removed }));
    }
    ApiResponse::ok(serde_json::json!({ "removed": 0 }))
}

/// Removes viewer temp files a run that did not exit cleanly left behind (exit removes the whole root). Only files
/// directly in the root and not modified for `max_age`, so a viewer open in another instance keeps its file; a link
/// is removed itself, never followed.
pub fn remove_stale_temp(max_age: std::time::Duration) -> usize {
    remove_stale_in(&temp_root(), max_age)
}

fn remove_stale_in(root: &Path, max_age: std::time::Duration) -> usize {
    let Ok(entries) = fs::read_dir(root) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        // DirEntry::metadata does not follow links.
        let stale = entry.metadata().is_ok_and(|meta| {
            !meta.is_dir() && meta.modified().is_ok_and(|at| at.elapsed().unwrap_or_default() >= max_age)
        });
        if stale && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Folders in the temp root that hold one external edit each (`edit_external.rs`).
pub(crate) const EDIT_DIR_PREFIX: &str = "edit-";

/// Empties the temp root at exit, except the folders of external edits (`edit-*`, `edit_external.rs`): those still
/// there hold an edit that never reached the server, so only an empty one is removed.
pub fn cleanup_all_temp() {
    cleanup_all_in(&temp_root());
}

fn cleanup_all_in(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else { return };
    let mut kept = false;
    for entry in entries.flatten() {
        let path = entry.path();
        // DirEntry::file_type does not follow links: a link is removed itself.
        let dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if dir && entry.file_name().to_string_lossy().starts_with(EDIT_DIR_PREFIX) {
            kept |= fs::remove_dir(&path).is_err();
        } else if dir {
            let _ = fs::remove_dir_all(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    if !kept {
        let _ = fs::remove_dir(root);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DiffLine {
    pub old_lineno: Option<usize>,
    pub new_lineno: Option<usize>,
    pub op: String, // "equal", "insert", "delete"
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FileDiffPreview {
    pub path: String,
    pub is_binary: bool,
    pub diff_mode: String,
    pub total_insertions: usize,
    pub total_deletions: usize,
    pub lines: Vec<DiffLine>,
    /// Either side was longer than the 256 KiB preview cap, so only its first 256 KiB were compared.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPreviewFileDiffRequest {
    pub profile_id: String,
    pub local_path: String,
    pub remote_path: String,
    pub diff_mode: Option<String>,
}

/// Bytes of each side the sync diff preview compares; callers pass up to one byte more so a longer file shows as truncated.
pub const DIFF_PREVIEW_CAP: usize = 256 * 1024;

pub fn compute_text_diff_preview(
    path: &str,
    old_bytes: &[u8],
    new_bytes: &[u8],
    diff_mode: Option<String>,
) -> FileDiffPreview {
    let mode = diff_mode.unwrap_or_else(|| "unified".to_string());
    let truncated = old_bytes.len() > DIFF_PREVIEW_CAP || new_bytes.len() > DIFF_PREVIEW_CAP;
    let old_capped = &old_bytes[..old_bytes.len().min(DIFF_PREVIEW_CAP)];
    let new_capped = &new_bytes[..new_bytes.len().min(DIFF_PREVIEW_CAP)];

    // Check for NUL byte (binary detection)
    if old_capped.contains(&0) || new_capped.contains(&0) {
        return FileDiffPreview {
            path: path.to_string(),
            is_binary: true,
            diff_mode: mode,
            total_insertions: 0,
            total_deletions: 0,
            lines: Vec::new(),
            truncated,
        };
    }

    let old_str = String::from_utf8_lossy(old_capped);
    let new_str = String::from_utf8_lossy(new_capped);

    let old_lines: Vec<&str> = old_str.lines().collect();
    let new_lines: Vec<&str> = new_str.lines().collect();

    // 1. Strip common prefix
    let mut prefix_len = 0;
    while prefix_len < old_lines.len()
        && prefix_len < new_lines.len()
        && old_lines[prefix_len] == new_lines[prefix_len]
    {
        prefix_len += 1;
    }

    // 2. Strip common suffix
    let mut suffix_len = 0;
    while suffix_len < (old_lines.len() - prefix_len)
        && suffix_len < (new_lines.len() - prefix_len)
        && old_lines[old_lines.len() - 1 - suffix_len] == new_lines[new_lines.len() - 1 - suffix_len]
    {
        suffix_len += 1;
    }

    let old_mid = &old_lines[prefix_len..old_lines.len() - suffix_len];
    let new_mid = &new_lines[prefix_len..new_lines.len() - suffix_len];

    // 3. LCS DP on middle lines (capped at 1000 lines for interactive speed)
    let m = old_mid.len().min(1000);
    let n = new_mid.len().min(1000);
    let mut dp = vec![vec![0u32; n + 1]; m + 1];

    for i in 0..m {
        for j in 0..n {
            if old_mid[i] == new_mid[j] {
                dp[i + 1][j + 1] = dp[i][j] + 1;
            } else {
                dp[i + 1][j + 1] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    let mut mid_diff = Vec::new();
    let mut i = m;
    let mut j = n;
    while i > 0 || j > 0 {
        if i > 0 && j > 0 && old_mid[i - 1] == new_mid[j - 1] {
            mid_diff.push(("equal", old_mid[i - 1]));
            i -= 1;
            j -= 1;
        } else if j > 0 && (i == 0 || dp[i][j - 1] >= dp[i - 1][j]) {
            mid_diff.push(("insert", new_mid[j - 1]));
            j -= 1;
        } else if i > 0 {
            mid_diff.push(("delete", old_mid[i - 1]));
            i -= 1;
        }
    }
    mid_diff.reverse();
    // Past the cap the lines are shown as they are, not matched; left out, they made the counts and line numbers wrong.
    mid_diff.extend(old_mid[m..].iter().map(|line| ("delete", *line)));
    mid_diff.extend(new_mid[n..].iter().map(|line| ("insert", *line)));

    let mut result_lines = Vec::new();
    let mut old_lineno = 1;
    let mut new_lineno = 1;
    let mut total_insertions = 0;
    let mut total_deletions = 0;

    // Common prefix lines
    for line in &old_lines[..prefix_len] {
        result_lines.push(DiffLine {
            old_lineno: Some(old_lineno),
            new_lineno: Some(new_lineno),
            op: "equal".into(),
            content: line.to_string(),
        });
        old_lineno += 1;
        new_lineno += 1;
    }

    // Middle diff lines
    for (op, content) in mid_diff {
        match op {
            "equal" => {
                result_lines.push(DiffLine {
                    old_lineno: Some(old_lineno),
                    new_lineno: Some(new_lineno),
                    op: "equal".into(),
                    content: content.to_string(),
                });
                old_lineno += 1;
                new_lineno += 1;
            }
            "delete" => {
                total_deletions += 1;
                result_lines.push(DiffLine {
                    old_lineno: Some(old_lineno),
                    new_lineno: None,
                    op: "delete".into(),
                    content: content.to_string(),
                });
                old_lineno += 1;
            }
            "insert" => {
                total_insertions += 1;
                result_lines.push(DiffLine {
                    old_lineno: None,
                    new_lineno: Some(new_lineno),
                    op: "insert".into(),
                    content: content.to_string(),
                });
                new_lineno += 1;
            }
            _ => {}
        }
    }

    // Common suffix lines
    for line in &old_lines[old_lines.len() - suffix_len..] {
        result_lines.push(DiffLine {
            old_lineno: Some(old_lineno),
            new_lineno: Some(new_lineno),
            op: "equal".into(),
            content: line.to_string(),
        });
        old_lineno += 1;
        new_lineno += 1;
    }

    FileDiffPreview {
        path: path.to_string(),
        is_binary: false,
        diff_mode: mode,
        total_insertions,
        total_deletions,
        lines: result_lines,
        truncated,
    }
}

#[tauri::command]
pub async fn sync_preview_file_diff(
    state: State<'_, Arc<AppState>>,
    request: SyncPreviewFileDiffRequest,
) -> Result<ApiResponse<FileDiffPreview>, String> {
    Ok(match file_diff_preview(&state, request).await {
        Ok(preview) => ApiResponse::ok(preview),
        Err(err) => ApiResponse::err(err),
    })
}

/// Compares up to `DIFF_PREVIEW_CAP + 1` bytes of each side, so the preview knows when a file was cut. A file that is not
/// there counts as empty; one that cannot be read is an error, or all of its lines would show as deleted.
pub async fn file_diff_preview(state: &AppState, request: SyncPreviewFileDiffRequest) -> Result<FileDiffPreview, String> {
    let limit = DIFF_PREVIEW_CAP as u64 + 1;
    let local = match File::open(&request.local_path) {
        Ok(file) => read_up_to(file, limit).map_err(|e| format!("{}: {e}", request.local_path))?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(format!("{}: {err}", request.local_path)),
    };
    let remote = remote_diff_bytes(state, &request.profile_id, &request.remote_path, limit).await?;
    Ok(compute_text_diff_preview(&request.remote_path, &local, &remote, request.diff_mode))
}

async fn remote_diff_bytes(state: &AppState, profile_id: &str, path: &str, limit: u64) -> Result<Vec<u8>, String> {
    crate::russh_client::with_russh_transfer_sftp(state, profile_id, |mut stream| async move {
        match crate::russh_client::russh_remote_stat(&mut stream, path).await {
            Ok(stat) => refuse_special_file(path, &stat)?,
            Err(err) if err.contains("(code 2)") => return Ok(Vec::new()),
            Err(err) => return Err(err),
        }
        let read = read_remote_bytes(&mut stream, path, 0, limit).await;
        if read.is_err() {
            stream.discard();
        }
        read
    })
    .await
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn test_temp_target_name_keeps_normal_names() {
        assert_eq!(temp_target_name("id", "/srv/report.pdf"), "id-report.pdf");
    }

    #[cfg(windows)]
    #[test]
    fn test_temp_target_name_has_no_stream_syntax_on_windows() {
        let name = temp_target_name("id", "/srv/a:b");
        assert!(!name.contains(':'), "temp file name {name:?} would create an NTFS stream");
    }

    #[test]
    fn test_compute_text_diff_preview_basic() {
        let old = b"line 1\nline 2\nline 3\n";
        let new = b"line 1\nline 2 modified\nline 3\nline 4\n";
        let preview = compute_text_diff_preview("file.txt", old, new, None);

        assert!(!preview.is_binary);
        assert_eq!(preview.total_deletions, 1); // line 2 deleted
        assert_eq!(preview.total_insertions, 2); // line 2 modified + line 4 inserted
        assert_eq!(preview.diff_mode, "unified");
    }

    #[test]
    fn a_long_changed_part_is_shown_whole() {
        let text = |word: &str| (0..1500).map(|n| format!("{word} {n}\n")).collect::<String>() + "end\n";
        let preview = compute_text_diff_preview("f", text("old").as_bytes(), text("new").as_bytes(), None);
        assert_eq!((preview.total_deletions, preview.total_insertions), (1500, 1500));
        let last = preview.lines.last().unwrap();
        assert_eq!((last.content.as_str(), last.old_lineno, last.new_lineno), ("end", Some(1501), Some(1501)));
    }

    #[test]
    fn test_compute_text_diff_preview_binary_detection() {
        let old = b"line 1\x00binary\n";
        let new = b"line 1\n";
        let preview = compute_text_diff_preview("app.exe", old, new, None);

        assert!(preview.is_binary);
        assert_eq!(preview.total_insertions, 0);
        assert_eq!(preview.total_deletions, 0);
        assert!(preview.lines.is_empty());
    }

    /// In-memory SFTP server for OPEN / READ / CLOSE that answers at most `cap` bytes per READ (like a server's own
    /// READ limit) and fails every READ at or past `fail_at`.
    async fn fake_sftp_server(mut srv: tokio::io::DuplexStream, data: Vec<u8>, cap: usize, fail_at: Option<u64>) {
        use crate::sftp_pipeline::*;
        use tokio::io::AsyncWriteExt;
        let status = |reply: &mut Vec<u8>, id: u32, code: u32| {
            reply.push(SSH_FXP_STATUS);
            reply.extend_from_slice(&id.to_be_bytes());
            reply.extend_from_slice(&code.to_be_bytes());
            encode_string("fake", reply);
            encode_string("", reply);
        };
        let mut buf = Vec::new();
        while let Ok((msg_type, id, body)) = read_sftp_packet_framed(&mut srv, &mut buf).await {
            let mut reply = Vec::new();
            match msg_type {
                SSH_FXP_OPEN => {
                    reply.push(SSH_FXP_HANDLE);
                    reply.extend_from_slice(&id.to_be_bytes());
                    encode_bytes(b"h1", &mut reply);
                }
                SSH_FXP_READ => {
                    let mut at = 5;
                    decode_bytes(&body, &mut at).unwrap();
                    let offset = u64::from_be_bytes(body[at..at + 8].try_into().unwrap());
                    let len = u32::from_be_bytes(body[at + 8..at + 12].try_into().unwrap()) as usize;
                    if fail_at.is_some_and(|f| offset >= f) {
                        status(&mut reply, id, SSH_FX_FAILURE);
                    } else if offset >= data.len() as u64 {
                        status(&mut reply, id, SSH_FX_EOF);
                    } else {
                        let start = offset as usize;
                        let end = (start + len.min(cap)).min(data.len());
                        reply.push(SSH_FXP_DATA);
                        reply.extend_from_slice(&id.to_be_bytes());
                        encode_bytes(&data[start..end], &mut reply);
                    }
                }
                _ => status(&mut reply, id, SSH_FX_OK),
            }
            if write_sftp_packet_async(&mut srv, &reply).await.is_err() || srv.flush().await.is_err() {
                break;
            }
        }
    }

    fn fake_server(data: &[u8], cap: usize, fail_at: Option<u64>) -> tokio::io::DuplexStream {
        let (client, srv) = tokio::io::duplex(1 << 20);
        tokio::spawn(fake_sftp_server(srv, data.to_vec(), cap, fail_at));
        client
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_range_read_returns_the_whole_range_when_the_server_answers_short() {
        let data = pattern(3 * 1024 * 1024 + 17);
        // 32 KiB per READ, the smallest common server limit; the range spans ~94 of them.
        let mut stream = fake_server(&data, 32 * 1024, None);
        let bytes = read_remote_bytes(&mut stream, "/f.pdf", 12_345, 3_000_000).await.unwrap();
        assert_eq!(bytes.len(), 3_000_000);
        assert!(bytes == data[12_345..3_012_345], "range bytes differ");

        // A cap that does not divide the 64 KiB request, and a range that runs into EOF.
        let mut stream = fake_server(&data, 1000, None);
        let tail = read_remote_bytes(&mut stream, "/f.pdf", data.len() as u64 - 100, 4096).await.unwrap();
        assert!(tail == data[data.len() - 100..], "tail bytes differ");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_temp_copy_is_complete_and_a_failed_copy_leaves_no_file() {
        let dir = crate::test_dir::tempdir().unwrap();
        let data = pattern(2 * 1024 * 1024 + 5);

        let target = dir.path().join("ok.bin");
        let mut stream = fake_server(&data, 4096, None);
        copy_remote_to_file(&mut stream, "/f.bin", data.len() as u64, &target).await.unwrap();
        assert!(fs::read(&target).unwrap() == data, "temp copy differs");

        let target = dir.path().join("failed.bin");
        let mut stream = fake_server(&data, 4096, Some(1024 * 1024));
        let err = copy_remote_to_file(&mut stream, "/f.bin", data.len() as u64, &target).await.unwrap_err();
        assert!(err.contains("SFTP Pipelined Read failed"), "{err}");
        assert!(!target.exists(), "the partial temp file must be removed");
    }

    #[test]
    fn local_range_read_keeps_reading_after_a_short_read() {
        struct Trickle<'a>(&'a [u8]);
        impl Read for Trickle<'_> {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let n = out.len().min(7).min(self.0.len());
                out[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        let data = pattern(1000);
        assert_eq!(read_up_to(Trickle(&data), 500).unwrap(), data[..500]);
        assert_eq!(read_up_to(Trickle(&data[..50]), 500).unwrap(), data[..50]);

        let dir = crate::test_dir::tempdir().unwrap();
        let path = dir.path().join("big.bin");
        let data = pattern(5 * 1024 * 1024);
        fs::write(&path, &data).unwrap();
        let range = read_local_range(&path, 100, 4 * 1024 * 1024).unwrap();
        assert!(range.bytes == data[100..100 + 4 * 1024 * 1024]);
        assert!(!range.eof);
        let tail = read_local_range(&path, data.len() as u64 - 10, 4096).unwrap();
        assert_eq!(tail.bytes.len(), 10);
        assert!(tail.eof);
    }

    #[test]
    fn asset_protocol_serves_only_files_directly_in_the_temp_root() {
        use tauri::Manager;
        let dir = crate::test_dir::tempdir().unwrap();
        let root = dir.path().join("viewer_cache");
        fs::create_dir_all(root.join("sub")).unwrap();
        let inside = root.join("id-doc.pdf");
        let nested = root.join("sub").join("id-x.pdf");
        let outside = dir.path().join("secret.pdf");
        for file in [&inside, &nested, &outside] {
            fs::write(file, b"%PDF").unwrap();
        }
        let app = tauri::test::mock_app();
        assert!(!app.asset_protocol_scope().is_allowed(&inside), "the config scope must start empty");

        allow_dir_for_assets(&app, &root).unwrap();
        let scope = app.asset_protocol_scope();
        assert!(scope.is_allowed(&inside));
        assert!(!scope.is_allowed(&outside));
        assert!(!scope.is_allowed(&nested));
        assert!(!scope.is_allowed(root.join("..").join("secret.pdf")));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("id-link.pdf")).unwrap();
            assert!(!scope.is_allowed(root.join("id-link.pdf")), "a link inside the root must not reach outside");
        }
    }

    /// WebView2 sends invokes to http://ipc.localhost and tauri does not add it to the CSP itself; blocked, every invoke
    /// falls back to postMessage. pdf.js fetches the temp file through the asset protocol.
    #[test]
    fn csp_lets_ipc_and_asset_fetches_through() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let csp = conf["app"]["security"]["csp"].as_str().unwrap();
        let connect = csp.split(';').find(|d| d.trim().starts_with("connect-src")).unwrap();
        for source in ["ipc:", "http://ipc.localhost", "ipc://localhost", "asset:", "http://asset.localhost", "https://asset.localhost"] {
            assert!(connect.split_whitespace().any(|s| s == source), "connect-src lacks {source}");
        }
        assert_eq!(conf["app"]["security"]["assetProtocol"], serde_json::json!({ "enable": true, "scope": [] }));
    }

    /// The process-wide temp root for tests, never the real app data folder.
    pub(crate) fn test_temp_root() -> PathBuf {
        static ROOT: OnceLock<PathBuf> = OnceLock::new();
        let root = ROOT
            .get_or_init(|| {
                let root = std::env::temp_dir().join(format!("firesend-viewer-test-{}", std::process::id()));
                init_viewer_cache_dir(root.clone());
                root
            })
            .clone();
        assert_eq!(temp_root(), root, "viewer temp root was set elsewhere");
        ensure_temp_root().unwrap()
    }

    #[test]
    fn cleanup_only_removes_files_inside_the_temp_root() {
        let root = test_temp_root();
        let outside_dir = crate::test_dir::tempdir().unwrap();
        let outside = outside_dir.path().join("t9-keep.txt");
        fs::write(&outside, b"user file").unwrap();
        let cleanup = |path: &Path| cleanup_temp(ViewerCleanupTempRequest { temp_id: None, path: Some(path.to_string_lossy().into()) });

        let refused = cleanup(&outside);
        assert_eq!(refused.error.as_deref(), Some("Refusing to remove a file outside the viewer temp directory."));
        assert!(!cleanup(&root.join("..").join(outside_dir.path().file_name().unwrap()).join("t9-keep.txt")).ok);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("t9-link.txt")).unwrap();
            assert!(!cleanup(&root.join("t9-link.txt")).ok, "a link inside the root must not delete its target");
            fs::remove_file(root.join("t9-link.txt")).unwrap();
        }
        assert!(outside.exists());

        let inside = root.join("t9-a.txt");
        fs::write(&inside, b"x").unwrap();
        assert!(cleanup(&inside).ok);
        assert!(!inside.exists());

        fs::write(root.join("t8-a.txt"), b"x").unwrap();
        fs::write(root.join("t80-a.txt"), b"x").unwrap();
        let by_id = cleanup_temp(ViewerCleanupTempRequest { temp_id: Some("t8".into()), path: None });
        assert_eq!(by_id.data, Some(serde_json::json!({ "removed": 1 })));
        assert!(root.join("t80-a.txt").exists());
        fs::remove_file(root.join("t80-a.txt")).unwrap();
        let escape = cleanup_temp(ViewerCleanupTempRequest { temp_id: Some(format!("..{}t9", std::path::MAIN_SEPARATOR)), path: None });
        assert_eq!(escape.data, Some(serde_json::json!({ "removed": 0 })));
        assert!(outside.exists());
    }

    #[test]
    fn exit_cleanup_keeps_edit_folders_that_still_hold_a_copy() {
        let dir = crate::test_dir::tempdir().unwrap();
        let root = dir.path().join("viewer_cache");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join("edit-kept")).unwrap();
        fs::create_dir_all(root.join("edit-empty")).unwrap();
        fs::write(root.join("t1-a.txt"), b"x").unwrap();
        fs::write(root.join("sub").join("b.txt"), b"x").unwrap();
        fs::write(root.join("edit-kept").join("report.docx"), b"unsent edit").unwrap();
        cleanup_all_in(&root);
        let left: Vec<_> = fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["edit-kept"]);
        assert_eq!(fs::read(root.join("edit-kept").join("report.docx")).unwrap(), b"unsent edit");
        fs::remove_file(root.join("edit-kept").join("report.docx")).unwrap();
        cleanup_all_in(&root);
        assert!(!root.exists(), "nothing kept: the root goes");
    }

    #[test]
    fn startup_sweep_removes_only_old_files_directly_in_the_root() {
        let dir = crate::test_dir::tempdir().unwrap();
        let root = dir.path().join("viewer_cache");
        fs::create_dir_all(root.join("sub")).unwrap();
        let outside = dir.path().join("keep.txt");
        for file in [root.join("id-a.pdf"), root.join("sub").join("id-b.pdf"), outside.clone()] {
            fs::write(file, b"x").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("id-link.pdf")).unwrap();

        assert_eq!(remove_stale_in(&root, std::time::Duration::from_secs(3600)), 0, "fresh files stay");
        assert!(root.join("id-a.pdf").exists());
        let removed = remove_stale_in(&root, std::time::Duration::ZERO);
        assert_eq!(removed, if cfg!(unix) { 2 } else { 1 });
        assert!(!root.join("id-a.pdf").exists());
        assert!(root.join("sub").join("id-b.pdf").exists());
        assert!(outside.exists(), "a link's target outside the root is never touched");
        assert_eq!(remove_stale_in(&dir.path().join("missing"), std::time::Duration::ZERO), 0);
    }

    /// Manual measurement, not run by the gate: `FIRESEND_VIEWER_BENCH="host port user password fingerprint path"`
    /// (a throwaway test sshd). Times the old temp copy (one 64 KiB READ per round trip) against the pipelined one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore]
    async fn bench_remote_temp_copy() {
        let Ok(spec) = std::env::var("FIRESEND_VIEWER_BENCH") else { return };
        let [host, port, user, password, fingerprint, path]: [&str; 6] =
            spec.split(' ').collect::<Vec<_>>().try_into().expect("six fields");
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("bench.sqlite");
        crate::app_db::init(&db).unwrap();
        let password = secrecy::SecretString::from(password.to_string());
        let handle = crate::russh_client::open_russh_session_raw_verified(
            host, port.parse().unwrap(), user, Some(&password), None, None, &db, Some(fingerprint),
        )
        .await
        .unwrap();
        for round in 1..=2 {
            let mut stream = crate::russh_client::open_russh_sftp_stream(&handle).await.unwrap();
            crate::sftp_pipeline::sftp_init_subsystem_async(&mut stream).await.unwrap();
            let size = crate::russh_client::russh_remote_stat(&mut stream, path).await.unwrap().size;

            let target = dir.path().join("old.bin");
            let started = std::time::Instant::now();
            let handle = sftp_open_remote_file_async(&mut stream, 1, path, SSH_FXF_READ).await.unwrap();
            let mut out = File::create(&target).unwrap();
            let mut at = 0u64;
            while at < size {
                let chunk = crate::sftp_pipeline::sftp_read_remote_chunk_async(
                    &mut stream, 2, &handle, at, (64 * 1024u64).min(size - at) as u32,
                )
                .await
                .unwrap();
                if chunk.is_empty() {
                    break;
                }
                out.write_all(&chunk).unwrap();
                at += chunk.len() as u64;
            }
            out.flush().unwrap();
            drop(out);
            sftp_close_remote_handle_async(&mut stream, 3, &handle).await.unwrap();
            let old = started.elapsed();
            assert_eq!(fs::metadata(&target).unwrap().len(), size);

            let target = dir.path().join("new.bin");
            let started = std::time::Instant::now();
            copy_remote_to_file(&mut stream, path, size, &target).await.unwrap();
            let new = started.elapsed();
            assert_eq!(fs::metadata(&target).unwrap().len(), size);
            assert!(fs::read(&target).unwrap() == fs::read(dir.path().join("old.bin")).unwrap());
            let mbps = |d: std::time::Duration| size as f64 / 1_048_576.0 / d.as_secs_f64();
            eprintln!(
                "VIEWER_BENCH round {round}: {size} bytes, old {:.2}s ({:.1} MiB/s), pipelined {:.2}s ({:.1} MiB/s)",
                old.as_secs_f64(), mbps(old), new.as_secs_f64(), mbps(new)
            );
        }
    }

    /// A 4 GB film was copied into the temp folder before it played.
    #[test]
    fn a_file_on_this_pc_is_used_where_it_is_and_never_cleaned_up() {
        use tauri::Manager;
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("viewer.sqlite"));
        let app = tauri::test::mock_app();
        let film = dir.path().join("a film [1080p].mkv");
        let notes = dir.path().join("notes.html");
        for file in [&film, &notes] {
            fs::write(file, b"content").unwrap();
        }
        let open = |file: &Path| {
            let request = ViewerMaterializeTempRequest { source: "local".into(), path: file.to_string_lossy().into_owned(), profile_id: None };
            materialize_temp(&app, &state, request).data.unwrap()
        };
        let (shown, page) = (open(&film), open(&notes));
        assert_eq!((shown.temp_id.as_str(), shown.size), ("", 7));
        assert_eq!(fs::canonicalize(&shown.path).unwrap(), fs::canonicalize(&film).unwrap());
        let scope = app.asset_protocol_scope();
        assert!(scope.is_allowed(&film));
        assert!(!scope.is_allowed(&notes) && !scope.is_allowed(dir.path().join("viewer.sqlite")));
        for path in [shown.path, page.path] {
            assert!(!cleanup_temp(ViewerCleanupTempRequest { temp_id: Some(String::new()), path: Some(path) }).ok);
        }
        assert!(film.exists() && notes.exists());
    }

    // ---- Round 22: .ts as text, safe local save, change check (unit) ----

    #[test]
    fn typescript_files_open_as_text_and_a_real_mpeg_ts_stays_video() {
        let source = b"export const answer: number = 42;\nimport { x } from './x';\n";
        for name in ["a.ts", "a.mts", "a.cts", "a.tsx", "A.TS"] {
            let mime = detect_mime(name, source);
            assert_eq!(classify_viewer(name, &mime, source), ("text".to_string(), false), "{name} ({mime})");
        }
        // Two 188-byte transport stream packets: sync byte 0x47, binary payload.
        let mut packets = vec![0u8; 376];
        packets[0] = 0x47;
        packets[188] = 0x47;
        for name in ["clip.ts", "clip.mts"] {
            let mime = detect_mime(name, &packets);
            assert_eq!(classify_viewer(name, &mime, &packets).0, "video", "{name} ({mime})");
        }
    }

    fn local_save(path: &Path, content: &str, expected: Option<(u64, u64)>, force: bool) -> ApiResponse<serde_json::Value> {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("t.sqlite"));
        save(
            &state,
            ViewerSaveRequest {
                source: "local".into(),
                path: path.to_string_lossy().into_owned(),
                content: content.into(),
                profile_id: None,
                expected_mtime: expected.map(|(mtime, _)| mtime),
                expected_size: expected.map(|(_, size)| size),
                force: force.then_some(true),
            },
        )
    }

    pub(crate) fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn local_mtime(path: &Path) -> u64 {
        fs::metadata(path).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
    }

    #[test]
    fn local_save_writes_a_new_file_and_never_rewrites_the_old_one_in_place() {
        let dir = crate::test_dir::tempdir().unwrap();
        let target = dir.path().join("notes.txt");
        fs::write(&target, b"old text").unwrap();
        // A hard link shares the old file's data: an in-place write would change it too.
        let link = dir.path().join("link.txt");
        fs::hard_link(&target, &link).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        }

        let saved = local_save(&target, "new text, longer", None, false);
        assert!(saved.ok, "{:?}", saved.error);
        assert_eq!(fs::read_to_string(&target).unwrap(), "new text, longer");
        assert_eq!(fs::read_to_string(&link).unwrap(), "old text", "the old file was rewritten in place");
        assert_eq!(names_in(dir.path()), ["link.txt", "notes.txt"], "no temp file may stay");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o7777, 0o640, "mode not kept");
        }
        let data = saved.data.unwrap();
        assert_eq!(data["size"], 16);
        assert_eq!(data["mtime"], local_mtime(&target));

        // A new file is created the same way.
        let fresh = dir.path().join("fresh.txt");
        assert!(local_save(&fresh, "x", None, false).ok);
        assert_eq!(fs::read_to_string(&fresh).unwrap(), "x");
    }

    #[test]
    fn local_save_refuses_a_read_only_file_and_leaves_it_alone() {
        #[cfg(unix)]
        if unsafe { libc::geteuid() } == 0 {
            return; // root writes through any mode
        }
        let dir = crate::test_dir::tempdir().unwrap();
        let target = dir.path().join("locked.txt");
        fs::write(&target, b"keep me").unwrap();
        let mut perms = fs::metadata(&target).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&target, perms.clone()).unwrap();

        let saved = local_save(&target, "changed", None, false);
        assert!(!saved.ok);
        assert!(saved.error.as_deref().unwrap_or_default().contains("read-only"), "{:?}", saved.error);
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me");
        assert!(fs::metadata(&target).unwrap().permissions().readonly());
        assert_eq!(names_in(dir.path()), ["locked.txt"], "no temp file may stay");
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(&target, perms).unwrap();
    }

    #[test]
    fn local_save_whose_rename_fails_keeps_the_original_and_removes_the_temp() {
        let dir = crate::test_dir::tempdir().unwrap();
        #[cfg(windows)]
        let (target, _holder) = {
            use std::os::windows::fs::OpenOptionsExt;
            let target = dir.path().join("busy.txt");
            fs::write(&target, b"original").unwrap();
            // Another program holds the file open for read and write but not delete: a rename over it fails.
            let holder = fs::OpenOptions::new().read(true).share_mode(0x1 | 0x2).open(&target).unwrap();
            (target, holder)
        };
        #[cfg(unix)]
        let target = {
            // A folder can never be replaced by a file.
            let target = dir.path().join("busy.txt");
            fs::create_dir(&target).unwrap();
            fs::write(target.join("inside"), b"original").unwrap();
            target
        };

        let saved = local_save(&target, "new", None, false);
        assert!(!saved.ok, "the save must fail");
        #[cfg(windows)]
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");
        #[cfg(unix)]
        assert_eq!(fs::read_to_string(target.join("inside")).unwrap(), "original");
        assert_eq!(names_in(dir.path()), ["busy.txt"], "no temp file may stay");
    }

    #[test]
    fn local_save_refuses_a_file_changed_since_it_was_opened_unless_forced() {
        let dir = crate::test_dir::tempdir().unwrap();
        let target = dir.path().join("doc.txt");
        fs::write(&target, b"opened").unwrap();
        let opened = open(&crate::mcp::create_headless_app_state(dir.path().join("o.sqlite")), ViewerOpenRequest {
            source: "local".into(),
            path: target.to_string_lossy().into_owned(),
            profile_id: None,
        })
        .data
        .unwrap();
        assert_eq!(opened.mtime, Some(local_mtime(&target)));
        let expected = (opened.mtime.unwrap(), opened.size);

        fs::write(&target, b"changed by another program").unwrap();
        let refused = local_save(&target, "mine", Some(expected), false);
        let error = refused.error.unwrap_or_default();
        assert!(error.starts_with("REMOTE_CHANGED: "), "{error}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "changed by another program");

        let now = (local_mtime(&target), 26);
        let saved = local_save(&target, "mine", Some(now), false);
        assert!(saved.ok, "{:?}", saved.error);
        assert_eq!(fs::read_to_string(&target).unwrap(), "mine");

        let forced = local_save(&target, "forced", Some(expected), true);
        assert!(forced.ok, "{:?}", forced.error);
        assert_eq!(fs::read_to_string(&target).unwrap(), "forced");
        // A file deleted since it was opened has changed too.
        fs::remove_file(&target).unwrap();
        assert!(local_save(&target, "x", Some(now), false).error.unwrap_or_default().starts_with("REMOTE_CHANGED: "));
        assert!(!target.exists());
        assert!(local_save(&target, "x", None, false).ok, "without expectations a missing file is created");
    }

    #[test]
    fn requests_from_older_frontends_still_parse() {
        let save: ViewerSaveRequest =
            serde_json::from_value(serde_json::json!({ "source": "remote", "path": "/a", "content": "" })).unwrap();
        assert!(save.profile_id.is_none() && save.expected_mtime.is_none() && save.expected_size.is_none() && save.force.is_none());
        let open: ViewerOpenRequest = serde_json::from_value(serde_json::json!({ "source": "remote", "path": "/a" })).unwrap();
        assert!(open.profile_id.is_none());
        let tab: ViewerOpenRequest =
            serde_json::from_value(serde_json::json!({ "source": "remote", "path": "/a", "profileId": "p1" })).unwrap();
        assert_eq!(tab.profile_id.as_deref(), Some("p1"));
    }

    #[test]
    fn change_check_table() {
        // (mtime, size) now; expectations are (mtime, size) from the open.
        let now = Some((100, 10));
        assert!(!changed_since_open(None, None, None), "no expectations: no check");
        assert!(!changed_since_open(Some(100), Some(10), now));
        assert!(changed_since_open(Some(101), Some(10), now));
        assert!(changed_since_open(Some(100), Some(11), now));
        assert!(!changed_since_open(None, Some(10), now), "size alone");
        assert!(changed_since_open(Some(100), None, Some((99, 10))), "mtime alone");
        assert!(changed_since_open(Some(100), Some(10), None), "deleted since open");
    }

    /// Live: the viewer against tools/sftp_test_server.py (asyncssh, two servers on ports the OS picks).
    /// `start_server` and `connect` are also used by the MCP remote rename tests.
    pub(crate) mod live {
        use super::*;
        use std::io::{BufRead, BufReader};
        use std::process::{Child, Command, Stdio};

        pub(crate) struct Server(Child, pub(crate) u16);

        impl Drop for Server {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        pub(crate) fn start_server(root: &Path, extra: &[&str]) -> Server {
            let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/sftp_test_server.py");
            let mut child = Command::new("python")
                .arg(&script)
                .args(["--host", "127.0.0.1", "--port", "0", "--username", "user", "--password", "pass", "--root"])
                .arg(root)
                .args(extra)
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

        /// Trusts the server's host key the way the UI does, saves a password profile named `profile_id` and primes
        /// its pool (what connecting does).
        pub(crate) fn connect(state: &Arc<AppState>, profile_id: &str, port: u16) {
            let refused = crate::ssh::open_session_raw_verified("127.0.0.1", port as i64, "probe", None, None, None, None)
                .err()
                .expect("an untrusted host must be refused");
            let details: serde_json::Value = serde_json::from_str(&refused).expect("HOST_KEY_UNKNOWN json");
            let trust = crate::models::HostKeyTrustInput {
                host: details["host"].as_str().unwrap().to_string(),
                fingerprint: details["receivedFingerprint"].as_str().unwrap().to_string(),
            };
            assert!(crate::ssh::trust_host_key(&state.db_path, &trust).ok);
            let profile = crate::models::ProfileInput {
                id: Some(profile_id.to_string()),
                name: profile_id.to_string(),
                host: "127.0.0.1".into(),
                port: port as i64,
                username: "user".into(),
                auth_kind: "password".into(),
                default_remote_path: "/".into(),
                protocol: Some(Some("sftp".to_string())),
                ..Default::default()
            };
            crate::app_db::save_profile(&state.db_path, &profile).unwrap();
            let record =
                crate::app_db::list_profiles(&state.db_path).unwrap().into_iter().find(|p| p.id == profile_id).unwrap();
            let password = Arc::new(secrecy::SecretString::from("pass".to_string()));
            crate::ssh::prime_session_pool(state, &record, Some(password), None, None);
        }

        struct One {
            _base: crate::test_dir::TestDir,
            root: PathBuf,
            state: Arc<AppState>,
            profile: String,
            _server: Server,
        }

        fn one(extra: &[&str]) -> One {
            let base = crate::test_dir::tempdir().unwrap();
            let root = base.path().join("server");
            fs::create_dir_all(&root).unwrap();
            let server = start_server(&root, extra);
            let state = crate::mcp::create_headless_app_state(base.path().join("t.sqlite"));
            let profile = format!("p-view-{}", Uuid::new_v4().simple());
            connect(&state, &profile, server.1);
            One { _base: base, root, state, profile, _server: server }
        }

        fn save_req(profile: &str, content: &str, expected: Option<(Option<u64>, u64)>, force: bool) -> ViewerSaveRequest {
            ViewerSaveRequest {
                source: "remote".into(),
                path: "/f.txt".into(),
                content: content.into(),
                profile_id: Some(profile.into()),
                expected_mtime: expected.and_then(|(mtime, _)| mtime),
                expected_size: expected.map(|(_, size)| size),
                force: force.then_some(true),
            }
        }

        #[test]
        fn every_viewer_call_uses_the_tab_server_and_never_another() {
            let base = crate::test_dir::tempdir().unwrap();
            let (root_a, root_b) = (base.path().join("a"), base.path().join("b"));
            fs::create_dir_all(&root_a).unwrap();
            fs::create_dir_all(&root_b).unwrap();
            fs::write(root_a.join("f.txt"), b"server A").unwrap();
            fs::write(root_b.join("f.txt"), b"server B, longer").unwrap();
            let (server_a, server_b) = (start_server(&root_a, &[]), start_server(&root_b, &[]));
            let state = crate::mcp::create_headless_app_state(base.path().join("t.sqlite"));
            connect(&state, "pa", server_a.1);
            connect(&state, "pb", server_b.1);

            for (profile, root, expected) in [("pb", &root_b, "server B, longer"), ("pa", &root_a, "server A")] {
                let opened = open(&state, ViewerOpenRequest {
                    source: "remote".into(),
                    path: "/f.txt".into(),
                    profile_id: Some(profile.into()),
                });
                assert_eq!(opened.data.unwrap().size, expected.len() as u64, "open on {profile}");
                let range = ViewerReadRangeRequest {
                    source: "remote".into(),
                    path: "/f.txt".into(),
                    offset: 0,
                    length: 1024,
                    profile_id: Some(profile.into()),
                };
                assert_eq!(read_range(&state, range.clone()).data.unwrap().bytes, expected.as_bytes(), "readRange on {profile}");
                assert_eq!(&read_range_bin(&state, range).unwrap()[8..], expected.as_bytes(), "readRangeBin on {profile}");
                let temp = materialize_temp(&tauri::test::mock_app(), &state, ViewerMaterializeTempRequest {
                    source: "remote".into(),
                    path: "/f.txt".into(),
                    profile_id: Some(profile.into()),
                })
                .data
                .unwrap();
                assert_eq!(fs::read_to_string(&temp.path).unwrap(), expected, "materializeTemp on {profile}");
                let _ = fs::remove_file(&temp.path);
                let saved = save(&state, save_req(profile, &format!("saved to {profile}"), None, false));
                assert!(saved.ok, "{:?}", saved.error);
                assert_eq!(fs::read_to_string(root.join("f.txt")).unwrap(), format!("saved to {profile}"));
            }
            assert_eq!(fs::read_to_string(root_a.join("f.txt")).unwrap(), "saved to pa");
            assert_eq!(fs::read_to_string(root_b.join("f.txt")).unwrap(), "saved to pb");

            // The saved connection was changed to another server while a file from the old one is open.
            let port = |id: &str| state.session_pools.lock().unwrap()[id].profile.port;
            let here = format!("pb|user@127.0.0.1:{}", port("pb"));
            assert!(save(&state, save_req(&here, "saved to pb", None, false)).ok);
            let elsewhere = format!("pb|user@127.0.0.1:{}", port("pa"));
            let refused = save(&state, save_req(&elsewhere, "wrong server", None, true)).error.unwrap();
            assert!(refused.contains(&format!("now leads to user@127.0.0.1:{}", port("pb"))), "{refused}");
            assert_eq!(fs::read_to_string(root_b.join("f.txt")).unwrap(), "saved to pb");

            // B disconnects; A stays connected. Every call for B fails and nothing reaches A.
            crate::ssh::remove_session_pool_for_profile(&state, "pb");
            let saved = save(&state, save_req("pb", "lost?", None, false));
            assert_eq!(saved.error.as_deref(), Some("pb is not connected; reconnect and save again."));
            let opened = open(&state, ViewerOpenRequest { source: "remote".into(), path: "/f.txt".into(), profile_id: Some("pb".into()) });
            assert_eq!(opened.error.as_deref(), Some("pb is not connected; reconnect and try again."));
            let archive = crate::models::ArchiveOpenRequest { source: "remote".into(), path: "/f.zip".into(), profile_id: Some("pb".into()) };
            assert_eq!(crate::archive::open_archive(&state, archive).error.as_deref(), Some("pb is not connected; reconnect and try again."));
            assert_eq!(fs::read_to_string(root_a.join("f.txt")).unwrap(), "saved to pa", "A was written for B's tab");
            assert_eq!(fs::read_to_string(root_b.join("f.txt")).unwrap(), "saved to pb");
            assert!(!state.session_pools.lock().unwrap().contains_key("pb"), "B must not be reconnected silently");
        }

        #[test]
        fn a_refused_rename_keeps_the_server_file_and_leaves_no_temp() {
            let f = one(&["--fail-rename-into-place"]);
            fs::write(f.root.join("f.txt"), b"original").unwrap();
            let saved = save(&f.state, save_req(&f.profile, "new content", None, false));
            assert!(!saved.ok, "the save must fail");
            assert_eq!(fs::read_to_string(f.root.join("f.txt")).unwrap(), "original");
            assert_eq!(names_in(&f.root), ["f.txt"], "no temp or moved-aside file may stay");
        }

        #[test]
        fn a_refused_close_fails_the_save_and_keeps_the_server_file() {
            let f = one(&["--fail-close-matching", "firesend-edit-tmp"]);
            fs::write(f.root.join("f.txt"), b"original").unwrap();
            let saved = save(&f.state, save_req(&f.profile, "new content", None, false));
            let error = saved.error.unwrap_or_default();
            assert!(error.contains("Close"), "{error}");
            assert_eq!(fs::read_to_string(f.root.join("f.txt")).unwrap(), "original");
            assert_eq!(names_in(&f.root), ["f.txt"], "no temp file may stay");
        }

        #[test]
        fn a_server_save_replaces_the_file_and_keeps_its_mode() {
            let f = one(&[]);
            fs::write(f.root.join("f.txt"), b"original").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(f.root.join("f.txt"), fs::Permissions::from_mode(0o751)).unwrap();
            }
            let saved = save(&f.state, save_req(&f.profile, "new content", None, false));
            assert!(saved.ok, "{:?}", saved.error);
            assert_eq!(fs::read_to_string(f.root.join("f.txt")).unwrap(), "new content");
            assert_eq!(names_in(&f.root), ["f.txt"]);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(f.root.join("f.txt")).unwrap().permissions().mode() & 0o7777;
                assert_eq!(mode, 0o751, "mode not kept");
            }
            // A new file can be saved too (no original to compare or keep).
            let mut fresh = save_req(&f.profile, "brand new", None, false);
            fresh.path = "/fresh.txt".into();
            assert!(save(&f.state, fresh).ok);
            assert_eq!(fs::read_to_string(f.root.join("fresh.txt")).unwrap(), "brand new");
        }

        #[test]
        fn a_file_changed_on_the_server_since_it_was_opened_is_not_overwritten() {
            let f = one(&[]);
            fs::write(f.root.join("f.txt"), b"opened").unwrap();
            let opened = open(&f.state, ViewerOpenRequest {
                source: "remote".into(),
                path: "/f.txt".into(),
                profile_id: Some(f.profile.clone()),
            })
            .data
            .unwrap();
            assert!(opened.mtime.is_some(), "open must report the server mtime");
            let expected = Some((opened.mtime, opened.size));

            fs::write(f.root.join("f.txt"), b"changed by someone else").unwrap();
            let refused = save(&f.state, save_req(&f.profile, "mine", expected, false));
            assert_eq!(refused.error.as_deref(), Some("REMOTE_CHANGED: Changed on the server since you opened it."));
            assert_eq!(fs::read_to_string(f.root.join("f.txt")).unwrap(), "changed by someone else");
            assert_eq!(names_in(&f.root), ["f.txt"]);

            let forced = save(&f.state, save_req(&f.profile, "mine", expected, true));
            assert!(forced.ok, "{:?}", forced.error);
            assert_eq!(fs::read_to_string(f.root.join("f.txt")).unwrap(), "mine");
            // The save answers the new mtime and size, so the next save checks against them.
            let data = forced.data.unwrap();
            let next = Some((data["mtime"].as_u64(), data["size"].as_u64().unwrap()));
            assert_eq!(next.unwrap().1, 4);
            let again = save(&f.state, save_req(&f.profile, "mine again", next, false));
            assert!(again.ok, "{:?}", again.error);
            assert_eq!(fs::read_to_string(f.root.join("f.txt")).unwrap(), "mine again");
        }
    }
}
