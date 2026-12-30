//! The windows that files open in, apart from the main one. Each holds tabs (`files.html`); a tab can be dragged to
//! another window or out of all of them. Files wait here until the page of their window fetches them, so nothing is
//! lost while a window is still starting or is just closing: a moved tab can carry text that is not saved anywhere.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window, WindowEvent};

use crate::models::ApiResponse;

const PREFIX: &str = "editor-"; // the name in capabilities/default.json
const DEFAULT_SIZE: (f64, f64) = (1100.0, 760.0);
/// A page that has not reacted to a question for this long hangs; it cannot keep its window or the app open.
const PAGE_HANGS: Duration = Duration::from_secs(10);

struct Windows {
    waiting: BTreeMap<String, Vec<Value>>,
    /// Windows with text that is not saved.
    unsaved: BTreeSet<String>,
    /// Windows whose page was asked to close and has not reacted yet, and since when.
    asked: BTreeMap<String, Instant>,
    /// The window used last is the last one; that is where the next file opens.
    used: Vec<String>,
    size: (f64, f64),
}

static WINDOWS: Mutex<Windows> =
    Mutex::new(Windows { waiting: BTreeMap::new(), unsaved: BTreeSet::new(), asked: BTreeMap::new(), used: Vec::new(), size: DEFAULT_SIZE });
static NEXT: AtomicUsize = AtomicUsize::new(1);

/// Whoever has changed the list says at the end whether there is unsaved text.
struct Held(std::sync::MutexGuard<'static, Windows>);

impl std::ops::Deref for Held {
    type Target = Windows;
    fn deref(&self) -> &Windows {
        &self.0
    }
}

impl std::ops::DerefMut for Held {
    fn deref_mut(&mut self) -> &mut Windows {
        &mut self.0
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        tell_the_setup(!self.0.unsaved.is_empty());
    }
}

fn windows() -> Held {
    Held(WINDOWS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
}

/// A setup or uninstaller that runs without anybody watching does not end an app in which this event is set, nor one
/// without the event: versions up to 0.3.1 cannot say it (`CloseRunning` in installer.nsi).
#[cfg(target_os = "windows")]
pub fn tell_the_setup(unsaved: bool) {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateEventW(security: *const c_void, manual: i32, initial: i32, name: *const u16) -> *mut c_void;
        fn SetEvent(event: *mut c_void) -> i32;
        fn ResetEvent(event: *mut c_void) -> i32;
    }
    static EVENT: Mutex<usize> = Mutex::new(0);
    let mut event = EVENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if *event == 0 {
        let name: Vec<u16> = format!("Local\\FireSendUnsaved-{}\0", std::process::id()).encode_utf16().collect();
        // SAFETY: the name ends with a zero and outlives the call.
        *event = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) } as usize;
    }
    let event = *event as *mut c_void;
    // SAFETY: a handle of ours that is never closed; both refuse a null one.
    unsafe { if unsaved { SetEvent(event) } else { ResetEvent(event) } };
}

#[cfg(not(target_os = "windows"))]
pub fn tell_the_setup(_unsaved: bool) {}

pub fn any_unsaved() -> bool {
    !windows().unsaved.is_empty()
}

/// A tab on its way to another window with text that is not saved.
fn has_unsaved_text(file: &Value) -> bool {
    file["draft"]["content"] != file["draft"]["savedContent"]
}

/// Asks the page of a window with `event`. False when it was asked before and hangs, or when the window is gone.
fn ask<R: Runtime>(app: &AppHandle<R>, label: &str, event: &str) -> bool {
    let Some(window) = app.get_webview_window(label) else { return false };
    let starting = {
        let mut windows = windows();
        match windows.asked.get(label) {
            Some(since) if since.elapsed() >= PAGE_HANGS => return false,
            Some(_) => return true,
            None => windows.asked.insert(label.to_string(), Instant::now()),
        };
        windows.waiting.contains_key(label)
    };
    show(&window);
    if !starting {
        let _ = app.emit_to(label, event, ());
    }
    true
}

fn show<R: Runtime>(window: &WebviewWindow<R>) {
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
}

/// Before the app ends: true when a window was asked to deal with its unsaved text; its page then calls `app_quit`, or
/// `editor_unsaved` when its question is on screen.
pub fn asks_about_unsaved_edits<R: Runtime>(app: &AppHandle<R>) -> bool {
    loop {
        let Some(label) = windows().unsaved.first().cloned() else { return false };
        if ask(app, &label, "desktop:unsaved-edits") {
            return true;
        }
        windows().unsaved.remove(&label);
    }
}

/// The main window is closing for good: the others go with it.
pub fn close_all<R: Runtime>(app: &AppHandle<R>) {
    for (label, window) in app.webview_windows() {
        if label.starts_with(PREFIX) {
            let _ = window.destroy();
        }
    }
}

pub fn handle_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    let label = window.label();
    if !label.starts_with(PREFIX) {
        return;
    }
    match event {
        WindowEvent::Focused(true) => {
            let mut windows = windows();
            windows.used.retain(|used| used != label);
            windows.used.push(label.to_string());
        }
        WindowEvent::Resized(size) if size.width > 0 && !window.is_maximized().unwrap_or(false) => {
            let size = size.to_logical::<f64>(window.scale_factor().unwrap_or(1.0));
            windows().size = (size.width, size.height);
        }
        WindowEvent::CloseRequested { api, .. } => {
            // Always through the page: it asks about unsaved text and ends what its tabs started, then `files_close`.
            if ask(window.app_handle(), label, "files:close") {
                api.prevent_close();
            }
        }
        WindowEvent::Destroyed => {
            let left = {
                let mut windows = windows();
                windows.unsaved.remove(label);
                windows.asked.remove(label);
                windows.used.retain(|used| used != label);
                windows.waiting.remove(label).unwrap_or_default()
            };
            if !left.is_empty() {
                // They came while the window was closing.
                let app = window.app_handle().clone();
                std::thread::spawn(move || open(&app, left, true, None, None));
            }
        }
        _ => {}
    }
}

/// Opens `files` in the window `target`, else in the one used last, else (or with `new_window`) in a new one at `at`.
fn open<R: Runtime>(
    app: &AppHandle<R>,
    files: Vec<Value>,
    new_window: bool,
    target: Option<String>,
    at: Option<(f64, f64)>,
) -> Result<String, String> {
    let unsaved = files.iter().any(has_unsaved_text);
    let known = target.or_else(|| if new_window { None } else { windows().used.last().cloned() });
    if let Some((label, window)) = known.and_then(|label| Some((label.clone(), app.get_webview_window(&label)?))) {
        {
            let mut windows = windows();
            windows.waiting.entry(label.clone()).or_default().extend(files);
            if unsaved {
                windows.unsaved.insert(label.clone());
            }
        }
        app.emit_to(label.as_str(), "files:waiting", ()).map_err(|e| e.to_string())?;
        show(&window);
        return Ok(label);
    }
    let label = format!("{PREFIX}{}", NEXT.fetch_add(1, Ordering::SeqCst));
    let (mut width, mut height) = {
        let mut windows = windows();
        windows.waiting.insert(label.clone(), files);
        if unsaved {
            windows.unsaved.insert(label.clone()); // the page says so itself once it has the text
        }
        windows.used.push(label.clone()); // a second file opened right away comes here, too
        windows.size
    };
    // Tauri's test app has no monitor and panics when asked.
    let monitor = if cfg!(test) { None } else { app.primary_monitor().ok().flatten() };
    if let Some(monitor) = monitor {
        let screen = monitor.size().to_logical::<f64>(monitor.scale_factor());
        (width, height) = (width.min(screen.width * 0.95), height.min(screen.height * 0.9));
    }
    let mut builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::App("files.html".into()))
        .title("FireSend")
        .inner_size(width, height)
        .min_inner_size(420.0, 300.0)
        .visible(false)
        .disable_drag_drop_handler() // tabs are dragged with the page's own drag and drop
        .on_page_load(|window, load| {
            if load.event() == tauri::webview::PageLoadEvent::Finished {
                show(&window);
            }
        });
    if let Some((x, y)) = at {
        builder = builder.position(x.max(0.0), y.max(0.0));
    }
    if let Err(err) = builder.build() {
        let mut windows = windows();
        windows.waiting.remove(&label);
        windows.unsaved.remove(&label);
        windows.used.retain(|used| *used != label);
        return Err(format!("Could not open a window for this file: {err}"));
    }
    Ok(label)
}

#[tauri::command(async)]
pub fn files_open(
    app: AppHandle,
    files: Vec<Value>,
    new_window: bool,
    target: Option<String>,
    at: Option<(f64, f64)>,
) -> ApiResponse<String> {
    match open(&app, files, new_window, target, at) {
        Ok(label) => ApiResponse::ok(label),
        Err(err) => ApiResponse::err(err),
    }
}

/// The files that wait for the window of the page that asks.
#[tauri::command(async)]
pub fn files_take(window: WebviewWindow) -> ApiResponse<Vec<Value>> {
    let mut windows = windows();
    windows.asked.remove(window.label()); // the page runs
    ApiResponse::ok(windows.waiting.remove(window.label()).unwrap_or_default())
}

#[tauri::command(async)]
pub fn files_close(window: WebviewWindow) -> ApiResponse<Value> {
    if window.label().starts_with(PREFIX) {
        let _ = window.destroy();
    }
    ApiResponse::ok(serde_json::json!({}))
}

#[tauri::command(async)]
pub fn files_title(window: WebviewWindow, title: String) -> ApiResponse<Value> {
    let _ = window.set_title(&title);
    ApiResponse::ok(serde_json::json!({}))
}

/// Whether any window holds text that is not saved.
#[tauri::command(async)]
pub fn files_unsaved() -> ApiResponse<bool> {
    ApiResponse::ok(any_unsaved())
}

/// Whether the page's window holds unsaved text; closing it or the app then asks first.
#[tauri::command]
pub fn editor_unsaved<R: Runtime>(window: WebviewWindow<R>, unsaved: bool) -> ApiResponse<Value> {
    set_unsaved(window.label(), unsaved);
    ApiResponse::ok(serde_json::json!({}))
}

fn set_unsaved(label: &str, unsaved: bool) {
    let mut windows = windows();
    windows.asked.remove(label);
    if unsaved {
        windows.unsaved.insert(label.to_string());
    } else if !windows.waiting.get(label).is_some_and(|files| files.iter().any(has_unsaved_text)) {
        windows.unsaved.remove(label);
    }
}

/// The page's answer to `desktop:unsaved-edits`: its text is saved or given up. The next window with unsaved text is asked.
#[tauri::command(async)]
pub fn app_quit(window: WebviewWindow) -> ApiResponse<Value> {
    set_unsaved(window.label(), false);
    if !asks_about_unsaved_edits(window.app_handle()) {
        crate::desktop_shell::request_quit(window.app_handle());
    }
    ApiResponse::ok(serde_json::json!({}))
}

/// The list is one per process, and on Linux all tests share a process: one test at a time, from an empty list.
#[cfg(test)]
pub(crate) fn only_this_test() -> std::sync::MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let turn = ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut windows = windows();
    windows.waiting.clear();
    windows.unsaved.clear();
    windows.asked.clear();
    windows.used.clear();
    turn
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tauri::Listener;

    #[test]
    fn files_go_to_the_window_used_last_and_wait_for_its_page() {
        let _turn = only_this_test();
        let app = tauri::test::mock_app();
        let app = app.handle();
        let first = open(app, vec!["a".into()], false, None, None).unwrap();
        assert_eq!(open(app, vec!["b".into()], false, None, None).unwrap(), first);
        let second = open(app, vec!["c".into()], true, None, Some((40.0, 50.0))).unwrap();
        assert_ne!(second, first);
        assert_eq!(open(app, vec!["d".into()], false, None, None).unwrap(), second);
        assert_eq!(open(app, vec!["e".into()], false, Some(first.clone()), None).unwrap(), first);
        // A window that is gone is no reason to lose the file.
        let third = open(app, vec!["f".into()], false, Some("editor-99".into()), None).unwrap();
        assert!(third != first && third != second);
        let waiting = &windows().waiting;
        assert_eq!(waiting[&first], ["a", "b", "e"]);
        assert_eq!(waiting[&second], ["c", "d"]);
    }

    /// As `CloseRunning` in installer.nsi asks; elsewhere no setup asks.
    fn the_setup_sees_unsaved_text() -> bool {
        #[cfg(target_os = "windows")]
        {
            #[link(name = "kernel32")]
            extern "system" {
                fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> *mut std::ffi::c_void;
                fn WaitForSingleObject(handle: *mut std::ffi::c_void, milliseconds: u32) -> u32;
                fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
            }
            let name: Vec<u16> = format!("Local\\FireSendUnsaved-{}\0", std::process::id()).encode_utf16().collect();
            // SAFETY: the name ends with a zero; the handle is closed once.
            unsafe {
                let event = OpenEventW(0x0010_0000, 0, name.as_ptr());
                assert!(!event.is_null(), "the setup takes this for an old version");
                let set = WaitForSingleObject(event, 0) == 0;
                CloseHandle(event);
                set
            }
        }
        #[cfg(not(target_os = "windows"))]
        any_unsaved()
    }

    #[test]
    fn a_tab_on_its_way_with_unsaved_text_counts_as_unsaved() {
        let _turn = only_this_test();
        let app = tauri::test::mock_app();
        let app = app.handle();
        let draft = |content: &str| serde_json::json!({ "name": "a.txt", "draft": { "content": content, "savedContent": "saved" } });
        let window = open(app, vec![draft("saved")], true, None, None).unwrap();
        assert!(!any_unsaved());
        assert!(!the_setup_sees_unsaved_text());
        open(app, vec![draft("typed")], false, Some(window.clone()), None).unwrap();
        assert!(any_unsaved());
        assert!(the_setup_sees_unsaved_text());
        // The page starts and has no tabs yet: the text still waits here, and neither the app nor the window may end.
        set_unsaved(&window, false);
        assert!(any_unsaved());
        assert!(asks_about_unsaved_edits(app) && asks_about_unsaved_edits(app));
        windows().waiting.remove(&window);
        set_unsaved(&window, false);
        assert!(!any_unsaved());
        assert!(!the_setup_sees_unsaved_text());
    }

    #[test]
    fn each_window_with_unsaved_text_is_asked_until_it_hangs() {
        let _turn = only_this_test();
        let app = tauri::test::mock_app();
        let app = app.handle();
        let (one, two) = (open(app, vec![], true, None, None).unwrap(), open(app, vec![], true, None, None).unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        windows().waiting.clear(); // both pages fetched their files
        for label in [&one, &two] {
            let (seen, name) = (Arc::clone(&asked), label.clone());
            app.get_webview_window(label).unwrap().listen("desktop:unsaved-edits", move |_| seen.lock().unwrap().push(name.clone()));
        }
        assert!(!asks_about_unsaved_edits(app));
        set_unsaved(&one, true);
        set_unsaved(&two, true);
        set_unsaved("editor-gone", true);
        assert!(any_unsaved());
        assert!(asks_about_unsaved_edits(app));
        assert_eq!(*asked.lock().unwrap(), [one.clone()]);
        // A second click while the page is busy neither ends the app nor asks twice.
        assert!(asks_about_unsaved_edits(app));
        assert_eq!(*asked.lock().unwrap(), [one.clone()]);
        // Its question is on screen; the user clicks X again.
        set_unsaved(&one, true);
        assert!(asks_about_unsaved_edits(app));
        assert_eq!(*asked.lock().unwrap(), [one.clone(), one.clone()]);
        // No reaction for long: this page hangs, the next window is asked.
        let long_ago = Instant::now().checked_sub(PAGE_HANGS).unwrap();
        windows().asked.insert(one.clone(), long_ago);
        assert!(asks_about_unsaved_edits(app));
        assert_eq!(*asked.lock().unwrap(), [one.clone(), one, two.clone()]);
        windows().asked.insert(two, long_ago);
        assert!(!asks_about_unsaved_edits(app));
    }
}
