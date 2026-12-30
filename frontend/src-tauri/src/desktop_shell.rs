use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

use tauri::{
    menu::MenuBuilder,
    tray::{
        MouseButton,
        MouseButtonState,
        TrayIconBuilder,
        TrayIconEvent,
    },
    AppHandle,
    Emitter,
    Manager,
    Runtime,
    Window,
    WindowEvent,
};

use crate::models::ApiResponse;
use crate::{
    file_windows,
    state::AppState,
    transfer,
    transfer_observer::TauriTransferObserver,
    viewer,
};

const TRAY_SHOW_ID: &str = "tray_show";
const TRAY_PAUSE_ALL_ID: &str = "tray_pause_all";
const TRAY_RESUME_ALL_ID: &str = "tray_resume_all";
const TRAY_QUIT_ID: &str = "tray_quit";

/// Keeps the window on the app's own pages. On Linux a file dropped next to the lists opened in place of the app: WebKitGTK
/// loads it by itself, whatever the page answers. `about:`, `blob:` and `data:` are frames of the viewer.
pub fn stay_in_app<R: Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("stay-in-app")
        .on_navigation(|_, url| {
            let own = is_own_page(url, tauri::is_dev());
            if !own {
                eprintln!("[NAVIGATION] refused {}:", url.scheme());
            }
            own
        })
        .build()
}

fn is_own_page(url: &tauri::Url, dev: bool) -> bool {
    match url.scheme() {
        "tauri" | "about" | "blob" | "data" => true,
        "http" | "https" => url.host_str().is_some_and(|host| host == "tauri.localhost" || (dev && host == "127.0.0.1")),
        _ => false,
    }
}

fn app_state<R: Runtime>(app: &AppHandle<R>) -> Arc<AppState> {
    app.state::<Arc<AppState>>().inner().clone()
}

pub fn show_main_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn request_quit<R: Runtime + 'static>(app: &AppHandle<R>) {
    let state = app_state(app);
    if state.is_quitting.swap(true, Ordering::SeqCst) {
        return;
    }

    let observer = TauriTransferObserver::new(app.clone(), Arc::clone(&state.progress_batcher));
    let _ = transfer::pause_all(&observer, state.as_ref());
    store_window_state(&state.db_path);
    for window in app.webview_windows().into_values() {
        let _ = window.hide();
    }

    let app_handle = app.clone();
    thread::spawn(move || {
        let start = std::time::Instant::now();
        // Wait up to 3000ms for active workers to wind down gracefully.
        // If workers are blocked in synchronous libssh2 socket calls (finding A-3),
        // enforce a hard timeout so the process never hangs indefinitely.
        while state.active_transfer_count.load(Ordering::SeqCst) > 0 {
            if start.elapsed() >= Duration::from_millis(3000) {
                eprintln!("[desktop_shell] request_quit: 3s graceful drain deadline exceeded, forcing exit");
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        viewer::cleanup_all_temp();
        app_handle.exit(0);
        // Hard OS process termination fallback if any worker thread is indefinitely blocked
        thread::sleep(Duration::from_millis(500));
        std::process::exit(0);
    });
}

pub fn setup<R: Runtime + 'static>(app: &AppHandle<R>) -> tauri::Result<()> {
    let menu = MenuBuilder::new(app)
        .text(TRAY_SHOW_ID, "Show")
        .text(TRAY_PAUSE_ALL_ID, "Pause all transfers")
        .text(TRAY_RESUME_ALL_ID, "Resume all transfers")
        .separator()
        .text(TRAY_QUIT_ID, "Quit")
        .build()?;

    let mut tray_builder = TrayIconBuilder::with_id("firesend-tray")
        .menu(&menu)
        .tooltip("FireSend Desktop")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            TRAY_SHOW_ID => show_main_window(app),
            TRAY_PAUSE_ALL_ID => {
                let state = app_state(app);
                let observer = TauriTransferObserver::new(app.clone(), Arc::clone(&state.progress_batcher));
                let _ = transfer::pause_all(&observer, state.as_ref());
            }
            TRAY_RESUME_ALL_ID => {
                let state = app_state(app);
                let observer = TauriTransferObserver::new_arc(app, Arc::clone(&state.progress_batcher));
                let _ = transfer::resume_all(observer, state);
            }
            TRAY_QUIT_ID => {
                if !file_windows::asks_about_unsaved_edits(app) {
                    request_quit(app);
                }
            }
            unknown_id => {
                // BUG FIX: Avoid silently swallowing unexpected tray events so regressions are observable.
                eprintln!("Unhandled tray menu event: {unknown_id}");
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        tray_builder = tray_builder.icon(icon);
    }

    tray_builder.build(app)?;

    // Restore window size, position, and maximized state from previous session
    restore_window_state(app);
    #[cfg(any(windows, target_os = "linux"))]
    watch_dropped_files(app);

    Ok(())
}

/// The number of a "files dropped" message, given as the JSON WebView2 hands over. The page sends text: the framework's own
/// message handler comes first and fails on anything else, and then this one is never called.
#[cfg(windows)]
fn dropped_files_id(message: &str) -> Option<u64> {
    let text: String = serde_json::from_str(message).ok()?;
    serde_json::from_str::<serde_json::Value>(&text).ok()?.get("firesendDropped")?.as_u64()
}

/// Files dropped from another program: the page sees names only, and WebView2 tells the app the paths. The page posts the
/// files with a number (`services/droppedFiles.js`) and gets `desktop:files-dropped` back.
#[cfg(windows)]
fn watch_dropped_files<R: Runtime>(app: &AppHandle<R>) {
    use webview2_com::{take_pwstr, Microsoft::Web::WebView2::Win32::*, WebMessageReceivedEventHandler};
    use windows_core::{Interface, PWSTR};

    unsafe fn text(read: impl FnOnce(*mut PWSTR) -> windows_core::Result<()>) -> windows_core::Result<String> {
        let mut value = PWSTR::null();
        read(&mut value)?;
        Ok(take_pwstr(value))
    }

    let Some(window) = app.get_webview_window("main") else { return };
    let app = app.clone();
    let watching = window.with_webview(move |webview| unsafe {
        let handler = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let Some(id) = dropped_files_id(&text(|value| args.WebMessageAsJson(value))?) else { return Ok(()) };
            let files = args.cast::<ICoreWebView2WebMessageReceivedEventArgs2>()?.AdditionalObjects()?;
            let mut count = 0;
            files.Count(&mut count)?;
            let paths: Vec<String> = (0..count)
                .filter_map(|n| files.GetValueAtIndex(n).ok()?.cast::<ICoreWebView2File>().ok())
                .filter_map(|file| text(|value| file.Path(value)).ok())
                .filter(|path| !path.is_empty())
                .collect();
            let _ = app.emit("desktop:files-dropped", serde_json::json!({ "id": id, "paths": paths }));
            Ok(())
        }));
        let mut token = 0;
        let added = webview.controller().CoreWebView2().and_then(|core| core.add_WebMessageReceived(&handler, &mut token));
        if let Err(err) = added {
            eprintln!("[DROP] files from other programs cannot be dropped: {err}");
        }
    });
    if let Err(err) = watching {
        eprintln!("[DROP] files from other programs cannot be dropped: {err}");
    }
}

/// The files dragged over the window last (Linux).
static DRAGGED_FILES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// WebKitGTK gives the page names only, too. GTK hands the paths over while the files are above the window; they are noted
/// here and nothing is taken from the page, which asks for them when it gets the drop (`dragged_files`).
#[cfg(target_os = "linux")]
fn watch_dropped_files<R: Runtime>(app: &AppHandle<R>) {
    use gtk::prelude::WidgetExt;
    const URI_LIST: u32 = 2; // WebKit's number for text/uri-list, as in wry

    let Some(window) = app.get_webview_window("main") else { return };
    let watching = window.with_webview(|webview| {
        webview.inner().connect_drag_data_received(|_, _, _, _, data, info, _| {
            if info == URI_LIST {
                *DRAGGED_FILES.lock().unwrap_or_else(|e| e.into_inner()) = file_paths(data.uris().iter().map(|uri| uri.as_str()));
            }
        });
    });
    if let Err(err) = watching {
        eprintln!("[DROP] files from other programs cannot be dropped: {err}");
    }
}

#[cfg(target_os = "linux")]
fn file_paths<'a>(uris: impl Iterator<Item = &'a str>) -> Vec<String> {
    uris.filter_map(|uri| gtk::glib::filename_from_uri(uri).ok()?.0.into_os_string().into_string().ok()).collect()
}

pub fn dragged_files() -> Vec<String> {
    DRAGGED_FILES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn restore_window_state<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let state = app_state(app);
        if let Ok(saved) = crate::app_db::get_window_state(&state.db_path) {
            // Restore geometry first if valid. The first start keeps the window it has: Tauri fitted it to the screen.
            if saved != Default::default() && saved.width >= 800 && saved.height >= 600 {
                let _ = window.set_size(tauri::Size::Physical(tauri::PhysicalSize::new(saved.width, saved.height)));
            }

            // Restore position if on a valid connected monitor (not on Wayland, where a client cannot place its window)
            if let (Some(x), Some(y), false) = (saved.x, saved.y, wayland_session(|key| std::env::var(key).ok())) {
                let is_on_screen = if let Ok(monitors) = window.available_monitors() {
                    monitors.iter().any(|m| title_bar_on_monitor((x, y, saved.width), (m.position().x, m.position().y, m.size().width, m.size().height)))
                } else {
                    true
                };

                if is_on_screen {
                    let _ = window.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(x, y)));
                }
            }

            // Known before the first event, so a start that is maximized keeps the size to go back to.
            if let Ok(mut last) = WINDOW.lock() {
                *last = Some(saved.clone());
            }

            // Restore maximized state
            if saved.maximized {
                let _ = window.maximize();
            }
        }
    }
}

/// Enough of the title bar is on the monitor (x, y, width, height) to grab it. The corner alone does not say so: a window
/// snapped to the left edge starts a few pixels outside, and one half off the right edge starts inside.
fn title_bar_on_monitor((x, y, width): (i32, i32, u32), (left, top, w, h): (i32, i32, u32, u32)) -> bool {
    let shown = (x + width as i32).min(left + w as i32) - x.max(left);
    shown >= 100 && y >= top - 8 && y < top + h as i32 - 30
}

/// True on a Wayland session or GDK backend: there only size and maximized state can be restored, not the position.
fn wayland_session(var: impl Fn(&str) -> Option<String>) -> bool {
    cfg!(target_os = "linux")
        && (var("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            || var("GDK_BACKEND").is_some_and(|v| v.trim_start().starts_with("wayland")))
}

#[derive(Debug, PartialEq, Eq)]
enum CloseAction {
    Close,
    Hide,
    Minimize,
}

/// What closing the main window does. With work running or close-to-tray on, the window hides to the tray; with no tray
/// to bring it back from (Linux without a StatusNotifierWatcher, e.g. stock GNOME) it minimizes while work runs and
/// closes normally when idle. `tray` is only asked when hiding is wanted.
fn close_action(has_work: bool, close_to_tray: bool, tray: impl FnOnce() -> bool) -> CloseAction {
    if !has_work && !close_to_tray {
        CloseAction::Close
    } else if tray() {
        CloseAction::Hide
    } else if has_work {
        CloseAction::Minimize
    } else {
        CloseAction::Close
    }
}

/// Whether a tray icon can be shown. Windows (and macOS) always have one; Linux needs a StatusNotifierWatcher owner on
/// the session bus (KDE, most other desktops; GNOME only with the AppIndicator extension).
fn tray_host_present() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux_dbus::tray_host_present()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// The main window as last seen. A drag reports every step, so it is stored only when the window loses focus or closes.
static WINDOW: std::sync::Mutex<Option<crate::models::WindowState>> = std::sync::Mutex::new(None);

/// `size` is the inner size, the one `set_size` takes: the outer one would make the window grow at every start. A
/// maximized window keeps the geometry it goes back to.
fn next_window_state(
    before: Option<crate::models::WindowState>,
    size: (u32, u32),
    position: Option<(i32, i32)>,
    maximized: bool,
) -> crate::models::WindowState {
    match before {
        Some(before) if maximized => crate::models::WindowState { maximized, ..before },
        _ => crate::models::WindowState {
            width: size.0,
            height: size.1,
            x: position.map(|p| p.0),
            y: position.map(|p| p.1),
            maximized,
        },
    }
}

fn remember_window<R: Runtime>(window: &Window<R>) {
    if window.is_minimized().unwrap_or(false) {
        return;
    }
    let Ok(size) = window.inner_size() else { return };
    let position = window.outer_position().ok().map(|p| (p.x, p.y));
    if let Ok(mut last) = WINDOW.lock() {
        *last = Some(next_window_state(last.take(), (size.width, size.height), position, window.is_maximized().unwrap_or(false)));
    }
}

fn store_window_state(db_path: &std::path::Path) {
    let last = WINDOW.lock().ok().and_then(|last| last.clone());
    if let Some(last) = last {
        let _ = crate::app_db::save_window_state(db_path, &last);
    }
}

/// The size of everything on the page in percent, as the user chose it; 0 follows the size of the window.
static ZOOM: AtomicU32 = AtomicU32::new(0);
/// What each window shows now, so a window being resized is not told the same thing again and again.
static ZOOMED: Mutex<BTreeMap<String, u32>> = Mutex::new(BTreeMap::new());

/// Percent for a window of this size (not counting the scaling Windows does): a big window at 100 % is all empty space
/// with small letters in it. The main window always keeps the room its page needs (820x540).
fn zoom_for(chosen: u32, main: bool, width: f64, height: f64) -> u32 {
    let percent = match chosen {
        0 if width >= 3400.0 && height >= 1700.0 => 175,
        0 if width >= 2300.0 && height >= 1150.0 => 125,
        0 if width >= 1700.0 && height >= 850.0 => 110,
        0 => 100,
        chosen => chosen,
    };
    let (least_width, least_height) = if main { (820.0, 540.0) } else { (420.0, 300.0) }; // file_windows.rs: a window with files
    let most = (width / least_width).min(height / least_height) * 100.0;
    percent.min((most as u32).max(100))
}

#[cfg(test)]
#[test]
fn the_page_grows_with_the_window_and_a_choice_never_takes_the_room_the_page_needs() {
    assert_eq!(zoom_for(0, true, 1440.0, 900.0), 100);
    assert_eq!(zoom_for(0, true, 1920.0, 1017.0), 110);
    assert_eq!(zoom_for(0, true, 2560.0, 1377.0), 125);
    assert_eq!(zoom_for(0, true, 3840.0, 2097.0), 175);
    assert_eq!(zoom_for(0, true, 2560.0, 600.0), 100, "wide but low");
    assert_eq!(zoom_for(200, true, 1640.0, 1200.0), 200);
    assert_eq!(zoom_for(200, true, 1230.0, 1200.0), 150, "820 wide is the least the page can do with");
    assert_eq!(zoom_for(150, true, 820.0, 540.0), 100);
    assert_eq!(zoom_for(80, true, 820.0, 540.0), 80);
    assert_eq!(zoom_for(150, false, 420.0, 300.0), 100, "the smallest window with a file");
    assert_eq!(zoom_for(150, false, 700.0, 500.0), 150);
}

pub fn zoom_window<R: Runtime>(window: &Window<R>) {
    let (Ok(size), Ok(scale)) = (window.inner_size(), window.scale_factor()) else { return };
    if size.width == 0 || size.height == 0 {
        return; // minimized
    }
    let size = size.to_logical::<f64>(scale);
    let percent = zoom_for(ZOOM.load(Ordering::SeqCst), window.label() == "main", size.width, size.height);
    let now = ZOOMED.lock().ok().and_then(|zoomed| zoomed.get(window.label()).copied()).unwrap_or(100);
    if now == percent {
        return;
    }
    if let Some(webview) = window.app_handle().get_webview_window(window.label()) {
        if webview.set_zoom(f64::from(percent) / 100.0).is_ok() {
            if let Ok(mut zoomed) = ZOOMED.lock() {
                zoomed.insert(window.label().to_string(), percent);
            }
        }
    }
}

/// `percent`: 50 to 200, or 0 for "by the size of the window". Holds for every window.
#[tauri::command(async)]
pub fn window_zoom<R: Runtime>(app: AppHandle<R>, percent: u32) -> ApiResponse<bool> {
    ZOOM.store(if percent == 0 { 0 } else { percent.clamp(50, 200) }, Ordering::SeqCst);
    for window in app.webview_windows().into_values() {
        // On the thread that also handles a resize, so that the later of the two wins.
        let window = window.as_ref().window();
        let _ = window.clone().run_on_main_thread(move || zoom_window(&window));
    }
    ApiResponse::ok(true)
}

pub fn handle_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    match event {
        WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => zoom_window(window),
        WindowEvent::Destroyed => {
            if let Ok(mut zoomed) = ZOOMED.lock() {
                zoomed.remove(window.label());
            }
        }
        _ => {}
    }
    if window.label() != "main" {
        file_windows::handle_window_event(window, event);
        return;
    }

    let app = window.app_handle();
    let state = app_state(app);

    match event {
        WindowEvent::Resized(_) | WindowEvent::Moved(_) => remember_window(window),
        WindowEvent::Focused(false) => store_window_state(&state.db_path),
        WindowEvent::CloseRequested { api, .. } => {
            remember_window(window);
            store_window_state(&state.db_path);

            if state.is_quitting.load(Ordering::SeqCst) {
                return;
            }

            let has_work = transfer::has_background_work(state.as_ref());
            let close_idle = state.close_to_tray_when_idle.load(Ordering::SeqCst);

            // 1. If active background transfers exist: ALWAYS prevent close and minimize to tray to avoid data loss.
            // 2. If idle: ONLY minimize to tray if the user enabled `close_to_tray_when_idle`; otherwise allow process exit.
            // Off Windows there may be no tray to come back from (see `close_action`).
            match close_action(has_work, close_idle, tray_host_present) {
                CloseAction::Close => {
                    if file_windows::asks_about_unsaved_edits(app) {
                        api.prevent_close();
                    } else {
                        file_windows::close_all(app);
                    }
                }
                CloseAction::Hide => {
                    api.prevent_close();
                    let _ = window.hide();
                }
                CloseAction::Minimize => {
                    api.prevent_close();
                    let _ = window.minimize();
                }
            }
        }
        _ => {}
    }
}


pub fn calculate_progress_bar_state(
    done_bytes: u64,
    total_bytes: u64,
    has_active: bool,
    has_error: bool,
    has_paused: bool,
) -> (tauri::window::ProgressBarState, u64) {
    use tauri::window::{ProgressBarState, ProgressBarStatus};

    if !has_active {
        (
            ProgressBarState {
                progress: None,
                status: Some(ProgressBarStatus::None),
            },
            0u64,
        )
    } else if has_error {
        let pct = if total_bytes > 0 {
            ((done_bytes as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0) as u64
        } else {
            0
        };
        (
            ProgressBarState {
                progress: Some(pct),
                status: Some(ProgressBarStatus::Error),
            },
            pct,
        )
    } else if has_paused {
        let pct = if total_bytes > 0 {
            ((done_bytes as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0) as u64
        } else {
            0
        };
        (
            ProgressBarState {
                progress: Some(pct),
                status: Some(ProgressBarStatus::Paused),
            },
            pct,
        )
    } else if total_bytes == 0 {
        (
            ProgressBarState {
                progress: None,
                status: Some(ProgressBarStatus::Indeterminate),
            },
            0,
        )
    } else {
        let pct = ((done_bytes as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0) as u64;
        (
            ProgressBarState {
                progress: Some(pct),
                status: Some(ProgressBarStatus::Normal),
            },
            pct,
        )
    }
}

/// Asks Windows not to sleep (`keep_awake`) or drops that request. The request belongs to the calling thread, so call it
/// from one long-lived thread (the stats sampler). Returns the previous execution-state flags (0 off Windows).
pub fn set_keep_awake(keep_awake: bool) -> u32 {
    #[cfg(windows)]
    {
        const ES_CONTINUOUS: u32 = 0x8000_0000;
        const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
        #[link(name = "kernel32")]
        extern "system" {
            fn SetThreadExecutionState(flags: u32) -> u32;
        }
        let flags = if keep_awake { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS };
        // SAFETY: takes a flag word and touches no memory of ours.
        unsafe { SetThreadExecutionState(flags) }
    }
    #[cfg(not(windows))]
    {
        // Linux: a systemd-logind (else portal) sleep/idle inhibitor is held while `keep_awake` is true.
        #[cfg(target_os = "linux")]
        linux_dbus::set_inhibit(keep_awake);
        #[cfg(not(target_os = "linux"))]
        let _ = keep_awake;
        0
    }
}

/// The bar to set: `state`, or a cleared bar when the user turned taskbar progress off (it may still show from before).
pub fn shown_progress_bar(enabled: bool, state: tauri::window::ProgressBarState) -> tauri::window::ProgressBarState {
    if enabled {
        state
    } else {
        calculate_progress_bar_state(0, 0, false, false, false).0
    }
}

pub fn update_taskbar_progress<R: Runtime>(
    app: &AppHandle<R>,
    taskbar_progress_enabled: bool,
    done_bytes: u64,
    total_bytes: u64,
    has_active: bool,
    has_error: bool,
    has_paused: bool,
) {
    let (pb_state, pct) = calculate_progress_bar_state(
        done_bytes,
        total_bytes,
        has_active,
        has_error,
        has_paused,
    );

    if let Some(window) = app.get_webview_window("main") {
        let _ = window.set_progress_bar(shown_progress_bar(taskbar_progress_enabled, pb_state));
    }

    if let Some(tray) = app.tray_by_id("firesend-tray") {
        if has_active {
            let _ = tray.set_tooltip(Some(format!("FireSend Desktop — {pct}% transferred")));
        } else {
            let _ = tray.set_tooltip(Some("FireSend Desktop — Idle".to_string()));
        }
    }
}

/// Linux desktop integration over D-Bus (zbus): tray host check, keep-awake inhibitor, reveal in the file manager.
#[cfg(target_os = "linux")]
pub(crate) mod linux_dbus {
    use std::{collections::HashMap, path::Path, sync::Mutex};
    use zbus::{
        blocking::Connection,
        message::{Flags, Message},
        zvariant::{OwnedFd, OwnedObjectPath, Value},
    };

    const DBUS: &str = "org.freedesktop.DBus";
    const SNI_WATCHER: &str = "org.kde.StatusNotifierWatcher";
    const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    const WHO: &str = "FireSend Desktop";
    const WHY: &str = "File transfers are running";

    fn has_owner(conn: &Connection, name: &str) -> zbus::Result<bool> {
        conn.call_method(Some(DBUS), "/org/freedesktop/DBus", Some(DBUS), "NameHasOwner", &(name,))?
            .body()
            .deserialize()
    }

    fn activatable(conn: &Connection, name: &str) -> zbus::Result<bool> {
        let names: Vec<String> = conn
            .call_method(Some(DBUS), "/org/freedesktop/DBus", Some(DBUS), "ListActivatableNames", &())?
            .body()
            .deserialize()?;
        Ok(names.iter().any(|n| n == name))
    }

    /// A StatusNotifierWatcher owns its name on the session bus; without one the tray icon is invisible.
    pub fn tray_host_present() -> bool {
        Connection::session().and_then(|conn| has_owner(&conn, SNI_WATCHER)).unwrap_or(false)
    }

    /// Asks the file manager to show `path` selected (`org.freedesktop.FileManager1.ShowItems`). Sent without waiting
    /// for a reply (the bus may first have to start the file manager); errors when no file manager offers the call.
    pub fn show_item(path: &Path) -> Result<(), String> {
        let uri = url::Url::from_file_path(path).map_err(|_| format!("{} is not an absolute path", path.display()))?;
        let conn = Connection::session().map_err(|e| format!("no D-Bus session bus: {e}"))?;
        let available = has_owner(&conn, FILE_MANAGER).unwrap_or(false) || activatable(&conn, FILE_MANAGER).unwrap_or(false);
        if !available {
            return Err(format!("{FILE_MANAGER} is not available"));
        }
        let message = Message::method_call("/org/freedesktop/FileManager1", "ShowItems")
            .and_then(|m| m.destination(FILE_MANAGER))
            .and_then(|m| m.interface(FILE_MANAGER))
            .and_then(|m| m.with_flags(Flags::NoReplyExpected))
            .and_then(|m| m.build(&(vec![uri.as_str()], "")))
            .map_err(|e| e.to_string())?;
        conn.send(&message).map_err(|e| e.to_string())
    }

    enum Inhibitor {
        /// systemd-logind inhibitor: held as long as this fd is open.
        Logind(#[allow(dead_code)] OwnedFd),
        /// xdg-desktop-portal inhibitor: released by `Request.Close` (or when the connection closes).
        Portal(Connection, OwnedObjectPath),
        /// Neither was available; not retried until keep-awake is turned off and on again.
        Unavailable,
    }

    static INHIBITOR: Mutex<Option<Inhibitor>> = Mutex::new(None);

    fn logind_inhibit() -> zbus::Result<OwnedFd> {
        Connection::system()?
            .call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "Inhibit",
                &("sleep:idle", WHO, WHY, "block"),
            )?
            .body()
            .deserialize()
    }

    fn portal_inhibit() -> zbus::Result<(Connection, OwnedObjectPath)> {
        let conn = Connection::session()?;
        let options = HashMap::from([("reason", Value::from(WHY))]);
        const SUSPEND_AND_IDLE: u32 = 4 | 8;
        let handle: OwnedObjectPath = conn
            .call_method(
                Some(PORTAL),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.Inhibit"),
                "Inhibit",
                &("", SUSPEND_AND_IDLE, options),
            )?
            .body()
            .deserialize()?;
        Ok((conn, handle))
    }

    /// Holds a sleep/idle inhibitor while `on` is true (called every sampler tick; acts only on a change).
    pub fn set_inhibit(on: bool) {
        let mut held = INHIBITOR.lock().unwrap_or_else(|e| e.into_inner());
        if on == held.is_some() {
            return;
        }
        if !on {
            if let Some(Inhibitor::Portal(conn, handle)) = held.take() {
                let _ = conn.call_method(Some(PORTAL), handle.as_str(), Some("org.freedesktop.portal.Request"), "Close", &());
            }
            return;
        }
        *held = Some(match logind_inhibit() {
            Ok(fd) => Inhibitor::Logind(fd),
            Err(logind) => match portal_inhibit() {
                Ok((conn, handle)) => Inhibitor::Portal(conn, handle),
                Err(portal) => {
                    eprintln!("[KEEP_AWAKE] no sleep inhibitor: logind: {logind}; portal: {portal}");
                    Inhibitor::Unavailable
                }
            },
        });
    }

    /// "logind", "portal", "unavailable" or "none" (for tests).
    pub fn inhibitor_kind() -> &'static str {
        match &*INHIBITOR.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(Inhibitor::Logind(_)) => "logind",
            Some(Inhibitor::Portal(..)) => "portal",
            Some(Inhibitor::Unavailable) => "unavailable",
            None => "none",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_stays_on_the_apps_own_pages() {
        let own = |url: &str, dev| is_own_page(&url.parse().unwrap(), dev);
        for url in ["tauri://localhost/", "http://tauri.localhost/index.html", "https://tauri.localhost/", "about:srcdoc", "about:blank"] {
            assert!(own(url, false), "{url}");
        }
        for url in ["file:///home/u/a.txt", "https://example.com/", "http://tauri.localhost.example.com/", "http://127.0.0.1:1420/", "smb://nas/x"] {
            assert!(!own(url, false), "{url}");
        }
        assert!(own("http://127.0.0.1:1420/", true));
    }

    #[cfg(windows)]
    #[test]
    fn a_dropped_files_message_is_text() {
        assert_eq!(dropped_files_id(r#""{\"firesendDropped\":7}""#), Some(7));
        for other in [r#"{"firesendDropped":7}"#, r#""{\"cmd\":\"x\"}""#, r#""7""#, "null"] {
            assert_eq!(dropped_files_id(other), None, "{other}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dragged_uris_become_paths() {
        let uris = ["file:///home/me/a%20b%23.txt", "https://example.com/x", "file:///home/me/%C3%BC"];
        assert_eq!(file_paths(uris.into_iter()), ["/home/me/a b#.txt", "/home/me/ü"]);
    }

    #[test]
    fn a_window_at_the_edge_of_the_screen_opens_there_again() {
        let screen = (0, 0, 1920, 1040);
        assert!(title_bar_on_monitor((-8, 0, 976), screen), "snapped to the left");
        assert!(title_bar_on_monitor((1700, 500, 900), screen));
        assert!(title_bar_on_monitor((-1900, 40, 1000), (-1920, 0, 1920, 1080)), "a screen on the left");
        assert!(!title_bar_on_monitor((1900, 500, 900), screen), "only a sliver");
        assert!(!title_bar_on_monitor((2200, 40, 1000), screen), "the second screen is gone");
        assert!(!title_bar_on_monitor((100, 1030, 900), screen), "title bar below the screen");
    }
    use tauri::window::ProgressBarStatus;

    /// Closing the window or Quit in the tray ended the app and dropped the text typed in the editor.
    #[test]
    fn ending_the_app_asks_once_about_unsaved_text() {
        let _turn = file_windows::only_this_test();
        use tauri::Listener;
        let app = tauri::test::mock_app();
        let label = "editor-7";
        let window = tauri::WebviewWindowBuilder::new(&app, label, Default::default()).build().unwrap();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&asked);
        window.listen("desktop:unsaved-edits", move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        assert!(!file_windows::asks_about_unsaved_edits(app.handle()));
        assert!(file_windows::editor_unsaved(window.clone(), true).ok);
        let update = tauri::async_runtime::block_on(crate::updater::install(app.handle().clone()));
        assert!(update.error.unwrap().contains("unsaved changes"));
        assert!(file_windows::asks_about_unsaved_edits(app.handle()));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        // Saved: nothing is in the way any more.
        assert!(file_windows::editor_unsaved(window, false).ok);
        assert!(!file_windows::asks_about_unsaved_edits(app.handle()));
    }

    #[test]
    fn a_maximized_window_keeps_the_size_it_goes_back_to() {
        let normal = next_window_state(None, (1200, 800), Some((10, 20)), false);
        let big = next_window_state(Some(normal.clone()), (2560, 1400), Some((-8, -8)), true);
        assert_eq!((big.width, big.height, big.x, big.y, big.maximized), (1200, 800, Some(10), Some(20), true));
        let back = next_window_state(Some(big), (1300, 900), Some((30, 40)), false);
        assert_eq!((back.width, back.height, back.x, back.maximized), (1300, 900, Some(30), false));
    }

    #[test]
    fn test_taskbar_progress_states() {
        // Idle
        let (idle_state, idle_pct) = calculate_progress_bar_state(0, 0, false, false, false);
        assert!(matches!(idle_state.status, Some(ProgressBarStatus::None)));
        assert_eq!(idle_pct, 0);

        // Active 50%
        let (active_state, active_pct) = calculate_progress_bar_state(500, 1000, true, false, false);
        assert!(matches!(active_state.status, Some(ProgressBarStatus::Normal)));
        assert_eq!(active_state.progress, Some(50));
        assert_eq!(active_pct, 50);

        // Paused 75%
        let (paused_state, paused_pct) = calculate_progress_bar_state(750, 1000, true, false, true);
        assert!(matches!(paused_state.status, Some(ProgressBarStatus::Paused)));
        assert_eq!(paused_state.progress, Some(75));
        assert_eq!(paused_pct, 75);

        // Error
        let (err_state, _) = calculate_progress_bar_state(100, 1000, true, true, false);
        assert!(matches!(err_state.status, Some(ProgressBarStatus::Error)));
    }

    /// An existing row with the old stored `false` gets the bar back once; a later "off" (also after a factory
    /// reset) survives restarts.
    #[test]
    fn taskbar_progress_migration_turns_the_old_false_on_once_and_keeps_later_choices() {
        use crate::app_db::{get_desktop_settings, migrate_taskbar_progress_once, set_desktop_settings};
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("taskbar-migration.sqlite");
        crate::app_db::init(&db_path).unwrap();
        let off = crate::models::DesktopSettings { taskbar_progress_enabled: false, ..Default::default() };
        set_desktop_settings(&db_path, &off).unwrap();

        migrate_taskbar_progress_once(&db_path).unwrap();
        assert!(get_desktop_settings(&db_path).unwrap().taskbar_progress_enabled, "old stored false is migrated");

        set_desktop_settings(&db_path, &off).unwrap();
        migrate_taskbar_progress_once(&db_path).unwrap();
        assert!(!get_desktop_settings(&db_path).unwrap().taskbar_progress_enabled, "a later choice is kept");

        crate::app_db::factory_reset(&db_path).unwrap();
        set_desktop_settings(&db_path, &off).unwrap();
        migrate_taskbar_progress_once(&db_path).unwrap();
        assert!(!get_desktop_settings(&db_path).unwrap().taskbar_progress_enabled, "kept after a factory reset");
    }

    #[test]
    fn taskbar_progress_is_on_by_default_and_the_toggle_clears_the_bar() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("taskbar.sqlite");
        crate::app_db::init(&db_path).unwrap();
        assert!(crate::app_db::get_desktop_settings(&db_path).unwrap().taskbar_progress_enabled, "fresh install");
        crate::app_db::factory_reset(&db_path).unwrap();
        assert!(crate::app_db::get_desktop_settings(&db_path).unwrap().taskbar_progress_enabled, "after factory reset");

        let active = || calculate_progress_bar_state(500, 1000, true, false, false).0;
        let shown = shown_progress_bar(true, active());
        assert!(matches!(shown.status, Some(ProgressBarStatus::Normal)));
        assert_eq!(shown.progress, Some(50));
        let hidden = shown_progress_bar(false, active());
        assert!(matches!(hidden.status, Some(ProgressBarStatus::None)));
        assert_eq!(hidden.progress, None);
    }

    #[cfg(windows)]
    #[test]
    fn keep_awake_sets_and_drops_the_system_required_flag() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("sleep.sqlite");
        crate::app_db::init(&db_path).unwrap();
        assert!(crate::app_db::get_desktop_settings(&db_path).unwrap().prevent_system_sleep_during_transfer);

        const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
        set_keep_awake(true);
        assert_ne!(set_keep_awake(false) & ES_SYSTEM_REQUIRED, 0, "keep-awake request was not set");
        assert_eq!(set_keep_awake(false) & ES_SYSTEM_REQUIRED, 0, "keep-awake request was not dropped");
    }

    #[test]
    fn closing_without_a_tray_never_hides_the_window() {
        use CloseAction::*;
        let ask_not = || -> bool { panic!("tray must not be checked for a plain close") };
        assert_eq!(close_action(false, false, ask_not), Close);
        assert_eq!(close_action(true, false, || true), Hide, "work running, tray present");
        assert_eq!(close_action(false, true, || true), Hide, "close-to-tray on, tray present");
        assert_eq!(close_action(true, false, || false), Minimize, "work running, no tray: stay reachable");
        assert_eq!(close_action(true, true, || false), Minimize);
        assert_eq!(close_action(false, true, || false), Close, "idle, no tray: normal close");
        #[cfg(not(target_os = "linux"))]
        assert!(tray_host_present(), "Windows always has a tray, so its close behaviour is unchanged");
    }

    #[test]
    fn window_position_is_not_restored_on_wayland() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string())
        };
        let linux = cfg!(target_os = "linux");
        assert!(!wayland_session(env(&[])));
        assert!(!wayland_session(env(&[("WAYLAND_DISPLAY", ""), ("GDK_BACKEND", "x11")])));
        assert_eq!(wayland_session(env(&[("WAYLAND_DISPLAY", "wayland-0")])), linux);
        assert_eq!(wayland_session(env(&[("GDK_BACKEND", "wayland,x11")])), linux);
    }

    /// Needs a D-Bus session bus (the Linux test run uses dbus-run-session); fake services own the names.
    #[cfg(target_os = "linux")]
    mod linux_dbus_tests {
        use super::super::linux_dbus;
        use std::{sync::mpsc, time::Duration};

        fn session_bus() -> bool {
            let ok = zbus::blocking::Connection::session().is_ok();
            if !ok {
                eprintln!("no D-Bus session bus, skipping");
            }
            ok
        }

        #[test]
        fn tray_host_follows_the_status_notifier_watcher_name() {
            if !session_bus() {
                return;
            }
            let before = linux_dbus::tray_host_present();
            let watcher = zbus::blocking::connection::Builder::session()
                .unwrap()
                .name("org.kde.StatusNotifierWatcher")
                .unwrap()
                .build();
            let Ok(_watcher) = watcher else {
                assert!(before, "name taken by a real watcher");
                return;
            };
            assert!(!before, "no watcher on the bus before");
            assert!(linux_dbus::tray_host_present());
        }

        struct FakeFileManager(mpsc::Sender<(Vec<String>, String)>);
        #[zbus::interface(name = "org.freedesktop.FileManager1")]
        impl FakeFileManager {
            fn show_items(&self, uris: Vec<String>, startup_id: String) {
                let _ = self.0.send((uris, startup_id));
            }
        }

        #[test]
        fn reveal_asks_the_file_manager_to_select_the_item() {
            if !session_bus() {
                return;
            }
            let dir = crate::test_dir::tempdir().unwrap();
            let file = dir.path().join("a b#c.txt");
            std::fs::write(&file, b"x").unwrap();
            if linux_dbus::show_item(&file).is_ok() {
                eprintln!("a real FileManager1 is on this bus, skipping");
                return;
            }
            let (tx, rx) = mpsc::channel();
            let _server = zbus::blocking::connection::Builder::session()
                .unwrap()
                .name("org.freedesktop.FileManager1")
                .unwrap()
                .serve_at("/org/freedesktop/FileManager1", FakeFileManager(tx))
                .unwrap()
                .build()
                .unwrap();
            linux_dbus::show_item(&file).unwrap();
            let (uris, startup_id) = rx.recv_timeout(Duration::from_secs(5)).expect("ShowItems not received");
            assert_eq!(uris, vec![url::Url::from_file_path(&file).unwrap().to_string()]);
            assert!(uris[0].starts_with("file:///") && uris[0].ends_with("a%20b%23c.txt"), "{uris:?}");
            assert_eq!(startup_id, "");
            assert!(linux_dbus::show_item(std::path::Path::new("relative")).is_err());
        }

        struct FakePortal(mpsc::Sender<String>);
        #[zbus::interface(name = "org.freedesktop.portal.Inhibit")]
        impl FakePortal {
            fn inhibit(
                &self,
                window: String,
                flags: u32,
                options: std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
            ) -> zbus::zvariant::OwnedObjectPath {
                let _ = self.0.send(format!("inhibit {window:?} {flags} reason={}", options.contains_key("reason")));
                zbus::zvariant::OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/1_1/fs").unwrap()
            }
        }
        struct FakeRequest(mpsc::Sender<String>);
        #[zbus::interface(name = "org.freedesktop.portal.Request")]
        impl FakeRequest {
            fn close(&self) {
                let _ = self.0.send("close".into());
            }
        }

        /// Without logind (no system bus here) the portal inhibitor is taken once, kept across ticks, and closed when
        /// keep-awake goes off.
        #[test]
        fn keep_awake_takes_and_releases_an_inhibitor_once() {
            if !session_bus() || zbus::blocking::Connection::system().is_ok() {
                eprintln!("needs a session bus and no system bus, skipping");
                return;
            }
            let (tx, rx) = mpsc::channel();
            let _portal = zbus::blocking::connection::Builder::session()
                .unwrap()
                .name("org.freedesktop.portal.Desktop")
                .unwrap()
                .serve_at("/org/freedesktop/portal/desktop", FakePortal(tx.clone()))
                .unwrap()
                .serve_at("/org/freedesktop/portal/desktop/request/1_1/fs", FakeRequest(tx))
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(linux_dbus::inhibitor_kind(), "none");
            super::super::set_keep_awake(true);
            super::super::set_keep_awake(true);
            assert_eq!(linux_dbus::inhibitor_kind(), "portal");
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "inhibit \"\" 12 reason=true");
            super::super::set_keep_awake(false);
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "close");
            assert_eq!(linux_dbus::inhibitor_kind(), "none");
            assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "only one inhibit and one close");
        }
    }

    #[test]
    fn test_window_state_persistence_roundtrip() {
        let temp_dir = crate::test_dir::tempdir().unwrap();
        let db_path = temp_dir.path().join("test_window.sqlite");
        crate::app_db::init(&db_path).unwrap();

        // Initial default state
        let initial = crate::app_db::get_window_state(&db_path).unwrap();
        assert_eq!(initial.maximized, false);
        assert_eq!(initial.width, 1480);
        assert_eq!(initial.height, 920);

        // Save maximized state with custom geometry
        let maximized_state = crate::models::WindowState {
            width: 1920,
            height: 1080,
            x: Some(100),
            y: Some(50),
            maximized: true,
        };
        crate::app_db::save_window_state(&db_path, &maximized_state).unwrap();

        let loaded = crate::app_db::get_window_state(&db_path).unwrap();
        assert_eq!(loaded.maximized, true);
        assert_eq!(loaded.width, 1920);
        assert_eq!(loaded.height, 1080);
        assert_eq!(loaded.x, Some(100));
        assert_eq!(loaded.y, Some(50));
    }
}


