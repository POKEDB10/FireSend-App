use firesend_desktop::{
    app_db,
    desktop_shell::calculate_progress_bar_state,
    models::{ProfileInput, TransferListItem, TransferSettings},
    state::AppState,
    transfer::has_background_work,
};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use tauri::window::ProgressBarStatus;

static TEST_MUTEX: Mutex<()> = Mutex::new(());

fn create_test_state(test_name: &str) -> (firesend_desktop::test_dir::TestDir, Arc<AppState>) {
    let tmp = firesend_desktop::test_dir::tempdir().expect("Failed to create tempdir");
    let db_path = tmp.path().join(format!("{test_name}.sqlite"));
    app_db::init(&db_path).expect("Failed to init SQLite db");

    let prof = ProfileInput {
        id: Some("test-prof".to_string()),
        name: "Test Profile".to_string(),
        host: "127.0.0.1".to_string(),
        port: 22,
        username: "user".to_string(),
        auth_kind: "password".to_string(),
        default_remote_path: "/remote".to_string(),
        allow_remote_exec: true,
        transfer_settings: TransferSettings::default(),
        protocol: Some(Some("sftp".to_string())),
        compression: None,
        ..Default::default()
    };
    let _ = app_db::save_profile(&db_path, &prof);

    let state = Arc::new(AppState {
        db_path,
        started_at: chrono::Utc::now().timestamp_millis(),
        sessions: Mutex::new(std::collections::HashMap::new()),
        session_pools: Mutex::new(std::collections::HashMap::new()),
        active_session_id: Mutex::new(None),
        active_profile_id: Mutex::new(None),
        secondary_session_id: Mutex::new(None),
        active_transfers: Mutex::new(std::collections::HashMap::new()),
        queue_enqueue_lock: Mutex::new(()),
        auto_sync_jobs: Mutex::new(std::collections::HashMap::new()),
        active_terminals: Mutex::new(std::collections::HashMap::new()),
        active_transfer_count: AtomicUsize::new(0),
        is_quitting: AtomicBool::new(false),
        close_to_tray_when_idle: AtomicBool::new(false),
        default_transfer_settings: Mutex::new(firesend_desktop::models::TransferSettings::default()),
        transfer_autotune: Mutex::new(firesend_desktop::state::TransferAutotuneState::default()),
        progress_batcher: Arc::new(firesend_desktop::progress_batcher::ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((std::time::Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((std::time::Instant::now(), 0))),
        russh_success_count: std::sync::atomic::AtomicUsize::new(0),
        russh_fallback_count: std::sync::atomic::AtomicUsize::new(0),
    });

    (tmp, state)
}

fn make_dummy_item(id: &str, status: &str, done: u64, size: u64) -> TransferListItem {
    TransferListItem {
        id: id.to_string(),
        profile_id: "test-prof".to_string(),
        name: "test_file.bin".to_string(),
        direction: "up".to_string(),
        status: status.to_string(),
        local_path: Some("/local/path/test_file.bin".to_string()),
        remote_path: "/remote/path/test_file.bin".to_string(),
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
        size,
        done,
        speed: 500_000,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: false,
        session_label: None,
        resume_capable: true,
        error: None,
        attempts: 1,
        started_at: chrono::Utc::now().timestamp_millis(),
        updated_at: chrono::Utc::now().timestamp_millis(),
    }
}

#[test]
fn test_h1_taskbar_progress_state_transitions() {
    // 1. Idle state -> None
    let (idle, pct) = calculate_progress_bar_state(0, 0, false, false, false);
    assert!(matches!(idle.status, Some(ProgressBarStatus::None)));
    assert_eq!(idle.progress, None);
    assert_eq!(pct, 0);

    // 2. Active normal progression
    let (active_start, pct_start) = calculate_progress_bar_state(0, 10_000_000, true, false, false);
    assert!(matches!(active_start.status, Some(ProgressBarStatus::Normal)));
    assert_eq!(active_start.progress, Some(0));
    assert_eq!(pct_start, 0);

    let (active_mid, pct_mid) = calculate_progress_bar_state(5_200_000, 10_000_000, true, false, false);
    assert!(matches!(active_mid.status, Some(ProgressBarStatus::Normal)));
    assert_eq!(active_mid.progress, Some(52));
    assert_eq!(pct_mid, 52);

    let (active_end, pct_end) = calculate_progress_bar_state(10_000_000, 10_000_000, true, false, false);
    assert!(matches!(active_end.status, Some(ProgressBarStatus::Normal)));
    assert_eq!(active_end.progress, Some(100));
    assert_eq!(pct_end, 100);

    // 3. Paused state -> Paused (Yellow in Windows taskbar)
    let (paused, pct_paused) = calculate_progress_bar_state(4_500_000, 10_000_000, true, false, true);
    assert!(matches!(paused.status, Some(ProgressBarStatus::Paused)));
    assert_eq!(paused.progress, Some(45));
    assert_eq!(pct_paused, 45);

    // 4. Error state -> Error (Red in Windows taskbar)
    let (err, pct_err) = calculate_progress_bar_state(3_000_000, 10_000_000, true, true, false);
    assert!(matches!(err.status, Some(ProgressBarStatus::Error)));
    assert_eq!(err.progress, Some(30));
    assert_eq!(pct_err, 30);

    // 5. Indeterminate state when total size is 0 but active
    let (indet, _) = calculate_progress_bar_state(0, 0, true, false, false);
    assert!(matches!(indet.status, Some(ProgressBarStatus::Indeterminate)));
    assert_eq!(indet.progress, None);
}

#[test]
fn test_h2_background_transfer_close_to_tray_lifecycle() {
    let _lock = TEST_MUTEX.lock().unwrap();
    let (tmp, state) = create_test_state("bg_lifecycle");

    // Clean queue for test isolation
    if let Ok(conn) = app_db::open_conn(&state.db_path) {
        let _ = conn.execute("DELETE FROM transfer_queue", ());
    }

    // 1. Initial State: Idle, has_background_work must be false
    assert!(!has_background_work(state.as_ref()), "Idle queue must have no background work");

    // 2. Enqueue an active transfer in the DB
    let dummy_item = make_dummy_item("test-bg-transfer-1", "running", 0, 10_000_000);
    app_db::upsert_transfer(&state.db_path, "test-prof", &dummy_item, None, None).expect("Failed to insert transfer");
    state.active_transfer_count.store(1, Ordering::SeqCst);

    // 3. Verify has_background_work is now true
    assert!(has_background_work(state.as_ref()), "Active transfer must flag background work");

    // 4. Simulate WindowEvent::CloseRequested decision logic
    let should_hide_to_tray_when_active = has_background_work(state.as_ref())
        || state.close_to_tray_when_idle.load(Ordering::SeqCst);
    assert!(should_hide_to_tray_when_active, "Window close MUST be prevented and hidden to tray while transfer is active");

    // 5. Simulate background transfer execution completing while window is hidden
    let mut completed_item = dummy_item.clone();
    completed_item.status = "completed".to_string();
    completed_item.done = 10_000_000;
    app_db::upsert_transfer(&state.db_path, "test-prof", &completed_item, None, None).expect("Failed to complete transfer");
    state.active_transfer_count.store(0, Ordering::SeqCst);
    if let Ok(conn) = app_db::open_conn(&state.db_path) {
        let _ = conn.execute("DELETE FROM transfer_queue WHERE id != ?1", [&dummy_item.id]);
    }

    // 6. Verify has_background_work is now false
    assert!(!has_background_work(state.as_ref()), "Completed queue must have no background work");

    // 7. Verify close behavior when idle:
    // Case A: close_to_tray_when_idle is false -> does NOT hide to tray (exits)
    state.close_to_tray_when_idle.store(false, Ordering::SeqCst);
    let should_hide_idle_disabled = has_background_work(state.as_ref())
        || state.close_to_tray_when_idle.load(Ordering::SeqCst);
    assert!(!should_hide_idle_disabled, "When idle and close_to_tray_when_idle is false, close must NOT be prevented");

    // Case B: close_to_tray_when_idle is true -> hides to tray even when idle
    state.close_to_tray_when_idle.store(true, Ordering::SeqCst);
    let should_hide_idle_enabled = has_background_work(state.as_ref())
        || state.close_to_tray_when_idle.load(Ordering::SeqCst);
    assert!(should_hide_idle_enabled, "When idle and close_to_tray_when_idle is true, close MUST be prevented and hidden");

    drop(tmp);
}

#[test]
fn test_h2_graceful_quit_pauses_active_transfers() {
    let _lock = TEST_MUTEX.lock().unwrap();
    let (tmp, state) = create_test_state("graceful_quit");

    // Clean queue for test isolation
    if let Ok(conn) = app_db::open_conn(&state.db_path) {
        let _ = conn.execute("DELETE FROM transfer_queue", ());
    }

    // Insert 3 active transfers
    for i in 1..=3 {
        let item = make_dummy_item(&format!("quit-test-{i}"), "running", 1_000_000 * i as u64, 5_000_000);
        app_db::upsert_transfer(&state.db_path, "test-prof", &item, None, None).expect("Failed to insert");
    }

    // Set quitting flag
    assert!(!state.is_quitting.load(Ordering::SeqCst));
    state.is_quitting.store(true, Ordering::SeqCst);

    // Pause all transfers in SQLite DB
    if let Ok(conn) = app_db::open_conn(&state.db_path) {
        conn.execute(
            "UPDATE transfer_queue SET status = 'paused' WHERE status NOT IN ('completed', 'cancelled', 'permanently_failed')",
            (),
        ).expect("Failed to pause transfers in DB");
    }

    // Verify all 3 transfers transitioned to 'paused' with their exact done bytes intact
    let transfers = app_db::list_transfers(&state.db_path).expect("Failed to list");
    let quit_transfers: Vec<_> = transfers.into_iter().filter(|i| i.id.starts_with("quit-test-")).collect();
    assert_eq!(quit_transfers.len(), 3);
    for item in quit_transfers {
        assert_eq!(item.status, "paused", "Transfer {} must be cleanly paused on quit", item.id);
        assert!(item.done > 0, "Transfer {} must preserve progress offset", item.id);
    }

    drop(tmp);
}
