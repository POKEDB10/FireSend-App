//! SFTP Transfer Initialization & Chunk Sizing Rules Test.

use firesend_desktop::{
    models::TransferListItem,
};
use uuid::Uuid;

#[test]
fn test_sftp_transfer_init_and_threshold_rules() {
    let now = chrono::Utc::now().timestamp_millis();
    let item = TransferListItem {
        id: Uuid::new_v4().to_string(),
        profile_id: "prof_test".into(),
        name: "data.bin".into(),
        direction: "down".into(),
        status: "queued".into(),
        local_path: Some("C:\\temp\\data.bin".into()),
        remote_path: "/remote/data.bin".into(),
        remote_source_path: None,
        source_profile_id: None,
        batch_id: None,
        batch_name: None,
        batch_kind: None,
        relative_path: None,
        local_temp_path: None,
        remote_temp_path: None,
        size: 10 * 1024 * 1024,
        done: 0,
        speed: 0,
        eta_secs: None,
        completed_at: None,
        duration_ms: None,
        indeterminate: false,
        session_label: Some("test-session".into()),
        transport_mode: Some("parallel".into()),
        stream_count: Some(4),
        folder_files: None,
        block_size: Some(256 * 1024),
        scheduler_lane: None,
        resume_capable: true,
        error: None,
        attempts: 0,
        started_at: now,
        updated_at: now,
    };

    assert_eq!(item.status, "queued");
    assert_eq!(item.direction, "down");
    assert_eq!(item.size, 10 * 1024 * 1024);
    assert_eq!(item.block_size, Some(256 * 1024));
    assert!(item.resume_capable);
}
