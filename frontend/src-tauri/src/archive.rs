use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use bzip2::{read::MultiBzDecoder, write::BzEncoder, Compression as BzCompression};
use flate2::{read::MultiGzDecoder, write::GzEncoder, Compression as GzCompression};
use liblzma::{read::XzDecoder, write::XzEncoder};
use serde::Serialize;
use ssh2::{FileStat, Sftp};
use tempfile::NamedTempFile;

/// Round 39 item 14: our own temp names. On Windows, creating a file whose random `.tmpXXXXXX` name is already taken by
/// a folder fails with "Access is denied" (not "already exists"), which `tempfile` does not retry; test runs and other
/// programs leave `.tmp*` folders in %TEMP%. Files and folders get different prefixes, so a file name can only meet a
/// file (retried by `tempfile`).
fn temp_file() -> Result<NamedTempFile, String> {
    tempfile::Builder::new().prefix(".firesend-archive-").tempfile().map_err(|e| e.to_string())
}

fn temp_dir() -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new().prefix(".firesend-archive-dir-").tempdir().map_err(|e| e.to_string())
}
use walkdir::WalkDir;
use zip2::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};
use zstd::stream::{read::Decoder as ZstdDecoder, write::Encoder as ZstdEncoder};

use crate::{
    mcp::security::LocalPathGuard,
    models::{
        ApiResponse, ArchiveCreatePayload, ArchiveCreateRequest, ArchiveEntryPayload,
        ArchiveExtractPayload, ArchiveExtractRequest, ArchiveOpenPayload, ArchiveOpenRequest,
        ArchiveReadEntryPayload, ArchiveReadEntryRequest,
    },
    ssh,
    state::AppState,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    SevenZ,
    Gz,
    Bz2,
    Xz,
    Rar,
    Unsupported,
}

impl ArchiveKind {
    fn label(self) -> &'static str {
        match self {
            ArchiveKind::Zip => "zip",
            ArchiveKind::Tar => "tar",
            ArchiveKind::TarGz => "tar.gz",
            ArchiveKind::TarBz2 => "tar.bz2",
            ArchiveKind::TarXz => "tar.xz",
            ArchiveKind::TarZst => "tar.zst",
            ArchiveKind::SevenZ => "7z",
            ArchiveKind::Gz => "gz",
            ArchiveKind::Bz2 => "bz2",
            ArchiveKind::Xz => "xz",
            ArchiveKind::Rar => "rar",
            ArchiveKind::Unsupported => "unsupported",
        }
    }

    fn supports_create(self) -> bool {
        matches!(
            self,
            ArchiveKind::Zip
                | ArchiveKind::Tar
                | ArchiveKind::TarGz
                | ArchiveKind::TarBz2
                | ArchiveKind::TarXz
                | ArchiveKind::TarZst
                | ArchiveKind::SevenZ
        )
    }
}

struct MaterializedArchive {
    path: PathBuf,
    _temp: Option<Arc<NamedTempFile>>,
}

/// The last archive fetched from a server. Listing it, each preview and the extraction read the same copy while size
/// and time on the server stay the same (one stat instead of the whole file each time).
struct Downloaded {
    profile_id: String,
    path: String,
    stamp: (u64, u32),
    file: Arc<NamedTempFile>,
    used: Instant,
}

static DOWNLOADED: Mutex<Option<Downloaded>> = Mutex::new(None);
const KEEP_DOWNLOADED: Duration = Duration::from_secs(5 * 60);

/// Removes the kept copy; a file in use stays until its last reader is done.
pub fn forget_downloaded() {
    DOWNLOADED.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// The whole address counts, not only the saved connection's id: it may lead to another server by now.
fn downloaded(profile_id: &str, path: &str, stamp: (u64, u32)) -> Option<Arc<NamedTempFile>> {
    let mut slot = DOWNLOADED.lock().unwrap_or_else(|e| e.into_inner());
    let kept = slot.as_mut().filter(|d| d.profile_id == profile_id && d.path == path && d.stamp == stamp)?;
    kept.used = Instant::now();
    Some(Arc::clone(&kept.file))
}

fn keep_downloaded(profile_id: &str, path: &str, stamp: (u64, u32), file: &Arc<NamedTempFile>) {
    let kept = Downloaded { profile_id: profile_id.into(), path: path.into(), stamp, file: Arc::clone(file), used: Instant::now() };
    let old = DOWNLOADED.lock().unwrap_or_else(|e| e.into_inner()).replace(kept);
    // One thread waits as long as something is kept.
    if old.is_none() {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(30));
            let mut slot = DOWNLOADED.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().is_none_or(|d| d.used.elapsed() >= KEEP_DOWNLOADED) {
                slot.take();
                return;
            }
        });
    }
}

use crate::ssh::{active_profile_id, leads_back, LINK_LOOP, LINK_TO_NOTHING, SPECIAL_FILE};

fn classify_archive(path: &str) -> ArchiveKind {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        ArchiveKind::TarGz
    } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") {
        ArchiveKind::TarBz2
    } else if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        ArchiveKind::TarXz
    } else if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
        ArchiveKind::TarZst
    } else if lower.ends_with(".tar") {
        ArchiveKind::Tar
    } else if lower.ends_with(".zip") || lower.ends_with(".jar") {
        ArchiveKind::Zip
    } else if lower.ends_with(".7z") {
        ArchiveKind::SevenZ
    } else if lower.ends_with(".rar") {
        ArchiveKind::Rar
    } else if lower.ends_with(".gz") {
        ArchiveKind::Gz
    } else if lower.ends_with(".bz2") {
        ArchiveKind::Bz2
    } else if lower.ends_with(".xz") {
        ArchiveKind::Xz
    } else {
        ArchiveKind::Unsupported
    }
}

fn response_error<T: Serialize>(err: impl Into<String>) -> ApiResponse<T> {
    ApiResponse::err(err.into())
}

fn write_error<T: Serialize>(err: String) -> ApiResponse<T> {
    match err.strip_prefix(TARGET_EXISTS).and_then(|rest| rest.strip_prefix(": ")) {
        Some(message) => ApiResponse::err_with_code(TARGET_EXISTS, message),
        None => response_error(err),
    }
}

/// Shorter than listed is a broken read; a file that grew meanwhile (a log) is fine.
fn check_read_size(path: &str, expected: u64, actual: u64) -> Result<(), String> {
    if actual < expected {
        return Err(format!("Incomplete read of {path}: received {actual} bytes, expected {expected}"));
    }
    Ok(())
}

fn materialize_ssh2(state: &AppState, profile_id: &str, path: &str) -> Result<NamedTempFile, String> {
    ssh::with_transfer_sftp(state, profile_id, |sftp| {
        let mut temp = temp_file()?;
        let mut remote = sftp.open(Path::new(path)).map_err(|e| e.to_string())?;
        let size = remote.stat().map_err(|e| e.to_string())?.size.ok_or("Missing archive size")?;
        let read = io::copy(&mut remote, &mut temp).map_err(|e| e.to_string())?;
        check_read_size(path, size, read)?;
        temp.flush().map_err(|e| e.to_string())?;
        Ok(temp)
    })
}

fn materialize_archive(
    state: &AppState,
    source: &str,
    archive_path: &str,
    server: Option<&str>,
) -> Result<MaterializedArchive, String> {
    match source {
        "local" => {
            let path = PathBuf::from(archive_path);
            if !path.exists() {
                return Err("Local archive does not exist.".into());
            }
            Ok(MaterializedArchive { path, _temp: None })
        }
        "remote" => {
            let server = crate::viewer::pinned_profile(state, server, "try")?;
            let profile_id = crate::viewer::remote_profile(state, Some(&server), "try")?;
            // Read before the download: a change during it gives another stamp next time.
            let stamp = crate::transfer::queue::remote_stats(state, &profile_id, crate::sftp_pipeline::SSH_FXP_STAT, vec![archive_path.into()])
                .ok()
                .and_then(|mut replies| replies.pop()?.ok())
                .and_then(|attrs| Some((attrs.size?, attrs.mtime?)));
            if let Some(temp) = stamp.and_then(|stamp| downloaded(&server, archive_path, stamp)) {
                return Ok(MaterializedArchive { path: temp.path().to_path_buf(), _temp: Some(temp) });
            }
            let temp = if ssh::should_use_russh(state, &profile_id) {
                let archive_path_clone = archive_path.to_string();
                match crate::russh_client::with_russh_transfer_sftp_sync(state, &profile_id, |mut stream| async move {
                    let mut temp = temp_file()?;
                    if let Err(err) = crate::russh_client::russh_remote_read_file_to_writer(&mut stream, &archive_path_clone, &mut temp).await {
                        stream.discard();
                        return Err(err);
                    }
                    temp.flush().map_err(|e| e.to_string())?;
                    Ok(temp)
                }) {
                    Ok(t) => {
                        state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                        t
                    }
                    Err(err) => {
                        eprintln!("[CIRCUIT_BREAKER] russh materialize_archive failed ({err}); falling back to legacy ssh2 engine");
                        state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                        materialize_ssh2(state, &profile_id, archive_path)?
                    }
                }
            } else {
                materialize_ssh2(state, &profile_id, archive_path)?
            };
            let path = temp.path().to_path_buf();
            let temp = Arc::new(temp);
            if let Some(stamp) = stamp {
                keep_downloaded(&server, archive_path, stamp, &temp);
            }
            Ok(MaterializedArchive {
                path,
                _temp: Some(temp),
            })
        }
        _ => Err("Archive source must be remote or local.".into()),
    }
}

fn normalize_archive_path(raw: &str) -> Option<String> {
    // SECURITY: Reject any UNC paths (starting with \\ or //)
    if raw.starts_with("\\\\") || raw.starts_with("//") {
        return None;
    }

    // SECURITY: Reject any Windows drive-letter prefixes (e.g., C: or D:) at the start
    let mut chars = raw.chars();
    if let (Some(first_char), Some(':')) = (chars.next(), chars.next()) {
        if first_char.is_ascii_alphabetic() {
            return None;
        }
    }

    let trimmed = raw.replace('\\', "/");
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || segment.contains('\0') {
            return None;
        }
        // SECURITY: Reject any segment containing a colon on Windows.
        // On Windows, PathBuf::push() treats a segment starting with a drive
        // letter (e.g. "C:", "C:Windows") as an absolute root, silently
        // escaping the extraction directory (Zip-slip variant). A colon also
        // creates NTFS Alternate Data Streams (e.g. "file.txt:evil").
        if cfg!(target_os = "windows") && segment.contains(':') {
            return None;
        }
        parts.push(segment);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn safe_output_path(root: &Path, archive_path: &str) -> Result<PathBuf, String> {
    let normalized = normalize_archive_path(archive_path)
        .ok_or_else(|| format!("Archive entry has an unsafe path: {archive_path}"))?;
    let mut out = root.to_path_buf();
    for component in normalized.split('/') {
        // Windows rules per name: reserved device names and trailing dots/spaces get a `_` suffix.
        out.push(crate::transfer::types::local_name_for_remote(component)?);
    }
    Ok(out)
}

/// Opens a local file for reading; with a guard, the opened handle must be inside the MCP roots.
fn open_local(guard: Option<&LocalPathGuard>, path: &Path) -> Result<File, String> {
    match guard {
        Some(guard) => guard.open_read(path),
        None => File::open(path).map_err(|e| e.to_string()),
    }
}

fn archive_name_parent(path: &str) -> (String, String) {
    let normalized = normalize_archive_path(path).unwrap_or_default();
    let Some(index) = normalized.rfind('/') else {
        return (normalized, String::new());
    };
    (
        normalized.get(index + 1..).unwrap_or_default().to_string(),
        normalized.get(..index).unwrap_or_default().to_string(),
    )
}

fn entry_payload(path: &str, entry_type: &str, size: u64, modified: Option<i64>) -> Option<ArchiveEntryPayload> {
    let normalized = normalize_archive_path(path)?;
    let (name, parent) = archive_name_parent(&normalized);
    Some(ArchiveEntryPayload {
        path: normalized,
        name,
        parent,
        entry_type: entry_type.to_string(),
        size,
        modified,
    })
}

fn add_parent_dirs(entries: &mut Vec<ArchiveEntryPayload>) {
    let mut existing: HashSet<String> = entries
        .iter()
        .filter(|entry| entry.entry_type == "dir")
        .map(|entry| entry.path.clone())
        .collect();
    let paths: Vec<String> = entries.iter().map(|entry| entry.path.clone()).collect();
    for path in paths {
        let mut cursor = String::new();
        for segment in path.split('/').collect::<Vec<_>>().into_iter().take_while(|_| true) {
            if segment.is_empty() {
                continue;
            }
            let next = if cursor.is_empty() {
                segment.to_string()
            } else {
                format!("{cursor}/{segment}")
            };
            cursor = next.clone();
            if cursor == path {
                break;
            }
            if existing.insert(cursor.clone()) {
                let (name, parent) = archive_name_parent(&cursor);
                entries.push(ArchiveEntryPayload {
                    path: cursor.clone(),
                    name,
                    parent,
                    entry_type: "dir".into(),
                    size: 0,
                    modified: None,
                });
            }
        }
    }
}

fn sort_entries(entries: &mut Vec<ArchiveEntryPayload>) {
    add_parent_dirs(entries);
    entries.sort_by(|left, right| {
        left.parent
            .cmp(&right.parent)
            .then_with(|| left.entry_type.cmp(&right.entry_type))
            .then_with(|| left.name.to_ascii_lowercase().cmp(&right.name.to_ascii_lowercase()))
    });
    entries.dedup_by(|left, right| left.path == right.path && left.entry_type == right.entry_type);
}

fn source_name_from_archive(path: &Path, kind: ArchiveKind) -> String {
    let file_name = match path.file_name() {
        Some(v) => v.to_string_lossy(),
        None => return "decompressed".into(),
    };
    if let Some((name, extension)) = file_name.rsplit_once('.') {
        if !name.is_empty() && extension.eq_ignore_ascii_case(kind.label()) {
            return name.to_string();
        }
    }
    file_name.into_owned()
}

fn list_zip(path: &Path, guard: Option<&LocalPathGuard>) -> Result<Vec<ArchiveEntryPayload>, String> {
    let file = open_local(guard, path)?;
    let mut zip = ZipArchive::new(file).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for index in 0..zip.len() {
        // Raw: the list needs no password and no known compression.
        let file = zip.by_index_raw(index).map_err(|e| e.to_string())?;
        let raw = file.name().map_err(|e| e.to_string())?;
        let is_dir = file.is_dir() || raw.ends_with('/');
        let entry_type = if file.is_symlink() { "link" } else if is_dir { "dir" } else { "file" };
        if let Some(payload) = entry_payload(&raw, entry_type, file.size(), from_zip_time(file.last_modified())) {
            entries.push(payload);
        }
    }
    sort_entries(&mut entries);
    Ok(entries)
}

/// The unpacked bytes. A compressed file may be several streams in a row (`cat a.gz b.gz`, pbzip2, pixz): the plain
/// decoders end after the first one and report no error.
fn unpacked(kind: ArchiveKind, file: File) -> Result<Box<dyn Read>, String> {
    match kind {
        ArchiveKind::Tar => Ok(Box::new(file)),
        ArchiveKind::TarGz | ArchiveKind::Gz => Ok(Box::new(MultiGzDecoder::new(file))),
        ArchiveKind::TarBz2 | ArchiveKind::Bz2 => Ok(Box::new(MultiBzDecoder::new(file))),
        ArchiveKind::TarXz | ArchiveKind::Xz => Ok(Box::new(XzDecoder::new_multi_decoder(file))),
        ArchiveKind::TarZst => Ok(Box::new(ZstdDecoder::new(file).map_err(|e| e.to_string())?)),
        _ => Err("Unsupported stream archive.".into()),
    }
}

fn list_tar(path: &Path, kind: ArchiveKind, guard: Option<&LocalPathGuard>) -> Result<Vec<ArchiveEntryPayload>, String> {
    let file = open_local(guard, path)?;
    let reader = unpacked(kind, file)?;
    let mut archive = tar::Archive::new(reader);
    let mut entries = Vec::new();
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let header = entry.header();
        let size = header.size().unwrap_or_default();
        let modified = header.mtime().ok().and_then(|value| i64::try_from(value).ok());
        let path = entry
            .path()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        let kind = header.entry_type();
        let entry_type = if kind.is_symlink() || kind.is_hard_link() {
            "link"
        } else if kind.is_dir() {
            "dir"
        } else {
            "file"
        };
        if let Some(payload) = entry_payload(&path, entry_type, size, modified) {
            entries.push(payload);
        }
    }
    sort_entries(&mut entries);
    Ok(entries)
}

/// 7z link entry: a reparse point in the Windows attributes, or a unix mode (high 16 bits, flagged by 0x8000)
/// of type `S_IFLNK`.
fn sevenz_is_link(entry: &sevenz_rust2::ArchiveEntry) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const UNIX_EXTENSION: u32 = 0x8000;
    const S_IFMT: u32 = 0o170000;
    const S_IFLNK: u32 = 0o120000;
    let attrs = entry.windows_attributes;
    entry.has_windows_attributes
        && (attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 || (attrs & UNIX_EXTENSION != 0 && (attrs >> 16) & S_IFMT == S_IFLNK))
}

fn list_sevenz(path: &Path, guard: Option<&LocalPathGuard>) -> Result<Vec<ArchiveEntryPayload>, String> {
    let mut file = open_local(guard, path)?;
    let archive = sevenz_rust2::Archive::read(&mut file, &sevenz_rust2::Password::empty()).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for entry in archive.files {
        let entry_type = if sevenz_is_link(&entry) {
            "link"
        } else if entry.is_directory() {
            "dir"
        } else {
            "file"
        };
        let modified = entry
            .has_last_modified_date
            .then(|| SystemTime::from(entry.last_modified_date()))
            .and_then(|time| i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok());
        if let Some(payload) = entry_payload(entry.name(), entry_type, entry.size(), modified) {
            entries.push(payload);
        }
    }
    sort_entries(&mut entries);
    Ok(entries)
}

fn list_stream(path: &Path, kind: ArchiveKind) -> Result<Vec<ArchiveEntryPayload>, String> {
    let name = source_name_from_archive(path, kind);
    Ok(vec![ArchiveEntryPayload {
        path: name.clone(),
        name,
        parent: String::new(),
        entry_type: "file".into(),
        size: 0,
        modified: None,
    }])
}

fn list_archive(path: &Path, original: &Path, kind: ArchiveKind, guard: Option<&LocalPathGuard>) -> Result<Vec<ArchiveEntryPayload>, String> {
    match kind {
        ArchiveKind::Zip => list_zip(path, guard),
        ArchiveKind::Tar | ArchiveKind::TarGz | ArchiveKind::TarBz2 | ArchiveKind::TarXz | ArchiveKind::TarZst => {
            list_tar(path, kind, guard)
        }
        ArchiveKind::SevenZ => list_sevenz(path, guard),
        ArchiveKind::Gz | ArchiveKind::Bz2 | ArchiveKind::Xz => list_stream(original, kind),
        ArchiveKind::Rar => Err("RAR archives are not supported in this build because only pure Rust archive readers are allowed.".into()),
        ArchiveKind::Unsupported => Err("Unsupported archive format.".into()),
    }
}

fn selected_match(path: &str, selected: &HashSet<String>) -> bool {
    if selected.is_empty() {
        return true;
    }
    // The entry itself or a folder above it; a look at every chosen name took minutes for thousands of them.
    selected.contains(path) || path.match_indices('/').any(|(end, _)| selected.contains(&path[..end]))
}

fn create_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Where the entries go, and what became of them.
struct Extraction<'a> {
    root: &'a Path,
    skipped: &'a mut Vec<String>,
    written: HashSet<PathBuf>,
}

impl Extraction<'_> {
    /// Writes one file with its time from the archive. An entry whose name another one took already (letter case on
    /// Windows, names Windows changes) is read to its end and reported, never written over the first.
    fn file(&mut self, entry_path: &str, reader: &mut dyn Read, modified: Option<SystemTime>) -> Result<(), String> {
        let out_path = safe_output_path(self.root, entry_path)?;
        if self.written.contains(&out_path) || fs::symlink_metadata(&out_path).is_ok() {
            io::copy(reader, &mut io::sink()).map_err(|e| e.to_string())?;
            self.skipped.push(format!("{entry_path}: another entry has the same name on this system"));
            return Ok(());
        }
        create_parent(&out_path)?;
        let mut out = File::create(&out_path).map_err(|e| e.to_string())?;
        io::copy(reader, &mut out).map_err(|e| e.to_string())?;
        if let Some(time) = modified {
            let _ = out.set_modified(time);
        }
        self.written.insert(out_path);
        Ok(())
    }

    fn folder(&mut self, entry_path: &str) -> Result<(), String> {
        fs::create_dir_all(safe_output_path(self.root, entry_path)?).map_err(|e| e.to_string())
    }
}

fn unix_time(secs: i64) -> Option<SystemTime> {
    u64::try_from(secs).ok().filter(|secs| *secs > 0).map(|secs| UNIX_EPOCH + Duration::from_secs(secs))
}

/// ZIP keeps the local wall clock, from 1980 on, without a time zone.
pub(crate) fn zip_time(mtime: Option<i64>) -> zip2::DateTime {
    use chrono::{Datelike, Local, TimeZone, Timelike};
    mtime
        .and_then(|secs| Local.timestamp_opt(secs, 0).earliest())
        .and_then(|t| {
            let year = u16::try_from(t.year()).ok()?;
            zip2::DateTime::from_date_and_time(year, t.month() as u8, t.day() as u8, t.hour() as u8, t.minute() as u8, t.second() as u8).ok()
        })
        .unwrap_or_default()
}

/// The time of a ZIP entry; an entry without one says 1980-01-01.
fn from_zip_time(time: Option<zip2::DateTime>) -> Option<i64> {
    use chrono::{Local, TimeZone};
    let t = time.filter(|t| *t != zip2::DateTime::default())?;
    Local
        .with_ymd_and_hms(t.year().into(), t.month().into(), t.day().into(), t.hour().into(), t.minute().into(), t.second().into())
        .earliest()
        .map(|t| t.timestamp())
}

fn file_time(path: &Path) -> Option<i64> {
    let age = fs::metadata(path).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(age.as_secs()).ok()
}

fn extract_zip(path: &Path, out: &mut Extraction<'_>, selected: &HashSet<String>, guard: Option<&LocalPathGuard>) -> Result<(), String> {
    let file = open_local(guard, path)?;
    let mut zip = ZipArchive::new(file).map_err(|e| e.to_string())?;
    for index in 0..zip.len() {
        let mut file = zip.by_index(index).map_err(|e| e.to_string())?;
        let name = file.name().map_err(|e| e.to_string())?.into_owned();
        let Some(entry_path) = normalize_archive_path(&name) else {
            out.skipped.push(format!("{name}: unsafe path"));
            continue;
        };
        if !selected_match(&entry_path, selected) {
            continue;
        }
        if file.is_symlink() {
            out.skipped.push(format!("{entry_path}: link entry"));
            continue;
        }
        if file.is_dir() || name.ends_with('/') {
            out.folder(&entry_path)?;
        } else {
            let modified = from_zip_time(file.last_modified()).and_then(unix_time);
            out.file(&entry_path, &mut file, modified)?;
        }
    }
    Ok(())
}

fn extract_tar(
    path: &Path,
    kind: ArchiveKind,
    out: &mut Extraction<'_>,
    selected: &HashSet<String>,
    guard: Option<&LocalPathGuard>,
) -> Result<(), String> {
    let file = open_local(guard, path)?;
    let reader = unpacked(kind, file)?;
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let raw_path = entry.path().map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
        let Some(entry_path) = normalize_archive_path(&raw_path) else {
            out.skipped.push(format!("{raw_path}: unsafe path"));
            continue;
        };
        if !selected_match(&entry_path, selected) {
            continue;
        }
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            out.skipped.push(format!("{entry_path}: link entry"));
            continue;
        }
        if entry_type.is_dir() {
            out.folder(&entry_path)?;
        } else {
            let modified = entry.header().mtime().ok().and_then(|secs| i64::try_from(secs).ok()).and_then(unix_time);
            out.file(&entry_path, &mut entry, modified)?;
        }
    }
    Ok(())
}

fn extract_sevenz(path: &Path, out: &mut Extraction<'_>, selected: &HashSet<String>, guard: Option<&LocalPathGuard>) -> Result<(), String> {
    // Read from the one opened (and, with a guard, handle-checked) file: never reopened by name.
    let file = open_local(guard, path)?;
    let mut sevenz = sevenz_rust2::ArchiveReader::new(file, sevenz_rust2::Password::empty()).map_err(|e| e.to_string())?;
    sevenz.for_each_entries(|entry, reader| {
        // Entries of a solid block share one stream: an entry not written is still read to its end.
        let pass_over = |reader: &mut dyn Read| io::copy(reader, &mut io::sink()).map(|_| true).map_err(sevenz_rust2::Error::from);
        let Some(entry_path) = normalize_archive_path(entry.name()) else {
            out.skipped.push(format!("{}: unsafe path", entry.name()));
            return pass_over(reader);
        };
        if !selected_match(&entry_path, selected) {
            return pass_over(reader);
        }
        if sevenz_is_link(entry) {
            out.skipped.push(format!("{entry_path}: link entry"));
            return pass_over(reader);
        }
        let done = if entry.is_directory() {
            out.folder(&entry_path)
        } else {
            let modified = entry.has_last_modified_date.then(|| SystemTime::from(entry.last_modified_date()));
            out.file(&entry_path, reader, modified)
        };
        done.map(|()| true).map_err(|e| sevenz_rust2::Error::Other(e.into()))
    })
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn extract_stream(
    path: &Path,
    original: &Path,
    kind: ArchiveKind,
    out: &mut Extraction<'_>,
    selected: &HashSet<String>,
    guard: Option<&LocalPathGuard>,
) -> Result<(), String> {
    let entry_name = source_name_from_archive(original, kind);
    if !selected.is_empty() && !selected.contains(&entry_name) {
        return Ok(());
    }
    let input = open_local(guard, path)?;
    out.file(&entry_name, &mut unpacked(kind, input)?, None)
}

/// `guard` checks the archive file as it is opened; `skipped` collects entries not written (unsafe names, links).
fn extract_archive_to_dir(
    path: &Path,
    original: &Path,
    kind: ArchiveKind,
    out_dir: &Path,
    entries: &[String],
    guard: Option<&LocalPathGuard>,
    skipped: &mut Vec<String>,
) -> Result<u64, String> {
    let selected: HashSet<String> = entries.iter().filter_map(|entry| normalize_archive_path(entry)).collect();
    if selected.is_empty() && !entries.is_empty() {
        // An empty selection means everything.
        return Err("None of the chosen entries has a safe path; nothing was extracted.".into());
    }
    let mut extraction = Extraction { root: out_dir, skipped, written: HashSet::new() };
    let out = &mut extraction;
    match kind {
        ArchiveKind::Zip => extract_zip(path, out, &selected, guard),
        ArchiveKind::Tar | ArchiveKind::TarGz | ArchiveKind::TarBz2 | ArchiveKind::TarXz | ArchiveKind::TarZst => {
            extract_tar(path, kind, out, &selected, guard)
        }
        ArchiveKind::SevenZ => extract_sevenz(path, out, &selected, guard),
        ArchiveKind::Gz | ArchiveKind::Bz2 | ArchiveKind::Xz => extract_stream(path, original, kind, out, &selected, guard),
        ArchiveKind::Rar => Err("RAR archives are not supported in this build because only pure Rust archive readers are allowed.".into()),
        ArchiveKind::Unsupported => Err("Unsupported archive format.".into()),
    }?;
    Ok(extraction.written.len() as u64)
}

fn remote_join(base: &str, name: &str) -> String {
    let base = if base.is_empty() { "/" } else { base };
    let name = name.trim_matches('/');
    if base == "/" {
        format!("/{name}")
    } else {
        format!("{}/{}", base.trim_end_matches('/'), name)
    }
}

/// A path below the extraction folder in server form. Off Windows a backslash is part of the name.
fn remote_relative(relative: &Path) -> String {
    relative.components().map(|part| part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

fn upload_dir_to_remote(sftp: &Sftp, local_root: &Path, remote_dest: &str, overwrite: bool) -> Result<(), String> {
    ssh::create_remote_parent_dirs(sftp, remote_dest)?;
    for entry in WalkDir::new(local_root) {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let relative = path.strip_prefix(local_root).map_err(|e| e.to_string())?;
        if relative.as_os_str().is_empty() {
            continue;
        }
        let remote_path = remote_join(remote_dest, &remote_relative(relative));
        if entry.file_type().is_dir() {
            ssh::create_remote_parent_dirs(sftp, &remote_path)?;
        } else {
            upload_file_to_remote(sftp, path, &remote_path, overwrite)?;
        }
    }
    Ok(())
}

/// Files under way at the same time, each on its own channel of the pool's connection: a small file costs 4-7 round trips.
const FILES_AT_ONCE: usize = 4;

/// `local_root` was made for this upload: a file that has been sent is removed from it.
async fn upload_dir_to_remote_russh(pool: &Arc<crate::state::SessionPool>, local_root: &Path, remote_dest: &str, overwrite: bool) -> Result<(), String> {
    let mut folders = vec![remote_dest.to_string()];
    let mut files = Vec::new();
    // The bulk creation does not say what failed. A missing folder shows when a file goes into it; an empty one is
    // checked by itself.
    let mut empty = HashSet::from([remote_dest.to_string()]);
    for entry in WalkDir::new(local_root).min_depth(1) {
        let entry = entry.map_err(|e| e.to_string())?;
        let relative = entry.path().strip_prefix(local_root).map_err(|e| e.to_string())?;
        let remote_path = remote_join(remote_dest, &remote_relative(relative));
        let parent = relative.parent().filter(|parent| !parent.as_os_str().is_empty());
        empty.remove(&parent.map_or(remote_dest.to_string(), |parent| remote_join(remote_dest, &remote_relative(parent))));
        if entry.file_type().is_dir() {
            empty.insert(remote_path.clone());
            folders.push(remote_path);
        } else {
            files.push((entry.path().to_path_buf(), remote_path));
        }
    }
    crate::transfer::upload::prepare_remote_upload_dirs_pipelined(pool, &folders).await?;
    if !empty.is_empty() {
        let mut stream = crate::russh_client::russh_pool_checkout_sftp(pool).await?;
        for folder in empty {
            crate::russh_client::russh_create_remote_parent_dirs(&mut stream, &folder).await?;
        }
    }
    let mut files = files.into_iter();
    let mut running = tokio::task::JoinSet::new();
    let mut failed = None;
    loop {
        // After an error the files under way are waited for: a task stopped half way leaves answers on its channel,
        // and the other engine must not meet them on the same files.
        while failed.is_none() && running.len() < FILES_AT_ONCE {
            let Some((local, remote)) = files.next() else { break };
            let pool = Arc::clone(pool);
            running.spawn(async move {
                let mut stream = crate::russh_client::russh_pool_checkout_sftp(&pool).await?;
                let result = upload_file_to_remote_russh(&mut stream, &local, &remote, overwrite).await;
                match &result {
                    // Unpacked copies only: what is left is what the other engine has to send, should this one fail.
                    Ok(()) => drop(fs::remove_file(&local)),
                    Err(_) => stream.discard(),
                }
                result
            });
        }
        match running.join_next().await {
            Some(done) => {
                if let Err(e) = done.map_err(|e| e.to_string()).and_then(|result| result) {
                    failed.get_or_insert(e);
                }
            }
            None => return failed.map_or(Ok(()), Err),
        }
    }
}

/// With a guard, every folder and file is created through it, so a junction inside the destination that
/// leads outside the MCP roots is refused before anything is written through it.
fn copy_dir_to_local(local_root: &Path, destination: &Path, guard: Option<&LocalPathGuard>, overwrite: bool) -> Result<(), String> {
    match guard {
        Some(guard) => guard.create_dir_all(destination)?,
        None => fs::create_dir_all(destination).map_err(|e| e.to_string())?,
    }
    for entry in WalkDir::new(local_root).min_depth(1) {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let target = destination.join(path.strip_prefix(local_root).map_err(|e| e.to_string())?);
        match (entry.file_type().is_dir(), guard) {
            (true, Some(guard)) => guard.create_dir_all(&target)?,
            (true, None) => fs::create_dir_all(&target).map_err(|e| e.to_string())?,
            (false, _) => copy_to_local(path, &target, guard, overwrite)?,
        }
    }
    Ok(())
}

/// Copies with the file time. The copy takes the name only when it is complete, so a full disk never costs a file that
/// is being replaced. Without `overwrite` a file that came after the check stays too.
fn copy_to_local(source: &Path, target: &Path, guard: Option<&LocalPathGuard>, overwrite: bool) -> Result<(), String> {
    let mut input = File::open(source).map_err(|e| e.to_string())?;
    let modified = input.metadata().and_then(|meta| meta.modified()).ok();
    let mut write = |out: &mut File| {
        io::copy(&mut input, out).map_err(|e| e.to_string())?;
        if let Some(time) = modified {
            let _ = out.set_modified(time);
        }
        Ok::<_, String>(())
    };
    let temp = target.with_file_name(format!(".firesend-archive-{}", uuid::Uuid::new_v4().simple()));
    let place = |guard: Option<&LocalPathGuard>| {
        if !overwrite && fs::symlink_metadata(target).is_ok() {
            return refuse_existing(&[path_file_name(&target.to_string_lossy())], &target.parent().unwrap_or(target).to_string_lossy());
        }
        match guard {
            Some(guard) => {
                let (from, to) = (guard.hold_ancestors(&temp, false)?, guard.hold_ancestors(target, false)?);
                if overwrite { from.rename_to(&temp, &to, target) } else { from.rename_new(&temp, &to, target) }
            }
            None if overwrite => fs::rename(&temp, target),
            None => crate::transfer::mcp_guard::rename_new(&temp, target),
        }
        .or_else(|e| match e.kind() {
            io::ErrorKind::AlreadyExists if !overwrite => {
                refuse_existing(&[path_file_name(&target.to_string_lossy())], &target.parent().unwrap_or(target).to_string_lossy())
            }
            _ => Err(format!("Could not write {}: {e}", target.display())),
        })
    };
    let result = match guard {
        Some(guard) => guard.create_file(&temp).and_then(|mut out| write(&mut out)),
        None => create_parent(target).and_then(|()| File::create_new(&temp).map_err(|e| e.to_string())).and_then(|mut out| write(&mut out)),
    }
    .and_then(|()| place(guard));
    if result.is_err() && guard.is_none_or(|guard| guard.check(&temp).is_ok()) {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// The code of an answer that names files which are already there.
pub const TARGET_EXISTS: &str = "ARCHIVE_TARGET_EXISTS";

fn refuse_existing(existing: &[String], place: &str) -> Result<(), String> {
    if existing.is_empty() {
        return Ok(());
    }
    let shown = existing.iter().take(5).map(String::as_str).collect::<Vec<_>>().join(", ");
    let more = if existing.len() > 5 { format!(" and {} more", existing.len() - 5) } else { String::new() };
    Err(format!("{TARGET_EXISTS}: Already in {place}: {shown}{more}. Nothing was changed."))
}

/// Which of `paths` exist on the server. An answer that is neither yes nor no is an error: nothing may be replaced
/// because a check failed.
fn existing_remote(state: &AppState, profile_id: &str, paths: &[String]) -> Result<Vec<usize>, String> {
    let replies = crate::transfer::queue::remote_stats(state, profile_id, crate::sftp_pipeline::SSH_FXP_LSTAT, paths.to_vec())?;
    let mut found = Vec::new();
    for (index, reply) in replies.into_iter().enumerate() {
        match reply {
            Ok(_) => found.push(index),
            // "no such file", "no such path"
            Err((2 | 10, _)) => {}
            Err((code, message)) => return Err(format!("Could not check {} on the server (code {code}): {message}", paths[index])),
        }
    }
    Ok(found)
}

/// Refuses an extraction that would replace files. Folders are shared, as with any extraction.
fn refuse_replacing(state: &AppState, extracted: &Path, request: &ArchiveExtractRequest) -> Result<(), String> {
    let mut names = Vec::new();
    for entry in WalkDir::new(extracted).min_depth(1) {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().is_dir() {
            names.push(entry.path().strip_prefix(extracted).map_err(|e| e.to_string())?.to_path_buf());
        }
    }
    let existing: Vec<String> = if request.destination_source == "remote" {
        let targets: Vec<String> = names.iter().map(|name| remote_join(&request.destination, &remote_relative(name))).collect();
        existing_remote(state, &crate::viewer::remote_profile(state, request.profile_id.as_deref(), "try")?, &targets)?.into_iter().map(|index| remote_relative(&names[index])).collect()
    } else {
        let root = Path::new(&request.destination);
        names.iter().filter(|name| fs::symlink_metadata(root.join(name)).is_ok()).map(|name| remote_relative(name)).collect()
    };
    refuse_existing(&existing, &request.destination)
}

fn path_file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "item".to_string())
}

fn remote_is_dir(stat: &FileStat) -> bool {
    crate::ssh::is_dir_mode(stat.perm.unwrap_or_default())
}

/// One server entry to archive: a folder or a file, with its name inside the archive.
#[derive(Debug, Clone)]
struct RemoteArchiveItem {
    remote: String,
    name: String,
    is_dir: bool,
    mtime: Option<i64>,
    mode: Option<u32>,
}

/// Something still to look at: `above` are the real folders it lies in, to notice a link that leads back into one.
struct RemoteSource {
    remote: String,
    name: String,
    above: Vec<String>,
}

fn remote_sources(source_paths: &[String]) -> Vec<RemoteSource> {
    source_paths.iter().map(|path| RemoteSource { remote: path.clone(), name: path_file_name(path), above: Vec::new() }).collect()
}

/// Everything below the sources, folders before what is in them. Links are followed; one that leads nowhere or back
/// into a folder above it, and what is no file, is left out and named in `skipped`.
async fn collect_remote_russh(
    stream: &mut crate::russh_client::RusshSftpStream,
    source_paths: &[String],
    skipped: &mut Vec<String>,
) -> Result<Vec<RemoteArchiveItem>, String> {
    use crate::russh_client::{russh_remote_realpath, russh_remote_stat, russh_walk_tree_multiplexed_bfs};
    let mut todo = remote_sources(source_paths);
    let mut items = Vec::new();
    while let Some(source) = todo.pop() {
        let stat = match russh_remote_stat(stream, &source.remote).await {
            Ok(stat) => stat,
            // Only a link inside a folder has folders above it.
            Err(e) if !source.above.is_empty() && e.contains("(code 2)") => {
                skipped.push(format!("{}: {LINK_TO_NOTHING}", source.remote));
                continue;
            }
            Err(e) => return Err(e),
        };
        let item = |is_dir| RemoteArchiveItem {
            remote: source.remote.clone(),
            name: source.name.clone(),
            is_dir,
            mtime: Some(stat.mtime),
            mode: stat.permissions,
        };
        if stat.entry_type != "d" {
            match stat.entry_type.as_str() {
                "s" => skipped.push(format!("{}: {SPECIAL_FILE}", source.remote)),
                _ => items.push(item(false)),
            }
            continue;
        }
        let real = russh_remote_realpath(stream, &source.remote).await?;
        if leads_back(&real, &source.above) {
            skipped.push(format!("{}: {LINK_LOOP}", source.remote));
            continue;
        }
        items.push(item(true));
        let tree = russh_walk_tree_multiplexed_bfs(stream, &source.remote).await?;
        if let Some((_, error)) = tree.unreadable.into_iter().next() {
            return Err(error);
        }
        let root = source.remote.trim_end_matches('/');
        for entry in tree.entries {
            let below = entry.path.strip_prefix(root).unwrap_or(&entry.path).trim_start_matches('/').to_string();
            let name = format!("{}/{below}", source.name);
            match entry.entry_type.as_str() {
                "l" => {
                    let folder = below.rsplit_once('/').map_or("", |(folder, _)| folder);
                    let mut above = source.above.clone();
                    above.push(remote_join(&real, folder).trim_end_matches('/').to_string());
                    todo.push(RemoteSource { remote: entry.path, name, above });
                }
                "s" => skipped.push(format!("{}: {SPECIAL_FILE}", entry.path)),
                kind => items.push(RemoteArchiveItem {
                    is_dir: kind == "d",
                    remote: entry.path,
                    name,
                    mtime: Some(entry.mtime),
                    mode: entry.permissions,
                }),
            }
        }
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(items)
}

/// `collect_remote_russh` on the older engine.
fn collect_remote_ssh2(sftp: &Sftp, source_paths: &[String], skipped: &mut Vec<String>) -> Result<Vec<RemoteArchiveItem>, String> {
    let mut todo = remote_sources(source_paths);
    let mut items = Vec::new();
    while let Some(source) = todo.pop() {
        let stat = match ssh::stat_found(sftp, &source.remote)? {
            Some(stat) => stat,
            None if source.above.is_empty() => return Err(format!("{} does not exist.", source.remote)),
            None => {
                skipped.push(format!("{}: {LINK_TO_NOTHING}", source.remote));
                continue;
            }
        };
        if ssh::is_special_mode(stat.perm.unwrap_or(0)) {
            skipped.push(format!("{}: {SPECIAL_FILE}", source.remote));
            continue;
        }
        let is_dir = remote_is_dir(&stat);
        if is_dir {
            let Some(above) = ssh::enter_folder(sftp, &source.remote, false, &source.above) else {
                skipped.push(format!("{}: {LINK_LOOP}", source.remote));
                continue;
            };
            for (name, remote, _) in ssh::list_children(sftp, &source.remote)? {
                todo.push(RemoteSource { remote, name: format!("{}/{name}", source.name), above: above.clone() });
            }
        }
        items.push(RemoteArchiveItem {
            remote: source.remote,
            name: source.name,
            is_dir,
            mtime: stat.mtime.and_then(|t| i64::try_from(t).ok()),
            mode: stat.perm,
        });
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(items)
}

/// A TAR file with its compression.
enum TarOut {
    Plain(File),
    Gz(GzEncoder<File>),
    Bz2(BzEncoder<File>),
    Xz(XzEncoder<File>),
    Zst(ZstdEncoder<'static, File>),
}

impl TarOut {
    fn new(kind: ArchiveKind, file: File) -> Result<Self, String> {
        Ok(match kind {
            ArchiveKind::Tar => Self::Plain(file),
            ArchiveKind::TarGz => Self::Gz(GzEncoder::new(file, GzCompression::default())),
            ArchiveKind::TarBz2 => Self::Bz2(BzEncoder::new(file, BzCompression::default())),
            ArchiveKind::TarXz => Self::Xz(XzEncoder::new(file, 6)),
            ArchiveKind::TarZst => Self::Zst(ZstdEncoder::new(file, 0).map_err(|e| e.to_string())?),
            _ => return Err("Unsupported TAR variant.".into()),
        })
    }

    fn finish(self) -> Result<(), String> {
        match self {
            Self::Plain(file) => Ok(file),
            Self::Gz(out) => out.finish(),
            Self::Bz2(out) => out.finish(),
            Self::Xz(out) => out.finish(),
            Self::Zst(out) => out.finish(),
        }
        .map(drop)
        .map_err(|e| e.to_string())
    }

    fn inner(&mut self) -> &mut dyn Write {
        match self {
            Self::Plain(out) => out,
            Self::Gz(out) => out,
            Self::Bz2(out) => out,
            Self::Xz(out) => out,
            Self::Zst(out) => out,
        }
    }
}

impl Write for TarOut {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner().flush()
    }
}

/// Takes the entries of a server folder in order, whatever the archive format.
enum RemoteArchiveWriter {
    Zip(Box<ZipWriter<File>>, SimpleFileOptions),
    SevenZ(Box<sevenz_rust2::ArchiveWriter<File>>),
    Tar(Box<tar::Builder<TarOut>>),
}

impl RemoteArchiveWriter {
    fn create(path: &Path, kind: ArchiveKind, zip_level: Option<i64>) -> Result<Self, String> {
        let file = File::create(path).map_err(|e| e.to_string())?;
        Ok(match kind {
            ArchiveKind::Zip => Self::Zip(Box::new(ZipWriter::new(file)), zip_options(zip_level)),
            ArchiveKind::SevenZ => Self::SevenZ(Box::new(sevenz_rust2::ArchiveWriter::new(file).map_err(|e| e.to_string())?)),
            _ => Self::Tar(Box::new(tar::Builder::new(TarOut::new(kind, file)?))),
        })
    }

    /// `size` and `data`: the content as it was opened; ignored for a folder. A file that grows meanwhile ends at `size`.
    fn add(&mut self, item: &RemoteArchiveItem, size: u64, data: &mut dyn Read) -> Result<(), String> {
        let mut data = Counted(data.take(size), 0);
        match self {
            Self::Zip(zip, options) => {
                let options = zip_entry_options(*options, size, item.mtime, item.mode);
                if item.is_dir {
                    return zip.add_directory(format!("{}/", item.name), options).map_err(|e| e.to_string());
                }
                zip.start_file(item.name.as_str(), options).map_err(|e| e.to_string())?;
                io::copy(&mut data, zip).map_err(|e| e.to_string())?;
            }
            // 7z makes folders from the file paths.
            Self::SevenZ(_) if item.is_dir => return Ok(()),
            Self::SevenZ(writer) => {
                let mut entry = sevenz_rust2::ArchiveEntry::new();
                entry.name = item.name.replace('\\', "/");
                entry.size = size;
                entry.has_stream = true;
                set_sevenz_time(&mut entry, item.mtime);
                writer.push_archive_entry(entry, Some(&mut data)).map_err(|e| e.to_string())?;
            }
            Self::Tar(builder) => {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(if item.is_dir { tar::EntryType::Directory } else { tar::EntryType::Regular });
                header.set_size(if item.is_dir { 0 } else { size });
                header.set_mode(item.mode.map_or(if item.is_dir { 0o755 } else { 0o644 }, |mode| mode & 0o777));
                header.set_mtime(item.mtime.and_then(|time| u64::try_from(time).ok()).unwrap_or(0));
                header.set_cksum();
                if item.is_dir {
                    return builder.append_data(&mut header, &item.name, io::empty()).map_err(|e| e.to_string());
                }
                builder.append_data(&mut header, &item.name, &mut data).map_err(|e| e.to_string())?;
            }
        }
        check_read_size(&item.remote, size, data.1)
    }

    fn finish(self) -> Result<(), String> {
        match self {
            Self::Zip(zip, _) => zip.finish().map(drop).map_err(|e| e.to_string()),
            Self::SevenZ(writer) => writer.finish().map(drop).map_err(|e| e.to_string()),
            Self::Tar(builder) => builder.into_inner().map_err(|e| e.to_string())?.finish(),
        }
    }
}

/// Counts what was read through it.
struct Counted<R>(R, u64);

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1 += n as u64;
        Ok(n)
    }
}

/// A server file as it is read: pieces, each with the size the file had when opened. A file that cannot be read ends
/// with the error.
pub(crate) type RemotePieces = tokio::sync::mpsc::Receiver<Result<(u64, Vec<u8>), String>>;

/// Starts reading a file on a channel of its own; it ends when nobody receives any more.
fn read_remote(pool: &Arc<crate::state::SessionPool>, remote: String, piece: u64) -> RemotePieces {
    use crate::russh_client::{russh_pool_checkout_sftp, russh_remote_send_file};
    let (send, pieces) = tokio::sync::mpsc::channel(1);
    let pool = Arc::clone(pool);
    tokio::spawn(async move {
        let result = match russh_pool_checkout_sftp(&pool).await {
            Ok(mut stream) => {
                let result = tokio::select! {
                    result = russh_remote_send_file(&mut stream, &remote, piece, &send) => result,
                    () = send.closed() => Err("Nobody waits for this file any more.".into()),
                };
                if result.is_err() {
                    stream.discard();
                }
                result
            }
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            let _ = send.send(Err(e)).await;
        }
    });
    pieces
}

/// The files in order, `FILES_AT_ONCE` of them read at the same time. The pieces are small enough that a slow
/// connection still shows progress.
pub(crate) fn read_ahead(state: &Arc<AppState>, profile_id: &str, files: Vec<String>) -> tokio::sync::mpsc::Receiver<RemotePieces> {
    let (queue, queued) = tokio::sync::mpsc::channel(FILES_AT_ONCE - 1);
    let (state, profile_id) = (Arc::clone(state), profile_id.to_string());
    std::thread::spawn(move || {
        let reading = queue.clone();
        let result = crate::russh_client::with_russh_pool_sync(&state, &profile_id, |pool| async move {
            for remote in files {
                let Ok(slot) = reading.reserve().await else { break };
                slot.send(read_remote(&pool, remote, 2 * 1024 * 1024));
            }
            Ok(())
        });
        if let Err(err) = result {
            let (send, pieces) = tokio::sync::mpsc::channel(1);
            let _ = send.try_send(Err(err));
            let _ = queue.blocking_send(pieces);
        }
    });
    queued
}

/// A server file on its way to the archive writer: the size it had when opened, then its bytes.
struct RemoteContent {
    chunks: RemotePieces,
    now: io::Cursor<Vec<u8>>,
}

impl Read for RemoteContent {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.now.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            match self.chunks.blocking_recv() {
                Some(Ok((_, data))) => self.now = io::Cursor::new(data),
                Some(Err(e)) => return Err(io::Error::other(e)),
                None => return Ok(0),
            }
        }
    }
}

/// Reads up to `FILES_AT_ONCE` files at the same time; a thread of its own packs them in order.
async fn archive_remote_russh(
    pool: &Arc<crate::state::SessionPool>,
    source_paths: &[String],
    temp_path: &Path,
    kind: ArchiveKind,
    zip_level: Option<i64>,
) -> Result<Vec<String>, String> {
    use crate::russh_client::russh_pool_checkout_sftp;
    let mut skipped = Vec::new();
    let mut stream = russh_pool_checkout_sftp(pool).await?;
    let items = match collect_remote_russh(&mut stream, source_paths, &mut skipped).await {
        Ok(items) => items,
        Err(e) => {
            stream.discard();
            return Err(e);
        }
    };
    drop(stream);
    // One is being packed, the others wait here.
    let (queue, mut queued) = tokio::sync::mpsc::channel::<(RemoteArchiveItem, Option<RemoteContent>)>(FILES_AT_ONCE - 1);
    let temp_path = temp_path.to_path_buf();
    let writing = tokio::task::spawn_blocking(move || {
        let mut writer = RemoteArchiveWriter::create(&temp_path, kind, zip_level)?;
        while let Some((item, content)) = queued.blocking_recv() {
            let Some(mut content) = content else {
                writer.add(&item, 0, &mut io::empty())?;
                continue;
            };
            let (size, first) = content.chunks.blocking_recv().ok_or("A file could not be read: its task ended early.")??;
            content.now = io::Cursor::new(first);
            writer.add(&item, size, &mut content)?;
        }
        writer.finish()
    });
    for item in items {
        // `queue` refuses when the writer ended with an error; the readers then find their receiver gone and stop.
        if item.is_dir {
            if queue.send((item, None)).await.is_err() {
                break;
            }
            continue;
        }
        let Ok(slot) = queue.reserve().await else { break };
        let chunks = read_remote(pool, item.remote.clone(), 8 * 1024 * 1024);
        slot.send((item, Some(RemoteContent { chunks, now: io::Cursor::default() })));
    }
    drop(queue);
    writing.await.map_err(|e| e.to_string())??;
    Ok(skipped)
}

fn archive_remote_ssh2(
    sftp: &Sftp,
    source_paths: &[String],
    temp_path: &Path,
    kind: ArchiveKind,
    zip_level: Option<i64>,
) -> Result<Vec<String>, String> {
    let mut skipped = Vec::new();
    let items = collect_remote_ssh2(sftp, source_paths, &mut skipped)?;
    let mut writer = RemoteArchiveWriter::create(temp_path, kind, zip_level)?;
    for item in &items {
        if item.is_dir {
            writer.add(item, 0, &mut io::empty())?;
        } else {
            let mut remote = sftp.open(Path::new(&item.remote)).map_err(|e| e.to_string())?;
            let size = remote.stat().map_err(|e| e.to_string())?.size.ok_or("Missing file size")?;
            writer.add(item, size, &mut remote)?;
        }
    }
    writer.finish()?;
    Ok(skipped)
}

/// Deflate at the user's `archiveCompressionLevel` (1-9). Unset keeps level 3: ~2-3x faster than the default 6 with
/// only ~5% larger output, the right tradeoff for an interactive archive-create flow.
fn zip_options(level: Option<i64>) -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(level.unwrap_or(3).clamp(1, 9)))
}

/// `options` for one entry: its own time, its mode where known, and Zip64 when the size needs it.
fn zip_entry_options(options: SimpleFileOptions, size: u64, mtime: Option<i64>, mode: Option<u32>) -> SimpleFileOptions {
    let options = options.large_file(size >= crate::transfer::download::ZIP64_FROM).last_modified_time(zip_time(mtime));
    match mode {
        Some(mode) => options.unix_permissions(mode & 0o777),
        None => options,
    }
}

/// The folder must be there: the tree walk and `upload_archive` make it, once per folder and not once per file.
fn upload_file_to_remote(sftp: &Sftp, local_path: &Path, remote_path: &str, overwrite: bool) -> Result<(), String> {
    let mut input = File::open(local_path).map_err(|e| e.to_string())?;
    let size = input.metadata().map_err(|e| e.to_string())?.len();
    let temp = format!("{remote_path}.firesend-archive-{}", uuid::Uuid::new_v4().simple());
    let flags = ssh2::OpenFlags::WRITE | ssh2::OpenFlags::CREATE | ssh2::OpenFlags::EXCLUSIVE;
    let mut remote = sftp.open_mode(Path::new(&temp), flags, 0o644, ssh2::OpenType::File).map_err(|e| e.to_string())?;
    let result = (|| {
        let mut buf = [0u8; 32768];
        loop {
            let n = input.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            crate::transfer::upload::sftp_write_all(&mut remote, &buf[..n]).map_err(|e| e.to_string())?;
        }
        remote.close().map_err(|e| e.to_string())?;
        if !overwrite {
            if crate::transfer::types::remote_path_exists(sftp, remote_path)? {
                return came_meanwhile(remote_path);
            }
            // Without a flag a server refuses a name in use.
            return match sftp.rename(Path::new(&temp), Path::new(remote_path), Some(ssh2::RenameFlags::empty())) {
                Ok(()) => crate::transfer::upload::finish_remote_upload(sftp, remote_path, size, local_path.to_str()),
                Err(_) if crate::transfer::types::remote_path_exists(sftp, remote_path)? => came_meanwhile(remote_path),
                Err(err) => Err(format!("Could not write {remote_path}: {err}")),
            };
        }
        crate::transfer::upload::finalize_remote_upload(sftp, &temp, remote_path, size, local_path.to_str())
    })();
    drop(remote);
    if result.is_err() {
        let _ = sftp.unlink(Path::new(&temp));
    }
    result
}

/// A file that took the name after the look at all names, while the archive was read and sent.
fn came_meanwhile(remote_path: &str) -> Result<(), String> {
    let (folder, name) = remote_path.rsplit_once('/').unwrap_or(("", remote_path));
    refuse_existing(&[name.to_string()], if folder.is_empty() { "/" } else { folder })
}

fn upload_archive(sftp: &Sftp, local_path: &Path, remote_path: &str, overwrite: bool) -> Result<(), String> {
    if let Some((parent, _)) = remote_path.rsplit_once('/').filter(|(parent, _)| !parent.is_empty()) {
        ssh::create_remote_parent_dirs(sftp, parent)?;
    }
    upload_file_to_remote(sftp, local_path, remote_path, overwrite)
}

/// Best effort: a server may refuse to set times. An error is the connection's.
pub(crate) async fn set_remote_time(stream: &mut crate::russh_client::RusshSftpStream, path: &str, mtime: Option<i64>) -> Result<(), String> {
    let Some(mtime) = mtime.and_then(|secs| u32::try_from(secs).ok()) else { return Ok(()) };
    let refused = crate::transfer::upload::framed_status_request(stream, &mut Vec::new(), |id, payload| {
        payload.push(crate::viewer::SSH_FXP_SETSTAT);
        payload.extend_from_slice(&id.to_be_bytes());
        crate::sftp_pipeline::encode_string(path, payload);
        payload.extend_from_slice(&crate::transfer::upload::SSH_FILEXFER_ATTR_ACMODTIME.to_be_bytes());
        payload.extend_from_slice(&mtime.to_be_bytes());
        payload.extend_from_slice(&mtime.to_be_bytes());
    })
    .await?;
    if let Err((code, message)) = refused {
        eprintln!("[ARCHIVE] the server refused to set the time of {path} ({code}: {message})");
    }
    Ok(())
}

async fn upload_file_to_remote_russh(
    stream: &mut crate::russh_client::RusshSftpStream,
    local_path: &Path,
    remote_path: &str,
    overwrite: bool,
) -> Result<(), String> {
    use crate::russh_client::{russh_remote_exists, russh_remote_remove_file, russh_remote_replace, russh_remote_stat, russh_remote_write_file_from_reader};
    let mut input = File::open(local_path).map_err(|e| e.to_string())?;
    let size = input.metadata().map_err(|e| e.to_string())?.len();
    let temp = format!("{remote_path}.firesend-archive-{}", uuid::Uuid::new_v4().simple());
    let written = russh_remote_write_file_from_reader(stream, &temp, &mut input).await?;
    let result = async {
        set_remote_time(stream, &temp, file_time(local_path)).await?;
        if written != size || russh_remote_stat(stream, &temp).await?.size != size {
            return Err(format!("Upload size mismatch for {remote_path}, expected {size} bytes"));
        }
        if !overwrite {
            if russh_remote_exists(stream, remote_path).await? {
                return came_meanwhile(remote_path);
            }
            // The plain rename: a server refuses a name in use.
            return match crate::transfer::upload::framed_rename_once(stream, &mut Vec::new(), &temp, remote_path).await? {
                Ok(()) => Ok(()),
                Err(_) if russh_remote_exists(stream, remote_path).await? => came_meanwhile(remote_path),
                Err((code, message)) => Err(format!("Could not write {remote_path}: {message} (code {code})")),
            };
        }
        russh_remote_replace(stream, &temp, remote_path).await
    }.await;
    if result.is_err() {
        let _ = russh_remote_remove_file(stream, &temp).await;
    }
    result
}

fn validate_local_path(path: &str) -> Result<PathBuf, String> {
    let raw = PathBuf::from(path);
    if path.contains('\0') {
        return Err("Path contains invalid characters.".into());
    }
    if !raw.exists() {
        return Err("Local path does not exist.".into());
    }
    Ok(raw)
}

fn local_archive_entry_base(path: &Path) -> String {
    path.file_name()
        .map(|value| value.to_string_lossy().replace('\\', "/"))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "item".to_string())
}

/// One local entry to archive: a folder or a file, with its name inside the archive.
struct LocalArchiveItem {
    path: PathBuf,
    name: String,
    is_dir: bool,
}

/// Walks the sources depth first (a folder before its children). A link the guard refuses (it leads outside
/// the MCP roots) and a folder that loops back to a folder above it are skipped and listed in `skipped`.
fn collect_local_items(
    source_paths: &[String],
    guard: Option<&LocalPathGuard>,
    skipped: &mut Vec<String>,
) -> Result<Vec<LocalArchiveItem>, String> {
    let mut items = Vec::new();
    for source in source_paths {
        let path = validate_local_path(source)?;
        let name = local_archive_entry_base(&path);
        collect_local_item(&path, name, guard, &mut Vec::new(), &mut items, skipped)?;
    }
    Ok(items)
}

fn collect_local_item(
    path: &Path,
    name: String,
    guard: Option<&LocalPathGuard>,
    ancestors: &mut Vec<PathBuf>,
    items: &mut Vec<LocalArchiveItem>,
    skipped: &mut Vec<String>,
) -> Result<(), String> {
    let is_link = fs::symlink_metadata(path).map_err(|e| e.to_string())?.file_type().is_symlink();
    if let (true, Some(guard)) = (is_link, guard) {
        if let Err(e) = guard.check(path) {
            skipped.push(format!("{}: link skipped ({e})", path.display()));
            return Ok(());
        }
    }
    let kind = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.file_type();
    if !kind.is_dir() && !kind.is_file() {
        skipped.push(format!("{}: {SPECIAL_FILE}", path.display()));
        return Ok(());
    }
    if kind.is_file() {
        items.push(LocalArchiveItem { path: path.to_path_buf(), name, is_dir: false });
        return Ok(());
    }
    let real = fs::canonicalize(path).map_err(|e| e.to_string())?;
    if ancestors.contains(&real) {
        skipped.push(format!("{}: link loops back to a parent folder", path.display()));
        return Ok(());
    }
    let base = name.trim_end_matches('/').to_string();
    items.push(LocalArchiveItem { path: path.to_path_buf(), name, is_dir: true });
    ancestors.push(real);
    for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let child_name = format!("{base}/{}", entry.file_name().to_string_lossy());
        collect_local_item(&entry.path(), child_name, guard, ancestors, items, skipped)?;
    }
    ancestors.pop();
    Ok(())
}

fn append_local_tar_items<W: Write>(
    builder: &mut tar::Builder<W>,
    items: &[LocalArchiveItem],
    guard: Option<&LocalPathGuard>,
) -> Result<(), String> {
    for item in items {
        if item.is_dir {
            builder.append_dir(item.name.trim_end_matches('/'), &item.path).map_err(|e| e.to_string())?;
        } else {
            let mut file = open_local(guard, &item.path)?;
            builder.append_file(&item.name, &mut file).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn write_local_zip(
    source_paths: &[String],
    temp_path: &Path,
    level: Option<i64>,
    guard: Option<&LocalPathGuard>,
    skipped: &mut Vec<String>,
) -> Result<(), String> {
    let items = collect_local_items(source_paths, guard, skipped)?;
    let file = File::create(temp_path).map_err(|e| e.to_string())?;
    let mut zip = ZipWriter::new(file);
    let options = zip_options(level);
    for item in &items {
        let size = fs::metadata(&item.path).map(|meta| meta.len()).unwrap_or(0);
        let entry_options = zip_entry_options(options, size, file_time(&item.path), None);
        if item.is_dir {
            let dir_name = format!("{}/", item.name.trim_end_matches('/'));
            zip.add_directory(dir_name, entry_options).map_err(|e| e.to_string())?;
        } else {
            let mut input = open_local(guard, &item.path)?;
            zip.start_file(item.name.as_str(), entry_options).map_err(|e| e.to_string())?;
            io::copy(&mut input, &mut zip).map_err(|e| e.to_string())?;
        }
    }
    zip.finish().map_err(|e| e.to_string())?;
    Ok(())
}

// ── 7z (LZMA2) writers ───────────────────────────────────────────────────────
// sevenz-rust2's ArchiveWriter defaults to LZMA2 compression. Directory entries
// are implicit in 7z — the format stores full file paths and extractors create
// parent dirs as needed — so we only push file entries.

fn set_sevenz_time(entry: &mut sevenz_rust2::ArchiveEntry, mtime: Option<i64>) {
    if let Some(time) = mtime.and_then(unix_time).and_then(|time| time.try_into().ok()) {
        entry.last_modified_date = time;
        entry.has_last_modified_date = true;
    }
}

fn write_local_sevenz(
    source_paths: &[String],
    temp_path: &Path,
    guard: Option<&LocalPathGuard>,
    skipped: &mut Vec<String>,
) -> Result<(), String> {
    let items = collect_local_items(source_paths, guard, skipped)?;
    let file = File::create(temp_path).map_err(|e| e.to_string())?;
    let mut writer = sevenz_rust2::ArchiveWriter::new(file).map_err(|e| e.to_string())?;
    // Folders are implicit in 7z: only files are pushed.
    for item in items.iter().filter(|item| !item.is_dir) {
        let entry = sevenz_rust2::ArchiveEntry::from_path(&item.path, item.name.clone());
        let mut input = open_local(guard, &item.path)?;
        writer
            .push_archive_entry(entry, Some(&mut input))
            .map_err(|e| e.to_string())?;
    }
    writer.finish().map_err(|e| e.to_string())?;
    Ok(())
}

fn write_local_tar_variant(
    source_paths: &[String],
    temp_path: &Path,
    kind: ArchiveKind,
    guard: Option<&LocalPathGuard>,
    skipped: &mut Vec<String>,
) -> Result<(), String> {
    let items = collect_local_items(source_paths, guard, skipped)?;
    let file = File::create(temp_path).map_err(|e| e.to_string())?;
    let mut builder = tar::Builder::new(TarOut::new(kind, file)?);
    append_local_tar_items(&mut builder, &items, guard)?;
    builder.into_inner().map_err(|e| e.to_string())?.finish()
}

pub fn open_archive(state: &AppState, request: ArchiveOpenRequest) -> ApiResponse<ArchiveOpenPayload> {
    open_archive_checked(state, request, None)
}

/// `guard` (MCP) checks a local archive as it is opened.
pub fn open_archive_checked(
    state: &AppState,
    request: ArchiveOpenRequest,
    guard: Option<&LocalPathGuard>,
) -> ApiResponse<ArchiveOpenPayload> {
    if request.source == "local" {
        if let Err(err) = crate::local_fs::refuse_lossy_path(&request.path) {
            return response_error(err);
        }
    }
    let guard = guard.filter(|_| request.source == "local");
    let kind = classify_archive(&request.path);
    if kind == ArchiveKind::Rar {
        return ApiResponse::ok(ArchiveOpenPayload {
            source: request.source,
            path: request.path,
            archive_kind: kind.label().into(),
            entries: Vec::new(),
            unsupported: true,
            message: Some("RAR archives are not supported in this build because only pure Rust archive readers are allowed.".into()),
        });
    }
    if kind == ArchiveKind::Unsupported {
        return response_error("Unsupported archive format.");
    }
    match materialize_archive(state, &request.source, &request.path, request.profile_id.as_deref())
        .and_then(|materialized| list_archive(&materialized.path, Path::new(&request.path), kind, guard))
    {
        Ok(entries) => ApiResponse::ok(ArchiveOpenPayload {
            source: request.source,
            path: request.path,
            archive_kind: kind.label().into(),
            entries,
            unsupported: false,
            message: None,
        }),
        Err(err) => response_error(err),
    }
}

pub fn extract_archive(state: &AppState, request: ArchiveExtractRequest) -> ApiResponse<ArchiveExtractPayload> {
    match extract_archive_checked(state, request, None) {
        Ok((payload, _skipped)) => ApiResponse::ok(payload),
        Err(err) => write_error(err),
    }
}

/// Also returns the entries that were not written (unsafe names, link entries). `guard` (MCP) checks a local
/// archive as it is opened and every local folder and file as it is created.
pub fn extract_archive_checked(
    state: &AppState,
    mut request: ArchiveExtractRequest,
    guard: Option<&LocalPathGuard>,
) -> Result<(ArchiveExtractPayload, Vec<String>), String> {
    let kind = classify_archive(&request.path);
    if kind == ArchiveKind::Rar {
        return Err("RAR archives are not supported in this build because only pure Rust archive readers are allowed.".into());
    }
    if kind == ArchiveKind::Unsupported {
        return Err("Unsupported archive format.".into());
    }
    if request.source == "local" {
        crate::local_fs::refuse_lossy_path(&request.path)?;
    }
    if request.destination_source == "local" {
        crate::local_fs::refuse_lossy_path(&request.destination)?;
    }
    let read_guard = guard.filter(|_| request.source == "local");
    let dest_guard = guard.filter(|_| request.destination_source == "local");
    // Asked once: the user may switch to another server while the archive is read.
    if request.source == "remote" || request.destination_source == "remote" {
        request.profile_id = Some(crate::viewer::pinned_profile(state, request.profile_id.as_deref(), "try")?);
    }
    let overwrite = request.overwrite.unwrap_or(false);
    let mut skipped = Vec::new();
    let result: Result<ArchiveExtractPayload, String> = (|| {
        let materialized = materialize_archive(state, &request.source, &request.path, request.profile_id.as_deref())?;
        let temp_dir = temp_dir()?;
        let extracted =
            extract_archive_to_dir(&materialized.path, Path::new(&request.path), kind, temp_dir.path(), &request.entries, read_guard, &mut skipped)?;
        if !overwrite {
            refuse_replacing(state, temp_dir.path(), &request)?;
        }
        match request.destination_source.as_str() {
            "remote" => {
                let profile_id = crate::viewer::remote_profile(state, request.profile_id.as_deref(), "try")?;
                if ssh::should_use_russh(state, &profile_id) {
                    let dest = request.destination.clone();
                    let temp_path = temp_dir.path().to_path_buf();
                    let russh_res = crate::russh_client::with_russh_pool_sync(state, &profile_id, move |pool| async move {
                        upload_dir_to_remote_russh(&pool, &temp_path, &dest, overwrite).await
                    });
                    match russh_res {
                        Ok(()) => {
                            state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(err) => {
                            eprintln!("[CIRCUIT_BREAKER] russh upload_dir_to_remote failed ({err}); falling back to legacy ssh2 engine");
                            state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                            crate::viewer::remote_profile(state, request.profile_id.as_deref(), "try")?;
                            ssh::with_transfer_sftp(state, &profile_id, |sftp| {
                                upload_dir_to_remote(sftp, temp_dir.path(), &request.destination, overwrite)
                            })?;
                        }
                    }
                } else {
                    ssh::with_transfer_sftp(state, &profile_id, |sftp| {
                        upload_dir_to_remote(sftp, temp_dir.path(), &request.destination, overwrite)
                    })?;
                }
            }
            "local" => {
                copy_dir_to_local(temp_dir.path(), Path::new(&request.destination), dest_guard, overwrite)?;
            }
            _ => return Err("Archive destination must be remote or local.".to_string()),
        }
        Ok(ArchiveExtractPayload {
            destination: request.destination,
            extracted,
            skipped: Vec::new(),
        })
    })();
    result.map(|mut payload| {
        payload.skipped.clone_from(&skipped);
        (payload, skipped)
    })
}

pub fn create_archive(state: &AppState, request: ArchiveCreateRequest) -> ApiResponse<ArchiveCreatePayload> {
    match create_archive_checked(state, request, None) {
        Ok((payload, _skipped)) => ApiResponse::ok(payload),
        Err(err) => write_error(err),
    }
}

/// Also returns the local source entries that were skipped (links the guard refuses, link loops). `guard` (MCP)
/// checks every local source file as it is opened and a local archive target as it is created.
pub fn create_archive_checked(
    state: &AppState,
    request: ArchiveCreateRequest,
    guard: Option<&LocalPathGuard>,
) -> Result<(ArchiveCreatePayload, Vec<String>), String> {
    if request.source_paths.is_empty() {
        return Err("Choose at least one source path to archive.".into());
    }
    let kind = classify_archive(&request.archive_path);
    if !kind.supports_create() {
        return Err("Archive create/update supports ZIP, 7Z, and TAR variants in this version.".into());
    }
    if request.source == "local" {
        request.source_paths.iter().try_for_each(|p| crate::local_fs::refuse_lossy_path(p))?;
    }
    if request.destination_source == "local" {
        crate::local_fs::refuse_lossy_path(&request.archive_path)?;
    }
    let source_guard = guard.filter(|_| request.source == "local");
    let dest_guard = guard.filter(|_| request.destination_source == "local");
    let mut skipped = Vec::new();
    // shortcut: ZIP only; tar.gz/bz2/xz and 7z keep their library defaults until someone asks for those.
    let zip_level = crate::app_db::get_desktop_settings(&state.db_path)
        .ok()
        .and_then(|settings| settings.archive_compression_level);
    let result: Result<ArchiveCreatePayload, String> = (|| {
        // Asked once: the user may switch to another server while the archive is made.
        let remote = [&request.source, &request.destination_source].iter().any(|side| *side == "remote");
        let overwrite = request.overwrite.unwrap_or(false);
        let server = remote.then(|| crate::viewer::pinned_profile(state, request.profile_id.as_deref(), "try")).transpose()?;
        let same_server = || server.as_deref().map_or(Ok(String::new()), |server| crate::viewer::remote_profile(state, Some(server), "try"));
        let profile_id = same_server()?;
        if !overwrite {
            let exists = match request.destination_source.as_str() {
                "remote" => !existing_remote(state, &profile_id, std::slice::from_ref(&request.archive_path))?.is_empty(),
                _ => fs::symlink_metadata(&request.archive_path).is_ok(),
            };
            if exists {
                let (folder, name) = request.archive_path.rsplit_once(['/', '\\']).unwrap_or((".", &request.archive_path));
                refuse_existing(&[name.to_string()], if folder.is_empty() { "/" } else { folder })?;
            }
        }
        forget_downloaded();
        let temp = temp_file()?;
        match request.source.as_str() {
            "remote" => {
                if ssh::should_use_russh(state, &profile_id) {
                    let source_paths = request.source_paths.clone();
                    let temp_path = temp.path().to_path_buf();
                    let russh_res = crate::russh_client::with_russh_pool_sync(state, &profile_id, move |pool| async move {
                        archive_remote_russh(&pool, &source_paths, &temp_path, kind, zip_level).await
                    });
                    match russh_res {
                        Ok(left_out) => {
                            skipped = left_out;
                            state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(err) => {
                            eprintln!("[CIRCUIT_BREAKER] russh create_archive remote read failed ({err}); falling back to legacy ssh2 engine");
                            state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                            same_server()?;
                            skipped = ssh::with_transfer_sftp(state, &profile_id, |sftp| {
                                archive_remote_ssh2(sftp, &request.source_paths, temp.path(), kind, zip_level)
                            })?;
                        }
                    }
                } else {
                    skipped = ssh::with_transfer_sftp(state, &profile_id, |sftp| {
                        archive_remote_ssh2(sftp, &request.source_paths, temp.path(), kind, zip_level)
                    })?;
                }
            }
            "local" => match kind {
                ArchiveKind::Zip => write_local_zip(&request.source_paths, temp.path(), zip_level, source_guard, &mut skipped)?,
                ArchiveKind::SevenZ => write_local_sevenz(&request.source_paths, temp.path(), source_guard, &mut skipped)?,
                _ => write_local_tar_variant(&request.source_paths, temp.path(), kind, source_guard, &mut skipped)?,
            },
            _ => return Err("Archive source must be remote or local.".to_string()),
        }
        let bytes_written = fs::metadata(temp.path()).map_err(|e| e.to_string())?.len();
        // The saved connection may lead somewhere else by now.
        same_server()?;
        match request.destination_source.as_str() {
            "remote" => {
                if ssh::should_use_russh(state, &profile_id) {
                    let archive_path = request.archive_path.clone();
                    let temp_path = temp.path().to_path_buf();
                    let russh_res = crate::russh_client::with_russh_transfer_sftp_sync(state, &profile_id, move |mut stream| async move {
                        if let Some((parent, _)) = archive_path.rsplit_once('/').filter(|(parent, _)| !parent.is_empty()) {
                            crate::russh_client::russh_create_remote_parent_dirs(&mut stream, parent).await?;
                        }
                        upload_file_to_remote_russh(&mut stream, &temp_path, &archive_path, overwrite).await
                    });
                    match russh_res {
                        Ok(()) => {
                            state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(err) => {
                            eprintln!("[CIRCUIT_BREAKER] russh upload_file_to_remote failed ({err}); falling back to legacy ssh2 engine");
                            state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                            same_server()?;
                            ssh::with_transfer_sftp(state, &profile_id, |sftp| {
                                upload_archive(sftp, temp.path(), &request.archive_path, overwrite)
                            })?;
                        }
                    }
                } else {
                    ssh::with_transfer_sftp(state, &profile_id, |sftp| {
                        upload_archive(sftp, temp.path(), &request.archive_path, overwrite)
                    })?;
                }
            }
            "local" => {
                let target = PathBuf::from(&request.archive_path);
                copy_to_local(temp.path(), &target, dest_guard, overwrite)?;
            }
            _ => return Err("Archive destination must be remote or local.".to_string()),
        }
        Ok(ArchiveCreatePayload {
            archive_path: request.archive_path,
            archive_kind: kind.label().into(),
            source_count: request.source_paths.len() as u64,
            bytes_written,
            skipped: Vec::new(),
        })
    })();
    result.map(|mut payload| {
        payload.skipped.clone_from(&skipped);
        (payload, skipped)
    })
}

fn read_zip_entry(path: &Path, entry_path: &str, max_bytes: u64) -> Result<ArchiveReadEntryPayload, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut zip = ZipArchive::new(file).map_err(|e| e.to_string())?;
    // The list shows normalized names ("./a", "a\b" and "a//b" exist in real archives).
    let index = (0..zip.len())
        .find(|index| matches!(zip.name_for_index(*index), Some(Ok(name)) if normalize_archive_path(&name).as_deref() == Some(entry_path)))
        .ok_or("Archive entry not found.")?;
    let mut entry = zip.by_index(index).map_err(|e| e.to_string())?;
    let mut reader = entry.by_ref().take(max_bytes.saturating_add(1));
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let truncated = bytes.len() as u64 > max_bytes;
    if truncated {
        bytes.truncate(max_bytes as usize);
    }
    Ok(ArchiveReadEntryPayload {
        entry_path: entry_path.into(),
        bytes,
        truncated,
    })
}

fn read_tar_entry(path: &Path, kind: ArchiveKind, entry_path: &str, max_bytes: u64) -> Result<ArchiveReadEntryPayload, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let reader = unpacked(kind, file)?;
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let raw_path = entry.path().map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
        if normalize_archive_path(&raw_path).as_deref() != Some(entry_path) {
            continue;
        }
        let mut reader = entry.by_ref().take(max_bytes.saturating_add(1));
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let truncated = bytes.len() as u64 > max_bytes;
        if truncated {
            bytes.truncate(max_bytes as usize);
        }
        return Ok(ArchiveReadEntryPayload {
            entry_path: entry_path.into(),
            bytes,
            truncated,
        });
    }
    Err("Archive entry not found.".into())
}

fn read_stream_entry(path: &Path, original: &Path, kind: ArchiveKind, entry_path: &str, max_bytes: u64) -> Result<ArchiveReadEntryPayload, String> {
    let expected = source_name_from_archive(original, kind);
    if expected != entry_path {
        return Err("Archive entry not found.".into());
    }
    let input = File::open(path).map_err(|e| e.to_string())?;
    let mut reader = unpacked(kind, input)?.take(max_bytes.saturating_add(1));
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let truncated = bytes.len() as u64 > max_bytes;
    if truncated {
        bytes.truncate(max_bytes as usize);
    }
    Ok(ArchiveReadEntryPayload {
        entry_path: entry_path.into(),
        bytes,
        truncated,
    })
}

pub fn read_archive_entry(state: &AppState, request: ArchiveReadEntryRequest) -> ApiResponse<ArchiveReadEntryPayload> {
    let kind = classify_archive(&request.path);
    let Some(entry_path) = normalize_archive_path(&request.entry_path) else {
        return response_error("Archive entry path is unsafe.");
    };
    let max_bytes = request.max_bytes.unwrap_or(5 * 1024 * 1024).clamp(1, 64 * 1024 * 1024);
    let result = materialize_archive(state, &request.source, &request.path, request.profile_id.as_deref()).and_then(|materialized| match kind {
        ArchiveKind::Zip => read_zip_entry(&materialized.path, &entry_path, max_bytes),
        ArchiveKind::Tar | ArchiveKind::TarGz | ArchiveKind::TarBz2 | ArchiveKind::TarXz | ArchiveKind::TarZst => {
            read_tar_entry(&materialized.path, kind, &entry_path, max_bytes)
        }
        ArchiveKind::Gz | ArchiveKind::Bz2 | ArchiveKind::Xz => read_stream_entry(&materialized.path, Path::new(&request.path), kind, &entry_path, max_bytes),
        ArchiveKind::SevenZ => Err("Previewing individual 7Z entries is not supported yet; extract the file first.".into()),
        ArchiveKind::Rar => Err("RAR archives are not supported in this build because only pure Rust archive readers are allowed.".into()),
        ArchiveKind::Unsupported => Err("Unsupported archive format.".into()),
    });
    match result {
        Ok(payload) => ApiResponse::ok(payload),
        Err(err) => response_error(err),
    }
}

pub fn update_archive(_state: &AppState) -> ApiResponse<serde_json::Value> {
    response_error("Archive update supports ZIP and TAR rebuild flows only in this version. Use Create Archive to rebuild the archive.")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Round 39 item 14 (flaky `create_archive TAR.GZ failed: Access is denied ... at path ...\Temp\.tmpXXXXXX`):
    /// on Windows a new file whose name is taken by a folder fails with PermissionDenied, which `tempfile` does not
    /// retry, and %TEMP% held 32 303 left-over `.tmp*` folders. Our temp names never take that form, and a file name
    /// never takes a folder's.
    #[test]
    fn archive_temp_names_never_meet_a_left_over_tmp_folder() {
        let base = crate::test_dir::tempdir().unwrap();
        let taken = base.path().join(".tmpTAKEN1");
        fs::create_dir(&taken).unwrap();
        let err = fs::OpenOptions::new().write(true).create_new(true).open(&taken).unwrap_err();
        let expected = if cfg!(windows) { io::ErrorKind::PermissionDenied } else { io::ErrorKind::AlreadyExists };
        assert_eq!(err.kind(), expected, "{err}");

        let name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
        let (file, dir) = (temp_file().unwrap(), temp_dir().unwrap());
        let (file, dir) = (name(file.path()), name(dir.path()));
        assert!(file.starts_with(".firesend-archive-") && !file.starts_with(".firesend-archive-dir-"), "{file}");
        assert!(dir.starts_with(".firesend-archive-dir-"), "{dir}");
    }

    /// base/root (the MCP root, with dest/ inside) and base/outside (with out.txt).
    struct LinkFixture {
        _base: crate::test_dir::TestDir,
        state: std::sync::Arc<AppState>,
        root: PathBuf,
        outside: PathBuf,
        guard: LocalPathGuard,
    }

    fn link_fixture() -> LinkFixture {
        let base = crate::test_dir::tempdir().unwrap();
        let root = base.path().join("root");
        let outside = base.path().join("outside");
        fs::create_dir_all(root.join("dest")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("out.txt"), b"outside").unwrap();
        let state = crate::mcp::create_headless_app_state(base.path().join("a.sqlite"));
        let guard = LocalPathGuard::new(None, Some(root.to_str().unwrap()));
        LinkFixture { _base: base, state, root, outside, guard }
    }

    fn extract_local(f: &LinkFixture, archive: &Path, dest: &Path) -> Result<(ArchiveExtractPayload, Vec<String>), String> {
        let request = ArchiveExtractRequest { profile_id: None,
            source: "local".into(),
            path: archive.to_string_lossy().into_owned(),
            entries: Vec::new(),
            destination_source: "local".into(),
            destination: dest.to_string_lossy().into_owned(),
            overwrite: None,
        };
        extract_archive_checked(&f.state, request, Some(&f.guard))
    }

    fn names_in_tree(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = WalkDir::new(dir)
            .min_depth(1)
            .into_iter()
            .map(|e| e.unwrap().path().strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        names.sort();
        names
    }

    fn assert_skipped(skipped: &[String], entry: &str, reason: &str) {
        assert!(
            skipped.iter().any(|s| s.starts_with(&format!("{entry}: ")) && s.contains(reason)),
            "{entry} should be skipped ({reason}): {skipped:?}"
        );
    }

    #[test]
    fn zip_extract_skips_traversal_absolute_and_link_entries() {
        let f = link_fixture();
        let archive = f.root.join("evil.zip");
        let mut zip = ZipWriter::new(File::create(&archive).unwrap());
        let opts = SimpleFileOptions::default();
        for (name, body) in [("../evil.txt", "x"), ("/abs.txt", "x"), ("C:/drive.txt", "x"), ("ok/a.txt", "fine"), ("CON.txt", "dev")] {
            zip.start_file(name, opts).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.add_symlink("ok/link", "../../../outside/out.txt", opts).unwrap();
        zip.finish().unwrap();

        let dest = f.root.join("dest");
        let (payload, skipped) = extract_local(&f, &archive, &dest).unwrap();
        assert_eq!(payload.extracted, 2);
        let con = if cfg!(windows) { "CON_.txt" } else { "CON.txt" };
        assert_eq!(names_in_tree(&dest), vec![con.to_string(), "ok".into(), "ok/a.txt".into()]);
        assert_eq!(fs::read_to_string(dest.join("ok").join("a.txt")).unwrap(), "fine");
        for name in ["../evil.txt", "/abs.txt", "C:/drive.txt"] {
            assert_skipped(&skipped, name, "unsafe path");
        }
        assert_skipped(&skipped, "ok/link", "link entry");
        assert_eq!(names_in_tree(&f.outside), vec!["out.txt".to_string()], "nothing written outside");
        assert!(!f.root.parent().unwrap().join("evil.txt").exists());
        let listed = list_archive(&archive, &archive, ArchiveKind::Zip, Some(&f.guard)).unwrap();
        assert!(listed.iter().any(|e| e.path == "ok/link" && e.entry_type == "link"), "{listed:?}");
    }

    #[test]
    fn tar_extract_skips_traversal_absolute_and_link_entries() {
        let f = link_fixture();
        let archive = f.root.join("evil.tar");
        let mut builder = tar::Builder::new(File::create(&archive).unwrap());
        let mut entry = |name: &[u8], kind: tar::EntryType, link: Option<&str>, body: &[u8]| {
            let mut header = tar::Header::new_gnu();
            // Raw name bytes: Header::set_path refuses `..` and absolute names, a crafted archive does not.
            header.as_old_mut().name[..name.len()].copy_from_slice(name);
            header.set_entry_type(kind);
            if let Some(target) = link {
                header.set_link_name(target).unwrap();
            }
            header.set_mode(0o644);
            header.set_size(body.len() as u64);
            header.set_cksum();
            builder.append(&header, body).unwrap();
        };
        entry(b"../evil.txt", tar::EntryType::Regular, None, b"x");
        entry(b"/abs.txt", tar::EntryType::Regular, None, b"x");
        entry(b"ok/b.txt", tar::EntryType::Regular, None, b"fine");
        entry(b"ok/slink", tar::EntryType::Symlink, Some("../../../outside"), b"");
        entry(b"ok/hlink", tar::EntryType::Link, Some("../../../outside/out.txt"), b"");
        builder.into_inner().unwrap();

        let dest = f.root.join("dest");
        let (payload, skipped) = extract_local(&f, &archive, &dest).unwrap();
        assert_eq!(payload.extracted, 1);
        assert_eq!(names_in_tree(&dest), vec!["ok".to_string(), "ok/b.txt".into()]);
        assert_skipped(&skipped, "../evil.txt", "unsafe path");
        assert_skipped(&skipped, "/abs.txt", "unsafe path");
        assert_skipped(&skipped, "ok/slink", "link entry");
        assert_skipped(&skipped, "ok/hlink", "link entry");
        assert_eq!(names_in_tree(&f.outside), vec!["out.txt".to_string()], "nothing written outside");
        let listed = list_archive(&archive, &archive, ArchiveKind::Tar, Some(&f.guard)).unwrap();
        assert!(listed.iter().any(|e| e.path == "ok/slink" && e.entry_type == "link"), "{listed:?}");
    }

    /// A crafted 7z (one solid block, made with sevenz-rust2's writer): a `../` entry, a Windows reparse-point entry
    /// and a unix `S_IFLNK` entry are skipped and listed; the normal entries around them extract intact. The archive
    /// is read only through the handle `open_local` opened (code read: no by-name sevenz-rust2 call is left).
    #[test]
    fn sevenz_extract_skips_traversal_and_link_entries() {
        let f = link_fixture();
        let archive = f.root.join("evil.7z");
        let link_target = "../../../outside/out.txt";
        let entry = |name: &str, windows_attributes: Option<u32>| {
            let mut e = sevenz_rust2::ArchiveEntry::new();
            e.name = name.into();
            e.has_stream = true;
            e.has_windows_attributes = windows_attributes.is_some();
            e.windows_attributes = windows_attributes.unwrap_or(0);
            e
        };
        let items: Vec<(sevenz_rust2::ArchiveEntry, &[u8])> = vec![
            (entry("ok/a.txt", None), b"fine"),
            (entry("../evil.txt", None), b"evil"),
            (entry("ok/wlink", Some(0x400 | 0x20)), link_target.as_bytes()),
            (entry("ok/ulink", Some(0x8000 | (0o120777 << 16))), link_target.as_bytes()),
            (entry("ok/c.txt", None), b"after"),
        ];
        let mut writer = sevenz_rust2::ArchiveWriter::new(File::create(&archive).unwrap()).unwrap();
        let (entries, bodies): (Vec<_>, Vec<_>) = items.into_iter().unzip();
        let readers = bodies.into_iter().map(sevenz_rust2::SourceReader::new).collect();
        writer.push_archive_entries(entries, readers).unwrap();
        writer.finish().unwrap();

        let dest = f.root.join("dest");
        let (payload, skipped) = extract_local(&f, &archive, &dest).unwrap();
        assert_eq!(payload.extracted, 2);
        assert_eq!(names_in_tree(&dest), vec!["ok".to_string(), "ok/a.txt".into(), "ok/c.txt".into()]);
        assert_eq!(fs::read_to_string(dest.join("ok").join("a.txt")).unwrap(), "fine");
        assert_eq!(fs::read_to_string(dest.join("ok").join("c.txt")).unwrap(), "after", "skipped entries are read past");
        assert_skipped(&skipped, "../evil.txt", "unsafe path");
        assert_skipped(&skipped, "ok/wlink", "link entry");
        assert_skipped(&skipped, "ok/ulink", "link entry");
        assert_eq!(names_in_tree(&f.outside), vec!["out.txt".to_string()], "nothing written outside");
        assert!(!f.root.join("evil.txt").exists());

        let listed = list_archive(&archive, &archive, ArchiveKind::SevenZ, Some(&f.guard)).unwrap();
        let kind_of = |path: &str| listed.iter().find(|e| e.path == path).map(|e| e.entry_type.clone());
        assert_eq!(kind_of("ok/wlink").as_deref(), Some("link"));
        assert_eq!(kind_of("ok/ulink").as_deref(), Some("link"));
        assert_eq!(kind_of("ok/a.txt").as_deref(), Some("file"));

        // A normal 7z extracts, also without a guard (the GUI path).
        let plain = f.root.join("plain.7z");
        let mut writer = sevenz_rust2::ArchiveWriter::new(File::create(&plain).unwrap()).unwrap();
        writer.push_archive_entry(entry("sub/x.txt", None), Some(&b"x"[..])).unwrap();
        writer.finish().unwrap();
        let mut none = Vec::new();
        let n = extract_archive_to_dir(&plain, &plain, ArchiveKind::SevenZ, &f.root.join("clean"), &[], None, &mut none).unwrap();
        assert_eq!((n, none.len()), (1, 0));
        assert_eq!(fs::read(f.root.join("clean").join("sub").join("x.txt")).unwrap(), b"x");
    }

    /// One non-solid 7z entry per item, names stored as given (no writer-side cleanup).
    fn write_raw_sevenz(path: &Path, items: &[(&str, &[u8])]) {
        let mut writer = sevenz_rust2::ArchiveWriter::new(File::create(path).unwrap()).unwrap();
        for (name, body) in items {
            let mut entry = sevenz_rust2::ArchiveEntry::new();
            entry.name = (*name).into();
            entry.has_stream = true;
            writer.push_archive_entry(entry, Some(*body)).unwrap();
        }
        writer.finish().unwrap();
    }

    fn raw_sevenz_names(path: &Path) -> Vec<String> {
        let archive = sevenz_rust2::Archive::read(&mut File::open(path).unwrap(), &sevenz_rust2::Password::empty()).unwrap();
        archive.files.iter().map(|e| e.name().to_string()).collect()
    }

    /// Round 42: `../` entries (with `/` or `\`) and absolute entries (a real absolute path into `outside`, `/x`,
    /// a drive path, UNC) are refused as unsafe, with and without a guard, and nothing lands outside the target.
    #[test]
    fn sevenz_extract_refuses_traversal_and_absolute_entries() {
        let f = link_fixture();
        let archive = f.root.join("abs.7z");
        let planted = f.outside.join("planted.txt").to_string_lossy().into_owned();
        let unsafe_names = [
            "../../outside/rel.txt".to_string(),
            "..\\..\\outside\\bs.txt".to_string(),
            planted.clone(),
            planted.replace('\\', "/"),
            "/abs.txt".to_string(),
            "C:/drive.txt".to_string(),
            "\\\\server\\share\\unc.txt".to_string(),
        ];
        let mut items: Vec<(&str, &[u8])> = unsafe_names.iter().map(|n| (n.as_str(), &b"evil"[..])).collect();
        items.push(("ok.txt", b"fine"));
        write_raw_sevenz(&archive, &items);
        let stored = raw_sevenz_names(&archive);
        for name in &unsafe_names {
            assert!(stored.contains(name), "crafted name {name} kept by the writer: {stored:?}");
        }

        let dest = f.root.join("dest");
        let (payload, skipped) = extract_local(&f, &archive, &dest).unwrap();
        assert_eq!(payload.extracted, 1);
        assert_eq!(names_in_tree(&dest), vec!["ok.txt".to_string()]);
        for name in &unsafe_names {
            assert_skipped(&skipped, name, "unsafe path");
        }
        let mut none = Vec::new();
        let clean = f.root.join("clean");
        assert_eq!(extract_archive_to_dir(&archive, &archive, ArchiveKind::SevenZ, &clean, &[], None, &mut none).unwrap(), 1);
        assert_eq!(none.len(), unsafe_names.len(), "{none:?}");
        assert_eq!(names_in_tree(&clean), vec!["ok.txt".to_string()]);
        assert_eq!(names_in_tree(&f.outside), vec!["out.txt".to_string()], "nothing written outside");
        assert!(!f.root.join("abs.txt").exists() && !f.root.parent().unwrap().join("abs.txt").exists());

        let listed = list_archive(&archive, &archive, ArchiveKind::SevenZ, Some(&f.guard)).unwrap();
        assert_eq!(listed.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), vec!["ok.txt"]);
    }

    /// Round 42: a local 7z made by `create_archive_checked` lists every file with its size and extracts byte for
    /// byte (SHA-256); a junction/symlink in the source that leads outside the MCP root is skipped.
    #[test]
    fn sevenz_create_list_extract_round_trip_is_byte_identical() {
        use sha2::{Digest, Sha256};
        let f = link_fixture();
        let src = f.root.join("src");
        fs::create_dir_all(src.join("sub").join("deep")).unwrap();
        let big: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let files: Vec<(&str, Vec<u8>)> = vec![
            ("a.txt", b"alpha".to_vec()),
            ("empty.txt", Vec::new()),
            ("sub/big.bin", big),
            ("sub/deep/日本語.txt", "ü".repeat(1000).into_bytes()),
        ];
        for (name, body) in &files {
            fs::write(src.join(name), body).unwrap();
        }
        crate::mcp::security::tests::make_dir_link(&src.join("escape"), &f.outside);

        let archive = f.root.join("round.7z");
        let request = ArchiveCreateRequest {
            source: "local".into(),
            source_paths: vec![src.to_string_lossy().into_owned()],
            destination_source: "local".into(),
            archive_path: archive.to_string_lossy().into_owned(),
            overwrite: None,
            profile_id: None,
        };
        let (_, skipped) = create_archive_checked(&f.state, request, Some(&f.guard)).unwrap();
        assert_skipped(&skipped, &src.join("escape").to_string_lossy(), "resolves outside the app-wide MCP folder limit");

        let mut expected: Vec<(String, u64)> = files.iter().map(|(n, b)| (format!("src/{n}"), b.len() as u64)).collect();
        expected.sort();
        let listed = list_archive(&archive, &archive, ArchiveKind::SevenZ, Some(&f.guard)).unwrap();
        let mut listed: Vec<(String, u64)> =
            listed.into_iter().filter(|e| e.entry_type == "file").map(|e| (e.path, e.size)).collect();
        listed.sort();
        assert_eq!(listed, expected);

        let dest = f.root.join("dest");
        let (payload, skipped) = extract_local(&f, &archive, &dest).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(payload.extracted, files.len() as u64);
        let sha = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
        for (name, body) in &files {
            let got = fs::read(dest.join("src").join(name)).unwrap();
            assert_eq!(sha(&got), sha(body), "{name}");
        }
        assert!(!dest.join("src").join("escape").exists());
    }

    /// `make_dir_link` makes a junction on Windows and a `std::os::unix::fs::symlink` elsewhere.
    #[test]
    fn extract_refuses_a_junction_in_the_destination_that_leads_outside() {
        let f = link_fixture();
        let archive = f.root.join("plain.zip");
        let mut zip = ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("sub/x.txt", SimpleFileOptions::default()).unwrap();
        zip.write_all(b"x").unwrap();
        zip.finish().unwrap();
        let dest = f.root.join("dest");
        crate::mcp::security::tests::make_dir_link(&dest.join("sub"), &f.outside);

        let err = extract_local(&f, &archive, &dest).unwrap_err();
        assert!(err.contains("resolves outside the app-wide MCP folder limit"), "{err}");
        assert!(!f.outside.join("x.txt").exists());

        // The same archive into a plain folder still extracts.
        let (payload, _) = extract_local(&f, &archive, &f.root.join("clean")).unwrap();
        assert_eq!(payload.extracted, 1);
        assert!(f.root.join("clean").join("sub").join("x.txt").is_file());
    }

    /// `make_dir_link` makes a junction on Windows and a `std::os::unix::fs::symlink` elsewhere.
    #[test]
    fn create_skips_a_junction_to_outside_and_a_link_loop() {
        let f = link_fixture();
        let src = f.root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        crate::mcp::security::tests::make_dir_link(&src.join("escape"), &f.outside);
        crate::mcp::security::tests::make_dir_link(&src.join("loop"), &src);

        for name in ["out.zip", "out.tar"] {
            let archive = f.root.join(name);
            let request = ArchiveCreateRequest {
                source: "local".into(),
                source_paths: vec![src.to_string_lossy().into_owned()],
                destination_source: "local".into(),
                archive_path: archive.to_string_lossy().into_owned(),
                overwrite: None,
                profile_id: None,
            };
            let (_, skipped) = create_archive_checked(&f.state, request, Some(&f.guard)).unwrap();
            assert_skipped(&skipped, &src.join("escape").to_string_lossy(), "resolves outside the app-wide MCP folder limit");
            assert_skipped(&skipped, &src.join("loop").to_string_lossy(), "link loops back to a parent folder");
            let entries: Vec<String> =
                list_archive(&archive, &archive, classify_archive(name), None).unwrap().into_iter().map(|e| e.path).collect();
            assert_eq!(entries, vec!["src".to_string(), "src/a.txt".into()], "{name}");
        }
    }

    #[test]
    fn zip_create_uses_archive_compression_level() {
        let dir = crate::test_dir::tempdir().unwrap();
        let source = dir.path().join("log.txt");
        let text: String = (0..20_000u64).map(|i| format!("line {i} value {}\n", i * 7919 % 1000)).collect();
        fs::write(&source, &text).unwrap();
        let sources = vec![source.to_string_lossy().to_string()];
        let zip_size = |level: Option<i64>| {
            let out = dir.path().join(format!("out-{level:?}.zip"));
            write_local_zip(&sources, &out, level, None, &mut Vec::new()).unwrap();
            fs::metadata(&out).unwrap().len()
        };

        let (fast, unset, best) = (zip_size(Some(1)), zip_size(None), zip_size(Some(9)));
        assert!(best < fast, "level 9 ({best} B) must beat level 1 ({fast} B)");
        assert_eq!(unset, zip_size(Some(3)), "unset keeps level 3");
        assert_eq!(zip_size(Some(42)), best, "out-of-range levels clamp to 9");
    }

    #[test]
    fn test_archive_non_ascii_and_multibyte_filename_handling() {
        // 1. Valid non-ASCII paths (Japanese, Russian, German, Emoji) must be preserved intact
        assert_eq!(
            normalize_archive_path("日本語/ドキュメント.txt"),
            Some("日本語/ドキュメント.txt".to_string())
        );
        assert_eq!(
            normalize_archive_path("café/résumé.pdf"),
            Some("café/résumé.pdf".to_string())
        );
        assert_eq!(
            normalize_archive_path("документы/файл.tar"),
            Some("документы/файл.tar".to_string())
        );
        assert_eq!(
            normalize_archive_path("📁_folder/🎉_event.json"),
            Some("📁_folder/🎉_event.json".to_string())
        );
        assert_eq!(
            normalize_archive_path("Über/größe/datei.txt"),
            Some("Über/größe/datei.txt".to_string())
        );

        // 2. Windows drive-letter prefixes at start MUST be rejected
        assert_eq!(normalize_archive_path("C:/evil/path.txt"), None);
        assert_eq!(normalize_archive_path("C:\\evil\\path.txt"), None);
        assert_eq!(normalize_archive_path("d:file.txt"), None);
        assert_eq!(normalize_archive_path("Z:/archive.zip"), None);

        // 3. UNC network share paths MUST be rejected
        assert_eq!(normalize_archive_path("\\\\server\\share\\evil.txt"), None);
        assert_eq!(normalize_archive_path("//server/share/evil.txt"), None);

        // 4. Directory traversal and null byte injections MUST be rejected
        assert_eq!(normalize_archive_path("../foo.txt"), None);
        assert_eq!(normalize_archive_path("foo/../../bar.txt"), None);
        assert_eq!(normalize_archive_path("foo\0bar.txt"), None);
        assert_eq!(normalize_archive_path("/root.txt"), None);

        // 5. Windows ADS (Alternate Data Streams) and drive-slip in path segments
        if cfg!(target_os = "windows") {
            assert_eq!(normalize_archive_path("folder/file.txt:stream"), None);
            assert_eq!(normalize_archive_path("folder/C:drive"), None);
        }

        // 6. safe_output_path returns Ok for valid non-ASCII paths and handled Err for invalid paths
        let base_dir = Path::new("/base");
        let valid_out = safe_output_path(base_dir, "日本語/ドキュメント.txt");
        assert!(valid_out.is_ok());

        let valid_emoji = safe_output_path(base_dir, "📁_folder/🎉_event.json");
        assert!(valid_emoji.is_ok());

        let invalid_traversal = safe_output_path(base_dir, "日本語/../../evil.txt");
        assert!(invalid_traversal.is_err());

        let invalid_null = safe_output_path(base_dir, "café\0evil.txt");
        assert!(invalid_null.is_err());

        // 7. archive_name_parent correctly splits multibyte UTF-8 without panic
        assert_eq!(
            archive_name_parent("日本語/ドキュメント.txt"),
            ("ドキュメント.txt".to_string(), "日本語".to_string())
        );
        assert_eq!(
            archive_name_parent("📁_folder/🎉_event.json"),
            ("🎉_event.json".to_string(), "📁_folder".to_string())
        );
        assert_eq!(
            archive_name_parent("café/résumé.pdf"),
            ("résumé.pdf".to_string(), "café".to_string())
        );

        // 8. source_name_from_archive safely strips compression extensions with non-ASCII names
        assert_eq!(
            source_name_from_archive(Path::new("日本語ドキュメント.tar.gz"), ArchiveKind::Gz),
            "日本語ドキュメント.tar"
        );
        assert_eq!(
            source_name_from_archive(Path::new("café_résumé.bz2"), ArchiveKind::Bz2),
            "café_résumé"
        );
        assert_eq!(
            source_name_from_archive(Path::new("📁_folder_🎉.xz"), ArchiveKind::Xz),
            "📁_folder_🎉"
        );
    }

    /// `cat a.gz b.gz`, pbzip2 and pixz write several streams in a row; only the first one was read, without an error.
    #[test]
    fn every_stream_of_a_compressed_file_is_unpacked() {
        let dir = crate::test_dir::tempdir().unwrap();
        let mut tar = tar::Builder::new(Vec::new());
        for (name, size) in [("first.bin", 3000), ("second.bin", 5000)] {
            let mut header = tar::Header::new_gnu();
            header.set_size(size as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, &vec![b'x'; size][..]).unwrap();
        }
        let tar = tar.into_inner().unwrap();
        let packed = |kind: &str, part: &[u8]| match kind {
            "gz" => { let mut e = GzEncoder::new(Vec::new(), GzCompression::fast()); e.write_all(part).unwrap(); e.finish().unwrap() }
            "bz2" => { let mut e = BzEncoder::new(Vec::new(), BzCompression::fast()); e.write_all(part).unwrap(); e.finish().unwrap() }
            _ => { let mut e = XzEncoder::new(Vec::new(), 1); e.write_all(part).unwrap(); e.finish().unwrap() }
        };
        for kind in ["gz", "bz2", "xz"] {
            let two_streams = |bytes: &[u8]| [packed(kind, &bytes[..2000]), packed(kind, &bytes[2000..])].concat();
            for (file, bytes) in [(format!("log.{kind}"), &b"0123456789".repeat(700)), (format!("t.tar.{kind}"), &tar)] {
                let path = dir.path().join(&file);
                fs::write(&path, two_streams(bytes)).unwrap();
                let out = dir.path().join(format!("out-{file}"));
                let done = extract_archive_to_dir(&path, &path, classify_archive(&file), &out, &[], None, &mut Vec::new());
                assert_eq!(done, Ok(if file.starts_with("log") { 1 } else { 2 }), "{file}");
                if file.starts_with("log") {
                    assert!(fs::read(out.join("log")).unwrap() == *bytes, "{file}");
                }
            }
        }
    }

    #[test]
    fn a_choice_takes_what_is_below_it_and_names_keep_their_spaces() {
        let chosen = HashSet::from(["a/b".to_string(), " c".to_string()]);
        for (path, taken) in [("a/b", true), ("a/b/c/d", true), ("a", false), ("a/bc", false), (" c/x", true), ("c", false)] {
            assert_eq!(selected_match(path, &chosen), taken, "{path}");
        }
        assert_eq!(normalize_archive_path(" c/x ").as_deref(), Some(" c/x "));
        // 20,000 chosen entries of 20,000: this took minutes.
        let chosen: HashSet<String> = (0..20_000).map(|n| format!("folder/{n}.txt")).collect();
        let start = std::time::Instant::now();
        assert!(chosen.iter().all(|path| selected_match(path, &chosen)));
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    }

    #[test]
    fn what_an_extraction_leaves_out_is_said() {
        let f = link_fixture();
        let zip_path = f.root.join("mixed.zip");
        let mut zip = ZipWriter::new(File::create(&zip_path).unwrap());
        for name in ["a.txt", "A.txt", "../up.txt", "./b.txt"] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let dest = f.root.join("dest");
        let (payload, _) = extract_local(&f, &zip_path, &dest).unwrap();
        assert!(payload.skipped.iter().any(|line| line.contains("up.txt")), "{:?}", payload.skipped);
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"a.txt", "a later entry never replaces an earlier one");
        // Windows has one name for both; elsewhere both files are written.
        assert_eq!(payload.extracted, if cfg!(windows) { 2 } else { 3 }, "{:?}", payload.skipped);
        assert_eq!(payload.skipped.iter().any(|line| line.starts_with("A.txt")), cfg!(windows), "{:?}", payload.skipped);
        // The list shows "b.txt" for "./b.txt": reading it works.
        let read = |entry: &str| {
            let request = ArchiveReadEntryRequest { profile_id: None,
                source: "local".into(),
                path: zip_path.to_string_lossy().into_owned(),
                entry_path: entry.into(),
                max_bytes: None,
            };
            read_archive_entry(&f.state, request).data.map(|data| data.bytes)
        };
        assert_eq!(read("b.txt").as_deref(), Some(&b"./b.txt"[..]));
        // A choice of only unsafe names is not "everything".
        let request = ArchiveExtractRequest { profile_id: None,
            source: "local".into(),
            path: zip_path.to_string_lossy().into_owned(),
            entries: vec!["../up.txt".into()],
            destination_source: "local".into(),
            destination: f.root.join("other").to_string_lossy().into_owned(),
            overwrite: None,
        };
        assert!(extract_archive_checked(&f.state, request, None).is_err());
        assert!(!f.root.join("other").exists());
    }

    #[test]
    fn a_zip_entry_past_4_gib_is_written_as_zip64() {
        // The option decides, not the data: without it the library refuses the entry after 4 GiB were written.
        let mut zip = ZipWriter::new(io::Cursor::new(Vec::new()));
        zip.start_file("big", zip_entry_options(zip_options(None), 5 << 30, None, None)).unwrap();
        zip.write_all(b"x").unwrap();
        let big = zip.finish().unwrap().into_inner();
        let mut zip = ZipWriter::new(io::Cursor::new(Vec::new()));
        zip.start_file("big", zip_entry_options(zip_options(None), 5, None, None)).unwrap();
        zip.write_all(b"x").unwrap();
        assert!(big.len() > zip.finish().unwrap().into_inner().len(), "no Zip64 field for a 5 GiB entry");
    }
}
