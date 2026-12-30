use std::sync::{atomic::Ordering, Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_notification::NotificationExt;

use crate::models::TransferListItem;
use crate::progress_batcher::ProgressBatcher;
use crate::state::AppState;

/// Events recorded by transfer observers (useful for tests and decoupled reporting).
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)]
pub enum TransferEvent {
    StateChanged(TransferListItem),
    Progress(TransferListItem),
    Completed(TransferListItem),
    Error(TransferListItem),
    ListChanged(serde_json::Value),
}

/// Decoupled transfer observer trait.
///
/// Implementations handle forwarding progress, state transitions, completions,
/// and errors to UI or test harnesses without the transfer engine knowing about
/// Tauri runtime types.
pub trait TransferObserver: Send + Sync {
    fn on_state_changed(&self, transfer: &TransferListItem);
    fn on_progress(&self, transfer: &TransferListItem);
    fn on_completed(&self, transfer: &TransferListItem);
    fn on_error(&self, transfer: &TransferListItem);
    fn on_list_changed(&self, _payload: &serde_json::Value) {}
    fn on_phase(&self, _phase: &str, _elapsed: std::time::Duration) {}
}

/// Thread-safe in-memory mock observer for tests.
#[derive(Clone, Default)]
#[allow(dead_code)]
pub struct MockTransferObserver {
    events: Arc<Mutex<Vec<TransferEvent>>>,
}

#[allow(dead_code)]
impl MockTransferObserver {
    pub fn new() -> Self {
        Self {
            events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn new_with_events(events: Arc<Mutex<Vec<TransferEvent>>>) -> Self {
        Self { events }
    }

    pub fn events(&self) -> Vec<TransferEvent> {
        self.events.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.events.lock().unwrap().clear();
    }
}

impl TransferObserver for MockTransferObserver {
    fn on_state_changed(&self, transfer: &TransferListItem) {
        self.events
            .lock()
            .unwrap()
            .push(TransferEvent::StateChanged(transfer.clone()));
    }

    fn on_progress(&self, transfer: &TransferListItem) {
        self.events
            .lock()
            .unwrap()
            .push(TransferEvent::Progress(transfer.clone()));
    }

    fn on_completed(&self, transfer: &TransferListItem) {
        self.events
            .lock()
            .unwrap()
            .push(TransferEvent::Completed(transfer.clone()));
    }

    fn on_error(&self, transfer: &TransferListItem) {
        self.events
            .lock()
            .unwrap()
            .push(TransferEvent::Error(transfer.clone()));
    }

    fn on_list_changed(&self, payload: &serde_json::Value) {
        self.events
            .lock()
            .unwrap()
            .push(TransferEvent::ListChanged(payload.clone()));
    }
}

static NOTICES: Mutex<Notices> = Mutex::new(Notices { finished: 0, failed: 0, retrying: 0, last: None, shown: None });

/// Transfer results since the last desktop notification.
struct Notices {
    finished: u32,
    failed: u32,
    retrying: u32,
    /// The newest one's own title and body, and when it came.
    last: Option<(&'static str, String, Instant)>,
    shown: Option<Instant>,
}

impl Notices {
    const QUIET: Duration = Duration::from_secs(1);
    const APART: Duration = Duration::from_secs(30);

    /// True for the first one: the caller then waits for `take_when_quiet`.
    fn add(&mut self, transfer: &TransferListItem, title: &'static str, body: String) -> bool {
        match transfer.status.as_str() {
            "retry_wait" => self.retrying += 1,
            "completed" | "skipped" => self.finished += 1,
            _ => self.failed += 1,
        }
        self.last.replace((title, body, Instant::now())).is_none()
    }

    /// One text for all of them, once no other came for a second and the last notification is 30 s old.
    fn take_when_quiet(&mut self, now: Instant) -> Option<(&'static str, String)> {
        let quiet = self.last.as_ref().is_some_and(|(_, _, at)| now.saturating_duration_since(*at) >= Self::QUIET);
        let apart = self.shown.is_none_or(|at| now.saturating_duration_since(at) >= Self::APART);
        if !quiet || !apart {
            return None;
        }
        let (title, body, _) = self.last.take()?;
        let (finished, failed, retrying) = (self.finished, self.failed, self.retrying);
        (self.finished, self.failed, self.retrying, self.shown) = (0, 0, 0, Some(now));
        Some(match (finished, failed) {
            _ if finished + failed + retrying == 1 => (title, body),
            (0, 0) => ("Transfer issues, retrying", format!("{retrying} transfers are being retried.")),
            (_, 0) => ("Transfers finished", format!("{finished} finished successfully.")),
            (0, _) => ("Transfers failed", format!("{failed} failed.")),
            _ => ("Transfers finished with errors", format!("{finished} finished, {failed} failed.")),
        })
    }
}

/// The switch in Settings; on until the user turns it off.
fn notifications_wanted(db_path: &std::path::Path) -> bool {
    let prefs = crate::app_db::get_desktop_settings(db_path).ok().and_then(|settings| settings.ui_prefs_json);
    let prefs = prefs.and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    prefs.is_none_or(|prefs| prefs["notifications"] != false)
}

/// Tauri-backed observer implementation that emits IPC events and manages progress batching.
pub struct TauriTransferObserver<R: Runtime> {
    app: AppHandle<R>,
    batcher: Arc<ProgressBatcher>,
}

impl<R: Runtime> TauriTransferObserver<R> {
    pub fn new(app: AppHandle<R>, batcher: Arc<ProgressBatcher>) -> Self {
        Self { app, batcher }
    }

    pub fn new_arc(app: &AppHandle<R>, batcher: Arc<ProgressBatcher>) -> Arc<dyn TransferObserver>
    where
        R: 'static,
    {
        Arc::new(Self::new(app.clone(), batcher))
    }

    fn should_show_notification(app: &AppHandle<R>) -> bool {
        if app.try_state::<Arc<AppState>>().is_some_and(|state| !notifications_wanted(&state.db_path)) {
            return false;
        }
        app.get_webview_window("main")
            .map(|window| {
                let visible = window.is_visible().unwrap_or(true);
                let minimized = window.is_minimized().unwrap_or(false);
                !visible || minimized
            })
            .unwrap_or(false)
    }

    fn maybe_notify_transfer(&self, event: &str, transfer: &TransferListItem) {
        let title_and_body = match event {
            "transfer:completed" => Some((
                match transfer.direction.as_str() {
                    "up" => "Upload completed",
                    "down" => "Download completed",
                    "remote_copy" => "Remote copy completed",
                    "remote_relay" => "Relay copy completed",
                    "remote_url" => "Remote URL upload completed",
                    _ => "Transfer completed",
                },
                format!("{} finished successfully.", transfer.name),
            )),
            "transfer:error" => {
                let reason = transfer
                    .error
                    .clone()
                    .unwrap_or_else(|| "An unknown transfer error occurred.".into());
                let title = if transfer.status == "retry_wait" {
                    "Transfer issue, retrying"
                } else {
                    "Transfer failed"
                };
                Some((title, format!("{}: {}", transfer.name, reason)))
            }
            _ => None,
        };

        let Some((title, body)) = title_and_body else {
            return;
        };

        // Collected, then shown as one: a folder of 10,000 files used to send 10,000 notifications.
        if !NOTICES.lock().unwrap_or_else(|e| e.into_inner()).add(transfer, title, body) {
            return; // the thread that is already waiting shows it
        }
        let app = self.app.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(250));
            let Some((title, body)) = NOTICES.lock().unwrap_or_else(|e| e.into_inner()).take_when_quiet(Instant::now()) else {
                continue;
            };
            let quitting = app.try_state::<Arc<AppState>>().is_none_or(|state| state.is_quitting.load(Ordering::SeqCst));
            if !quitting && Self::should_show_notification(&app) {
                let _ = app.notification().builder().title(title).body(body).show();
            }
            return;
        });
    }
}

impl<R: Runtime> TransferObserver for TauriTransferObserver<R> {
    // One queue for all of them: the page treats them alike, the newest one per transfer wins, and a folder of small
    // files sends ten batches a second instead of three messages per file.
    fn on_state_changed(&self, transfer: &TransferListItem) {
        self.batcher.push(transfer.id.clone(), serde_json::json!(transfer));
    }

    fn on_progress(&self, transfer: &TransferListItem) {
        self.batcher.push(transfer.id.clone(), serde_json::json!(transfer));
    }

    fn on_completed(&self, transfer: &TransferListItem) {
        self.batcher.push(transfer.id.clone(), serde_json::json!(transfer));
        self.maybe_notify_transfer("transfer:completed", transfer);
    }

    fn on_error(&self, transfer: &TransferListItem) {
        self.batcher.push(transfer.id.clone(), serde_json::json!(transfer));
        self.maybe_notify_transfer("transfer:error", transfer);
    }

    fn on_list_changed(&self, payload: &serde_json::Value) {
        let _ = self.app.emit("transfer:list-changed", payload);
    }
}

impl<T: ?Sized + TransferObserver> TransferObserver for Arc<T> {
    fn on_state_changed(&self, transfer: &TransferListItem) {
        (**self).on_state_changed(transfer);
    }

    fn on_progress(&self, transfer: &TransferListItem) {
        (**self).on_progress(transfer);
    }

    fn on_completed(&self, transfer: &TransferListItem) {
        (**self).on_completed(transfer);
    }

    fn on_error(&self, transfer: &TransferListItem) {
        (**self).on_error(transfer);
    }

    fn on_list_changed(&self, payload: &serde_json::Value) {
        (**self).on_list_changed(payload);
    }

    fn on_phase(&self, phase: &str, elapsed: std::time::Duration) {
        (**self).on_phase(phase, elapsed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_can_be_switched_off() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("prefs.sqlite");
        crate::app_db::init(&db).unwrap();
        assert!(notifications_wanted(&db));
        for (prefs, wanted) in [(r#"{"notifications":false}"#, false), (r#"{"showHidden":true}"#, true), ("damaged", true)] {
            let settings = crate::models::DesktopSettings { ui_prefs_json: Some(prefs.into()), ..crate::app_db::get_desktop_settings(&db).unwrap() };
            crate::app_db::set_desktop_settings(&db, &settings).unwrap();
            assert_eq!(notifications_wanted(&db), wanted, "{prefs}");
        }
    }

    fn dummy_transfer(id: &str) -> TransferListItem {
        TransferListItem {
            id: id.to_string(),
            profile_id: "p1".to_string(),
            name: "test.dat".to_string(),
            direction: "up".to_string(),
            status: "queued".to_string(),
            local_path: Some("test.dat".to_string()),
            remote_path: "/test.dat".to_string(),
            remote_source_path: None,
            source_profile_id: None,
            batch_id: None,
            batch_name: None,
            batch_kind: None,
            relative_path: None,
            local_temp_path: None,
            remote_temp_path: None,
            transport_mode: None,
            stream_count: None,
            folder_files: None,
            block_size: None,
            scheduler_lane: None,
            size: 1000,
            done: 0,
            speed: 0,
            eta_secs: None,
            completed_at: None,
            duration_ms: None,
            indeterminate: false,
            resume_capable: true,
            error: None,
            attempts: 0,
            started_at: 0,
            updated_at: 0,
            session_label: None,
        }
    }

    /// The page gets the newest state of a transfer, once: its earlier steps are not sent as messages of their own.
    #[test]
    fn a_transfer_change_is_sent_to_the_page_once() {
        use tauri::Listener;
        let app = tauri::test::mock_app();
        let sent = Arc::new(Mutex::new(Vec::new()));
        for name in ["transfer:state", "transfer:completed", "transfer:error", "transfer:list-changed"] {
            let sent = Arc::clone(&sent);
            app.listen_any(name, move |_| sent.lock().unwrap().push(name));
        }
        let batcher = Arc::new(ProgressBatcher::new());
        let gui = TauriTransferObserver::new(app.handle().clone(), Arc::clone(&batcher));
        let mut item = dummy_transfer("item-1");
        for status in ["connecting", "running", "completed"] {
            item.status = status.into();
            if status == "completed" { gui.on_completed(&item) } else { gui.on_state_changed(&item) }
        }
        assert_eq!((batcher.pending_count(), sent.lock().unwrap().len()), (1, 0));
        assert_eq!(batcher.flush_item("item-1").unwrap()["status"], "completed");

        gui.on_list_changed(&serde_json::json!({ "count": 1 }));
        assert_eq!(*sent.lock().unwrap(), ["transfer:list-changed"]);
    }

    /// Round 48: every finished file showed a notification of its own.
    #[test]
    fn many_finished_transfers_make_one_notification() {
        let mut notices = Notices { finished: 0, failed: 0, retrying: 0, last: None, shown: None };
        let mut item = dummy_transfer("a");
        item.status = "completed".into();
        assert!(notices.add(&item, "Upload completed", "a finished successfully.".into()), "the first one starts the wait");
        let start = Instant::now();
        assert_eq!(notices.take_when_quiet(start), None, "more may follow");
        let one = start + Duration::from_secs(2);
        assert_eq!(notices.take_when_quiet(one), Some(("Upload completed", "a finished successfully.".to_string())), "a single one keeps its text");

        for _ in 0..9_998 {
            notices.add(&item, "Download completed", String::new());
        }
        item.status = "retry_wait".into();
        notices.add(&item, "Transfer issue, retrying", String::new());
        item.status = "permanently_failed".into();
        assert!(!notices.add(&item, "Transfer failed", String::new()));
        assert_eq!(notices.take_when_quiet(one + Duration::from_secs(5)), None, "30 s apart");
        let all = notices.take_when_quiet(one + Duration::from_secs(40));
        assert_eq!(all, Some(("Transfers finished with errors", "9998 finished, 1 failed.".to_string())));
        assert_eq!(notices.take_when_quiet(one + Duration::from_secs(90)), None, "nothing left");
    }

    #[test]
    fn test_mock_observer_records_all_events() {
        let observer = MockTransferObserver::new();
        let item = dummy_transfer("item-1");

        observer.on_state_changed(&item);
        observer.on_progress(&item);
        observer.on_completed(&item);
        observer.on_error(&item);
        observer.on_list_changed(&serde_json::json!({ "count": 1 }));

        let events = observer.events();
        assert_eq!(events.len(), 5);
        assert_eq!(events[0], TransferEvent::StateChanged(item.clone()));
        assert_eq!(events[1], TransferEvent::Progress(item.clone()));
        assert_eq!(events[2], TransferEvent::Completed(item.clone()));
        assert_eq!(events[3], TransferEvent::Error(item.clone()));
        assert_eq!(events[4], TransferEvent::ListChanged(serde_json::json!({ "count": 1 })));

        observer.clear();
        assert_eq!(observer.events().len(), 0);
    }
}
