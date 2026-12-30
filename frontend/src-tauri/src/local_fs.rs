use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use crate::models::{ApiResponse, LocalDirSizePayload, LocalEntry, LocalListPayload, LocalSearchPayload, LocalStat};

// ---------------------------------------------------------------------------
// Path safety primitives
// ---------------------------------------------------------------------------

/// Windows device names that map to system resources regardless of directory.
#[cfg(target_os = "windows")]
const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL",
    "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Returns true if *any* path component is a Windows reserved device name.
/// Also catches `NUL.txt`, `COM1.log`, etc. (Windows ignores the extension).
fn has_reserved_name(path: &Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        path.components().any(|c| {
            if let std::path::Component::Normal(s) = c {
                let name = s.to_string_lossy().to_ascii_uppercase();
                // Strip extension: "NUL.txt" -> "NUL"
                let stem = name.split('.').next().unwrap_or("");
                RESERVED_NAMES.contains(&stem)
            } else {
                false
            }
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        false
    }
}

/// Returns true if the final filename component contains a colon, which on
/// NTFS creates an Alternate Data Stream (e.g. `legit.txt:evil`). Windows only:
/// elsewhere `:` is an ordinary name character (downloads keep it there).
fn has_alternate_data_stream(path: &Path) -> bool {
    cfg!(windows) && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains(':'))
}

/// Returns an error string if the raw path string contains a null byte.
/// Null bytes terminate C strings and can bypass OS-level path checks.
fn check_null_byte(value: &str) -> Result<(), String> {
    if value.contains('\0') {
        Err("Path contains invalid characters (null byte).".to_string())
    } else {
        Ok(())
    }
}

/// Off Windows a file name is bytes; one that is not valid UTF-8 cannot reach the UI unchanged (it becomes U+FFFD).
/// Always false on Windows, which keeps its old behaviour.
pub(crate) fn is_non_utf8_name(name: &std::ffi::OsStr) -> bool {
    cfg!(unix) && name.to_str().is_none()
}

/// Off Windows, refuses a local path that carries U+FFFD: it came from a name that is not valid UTF-8, and acting on
/// the text would hit a different path (or a file whose real name contains U+FFFD). FireSend never guesses the bytes.
pub(crate) fn refuse_lossy_path(path: &str) -> Result<(), String> {
    if cfg!(unix) && path.contains('\u{FFFD}') {
        return Err(format!(
            "'{path}' contains a name that is not valid UTF-8 (shown as \u{FFFD}); FireSend cannot act on it. \
             Rename it with another tool first."
        ));
    }
    Ok(())
}

/// A name read from a local folder, as text. Off Windows a name that is not valid UTF-8 is refused with the folder
/// in the message; on Windows the old lossy conversion is kept.
pub(crate) fn utf8_child_name(name: &std::ffi::OsStr, folder: &Path) -> Result<String, String> {
    if is_non_utf8_name(name) {
        return Err(format!(
            "Folder '{}' contains a name that is not valid UTF-8 ('{}'); FireSend cannot transfer it. Rename it with \
             another tool first.",
            folder.display(),
            name.to_string_lossy()
        ));
    }
    Ok(name.to_string_lossy().into_owned())
}

fn default_root() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Strip the Windows verbatim prefix (`\\?\`) that `canonicalize()` adds.
/// Without this strip, paths like `\\?\C:\Users\...` are passed back into
/// `local_list` and Windows returns os error 123 (invalid path syntax).
#[cfg(target_os = "windows")]
pub(crate) fn strip_verbatim(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else if let Some(rest) = s.strip_prefix(r"\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn strip_verbatim(path: PathBuf) -> PathBuf {
    path
}

fn resolve_local_path(raw: Option<&str>) -> Result<PathBuf, String> {
    resolve_path(raw.unwrap_or_default(), false)
}

pub(crate) fn resolve_required_local_path(raw: &str) -> Result<PathBuf, String> {
    resolve_path(raw, true)
}

fn resolve_path(raw: &str, required: bool) -> Result<PathBuf, String> {
    check_null_byte(raw)?;
    refuse_lossy_path(raw)?;
    let path = if !raw.is_empty() {
        strip_verbatim(PathBuf::from(raw))
    } else if required {
        return Err("Path is required".into());
    } else {
        default_root()
    };
    if has_reserved_name(&path) {
        return Err("Path references a reserved system device name.".to_string());
    }
    if has_alternate_data_stream(&path) {
        return Err("Path contains an NTFS Alternate Data Stream specifier.".to_string());
    }

    let traversal = path.components().any(|c| c == std::path::Component::ParentDir);
    if !required {
        return if (traversal || !path.is_absolute()) && path.exists() {
            path.canonicalize().map(strip_verbatim).map_err(|e| e.to_string())
        } else {
            Ok(strip_verbatim(path))
        };
    }

    // Resolving the last component would turn a rename or delete of a link into one of its target.
    let Some(name) = path.file_name() else {
        // A drive root ("C:\\") or a path ending in "..": there is no link to keep.
        return path.canonicalize().map(strip_verbatim).map_err(|_| "Path must include a file or folder name.".into());
    };
    // Windows drops these: "notes." would open, overwrite or delete "notes".
    #[cfg(windows)]
    if name.to_string_lossy().ends_with(['.', ' ']) {
        return Err("Windows cannot use a name that ends with a dot or a space.".into());
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if path.is_absolute() && !traversal && parent.is_dir() {
        return Ok(parent.join(name));
    }
    let parent = parent.canonicalize().map_err(|_| "Parent directory does not exist or is inaccessible.")?;
    Ok(strip_verbatim(parent).join(name))
}

/// This program runs out of the Microsoft Store's package. The Store brings its updates, and Windows shows new files
/// below AppData to the package only.
pub fn in_store_package() -> bool {
    #[cfg(windows)]
    {
        const APPMODEL_ERROR_NO_PACKAGE: i32 = 15700;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentPackageFullName(length: *mut u32, name: *mut u16) -> i32;
        }
        let mut length = 0;
        // SAFETY: with a length of 0 nothing is written to the name, which may then be null.
        unsafe { GetCurrentPackageFullName(&mut length, std::ptr::null_mut()) != APPMODEL_ERROR_NO_PACKAGE }
    }
    #[cfg(not(windows))]
    false
}

pub fn secure_resolve_path(raw: &str) -> Result<PathBuf, String> {
    resolve_required_local_path(raw)
}

fn modified_ms(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|value| value.as_millis() as i64)
        .unwrap_or_default()
}

fn entry_type(metadata: &fs::Metadata) -> &'static str {
    if metadata.is_dir() {
        "dir"
    } else {
        "file"
    }
}

fn is_hidden(path: &Path, metadata: &fs::Metadata) -> bool {
    let starts_hidden = path
        .file_name()
        .and_then(|value| value.to_str())
        .map(|value| value.starts_with('.'))
        .unwrap_or(false);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        starts_hidden || metadata.file_attributes() & 0x2 != 0
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = metadata;
        starts_hidden
    }
}

fn directory_size(path: &Path) -> Result<u64, String> {
    let mut total = 0u64;
    let mut queue = VecDeque::from([path.to_path_buf()]);
    while let Some(current) = queue.pop_front() {
        let entries = fs::read_dir(&current).map_err(|e| e.to_string())?;
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let entry_path = entry.path();
            let metadata = entry.metadata().map_err(|e| e.to_string())?;
            if metadata.is_dir() {
                queue.push_back(entry_path);
            } else {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    Ok(total)
}

fn map_entry(path: &Path, metadata: &fs::Metadata) -> LocalEntry {
    let display_path = strip_verbatim(path.to_path_buf());
    LocalEntry {
        name: path
            .file_name()
            .and_then(|value| value.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| path.to_string_lossy().to_string()),
        path: display_path.to_string_lossy().to_string(),
        entry_type: entry_type(metadata).into(),
        is_hidden: is_hidden(path, metadata),
        size: if metadata.is_file() { metadata.len() } else { 0 },
        mtime: modified_ms(metadata),
        non_utf8_name: path.file_name().is_some_and(is_non_utf8_name),
    }
}

fn map_stat(path: &Path, metadata: &fs::Metadata) -> LocalStat {
    let display_path = strip_verbatim(path.to_path_buf());
    LocalStat {
        path: display_path.to_string_lossy().to_string(),
        entry_type: entry_type(metadata).into(),
        size: if metadata.is_file() {
            metadata.len()
        } else {
            directory_size(path).unwrap_or_default()
        },
        mtime: modified_ms(metadata),
    }
}

/// "~" and "~/name" as the pinned folders use them. Windows may keep Downloads, Desktop and Documents outside the home
/// folder (OneDrive).
fn from_home(raw: &str) -> Option<PathBuf> {
    let rest = raw.strip_prefix('~')?;
    let home = dirs::home_dir()?;
    if rest.is_empty() {
        return Some(home);
    }
    let name = rest.strip_prefix(['/', '\\'])?;
    let known = match name {
        "Downloads" => dirs::download_dir(),
        "Desktop" => dirs::desktop_dir(),
        "Documents" => dirs::document_dir(),
        _ => None,
    };
    Some(known.unwrap_or_else(|| home.join(name)))
}

pub fn list(local_path: Option<&str>) -> ApiResponse<LocalListPayload> {
    let real_path = match local_path.and_then(from_home).map_or_else(|| resolve_local_path(local_path), Ok) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    let metadata = match fs::metadata(&real_path) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err.to_string()),
    };
    if !metadata.is_dir() {
        return ApiResponse::err("Local path is not a directory");
    }

    let entries = match fs::read_dir(&real_path) {
        Ok(iter) => {
            let mut list = Vec::new();
            for entry in iter {
                let Ok(entry) = entry else {
                    continue;
                };
                let path = entry.path();
                let Ok(mut metadata) = entry.metadata() else {
                    continue;
                };
                // A link (junction too) is shown as what it leads to, so a linked folder opens; a dead one as a file.
                if metadata.is_symlink() {
                    metadata = fs::metadata(&path).unwrap_or(metadata);
                }
                list.push(map_entry(&path, &metadata));
            }
            list
        }
        Err(err) => return ApiResponse::err(err.to_string()),
    };

    ApiResponse::ok(LocalListPayload {
        list: entries,
        real_path: real_path.to_string_lossy().to_string(),
    })
}

pub fn stat(local_path: Option<&str>) -> ApiResponse<LocalStat> {
    let real_path = match resolve_local_path(local_path) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    match fs::metadata(&real_path) {
        Ok(metadata) => ApiResponse::ok(map_stat(&real_path, &metadata)),
        Err(err) => ApiResponse::err(err.to_string()),
    }
}

/// Recursive folder size for the size column. It stops after a second and then reports what it has as a lower bound:
/// opening the home folder read every file entry below it for half a minute. The same when something could not be read.
pub fn dir_size(local_path: Option<&str>) -> ApiResponse<LocalDirSizePayload> {
    dir_size_within(local_path, Duration::from_secs(1))
}

fn dir_size_within(local_path: Option<&str>, limit: Duration) -> ApiResponse<LocalDirSizePayload> {
    let started = Instant::now();
    let real_path = match resolve_local_path(local_path) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    let mut total = 0u64;
    let mut truncated = false;
    let mut queue = VecDeque::from([real_path.clone()]);
    while let Some(current) = queue.pop_front() {
        if started.elapsed() >= limit {
            truncated = true;
            break;
        }
        let entries = match fs::read_dir(&current) {
            Ok(value) => value,
            Err(_) => {
                truncated = true;
                continue;
            }
        };
        for (n, entry) in entries.enumerate() {
            // One folder can hold a million files.
            if n % 512 == 511 && started.elapsed() >= limit {
                truncated = true;
                break;
            }
            let Ok((entry, file_type)) = entry.and_then(|entry| entry.file_type().map(|kind| (entry, kind))) else {
                truncated = true;
                continue;
            };
            if file_type.is_dir() {
                // Skip symlinked directories during size aggregation to avoid infinite cycles
                if !file_type.is_symlink() {
                    queue.push_back(entry.path());
                }
            } else if !file_type.is_symlink() {
                match entry.metadata() {
                    Ok(metadata) => total = total.saturating_add(metadata.len()),
                    Err(_) => truncated = true,
                }
            }
        }
    }
    ApiResponse::ok(LocalDirSizePayload {
        path: real_path.to_string_lossy().to_string(),
        size: total,
        truncated,
    })
}

/// One search of a pane. It is over after `SEARCH_LIMIT`, or as soon as that pane asks for another one (an empty query
/// only stops the last one): nobody waits for the old answer any more.
pub(crate) struct SearchRun {
    newest: &'static AtomicU64,
    own: u64,
    until: Instant,
}

pub(crate) const SEARCH_LIMIT: Duration = Duration::from_secs(30);
pub(crate) const MAX_SEARCH_RESULTS: usize = 2000;

impl SearchRun {
    pub(crate) fn start(newest: &'static AtomicU64) -> Self {
        Self { newest, own: newest.fetch_add(1, Ordering::SeqCst) + 1, until: Instant::now() + SEARCH_LIMIT }
    }

    pub(crate) fn over(&self) -> bool {
        self.newest.load(Ordering::Relaxed) != self.own || Instant::now() >= self.until
    }
}

pub fn search(local_path: Option<&str>, query: &str) -> ApiResponse<LocalSearchPayload> {
    static NEWEST: AtomicU64 = AtomicU64::new(0);
    let run = SearchRun::start(&NEWEST);
    let root = match resolve_local_path(local_path) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    ApiResponse::ok(search_below(root, query, || run.over()))
}

fn search_below(root: PathBuf, query: &str, over: impl Fn() -> bool) -> LocalSearchPayload {
    let mut found = LocalSearchPayload::default();
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return found;
    }
    let mut queue = VecDeque::from([root]);
    while let Some(path) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&path) else {
            found.truncated = true;
            continue;
        };
        for entry in entries.flatten() {
            if over() || found.list.len() >= MAX_SEARCH_RESULTS {
                found.truncated = true;
                return found;
            }
            let child_path = entry.path();
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let Some(name) = child_path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if name.to_lowercase().contains(&needle) {
                found.list.push(map_entry(&child_path, &metadata));
            }
            if metadata.is_dir() {
                queue.push_back(child_path);
            }
        }
    }
    found
}

pub fn create_path(local_path: &str, create_kind: &str) -> ApiResponse<serde_json::Value> {
    let resolved = match resolve_required_local_path(local_path) {
        Ok(path) => path,
        Err(err) => return ApiResponse::err(err),
    };
    let kind = create_kind.trim().to_ascii_lowercase();
    if resolved.symlink_metadata().is_ok() {
        return ApiResponse::err(format!("{} is already there.", resolved.file_name().unwrap_or(resolved.as_os_str()).to_string_lossy()));
    }

    match kind.as_str() {
        "dir" | "directory" | "folder" => {
            if let Err(err) = fs::create_dir_all(&resolved) {
                return ApiResponse::err(err.to_string());
            }
            ApiResponse::ok(serde_json::json!({
                "created": true,
                "kind": "dir",
                "path": resolved.to_string_lossy().to_string(),
            }))
        }
        "file" => {
            if let Some(parent) = resolved.parent() {
                if !parent.as_os_str().is_empty() {
                    if let Err(err) = fs::create_dir_all(parent) {
                        return ApiResponse::err(err.to_string());
                    }
                }
            }
            if let Err(err) = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&resolved)
            {
                return ApiResponse::err(err.to_string());
            }
            ApiResponse::ok(serde_json::json!({
                "created": true,
                "kind": "file",
                "path": resolved.to_string_lossy().to_string(),
            }))
        }
        _ => ApiResponse::err("Unsupported create kind. Use 'file' or 'dir'."),
    }
}

pub fn rename_path(local_path: &str, new_name: &str) -> ApiResponse<serde_json::Value> {
    let source = match resolve_required_local_path(local_path) {
        Ok(path) => path,
        Err(err) => return ApiResponse::err(err),
    };
    if new_name.is_empty() {
        return ApiResponse::err("New name is required.");
    }
    if new_name.contains('/') || new_name.contains('\\') {
        return ApiResponse::err("New name must not contain path separators.");
    }

    let destination = match source.parent() {
        Some(parent) => parent.join(new_name),
        None => return ApiResponse::err("Cannot rename this path."),
    };

    // Windows finds "readme" when asked for "README": a change of letter case is a rename of the file itself.
    let same_file = cfg!(windows)
        && source.file_name().is_some_and(|old| old.to_string_lossy().to_lowercase() == new_name.to_lowercase())
        && fs::canonicalize(&source).ok() == fs::canonicalize(&destination).ok();
    if !same_file && destination.symlink_metadata().is_ok() {
        return ApiResponse::err("A file or folder with that name already exists.");
    }

    match fs::rename(&source, &destination) {
        Ok(_) => ApiResponse::ok(serde_json::json!({
            "renamed": true,
            "path": strip_verbatim(destination).to_string_lossy().to_string(),
        })),
        Err(err) => ApiResponse::err(err.to_string()),
    }
}

fn strip_readonly_recursive(path: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.is_symlink() {
            return;
        }
        let mut permissions = metadata.permissions();
        if permissions.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
        if metadata.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    strip_readonly_recursive(&entry.path());
                }
            }
        }
    }
}

fn refuse_root(path: &Path) -> Result<(), String> {
    match path.parent() {
        Some(_) => Ok(()),
        None => Err(format!("{} is a drive or file system root; it is never deleted.", path.display())),
    }
}

pub fn fast_delete_local_path(target: &Path) -> Result<(), String> {
    refuse_root(target)?;
    let metadata = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("Failed to read metadata for {}: {err}", target.display())),
    };
    if metadata.is_symlink() {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt;
            if metadata.file_type().is_symlink_dir() {
                return fs::remove_dir(target).map_err(|e| e.to_string());
            }
        }
        return fs::remove_file(target).map_err(|e| e.to_string());
    }

    if !metadata.is_dir() {
        if metadata.permissions().readonly() {
            let mut perms = metadata.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = fs::set_permissions(target, perms);
        }
        return fs::remove_file(target).map_err(|e| e.to_string());
    }

    // It's a directory
    // Attempt 1: Standard remove_dir_all
    if let Ok(()) = fs::remove_dir_all(target) {
        return Ok(());
    }

    // Attempt 2: Strip readonly flags recursively across all subfiles/dirs, then remove_dir_all
    strip_readonly_recursive(target);
    fs::remove_dir_all(target).map_err(|e| format!("Failed to remove directory {}: {e}", target.display()))
}

pub fn delete_path(local_path: &str) -> ApiResponse<serde_json::Value> {
    let target = match resolve_required_local_path(local_path) {
        Ok(path) => path,
        Err(err) => return ApiResponse::err(err),
    };

    match fast_delete_local_path(&target) {
        Ok(_) => ApiResponse::ok(serde_json::json!({
            "deleted": true,
            "path": strip_verbatim(target).to_string_lossy().to_string(),
        })),
        Err(err) => ApiResponse::err(err),
    }
}

/// Why the Recycle Bin did not take an item, for people.
fn recycle_reason(error: String) -> String {
    let known = [
        ("network path", "network drives have no Recycle Bin"),
        ("non-fixed drive", "this drive has no Recycle Bin"),
        ("too large to recycle", "it does not fit into the Recycle Bin"),
        ("NukeOnDelete", "the Recycle Bin is turned off for this drive"),
    ];
    known.iter().find(|(part, _)| error.contains(part)).map_or(error, |(_, reason)| reason.to_string())
}

/// Moves what it can; the rest with the reason. A batch stops at the first item it cannot move, so it is halved until
/// that item is alone.
fn recycle(paths: &[PathBuf], left: &mut Vec<(PathBuf, String)>) {
    if let Err(error) = crate::sync_plan::move_batch_to_recycle_bin(paths) {
        recycle_in_halves(paths, error, left);
    }
}

fn recycle_in_halves(paths: &[PathBuf], error: String, left: &mut Vec<(PathBuf, String)>) {
    let still_there: Vec<PathBuf> = paths.iter().filter(|path| path.symlink_metadata().is_ok()).cloned().collect();
    match still_there.as_slice() {
        [] => {}
        [path] => left.push((path.clone(), recycle_reason(error))),
        more => {
            let (first, second) = more.split_at(more.len() / 2);
            recycle(first, left);
            recycle(second, left);
        }
    }
}

/// Deletes files, folders and links (never what a link points to): into the Recycle Bin, or for good when `permanent`.
pub fn delete_paths(paths: &[String], permanent: bool) -> crate::models::LocalDeleteResult {
    use crate::models::{LocalDeleteProblem, LocalDeleteResult};
    let mut result = LocalDeleteResult::default();
    let mut to_bin: Vec<(PathBuf, &String)> = Vec::new();
    for path in paths {
        let checked = if permanent {
            delete_path(path).error.map_or(Ok(None), Err)
        } else {
            resolve_required_local_path(path).and_then(|target| refuse_root(&target).map(|()| Some(target)))
        };
        match checked {
            Ok(Some(target)) if target.symlink_metadata().is_ok() => to_bin.push((target, path)),
            Ok(_) => result.deleted.push(path.clone()),
            Err(error) => result.failed.push(LocalDeleteProblem { path: path.clone(), error }),
        }
    }
    let targets: Vec<PathBuf> = to_bin.iter().map(|(target, _)| target.clone()).collect();
    let mut left = Vec::new();
    match crate::sync_plan::check_recyclable(&targets) {
        // Just looked at as a whole: large folders are not read a second time.
        Ok(checked) => {
            if let Err(error) = crate::sync_plan::move_checked_to_recycle_bin(&targets, checked) {
                recycle_in_halves(&targets, error, &mut left);
            }
        }
        Err(error) => left = targets.into_iter().map(|target| (target, recycle_reason(error.clone()))).collect(),
    }
    let mut left: std::collections::HashMap<PathBuf, String> = left.into_iter().collect();
    for (target, path) in to_bin {
        match left.remove(&target) {
            Some(error) => result.not_recyclable.push(LocalDeleteProblem { path: path.clone(), error }),
            None => result.deleted.push(path.clone()),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A delete goes to the Recycle Bin; a link goes alone, never what it points to; what the bin refuses stays until
    /// the user says "for good".
    #[test]
    fn local_delete_uses_the_recycle_bin_and_never_follows_a_link() {
        let base = crate::test_dir::tempdir().unwrap();
        let shown = |name: &str| base.path().join(name).to_string_lossy().into_owned();
        let kept = base.path().join("kept");
        fs::create_dir(&kept).unwrap();
        fs::write(kept.join("keep.txt"), b"keep").unwrap();
        let tag = format!("fs-r70-{}.txt", uuid::Uuid::new_v4().simple());
        fs::write(base.path().join(&tag), b"to the bin").unwrap();
        fs::create_dir(base.path().join("folder")).unwrap();
        fs::write(base.path().join("folder/inner.txt"), b"inner").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&kept, base.path().join("link")).unwrap();
        // A junction needs no special rights, unlike a symbolic link.
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J", &shown("link"), &shown("kept")]).output().unwrap().status.success());

        let all = [shown(&tag), shown("folder"), shown("link"), shown("gone")];
        let result = delete_paths(&all, false);
        assert_eq!((result.not_recyclable, result.failed), (vec![], vec![]));
        assert_eq!(result.deleted.len(), 4);
        for path in &all {
            assert!(Path::new(path).symlink_metadata().is_err(), "{path} is still there");
        }
        assert_eq!(fs::read(kept.join("keep.txt")).unwrap(), b"keep", "the link's target must stay");
        #[cfg(target_os = "linux")]
        assert!(crate::sync_plan::linux_trash_tests::trashed(&base.path().join(&tag)).is_some());
        #[cfg(windows)]
        {
            let find = format!("(New-Object -ComObject Shell.Application).NameSpace(10).Items() | Where-Object {{ $_.Name -like '{}*' }}", &tag[..tag.len() - 4]);
            let found = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &find]).output().unwrap();
            assert!(!found.stdout.is_empty(), "not in the Recycle Bin");
        }

        // Windows reads "odd." as "odd": refused, and the neighbour stays.
        #[cfg(windows)]
        {
            let odd = format!(r"\\?\{}", shown("odd."));
            fs::write(&odd, b"odd").unwrap();
            fs::write(base.path().join("odd"), b"neighbour").unwrap();
            for permanent in [false, true] {
                assert_eq!(delete_paths(&[shown("odd.")], permanent).failed.len(), 1);
            }
            assert_eq!(fs::read(base.path().join("odd")).unwrap(), b"neighbour");
            // One item in use does not hold up the others.
            use std::os::windows::fs::OpenOptionsExt;
            for name in ["a.txt", "busy.txt", "c.txt"] {
                fs::write(base.path().join(name), b"x").unwrap();
            }
            let busy = fs::OpenOptions::new().read(true).share_mode(1).open(base.path().join("busy.txt")).unwrap();
            let result = delete_paths(&[shown("a.txt"), shown("busy.txt"), shown("c.txt")], false);
            assert_eq!(result.deleted, [shown("a.txt"), shown("c.txt")]);
            assert_eq!(result.not_recyclable[0].path, shown("busy.txt"));
            drop(busy);
            assert_eq!(delete_paths(&[shown("busy.txt")], true).deleted, [shown("busy.txt")]);
        }
        // Only the guard is asked, never a delete: a mistake there must not cost a drive.
        assert!(refuse_root(Path::new(if cfg!(windows) { r"C:\" } else { "/" })).is_err());
    }

    /// A local delete takes a socket and a FIFO as files (unlink), never as folders, and does not follow a link.
    #[cfg(unix)]
    #[test]
    fn local_delete_removes_sockets_and_fifos_as_files() {
        let base = crate::test_dir::tempdir().unwrap();
        let tree = base.path().join("tree");
        let outside = base.path().join("outside");
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"keep").unwrap();
        let _sock = std::os::unix::net::UnixListener::bind(tree.join("sock")).unwrap();
        let fifo = std::ffi::CString::new(tree.join("sub/fifo").to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        std::os::unix::fs::symlink(&outside, tree.join("link")).unwrap();
        fast_delete_local_path(&tree.join("sock")).unwrap();
        assert!(fs::symlink_metadata(tree.join("sock")).is_err(), "the socket itself is removed");
        fast_delete_local_path(&tree).unwrap();
        assert!(!tree.exists());
        assert!(outside.join("keep.txt").exists(), "the link was not followed");
    }

    /// The path check only: no test may ever hand a real root to the delete.
    #[test]
    fn a_root_is_refused_before_anything_is_deleted() {
        let roots: &[&str] = if cfg!(windows) { &["C:\\", "Z:\\", "\\\\server\\share\\"] } else { &["/"] };
        for root in roots {
            assert!(refuse_root(Path::new(root)).is_err(), "{root}");
        }
        assert!(refuse_root(crate::test_dir::tempdir().unwrap().path()).is_ok());
    }

    /// The delete once fell back to `cmd /C rmdir`, where "a&b" means: delete "a", then run "b".
    #[cfg(windows)]
    #[test]
    fn deleting_a_folder_named_like_a_command_touches_nothing_else() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = crate::test_dir::tempdir().unwrap();
        let (sibling, target) = (base.path().join("a"), base.path().join("a&b"));
        fs::create_dir(&sibling).unwrap();
        fs::write(sibling.join("keep.txt"), b"keep").unwrap();
        fs::create_dir(&target).unwrap();
        let held = fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(target.join("held")).unwrap();
        assert!(fast_delete_local_path(&target).is_err(), "a file in it is in use");
        assert_eq!(fs::read(sibling.join("keep.txt")).unwrap(), b"keep");
        drop(held);
        fast_delete_local_path(&target).unwrap();
        assert!(!target.exists());
    }

    // --- check_null_byte ---

    #[test]
    fn null_byte_is_rejected() {
        assert!(check_null_byte("C:\\legit\\\0evil").is_err());
    }

    #[test]
    fn null_byte_absent_is_ok() {
        assert!(check_null_byte("C:\\Users\\user\\Downloads").is_ok());
    }

    // --- has_reserved_name ---

    #[cfg(windows)] // Windows path syntax and device names
    #[test]
    fn nul_device_is_reserved() {
        assert!(has_reserved_name(Path::new("C:\\Windows\\NUL")));
    }

    #[cfg(windows)] // Windows path syntax and device names
    #[test]
    fn nul_with_extension_is_reserved() {
        // Windows ignores extensions on device names
        assert!(has_reserved_name(Path::new("C:\\Downloads\\NUL.txt")));
    }

    #[cfg(windows)] // Windows path syntax and device names
    #[test]
    fn com1_is_reserved() {
        assert!(has_reserved_name(Path::new("C:\\COM1")));
    }

    #[cfg(windows)] // Windows path syntax and device names
    #[test]
    fn lpt9_is_reserved() {
        assert!(has_reserved_name(Path::new("D:\\logs\\LPT9")));
    }

    #[test]
    fn normal_path_not_reserved() {
        assert!(!has_reserved_name(Path::new("C:\\Users\\user\\file.txt")));
    }

    #[test]
    fn word_containing_reserved_stem_not_reserved() {
        // "CONSOLE" should not match "CON"
        assert!(!has_reserved_name(Path::new("C:\\logs\\CONSOLE.log")));
    }

    // --- has_alternate_data_stream ---

    #[cfg(windows)]
    #[test]
    fn ads_colon_detected() {
        assert!(has_alternate_data_stream(Path::new("C:\\Users\\file.txt:evil")));
    }

    #[cfg(windows)] // Windows path syntax and device names
    #[test]
    fn plain_path_has_no_ads() {
        assert!(!has_alternate_data_stream(Path::new("C:\\Users\\file.txt")));
    }

    /// Off Windows a colon is an ordinary name character: such a file can be listed, renamed and deleted.
    #[cfg(not(windows))]
    #[test]
    fn colon_names_are_plain_names_off_windows() {
        assert!(!has_alternate_data_stream(Path::new("/home/u/file.txt:evil")));
        let dir = crate::test_dir::tempdir().unwrap();
        let named = dir.path().join("a:b.txt");
        fs::write(&named, b"x").unwrap();
        assert!(stat(named.to_str()).ok);
        let renamed = rename_path(named.to_str().unwrap(), "c:d.txt");
        assert!(renamed.ok, "{:?}", renamed.error);
        assert!(delete_path(dir.path().join("c:d.txt").to_str().unwrap()).ok);
    }

    // --- resolve_required_local_path (create-intent branch) ---

    #[test]
    fn traversal_path_rejected_when_parent_missing() {
        // ../../hopefully/nonexistent — parent won't canonicalize
        let result = resolve_required_local_path("../../hopefully_does_not_exist_XYZ/evil.txt");
        assert!(result.is_err(), "expected traversal path to be rejected");
    }

    // --- names that are not valid UTF-8 (Linux) ---

    /// A name made of invalid UTF-8 bytes is listed with the flag, and every operation on its (lossy) path is
    /// refused: never applied to the decoy file whose real name is that lossy text.
    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_names_are_flagged_and_every_operation_refuses_them() {
        use std::os::unix::ffi::OsStrExt;
        let dir = crate::test_dir::tempdir().unwrap();
        let bad = std::ffi::OsStr::from_bytes(b"bad\xff\xfename.txt");
        fs::write(dir.path().join(bad), b"real").unwrap();
        let lossy = bad.to_string_lossy().into_owned();
        fs::write(dir.path().join(&lossy), b"decoy").unwrap();
        let listed = list(Some(dir.path().to_str().unwrap())).data.unwrap().list;
        let flagged: Vec<&LocalEntry> = listed.iter().filter(|e| e.non_utf8_name).collect();
        assert_eq!((listed.len(), flagged.len()), (2, 1), "{listed:?}");
        // map_entry's existing fallback: a name that is not UTF-8 is shown as the whole lossy path (unchanged).
        assert_eq!(flagged[0].name, flagged[0].path);
        assert!(flagged[0].path.ends_with(&lossy));
        let shown = flagged[0].path.clone();

        let refused = |error: Option<String>, what: &str| {
            let error = error.unwrap_or_else(|| panic!("{what} must be refused"));
            assert!(error.contains("not valid UTF-8"), "{what}: {error}");
        };
        refused(stat(Some(&shown)).error, "stat");
        refused(list(Some(&shown)).error, "list");
        refused(rename_path(&shown, "renamed.txt").error, "rename");
        refused(delete_path(&shown).error, "delete");
        refused(create_path(&shown, "file").error, "create");
        refused(search(Some(&shown), "x").error, "search");
        assert_eq!(fs::read(dir.path().join(&lossy)).unwrap(), b"decoy", "the decoy is untouched");
        assert_eq!(fs::read(dir.path().join(bad)).unwrap(), b"real");
        assert!(!dir.path().join("renamed.txt").exists());

        let mut out = Vec::new();
        let err = crate::transfer::collect_local_upload_entries(dir.path(), "/r", None, None, "d".into(), &mut out)
            .unwrap_err();
        assert!(err.contains("not valid UTF-8"), "folder upload: {err}");
        let err = crate::mcp::security::McpSecurityManager::new().validate_local_path(None, &shown).unwrap_err();
        assert!(err.contains("not valid UTF-8"), "MCP: {err}");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let walked = crate::sync_plan::walk_local_sync(dir.path(), &cancel, None).unwrap();
        let unread: Vec<_> = walked.iter().filter(|i| i.unreadable.is_some()).collect();
        assert_eq!(unread.len(), 1, "sync skips it as unreadable: {walked:?}");
        assert_eq!(walked.len(), 2);
    }

    /// Windows keeps its old behaviour: no flag, no refusal.
    #[cfg(windows)]
    #[test]
    fn windows_never_refuses_a_replacement_character() {
        assert!(refuse_lossy_path("C:/dl/a\u{FFFD}b.txt").is_ok());
        assert!(!is_non_utf8_name(std::ffi::OsStr::new("a\u{FFFD}b.txt")));
    }
}

#[cfg(test)]
mod dir_size_tests {
    use super::*;

    #[test]
    fn a_folder_size_stops_at_its_time_limit() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/a"), [0u8; 700]).unwrap();
        let path = dir.path().to_str();
        let whole = dir_size(path).data.unwrap();
        assert_eq!((whole.size, whole.truncated), (700, false));
        let cut = dir_size_within(path, Duration::ZERO).data.unwrap();
        assert_eq!((cut.size, cut.truncated), (0, true));
    }

    #[test]
    fn a_search_finds_any_letter_case_and_says_when_it_is_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        for name in ["\u{c4}rger.txt", "sub/\u{e4}rger 2.txt", "other.txt"] {
            fs::write(dir.path().join(name), b"x").unwrap();
        }
        let whole = search(dir.path().to_str(), " \u{e4}RGER ").data.unwrap();
        assert_eq!((whole.list.len(), whole.truncated), (2, false));
        let stopped = search_below(dir.path().to_path_buf(), "txt", || true);
        assert_eq!((stopped.list.len(), stopped.truncated), (0, true));

        // A newer search of the same pane ends the older one.
        static NEWEST: AtomicU64 = AtomicU64::new(0);
        let old = SearchRun::start(&NEWEST);
        assert!(!old.over());
        let new = SearchRun::start(&NEWEST);
        assert!(old.over() && !new.over());
    }

    /// Windows refused it: the new name was "already taken", by the file itself.
    /// The pinned folders of a new installation ("~/Downloads") could not be opened.
    #[test]
    fn a_path_from_home_opens() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(list(Some("~")).data.unwrap().real_path, home.to_string_lossy());
        assert_eq!(from_home("~/Downloads"), dirs::download_dir().or_else(|| Some(home.join("Downloads"))));
        assert_eq!(from_home("~/Projects/x"), Some(home.join("Projects/x")));
        assert_eq!(from_home("~file"), None);
        assert_eq!(from_home("/srv/~"), None);
    }

    #[test]
    fn a_rename_may_change_only_the_letter_case() {
        let dir = crate::test_dir::tempdir().unwrap();
        let old = dir.path().join("Readme.TXT");
        fs::write(&old, b"x").unwrap();
        let renamed = rename_path(&old.to_string_lossy(), "README.txt");
        assert!(renamed.ok, "{:?}", renamed.error);
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["README.txt"]);
        fs::write(dir.path().join("other.txt"), b"y").unwrap();
        assert!(!rename_path(&dir.path().join("README.txt").to_string_lossy(), "other.txt").ok, "never replaces another file");
        assert_eq!(fs::read(dir.path().join("other.txt")).unwrap(), b"y");
    }

    /// "New folder" with a name that is there said it was created.
    #[test]
    fn creating_what_is_there_says_so_and_changes_nothing() {
        let dir = crate::test_dir::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        for (name, kind) in [("photos", "dir"), ("notes.txt", "file")] {
            assert!(create_path(&at(name), kind).ok, "{name}");
        }
        fs::write(at("notes.txt"), "mine").unwrap();
        for (name, kind) in [("photos", "dir"), ("photos", "file"), ("notes.txt", "file"), ("notes.txt", "dir")] {
            assert_eq!(create_path(&at(name), kind).error.unwrap(), format!("{name} is already there."));
        }
        assert_eq!(fs::read_to_string(at("notes.txt")).unwrap(), "mine");
    }

    /// Linked folders were listed as files of 0 bytes and could not be opened.
    #[test]
    fn a_linked_folder_is_listed_as_a_folder_and_deleting_it_keeps_its_target() {
        let dir = crate::test_dir::tempdir().unwrap();
        let (target, shown) = (dir.path().join("target"), dir.path().join("shown"));
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&shown).unwrap();
        fs::write(target.join("inside.txt"), b"keep").unwrap();
        let link = shown.join("link");
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&target).output().unwrap().status.success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let listed = list(Some(&shown.to_string_lossy())).data.unwrap().list;
        assert_eq!((listed.len(), listed[0].entry_type.as_str()), (1, "dir"));
        assert_eq!(list(Some(&listed[0].path)).data.unwrap().list[0].name, "inside.txt");
        assert!(delete_path(&listed[0].path).ok);
        assert!(link.symlink_metadata().is_err());
        assert_eq!(fs::read(target.join("inside.txt")).unwrap(), b"keep");
    }
}
