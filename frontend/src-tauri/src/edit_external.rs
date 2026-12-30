//! Edit a server file in a desktop app (round 25, WinSCP/FileZilla "edit"): the file is copied into its own folder in
//! the viewer temp root (`edit-<id>/<name>`), opened with the default app or the one the user picks, and every save
//! there is uploaded back through the viewer's safe remote save (temp next to the file, CLOSE checked, mode kept,
//! renamed over). A server file that changed since we downloaded or last uploaded it is never overwritten: nothing is
//! uploaded and `edit-external:state` says `conflict`. A copy whose last version did not reach the server is never
//! deleted (stop and app exit keep it).

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

use notify::{EventKind, RecursiveMode, Watcher};
use uuid::Uuid;

use crate::{
    models::{
        ApiResponse, EditExternalState, EditExternalStatePayload, ViewerEditExternalPayload,
        ViewerEditExternalStopPayload, ViewerMaterializeTempRequest,
    },
    state::AppState,
    viewer,
};

pub const EVENT: &str = "edit-external:state";
pub const NO_APP_FOR_TYPE: &str = "NO_APP_FOR_TYPE";
/// Editors save in bursts (temp file, rename, attributes): upload once the file was quiet this long.
const QUIET: Duration = Duration::from_secs(1);

pub type Emit = Arc<dyn Fn(&EditExternalStatePayload) + Send + Sync>;

/// Sends every state change to the frontend as the `edit-external:state` event.
pub fn emitter(app: tauri::AppHandle) -> Emit {
    use tauri::Emitter;
    Arc::new(move |payload: &EditExternalStatePayload| {
        let _ = app.emit(EVENT, payload);
    })
}

/// How the file is opened.
#[derive(Clone, Copy)]
pub enum Open {
    /// The app registered for its type.
    Default,
    /// The OS app chooser.
    Choose,
}

/// Size, modification time and SHA-256 of the local copy. The hash is there because an mtime can be coarse: a
/// same-size save in the same tick as the last sync differs only in content (it was skipped, and stop removed it).
/// A hash that cannot be read now but was before counts as changed (upload is tried, the copy is kept).
type Stamp = (u64, Option<SystemTime>, Option<String>);

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    let hash = path.to_str().and_then(|p| crate::transfer::checksum::hash_local_file_sha256(p).ok());
    Some((meta.len(), meta.modified().ok(), hash))
}

struct Synced {
    /// The server file as we last downloaded or wrote it: (mtime, size).
    remote: (Option<u64>, u64),
    /// The local copy when it last matched the server file.
    local: Option<Stamp>,
}

struct Edit {
    id: String,
    state: Arc<AppState>,
    /// The server as the tab names it (`viewer::remote_profile`), checked again at every upload.
    profile_id: String,
    remote_path: String,
    file: PathBuf,
    synced: Mutex<Synced>,
    emit: Emit,
}

/// None tells the worker to stop.
type Message = Option<notify::Result<notify::Event>>;

struct Running {
    edit: Arc<Edit>,
    watcher: notify::RecommendedWatcher,
    stop: flume::Sender<Message>,
    worker: JoinHandle<()>,
}

static EDITS: LazyLock<Mutex<HashMap<String, Running>>> = LazyLock::new(Default::default);

fn edits() -> std::sync::MutexGuard<'static, HashMap<String, Running>> {
    EDITS.lock().unwrap_or_else(|e| e.into_inner())
}

impl Edit {
    fn report(&self, state: EditExternalState) -> EditExternalStatePayload {
        EditExternalStatePayload {
            edit_id: self.id.clone(),
            path: self.remote_path.clone(),
            state,
            local_path: self.file.to_string_lossy().to_string(),
            remote_mtime: None,
            at: None,
            error: None,
            kept: None,
        }
    }
}

/// The upload must not happen: the server file now (`(mtime, size)`, None = gone) is not the one we last downloaded or
/// wrote (`base`).
fn conflict(base: (Option<u64>, u64), now: Option<(u64, u64)>) -> bool {
    viewer::changed_since_open(base.0, Some(base.1), now)
}

/// An event about the file named `name` in the watched folder (editors often write a temp file and rename it over,
/// so the folder is watched and the name matched). Reads are not changes.
fn touches(event: &notify::Event, name: &OsStr) -> bool {
    !matches!(event.kind, EventKind::Access(_)) && event.paths.iter().any(|path| path.file_name() == Some(name))
}

/// Waits for an event about `name`, then until `quiet` passed without another one: true. False on stop, even with a
/// change pending (stop keeps such a copy).
fn wait_for_save(rx: &flume::Receiver<Message>, name: &OsStr, quiet: Duration) -> bool {
    loop {
        match rx.recv() {
            Ok(Some(Ok(event))) if touches(&event, name) => break,
            Ok(Some(Err(err))) => eprintln!("[EDIT_EXTERNAL] watch error: {err}"),
            Ok(Some(Ok(_))) => {}
            Ok(None) | Err(_) => return false,
        }
    }
    let mut deadline = Instant::now() + quiet;
    loop {
        match rx.recv_deadline(deadline) {
            Ok(Some(Ok(event))) if touches(&event, name) => deadline = Instant::now() + quiet,
            Ok(Some(_)) => {}
            Err(flume::RecvTimeoutError::Timeout) => return true,
            Ok(None) | Err(flume::RecvTimeoutError::Disconnected) => return false,
        }
    }
}

fn run(edit: &Edit, rx: &flume::Receiver<Message>) {
    let name = edit.file.file_name().map(OsStr::to_os_string).unwrap_or_else(|| OsString::from("file"));
    while wait_for_save(rx, &name, QUIET) {
        upload(edit);
    }
}

const CHANGED_WHILE_SENT: &str = "The file was saved again while it was being sent.";

/// What went out of the local copy: an editor that saves again meanwhile cuts the file or mixes two versions.
#[derive(Default)]
struct Sent {
    checks: u8,
    len: u64,
    hash: sha2::Sha256,
}

struct Watched {
    data: fs::File,
    sent: Arc<Mutex<Sent>>,
}

impl std::io::Read for Watched {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.data.read(buf)?;
        let mut sent = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        sent.len += n as u64;
        sha2::Digest::update(&mut sent.hash, &buf[..n]);
        Ok(n)
    }
}

/// Uploads the local copy when it changed since it last matched the server file, unless the server file changed.
fn upload(edit: &Edit) {
    // Gone while an editor replaces it: the rename that brings it back is another event.
    let Some(local) = stamp(&edit.file) else { return };
    let base = {
        let synced = edit.synced.lock().unwrap_or_else(|e| e.into_inner());
        if synced.local.as_ref() == Some(&local) {
            return;
        }
        synced.remote
    };
    let seen = Arc::new(Mutex::new(None));
    let seen_in_check = Arc::clone(&seen);
    let sent = Arc::new(Mutex::new(Sent::default()));
    let (sent_in_check, wanted) = (Arc::clone(&sent), local.clone());
    let result = fs::File::open(&edit.file)
        .map_err(|e| format!("Could not read {}: {e}", edit.file.display()))
        .and_then(|data| {
            let profile_id = viewer::remote_profile(&edit.state, Some(&edit.profile_id), "save")?;
            let data = Watched { data, sent: Arc::clone(&sent) };
            viewer::save_remote_file(&edit.state, &profile_id, &edit.remote_path, data, Some(move |now| {
                let mut sent = sent_in_check.lock().unwrap_or_else(|e| e.into_inner());
                sent.checks += 1;
                // Asked before the first byte and again before the new file takes its place.
                if sent.checks > 1 && (sent.len, Some(hex::encode(sha2::Digest::finalize(sent.hash.clone())))) != (wanted.0, wanted.2.clone()) {
                    return Err(CHANGED_WHILE_SENT.to_string());
                }
                *seen_in_check.lock().unwrap_or_else(|e| e.into_inner()) = now;
                if conflict(base, now) {
                    Err(viewer::CHANGED_ON_SERVER.to_string())
                } else {
                    Ok(())
                }
            }))
        });
    let report = match result {
        Ok(answer) => {
            let remote = (answer["mtime"].as_u64(), answer["size"].as_u64().unwrap_or(local.0));
            *edit.synced.lock().unwrap_or_else(|e| e.into_inner()) = Synced { remote, local: Some(local) };
            let mut report = edit.report(EditExternalState::Uploaded);
            report.at = Some(chrono::Utc::now().timestamp_millis().max(0) as u64);
            report
        }
        // The save that changed it is the next event.
        Err(err) if err == CHANGED_WHILE_SENT => return,
        Err(err) if err == viewer::CHANGED_ON_SERVER => {
            let mut report = edit.report(EditExternalState::Conflict);
            report.remote_mtime = seen.lock().unwrap_or_else(|e| e.into_inner()).map(|(mtime, _)| mtime);
            eprintln!("[EDIT_EXTERNAL] {} changed on the server; not uploaded, local copy kept", edit.remote_path);
            report
        }
        Err(err) => {
            let mut report = edit.report(EditExternalState::Failed);
            report.error = Some(err);
            report
        }
    };
    (edit.emit)(&report);
}

/// Copies the server file into a new `edit-<id>` folder and starts watching it. Answers the edit id and the copy.
pub fn begin(
    state: &Arc<AppState>,
    request: &ViewerMaterializeTempRequest,
    emit: Emit,
) -> Result<(String, PathBuf), String> {
    // Before anything is downloaded: the server's name, then the local name it would get.
    refuse_runnable_name(request.path.rsplit('/').next().unwrap_or_default())?;
    refuse_runnable_name(&viewer::safe_local_name(&request.path))?;
    let profile_id = viewer::remote_profile(state, request.profile_id.as_deref(), "try")?;
    let id = Uuid::new_v4().simple().to_string();
    let dir = viewer::ensure_temp_root()?.join(format!("{}{id}", viewer::EDIT_DIR_PREFIX));
    fs::create_dir(&dir).map_err(|e| format!("Could not create the edit folder: {e}"))?;
    let file = dir.join(viewer::safe_local_name(&request.path));
    let started = (|| {
        let (size, mtime) = viewer::download_to(state, &profile_id, &request.path, &file)?;
        let (tx, rx) = flume::unbounded::<Message>();
        let stop = tx.clone();
        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = tx.send(Some(res));
        })
        .map_err(|e| format!("Could not watch the edited file: {e}"))?;
        watcher
            .watch(&dir, RecursiveMode::NonRecursive)
            .map_err(|e| format!("Could not watch the edited file: {e}"))?;
        let edit = Arc::new(Edit {
            id: id.clone(),
            state: Arc::clone(state),
            profile_id: request.profile_id.clone().unwrap_or_else(|| profile_id.clone()),
            remote_path: request.path.clone(),
            synced: Mutex::new(Synced { remote: (mtime, size), local: stamp(&file) }),
            file: file.clone(),
            emit,
        });
        let worker = std::thread::Builder::new()
            .name("edit-external".into())
            .spawn({
                let edit = Arc::clone(&edit);
                move || run(&edit, &rx)
            })
            .map_err(|e| format!("Could not start the edit watcher: {e}"))?;
        Ok::<_, String>(Running { edit, watcher, stop, worker })
    })();
    match started {
        Ok(running) => {
            edits().insert(id.clone(), running);
            Ok((id, file))
        }
        Err(err) => {
            // Nothing was edited yet: only our own copy and folder go.
            let _ = fs::remove_file(&file);
            let _ = fs::remove_dir(&dir);
            Err(err)
        }
    }
}

/// Stops watching. The copy is deleted only when its last version is on the server; else it is kept and its path
/// answered.
pub fn stop(edit_id: &str) -> Result<ViewerEditExternalStopPayload, String> {
    let running = edits().remove(edit_id).ok_or_else(|| "This file is no longer being edited.".to_string())?;
    Ok(finish(running))
}

/// App exit: stops every edit (copies with changes that did not reach the server are kept).
pub fn stop_all() {
    let all: Vec<Running> = edits().drain().map(|(_, running)| running).collect();
    for running in all {
        finish(running);
    }
}

fn finish(running: Running) -> ViewerEditExternalStopPayload {
    let Running { edit, watcher, stop, worker } = running;
    drop(watcher);
    let _ = stop.send(None);
    // An upload in progress finishes first, so the decision below sees its result.
    let _ = worker.join();
    let synced = edit.synced.lock().unwrap_or_else(|e| e.into_inner()).local.clone();
    let now = stamp(&edit.file);
    let kept = now.is_some() && now != synced;
    if kept {
        eprintln!("[EDIT_EXTERNAL] stopped; {} has changes not on the server, kept", edit.file.display());
    } else {
        match fs::remove_file(&edit.file) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                eprintln!("[EDIT_EXTERNAL] could not remove the edit copy: {err}")
            }
            _ => {}
        }
        // Not recursive: files an editor left next to it (lock, backup) stay, and so does the folder.
        if let Some(dir) = edit.file.parent() {
            let _ = fs::remove_dir(dir);
        }
    }
    let mut report = edit.report(EditExternalState::Stopped);
    report.kept = Some(kept);
    (edit.emit)(&report);
    ViewerEditExternalStopPayload {
        edit_id: edit.id.clone(),
        kept_path: kept.then(|| edit.file.to_string_lossy().to_string()),
    }
}

/// `viewer_edit_external` / `viewer_open_with`: a local file opens in place; a server file is copied, watched and
/// opened. Opening fails with code `NO_APP_FOR_TYPE` when no app is registered for the type (default app only).
pub fn start(
    state: &Arc<AppState>,
    request: ViewerMaterializeTempRequest,
    emit: Emit,
    how: Open,
) -> ApiResponse<ViewerEditExternalPayload> {
    let opened = match request.source.as_str() {
        "local" => crate::commands::validate_local_open_path(&request.path).and_then(|path| {
            let path = PathBuf::from(crate::commands::normalize_windows_path_for_ui(path));
            open(&path, how)?;
            Ok(ViewerEditExternalPayload { edit_id: None, local_path: path.to_string_lossy().to_string() })
        }),
        "remote" => begin(state, &request, emit).and_then(|(edit_id, file)| {
            if let Err(err) = open(&file, how) {
                let _ = stop(&edit_id);
                return Err(err);
            }
            Ok(ViewerEditExternalPayload { edit_id: Some(edit_id), local_path: file.to_string_lossy().to_string() })
        }),
        _ => Err("Viewer source must be remote or local.".into()),
    };
    answer(opened)
}

fn answer(opened: Result<ViewerEditExternalPayload, String>) -> ApiResponse<ViewerEditExternalPayload> {
    match opened {
        Ok(payload) => ApiResponse::ok(payload),
        Err(err) => match err.strip_prefix(NO_APP_PREFIX) {
            Some(message) => ApiResponse::err_with_code(NO_APP_FOR_TYPE, message),
            None => ApiResponse::err(err),
        },
    }
}

/// Marks an open error as "no app for this type" on its way to `start`.
const NO_APP_PREFIX: &str = "\u{0}NO_APP:";

fn no_app(path: &Path) -> String {
    match path.extension().and_then(OsStr::to_str).filter(|ext| !ext.is_empty()) {
        Some(ext) => format!("{NO_APP_PREFIX}No app on this computer opens .{ext} files."),
        None => format!("{NO_APP_PREFIX}No app on this computer opens this kind of file."),
    }
}

/// Types the OS runs, or that point it at something to run, instead of opening them as a document. Server names
/// are hostile: such a file is never copied or opened in another app.
const RUNNABLE: &[&str] = &[
    // Windows
    "exe", "com", "bat", "cmd", "ps1", "psm1", "psd1", "ps1xml", "psc1", "vbs", "vbe", "vb", "js", "jse", "wsf", "wsh",
    "ws", "hta", "lnk", "url", "scr", "msi", "msp", "mst", "cpl", "reg", "pif", "application", "gadget", "jar",
    "appref-ms", "settingcontent-ms", "msc", "scf", "inf", "chm", "library-ms", "search-ms", "appx", "appxbundle",
    "msix", "msixbundle",
    // Linux and other unix: launchers and scripts the default handler may run
    "desktop", "sh", "bash", "zsh", "csh", "ksh", "fish", "run", "bin", "appimage", "py", "pl", "rb",
    // macOS: apps, launchers, installers, scripts, links
    "app", "command", "terminal", "tool", "workflow", "pkg", "mpkg", "fileloc", "inetloc", "webloc", "scpt", "scptd",
    "applescript", "osax", "prefpane", "kext", "dmg",
];

/// Refuses a name whose type can run programs (`RUNNABLE`, and on Windows whatever `AssocIsDangerous` says).
fn refuse_runnable_name(name: &str) -> Result<(), String> {
    // Windows drops trailing dots and spaces: "a.bat." runs as a.bat.
    let trimmed = name.trim_end_matches(['.', ' ']);
    // The type is everything after the last dot, as the OS sees it: ".bat" is a .bat file. A name that is only a
    // type (empty stem), or nothing at all, is refused; no dot at all means no type.
    let (only_type, ext) = match trimmed.rsplit_once('.') {
        Some((stem, ext)) => (stem.is_empty(), ext.to_ascii_lowercase()),
        None => (trimmed.is_empty(), String::new()),
    };
    #[cfg(target_os = "windows")]
    let dangerous = !ext.is_empty() && windows_assoc::is_dangerous(&ext);
    #[cfg(not(target_os = "windows"))]
    let dangerous = false;
    if only_type || dangerous || RUNNABLE.contains(&ext.as_str()) {
        return Err(format!("FireSend won't open {name} in another app: this file type can run programs."));
    }
    Ok(())
}

/// Refuses a local file the OS would run instead of opening as a document: by its name, and off Windows any file with
/// an exec bit.
pub(crate) fn refuse_runnable(path: &Path) -> Result<(), String> {
    let name = path.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
    refuse_runnable_name(&name)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0) {
            return Err(format!("FireSend won't open {name} in another app: this file type can run programs."));
        }
    }
    Ok(())
}

fn open(path: &Path, how: Open) -> Result<(), String> {
    refuse_runnable(path)?;
    match how {
        Open::Default => open_default(path),
        Open::Choose => open_choose(path),
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn open_default(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    if let Some(ext) = path.extension().filter(|ext| !ext.is_empty()) {
        if !windows_assoc::has_app(ext) {
            return Err(no_app(path));
        }
    }
    // As `open_path`: no shell; explorer opens it with the registered app.
    std::process::Command::new(windows_assoc::system_exe("explorer.exe", false))
        .arg(path)
        .creation_flags(windows_assoc::CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not open {}: {e}", path.display()))
}

#[cfg(target_os = "windows")]
fn open_choose(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    // shortcut: OpenAs_RunDLL is undocumented; SHOpenWithDialog needs the `windows` crate, which is not a dependency.
    let mut arg = OsString::from("shell32.dll,OpenAs_RunDLL ");
    arg.push(path);
    std::process::Command::new(windows_assoc::system_exe("rundll32.exe", true))
        .raw_arg(arg)
        .creation_flags(windows_assoc::CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not show the app chooser: {e}"))
}

#[cfg(target_os = "windows")]
mod windows_assoc {
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::PathBuf};

    pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const ASSOCF_INIT_IGNOREUNKNOWN: u32 = 0x400;
    /// The friendly app name also resolves for apps that only register a DelegateExecute handler (Photos), where the
    /// command and executable queries fail.
    const ASSOCSTR_FRIENDLYAPPNAME: i32 = 4;
    /// HRESULT_FROM_WIN32(ERROR_NO_ASSOCIATION)
    const NO_ASSOCIATION: i32 = 0x8007_0483_u32 as i32;

    #[link(name = "shlwapi")]
    extern "system" {
        fn AssocIsDangerous(assoc: *const u16) -> i32;
        fn AssocQueryStringW(
            flags: u32,
            kind: i32,
            assoc: *const u16,
            extra: *const u16,
            out: *mut u16,
            out_len: *mut u32,
        ) -> i32;
    }

    /// False only when Windows says no app is registered for `.ext`; any other answer lets the open go ahead.
    pub fn has_app(ext: &OsStr) -> bool {
        let assoc: Vec<u16> = OsStr::new(".").encode_wide().chain(ext.encode_wide()).chain([0]).collect();
        let mut out = [0u16; 512];
        let mut len = out.len() as u32;
        // SAFETY: NUL-terminated input; `out` holds `len` u16s.
        let hr = unsafe {
            AssocQueryStringW(
                ASSOCF_INIT_IGNOREUNKNOWN,
                ASSOCSTR_FRIENDLYAPPNAME,
                assoc.as_ptr(),
                std::ptr::null(),
                out.as_mut_ptr(),
                &mut len,
            )
        };
        hr != NO_ASSOCIATION
    }

    /// Windows' own list of types that can run code (`AssocIsDangerous`).
    pub fn is_dangerous(ext: &str) -> bool {
        let assoc: Vec<u16> = OsStr::new(".").encode_wide().chain(OsStr::new(ext).encode_wide()).chain([0]).collect();
        // SAFETY: NUL-terminated input.
        unsafe { AssocIsDangerous(assoc.as_ptr()) != 0 }
    }

    /// `%SystemRoot%\<exe>` or `%SystemRoot%\System32\<exe>`, never a copy found through the current folder.
    pub fn system_exe(exe: &str, system32: bool) -> PathBuf {
        let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()));
        if system32 { root.join("System32").join(exe) } else { root.join(exe) }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn open_default(path: &Path) -> Result<(), String> {
    let mut child = std::process::Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    // xdg-open usually hands over and exits; it may also run the app itself, so it is not waited for long.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            // 3: no tool for this type, 4: the open action failed.
            Ok(Some(status)) if matches!(status.code(), Some(3 | 4)) => return Err(no_app(path)),
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("Could not open {}: xdg-open {status}", path.display())),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                std::thread::spawn(move || child.wait());
                return Ok(());
            }
            Err(err) => return Err(format!("Could not open {}: {err}", path.display())),
        }
    }
}

/// The desktop portal's app chooser (`OpenURI.OpenFile` with `ask`), else `xdg-open`.
#[cfg(target_os = "linux")]
fn open_choose(path: &Path) -> Result<(), String> {
    use zbus::zvariant::{Fd, Value};
    let chooser = (|| -> Result<(), String> {
        let file = fs::File::open(path).map_err(|e| e.to_string())?;
        let conn = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
        let options = HashMap::from([("ask", Value::from(true)), ("writable", Value::from(true))]);
        conn.call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.OpenURI"),
            "OpenFile",
            &("", Fd::from(&file), options),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    })();
    match chooser {
        Ok(()) => Ok(()),
        Err(err) => {
            eprintln!("[EDIT_EXTERNAL] no app chooser ({err}); opening with xdg-open");
            open_default(path)
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub(crate) fn open_default(path: &Path) -> Result<(), String> {
    std::process::Command::new("open")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not open {}: {e}", path.display()))
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn open_choose(path: &Path) -> Result<(), String> {
    open_default(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: EventKind, paths: &[&str]) -> Message {
        Some(Ok(notify::Event { kind, paths: paths.iter().map(PathBuf::from).collect(), attrs: Default::default() }))
    }

    fn modify() -> EventKind {
        EventKind::Modify(notify::event::ModifyKind::Any)
    }

    #[test]
    fn only_changes_to_the_edited_name_count() {
        let name = OsStr::new("report.docx");
        let some = |message: Message| message.unwrap().unwrap();
        assert!(touches(&some(event(modify(), &["/e/report.docx"])), name));
        // An editor's save: temp written, then renamed over the name.
        let rename = EventKind::Modify(notify::event::ModifyKind::Name(notify::event::RenameMode::Both));
        assert!(touches(&some(event(rename, &["/e/~WRL0001.tmp", "/e/report.docx"])), name));
        assert!(touches(&some(event(EventKind::Create(notify::event::CreateKind::File), &["/e/report.docx"])), name));
        assert!(!touches(&some(event(modify(), &["/e/~$report.docx"])), name), "lock file");
        assert!(!touches(&some(event(modify(), &["/e/report.docx.tmp"])), name));
        assert!(!touches(&some(event(modify(), &["/e/Report.docx2"])), name));
        let read = EventKind::Access(notify::event::AccessKind::Read);
        assert!(!touches(&some(event(read, &["/e/report.docx"])), name), "our own read for the upload");
    }

    #[test]
    fn a_burst_of_saves_gives_one_upload_after_the_quiet_time() {
        let name = OsStr::new("a.txt");
        let quiet = Duration::from_millis(300);
        let (tx, rx) = flume::unbounded::<Message>();
        let sender = std::thread::spawn({
            let tx = tx.clone();
            move || {
                for _ in 0..4 {
                    tx.send(event(modify(), &["/e/a.txt"])).unwrap();
                    tx.send(event(modify(), &["/e/other.txt"])).unwrap();
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
        let started = Instant::now();
        assert!(wait_for_save(&rx, name, quiet));
        let waited = started.elapsed();
        sender.join().unwrap();
        // Last event at ~300 ms, then 300 ms quiet.
        assert!(waited >= Duration::from_millis(550), "returned during the burst: {waited:?}");
        assert!(rx.is_empty(), "the whole burst was one save");

        // Other names never trigger; stop ends the wait.
        tx.send(event(modify(), &["/e/b.txt"])).unwrap();
        tx.send(None).unwrap();
        assert!(!wait_for_save(&rx, name, quiet));
        // Stop during the quiet time: no upload (stop keeps the copy instead).
        tx.send(event(modify(), &["/e/a.txt"])).unwrap();
        tx.send(None).unwrap();
        assert!(!wait_for_save(&rx, name, quiet));
        drop(tx);
        assert!(!wait_for_save(&rx, name, quiet), "watcher gone");
    }

    #[test]
    fn types_that_can_run_programs_are_refused_and_documents_are_not() {
        let refusal = |name: &str| refuse_runnable(Path::new(name)).err();
        for name in [
            "evil.bat", "x.LNK", "y.hta", "a.exe", "b.cmd", "c.js", "d.vbs", "e.ps1", "f.url", "g.scr", "h.msi",
            "i.cpl", "j.reg", "k.wsf", "l.jar", "m.appref-ms", "n.settingcontent-ms", "o.application", "p.pif",
            "q.desktop", "report.docx.exe", "trailing.bat.", "trailing.bat ", "/srv/dir/evil.Bat",
        ] {
            assert!(refusal(name).is_some(), "{name} must be refused");
        }
        assert_eq!(
            refusal("/srv/evil.bat").as_deref(),
            Some("FireSend won't open evil.bat in another app: this file type can run programs.")
        );
        for name in ["notes.txt", "doc.docx", "sheet.xlsx", "photo.jpg", "README", "page.html", "a.batch.txt"] {
            assert_eq!(refusal(name), None, "{name} must open");
        }
    }

    #[test]
    fn dot_files_and_mac_and_unix_launchers_are_refused() {
        let refused = |name: &str| refuse_runnable_name(name).is_err();
        // The OS takes everything after the last dot as the type, dot-files included.
        for name in [
            ".bat", ".LNK", "..hta", "a.b.ps1 ", "x.command", ".", "...", "x.terminal", "x.tool", "x.workflow",
            "x.pkg", "x.mpkg", "x.fileloc", "x.inetloc", "x.webloc", "x.scpt", "x.scptd", "x.applescript", "x.osax",
            "x.prefpane", "x.kext", "x.dmg", "x.sh", "x.bash", "x.zsh", "x.csh", "x.ksh", "x.fish", "x.run", "x.bin",
            "x.AppImage", "x.desktop", "x.py", "x.pl", "x.rb", ".bashrc",
        ] {
            assert!(refused(name), "{name:?} must be refused");
        }
        for name in ["notes.txt", "doc.docx", "README", "a.batch.txt", "data.json"] {
            assert!(!refused(name), "{name:?} must open");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_local_file_with_the_exec_bit_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_dir::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        fs::write(&path, b"#!/bin/sh\n").unwrap();
        assert_eq!(refuse_runnable(&path), Ok(()));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(refuse_runnable(&path).is_err(), "exec bit");
    }

    #[test]
    fn conflict_decision() {
        let base = (Some(100), 10);
        assert!(!conflict(base, Some((100, 10))), "unchanged since our download or upload");
        assert!(conflict(base, Some((101, 10))), "touched on the server");
        assert!(conflict(base, Some((100, 11))), "other size");
        assert!(conflict(base, None), "deleted on the server");
        assert!(!conflict((None, 10), Some((55, 10))), "no mtime known: size decides");
        assert!(conflict((None, 10), Some((55, 9))));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn a_type_without_an_app_is_no_app_for_type() {
        let dir = crate::test_dir::tempdir().unwrap();
        let path = dir.path().join(format!("x.fsnoapp{}", &Uuid::new_v4().simple().to_string()[..8]));
        fs::write(&path, b"x").unwrap();
        // Refused before anything is started, so no app chooser appears.
        assert_eq!(open_default(&path).err(), Some(no_app(&path)));
        assert!(windows_assoc::has_app(OsStr::new("txt")), "a type every Windows opens");
    }

    #[test]
    fn no_app_answer_carries_the_code_and_the_extension() {
        let refused = answer(Err(no_app(Path::new("/x/report.docx"))));
        assert_eq!(refused.code.as_deref(), Some("NO_APP_FOR_TYPE"));
        assert_eq!(refused.error.as_deref(), Some("No app on this computer opens .docx files."));
        let other = answer(Err("Could not open x".into()));
        assert_eq!((other.code, other.error.as_deref()), (None, Some("Could not open x")));
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("t.sqlite"));
        let bad = start(
            &state,
            ViewerMaterializeTempRequest { source: "ftp".into(), path: "/x".into(), profile_id: None },
            Arc::new(|_| {}),
            Open::Default,
        );
        assert_eq!(bad.error.as_deref(), Some("Viewer source must be remote or local."));
    }

    /// Live: tools/sftp_test_server.py on a port the OS picks.
    mod live {
        use super::*;
        use crate::viewer::tests::live::{connect, start_server};

        struct Fixture {
            _base: crate::test_dir::TestDir,
            root: PathBuf,
            state: Arc<AppState>,
            profile: String,
            _server: crate::viewer::tests::live::Server,
            events: flume::Receiver<EditExternalStatePayload>,
            emit: Emit,
        }

        fn fixture(content: &[u8]) -> Fixture {
            fixture_on(content, &[])
        }

        fn fixture_on(content: &[u8], server: &[&str]) -> Fixture {
            crate::viewer::tests::test_temp_root();
            let base = crate::test_dir::tempdir().unwrap();
            let root = base.path().join("server");
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("doc.txt"), content).unwrap();
            let server = start_server(&root, server);
            let state = crate::mcp::create_headless_app_state(base.path().join("t.sqlite"));
            let profile = format!("p-edit-{}", Uuid::new_v4().simple());
            connect(&state, &profile, server.1);
            let (tx, events) = flume::unbounded();
            let emit: Emit = Arc::new(move |payload: &EditExternalStatePayload| {
                let _ = tx.send(payload.clone());
            });
            Fixture { _base: base, root, state, profile, _server: server, events, emit }
        }

        impl Fixture {
            fn begin(&self) -> (String, PathBuf) {
                let request = ViewerMaterializeTempRequest {
                    source: "remote".into(),
                    path: "/doc.txt".into(),
                    profile_id: Some(self.profile.clone()),
                };
                begin(&self.state, &request, Arc::clone(&self.emit)).expect("begin")
            }

            fn next(&self) -> EditExternalStatePayload {
                self.events.recv_timeout(Duration::from_secs(20)).expect("an edit-external:state event")
            }

            fn remote(&self) -> String {
                fs::read_to_string(self.root.join("doc.txt")).unwrap()
            }
        }

        /// What an editor does: write a temp next to the file and rename it over.
        fn save_as_editor(file: &Path, content: &str) {
            let temp = file.with_file_name("~editor-save.tmp");
            fs::write(&temp, content).unwrap();
            fs::rename(&temp, file).unwrap();
        }

        #[test]
        fn a_save_in_the_app_reaches_the_server_and_a_server_change_is_never_overwritten() {
            let f = fixture(b"version 1");
            let (id, file) = f.begin();
            assert_eq!(fs::read_to_string(&file).unwrap(), "version 1");
            assert_eq!(file.file_name().unwrap(), "doc.txt", "the app sees the real name");

            save_as_editor(&file, "version 2 from the app");
            let uploaded = f.next();
            assert_eq!((uploaded.state, uploaded.edit_id.as_str()), (EditExternalState::Uploaded, id.as_str()));
            assert_eq!(uploaded.path, "/doc.txt");
            assert!(uploaded.at.is_some());
            assert_eq!(f.remote(), "version 2 from the app");
            let names: Vec<_> = fs::read_dir(&f.root).unwrap().map(|e| e.unwrap().file_name()).collect();
            assert_eq!(names, ["doc.txt"], "no temp left on the server");

            // Someone else changes the server file; our next save must not overwrite it.
            fs::write(f.root.join("doc.txt"), b"changed by someone else").unwrap();
            fs::write(&file, "version 3 from the app").unwrap();
            let refused = f.next();
            assert_eq!(refused.state, EditExternalState::Conflict);
            assert!(refused.remote_mtime.is_some(), "{refused:?}");
            assert_eq!(f.remote(), "changed by someone else");
            assert_eq!(fs::read_to_string(&file).unwrap(), "version 3 from the app", "local copy kept");

            // Stop after an edit that never reached the server keeps the copy.
            let stopped = stop(&id).unwrap();
            assert_eq!(stopped.kept_path.as_deref(), Some(file.to_string_lossy().as_ref()));
            assert!(file.exists());
            let event = f.next();
            assert_eq!((event.state, event.kept), (EditExternalState::Stopped, Some(true)));
            assert!(stop(&id).is_err(), "already stopped");
            fs::remove_file(&file).unwrap();
            fs::remove_dir(file.parent().unwrap()).unwrap();
        }

        /// An editor that saves again while the file is on its way cut it off, and the cut file replaced the good one.
        #[test]
        fn a_file_saved_again_while_it_is_sent_never_arrives_cut_off() {
            let f = fixture_on(b"good", &["--latency-ms", "100"]);
            let (id, file) = f.begin();
            fs::write(&file, vec![b'x'; 12 * 1024 * 1024]).unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            while fs::read_dir(&f.root).unwrap().count() < 2 {
                assert!(Instant::now() < deadline, "the upload did not begin");
                std::thread::sleep(Duration::from_millis(5));
            }
            fs::File::options().write(true).open(&file).unwrap().set_len(5).unwrap();
            assert_eq!(f.next().state, EditExternalState::Uploaded);
            assert_eq!(f.remote(), "xxxxx", "the first file to take the place is the whole new one");
            stop(&id).unwrap();
        }

        /// Edit folders in the temp root that hold a file named `name`.
        fn copies_named(name: &str) -> usize {
            fs::read_dir(viewer::ensure_temp_root().unwrap())
                .unwrap()
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(viewer::EDIT_DIR_PREFIX))
                .filter(|entry| entry.path().join(name).exists())
                .count()
        }

        #[test]
        fn a_server_file_that_can_run_programs_is_never_downloaded_or_opened() {
            let f = fixture(b"x");
            for name in ["evil.bat", "x.LNK", "y.hta", ".bat", "..hta", "a.b.ps1 ", "x.command"] {
                fs::write(f.root.join(name), b"@exit\r\n").unwrap();
                let request = ViewerMaterializeTempRequest {
                    source: "remote".into(),
                    path: format!("/{name}"),
                    profile_id: Some(f.profile.clone()),
                };
                for how in [Open::Default, Open::Choose] {
                    let refused = start(&f.state, request.clone(), Arc::clone(&f.emit), how);
                    assert_eq!(
                        refused.error,
                        Some(format!("FireSend won't open {name} in another app: this file type can run programs.")),
                    );
                }
                assert_eq!(copies_named(name), 0, "{name} was downloaded");
            }
            assert!(f.events.try_recv().is_err(), "no edit was started");
        }

        #[test]
        fn documents_still_open_and_the_copy_is_marked_as_from_the_internet() {
            let f = fixture(b"x");
            for name in ["notes.txt", "doc.docx", "README"] {
                fs::write(f.root.join(name), b"document").unwrap();
                let request = ViewerMaterializeTempRequest {
                    source: "remote".into(),
                    path: format!("/{name}"),
                    profile_id: Some(f.profile.clone()),
                };
                // begin + the check `open` runs first; the app itself is not started in a test.
                let (id, file) = begin(&f.state, &request, Arc::clone(&f.emit)).expect("a document is copied");
                assert_eq!(refuse_runnable(&file), Ok(()));
                #[cfg(windows)]
                {
                    let mut zone = file.as_os_str().to_os_string();
                    zone.push(":Zone.Identifier");
                    assert_eq!(fs::read_to_string(zone).unwrap(), "[ZoneTransfer]\r\nZoneId=3\r\n");
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o111, 0, "no exec bit");
                }
                stop(&id).unwrap();
            }
        }

        #[test]
        fn stop_after_an_uploaded_edit_removes_the_copy() {
            let f = fixture(b"one");
            let (id, file) = f.begin();
            fs::write(&file, "two").unwrap();
            assert_eq!(f.next().state, EditExternalState::Uploaded);
            assert_eq!(f.remote(), "two");
            let stopped = stop(&id).unwrap();
            assert_eq!(stopped.kept_path, None);
            assert!(!file.exists());
            assert!(!file.parent().unwrap().exists(), "the edit folder goes too");
            assert_eq!(f.next().kept, Some(false));

            // Unchanged copy: nothing to upload, removed on stop.
            let (id, file) = f.begin();
            assert_eq!(stop(&id).unwrap().kept_path, None);
            assert!(!file.parent().unwrap().exists());
        }

        /// Same size, mtime forced back to the synced one (a coarse clock tick): only the content differs.
        fn save_in_the_same_tick(file: &Path, content: &str) {
            let synced = fs::metadata(file).unwrap().modified().unwrap();
            fs::write(file, content).unwrap();
            fs::File::options().write(true).open(file).unwrap().set_modified(synced).unwrap();
        }

        #[test]
        fn a_same_size_save_in_the_same_mtime_tick_is_uploaded_and_kept() {
            let f = fixture(b"one");
            let (id, file) = f.begin();
            save_in_the_same_tick(&file, "two");
            assert_eq!(f.next().state, EditExternalState::Uploaded);
            assert_eq!(f.remote(), "two");

            // Stopped before the watcher's quiet second ends: the change is not uploaded, so the copy must stay.
            save_in_the_same_tick(&file, "six");
            let stopped = stop(&id).unwrap();
            assert_eq!(stopped.kept_path.as_deref(), Some(file.to_string_lossy().as_ref()));
            assert_eq!(fs::read_to_string(&file).unwrap(), "six");
            assert_eq!(f.remote(), "two");
            fs::remove_dir_all(file.parent().unwrap()).unwrap();
        }
    }
}
