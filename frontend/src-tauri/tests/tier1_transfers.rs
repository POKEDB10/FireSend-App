//! Tier 1 Transfer Engine Integration Tests.
//!
//! Fast (<15s), fully mocked integration tests exercising the decoupled transfer
//! engine lifecycle, state machine, queue operations, bulk actions, and event
//! dispatching through `MockTransferObserver`.
//!
//! Gates all daily PRs. Zero external socket or server dependencies.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};

use firesend_desktop::{
    app_db,
    models::{
        ProfileInput, TransferCommandRequest, TransferListItem, TransferSettings,
    },
    progress_batcher::ProgressBatcher,
    state::{AppState, RuntimeTransfer, TransferAutotuneState},
    transfer::{
        bulk_action, cancel, has_background_work, pause, resume, retry,
    },
    transfer_observer::{MockTransferObserver, TransferEvent, TransferObserver},
};

static TEST_MUTEX: Mutex<()> = Mutex::new(());

/// The test's folder. Transfers a test started (resume, retry, bulk actions) run on their own threads: they are
/// stopped before the folder with the database is deleted (Round 39 item 11).
struct TestEnv {
    state: Arc<AppState>,
    _dir: firesend_desktop::test_dir::TestDir,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        firesend_desktop::test_dir::stop_transfers(&self.state, 1);
    }
}

fn create_test_state(test_name: &str) -> (TestEnv, Arc<AppState>, Arc<MockTransferObserver>) {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let db_path = tmp.path().join(format!("{test_name}.sqlite"));
    app_db::init(&db_path).expect("Failed to init SQLite db");

    let profile = ProfileInput {
        id: Some("prof_tier1".to_string()),
        name: "Tier 1 Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: 22,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/remote".to_string(),
        allow_remote_exec: false,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
};
    app_db::save_profile(&db_path, &profile).expect("save_profile failed");

    let observer = Arc::new(MockTransferObserver::new());

    let state = Arc::new(AppState {
        db_path,
        started_at: chrono::Utc::now().timestamp_millis(),
        sessions: Mutex::new(HashMap::new()),
        session_pools: Mutex::new(HashMap::new()),
        active_session_id: Mutex::new(None),
        active_profile_id: Mutex::new(None),
        secondary_session_id: Mutex::new(None),
        active_transfers: Mutex::new(HashMap::new()),
        queue_enqueue_lock: Mutex::new(()),
        auto_sync_jobs: Mutex::new(HashMap::new()),
        active_terminals: Mutex::new(HashMap::new()),
        active_transfer_count: AtomicUsize::new(0),
        is_quitting: AtomicBool::new(false),
        close_to_tray_when_idle: AtomicBool::new(false),
        default_transfer_settings: Mutex::new(TransferSettings::default()),
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    });

    (TestEnv { state: Arc::clone(&state), _dir: tmp }, state, observer)
}

fn create_dummy_transfer(
    id: &str,
    profile_id: &str,
    status: &str,
    size: u64,
    done: u64,
) -> TransferListItem {
    let now = chrono::Utc::now().timestamp_millis();
    TransferListItem {
        id: id.to_string(),
        profile_id: profile_id.to_string(),
        name: format!("{id}.bin"),
        direction: "down".to_string(),
        status: status.to_string(),
        local_path: Some(format!("C:\\temp\\{id}.bin")),
        remote_path: format!("/remote/{id}.bin"),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: None,
        transport_mode: Some("single".to_string()),
        stream_count: Some(1),
        folder_files: None,
        block_size: Some(64 * 1024),
        scheduler_lane: None,
        size,
        done,
        speed: 0,
        eta_secs: None,
        completed_at: if status == "completed" { Some(now) } else { None },
        duration_ms: None,
        indeterminate: false,
        session_label: None,
        resume_capable: true,
        error: if status == "failed" {
            Some("Simulated transfer error".to_string())
        } else {
            None
        },
        attempts: if status == "failed" { 1 } else { 0 },
        started_at: now,
        updated_at: now,
    }
}

// ── Test 1: MockTransferObserver records all transfer event types in exact order ─
#[test]
fn test_tier1_mock_observer_records_all_event_types() {
    let observer = MockTransferObserver::new();
    let item = create_dummy_transfer("item_events", "prof_1", "running", 1000, 500);

    observer.on_state_changed(&item);
    observer.on_progress(&item);
    observer.on_completed(&item);
    observer.on_error(&item);
    observer.on_list_changed(&serde_json::json!({ "type": "refresh" }));

    let events = observer.events();
    assert_eq!(events.len(), 5, "All 5 event types must be recorded");
    assert_eq!(events[0], TransferEvent::StateChanged(item.clone()));
    assert_eq!(events[1], TransferEvent::Progress(item.clone()));
    assert_eq!(events[2], TransferEvent::Completed(item.clone()));
    assert_eq!(events[3], TransferEvent::Error(item.clone()));
    assert_eq!(
        events[4],
        TransferEvent::ListChanged(serde_json::json!({ "type": "refresh" }))
    );

    observer.clear();
    assert!(observer.events().is_empty(), "Observer clear() must empty event list");
}

// ── Test 2: Pause and resume lifecycle with MockTransferObserver ─────────────────
#[test]
fn test_tier1_pause_and_resume_lifecycle() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, state, observer) = create_test_state("test_tier1_pause_resume");

    let item = create_dummy_transfer("transfer_pause_res", "prof_tier1", "queued", 10_000, 2_000);
    app_db::upsert_transfer(&state.db_path, "prof_tier1", &item, None, None)
        .expect("upsert_transfer failed");

    // Register active transfer worker
    let worker = Arc::new(Mutex::new(RuntimeTransfer {
        small: false,
        profile_id: "prof_tier1".to_string(),
        paused: false,
        cancelled: false,
    }));
    state.active_transfers.lock().unwrap().insert(item.id.clone(), worker.clone());
    state.active_transfer_count.store(1, Ordering::SeqCst);

    // 1. Pause active transfer
    let pause_req = TransferCommandRequest { transfer_id: item.id.clone() };
    let pause_res = pause(observer.as_ref(), &state, &pause_req);
    assert!(pause_res.ok, "Pause must succeed: {:?}", pause_res.error);

    // Verify worker state changed to paused
    assert!(worker.lock().unwrap().paused, "Worker must have paused flag set");

    // Verify database record status is 'paused'
    let updated = app_db::list_transfers(&state.db_path).unwrap();
    let found = updated.iter().find(|t| t.id == item.id).unwrap();
    assert_eq!(found.status, "paused", "Database status must be 'paused'");

    // Verify observer received StateChanged event
    let events = observer.events();
    let has_paused_event = events.iter().any(|ev| match ev {
        TransferEvent::StateChanged(it) => it.id == item.id && it.status == "paused",
        _ => false,
    });
    assert!(has_paused_event, "Observer must receive StateChanged('paused')");

    // A real worker ends after a pause; resume waits for that (lifecycle.rs tests the waiting).
    state.active_transfers.lock().unwrap().remove(&item.id);

    // 2. Resume the paused transfer
    observer.clear();
    let resume_req = TransferCommandRequest { transfer_id: item.id.clone() };
    let resume_res = resume(observer.clone(), state.clone(), &resume_req);
    assert!(resume_res.ok, "Resume must succeed: {:?}", resume_res.error);

    // Verify database record status transitions to 'queued' or 'connecting'
    let after_resume = app_db::list_transfers(&state.db_path).unwrap();
    let found_resumed = after_resume.iter().find(|t| t.id == item.id).unwrap();
    assert!(
        found_resumed.status == "queued" || found_resumed.status == "connecting",
        "Status must become 'queued' or 'connecting' after resume, got {}",
        found_resumed.status
    );

    // Verify observer received StateChanged event
    let events_after_resume = observer.events();
    let has_queued_event = events_after_resume.iter().any(|ev| match ev {
        TransferEvent::StateChanged(it) => it.id == item.id && (it.status == "queued" || it.status == "connecting"),
        _ => false,
    });
    assert!(has_queued_event, "Observer must receive StateChanged('queued' or 'connecting') on resume");
}

// ── Test 3: Cancellation lifecycle ──────────────────────────────────────────────
#[test]
fn test_tier1_cancel_lifecycle() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, state, observer) = create_test_state("test_tier1_cancel");

    let item = create_dummy_transfer("transfer_cancel_test", "prof_tier1", "queued", 5_000, 1_000);
    app_db::upsert_transfer(&state.db_path, "prof_tier1", &item, None, None)
        .expect("upsert_transfer failed");

    let worker = Arc::new(Mutex::new(RuntimeTransfer {
        small: false,
        profile_id: "prof_tier1".to_string(),
        paused: false,
        cancelled: false,
    }));
    state.active_transfers.lock().unwrap().insert(item.id.clone(), worker.clone());
    state.active_transfer_count.store(1, Ordering::SeqCst);

    // Cancel the transfer
    let cancel_req = TransferCommandRequest { transfer_id: item.id.clone() };
    let cancel_res = cancel(observer.as_ref(), &state, &cancel_req);
    assert!(cancel_res.ok, "Cancel must succeed: {:?}", cancel_res.error);

    // Verify worker has cancelled flag
    assert!(worker.lock().unwrap().cancelled, "Worker cancelled flag must be set");

    // Verify DB updated to cancelled
    let db_items = app_db::list_transfers(&state.db_path).unwrap();
    let item_in_db = db_items.iter().find(|t| t.id == item.id).unwrap();
    assert_eq!(item_in_db.status, "cancelled", "DB status must be 'cancelled'");

    // Verify observer event
    let events = observer.events();
    assert!(
        events.iter().any(|ev| match ev {
            TransferEvent::StateChanged(it) => it.id == item.id && it.status == "cancelled",
            _ => false,
        }),
        "Observer must receive StateChanged('cancelled')"
    );
}

// ── Test 4: Retry and error recovery ────────────────────────────────────────────
#[test]
fn test_tier1_retry_lifecycle() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, state, observer) = create_test_state("test_tier1_retry");

    let mut item = create_dummy_transfer("transfer_retry_test", "prof_tier1", "failed", 10_000, 3_000);
    item.error = Some("Connection dropped by remote server".to_string());
    item.attempts = 2;
    app_db::upsert_transfer(&state.db_path, "prof_tier1", &item, None, None)
        .expect("upsert_transfer failed");

    // Call retry
    let retry_req = TransferCommandRequest { transfer_id: item.id.clone() };
    let retry_res = retry(observer.clone(), state.clone(), &retry_req);
    assert!(retry_res.ok, "Retry must succeed: {:?}", retry_res.error);

    // Verify item in DB reset to queued or connecting with attempts = 0 and error cleared
    let db_items = app_db::list_transfers(&state.db_path).unwrap();
    let item_in_db = db_items.iter().find(|t| t.id == item.id).unwrap();
    assert!(started_again(item_in_db), "The item must be queued or started, got {}", item_in_db.status);
    // Its first new try may be over already.
    let tries = i64::from(item_in_db.status == "retry_wait");
    assert_eq!(item_in_db.attempts, tries, "Attempts must be reset on manual retry");
    assert!(tries == 1 || item_in_db.error.is_none(), "Error must be cleared on manual retry");

    // Verify observer received StateChanged('queued' or 'connecting')
    let events = observer.events();
    assert!(
        events.iter().any(|ev| match ev {
            TransferEvent::StateChanged(it) => it.id == item.id && (it.status == "queued" || it.status == "connecting"),
            _ => false,
        }),
        "Observer must receive StateChanged('queued' or 'connecting') on retry"
    );
}

/// There is no server here: on a quick PC the first try has failed before the row is read.
fn started_again(item: &TransferListItem) -> bool {
    matches!(item.status.as_str(), "queued" | "connecting" | "running") || item.status == "retry_wait" && item.attempts == 1
}

// ── Test 5: Bulk actions (pause, resume, cancel) ────────────────────────────────
#[test]
fn test_tier1_bulk_action_orchestration() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, state, observer) = create_test_state("test_tier1_bulk");

    // Create 3 queued transfers and 2 running transfers
    for i in 0..5 {
        let status = if i < 3 { "queued" } else { "running" };
        let item = create_dummy_transfer(&format!("bulk_{i}"), "prof_tier1", status, 10_000, 0);
        app_db::upsert_transfer(&state.db_path, "prof_tier1", &item, None, None).unwrap();
        if status == "running" {
            let worker = Arc::new(Mutex::new(RuntimeTransfer {
                small: false,
                profile_id: "prof_tier1".to_string(),
                paused: false,
                cancelled: false,
            }));
            state.active_transfers.lock().unwrap().insert(item.id.clone(), worker);
        }
    }

    // 1. Bulk pause
    let pause_res = bulk_action(observer.clone(), state.clone(), "pause", None);
    assert!(pause_res.ok, "Bulk pause must succeed: {:?}", pause_res.error);
    let items_paused = app_db::list_transfers(&state.db_path).unwrap();
    for it in &items_paused {
        assert_eq!(it.status, "paused", "All items must be paused");
    }

    // Real workers end after a pause; resume waits for that.
    state.active_transfers.lock().unwrap().clear();

    // 2. Bulk resume
    let resume_res = bulk_action(observer.clone(), state.clone(), "resume", None);
    assert!(resume_res.ok, "Bulk resume must succeed: {:?}", resume_res.error);
    let items_resumed = app_db::list_transfers(&state.db_path).unwrap();
    for it in &items_resumed {
        assert!(started_again(it), "Resumed items must be queued or started, got {}", it.status);
    }

    // 3. Bulk cancel
    let cancel_res = bulk_action(observer.clone(), state.clone(), "cancel", None);
    assert!(cancel_res.ok, "Bulk cancel must succeed: {:?}", cancel_res.error);
    let items_cancelled = app_db::list_transfers(&state.db_path).unwrap();
    for it in &items_cancelled {
        assert_eq!(it.status, "cancelled", "All items must be cancelled");
    }
}

// ── Test 6: Concurrency accounting and background work detection ────────────────
#[test]
fn test_tier1_concurrency_accounting_and_background_work() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, state, _observer) = create_test_state("test_tier1_concurrency");

    // Initially zero background work
    assert!(!has_background_work(&state), "Initially should have no background work");

    // Add active transfer count
    state.active_transfer_count.fetch_add(1, Ordering::SeqCst);
    assert!(has_background_work(&state), "Active transfer count > 0 implies background work");

    state.active_transfer_count.fetch_sub(1, Ordering::SeqCst);
    assert!(!has_background_work(&state), "Back to zero active transfers implies no work");

    // Queued transfer in database also counts as background work
    let item = create_dummy_transfer("queued_work", "prof_tier1", "queued", 1_000, 0);
    app_db::upsert_transfer(&state.db_path, "prof_tier1", &item, None, None).unwrap();
    assert!(has_background_work(&state), "Queued transfer in DB implies background work");
}
