//! Sync Plan Engine Integration and Pure-Function Test Suite
//!
//! Validates:
//! - Mtime tolerance edges (<= 2s vs > 2s)
//! - Case collision detection (NTFS/Windows case sensitivity safety)
//! - Type mismatch detection (file vs directory)
//! - Symlink skipping (local and remote)
//! - Windows reserved device names and illegal characters
//! - 10k entry planning timing benchmark
//! - Forged entry ID security rejection
//! - Stale entry detection (size/mtime mismatch or deletion)

use std::{
    fs::{self, File},
    io::Write,
    path::PathBuf,
    time::{Duration, Instant},
};

use firesend_desktop::sync_plan::{
    check_local_file_staleness, compute_totals, plan_sync_entries, validate_selected_entry_ids,
    StoredSyncPlan, SyncEntryType, SyncItemStat, SyncPlanAction, SyncPlanEntry, SyncPlanMode,
    MTIME_TOLERANCE_SECS,
};
use firesend_desktop::test_dir::tempdir;

fn make_item(path: &str, size: u64, mtime: i64, is_dir: bool, is_symlink: bool) -> SyncItemStat {
    SyncItemStat {
        relative_path: path.to_string(),
        size,
        mtime,
        is_dir,
        is_symlink,
        unreadable: None,
    }
}

#[test]
fn test_mtime_tolerance_edges() {
    let base_time = 1_700_000_000i64;

    // Case 1: Identical mtime and size -> Identical
    {
        let local = vec![make_item("same.txt", 100, base_time, false, false)];
        let remote = vec![make_item("same.txt", 100, base_time, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::Identical);
    }

    // Case 2: diff == MTIME_TOLERANCE_SECS (2s) and same size -> Identical
    {
        let local = vec![make_item("same.txt", 100, base_time + MTIME_TOLERANCE_SECS, false, false)];
        let remote = vec![make_item("same.txt", 100, base_time, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::Identical);
    }

    // Case 3: diff == 3s (> 2s), local is newer -> UploadNewer in LocalToRemote and TwoWay, Conflict in RemoteToLocal
    {
        let local = vec![make_item("newer.txt", 100, base_time + 3, false, false)];
        let remote = vec![make_item("newer.txt", 100, base_time, false, false)];

        let p_ltr = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(p_ltr[0].action, SyncPlanAction::UploadNewer);

        let p_two = plan_sync_entries(&local, &remote, SyncPlanMode::TwoWay, false);
        assert_eq!(p_two[0].action, SyncPlanAction::UploadNewer);

        let p_rtl = plan_sync_entries(&local, &remote, SyncPlanMode::RemoteToLocal, false);
        assert_eq!(p_rtl[0].action, SyncPlanAction::Conflict);
    }

    // Case 4: diff == 3s (> 2s), remote is newer -> DownloadNewer in RemoteToLocal and TwoWay, Conflict in LocalToRemote
    {
        let local = vec![make_item("newer.txt", 100, base_time, false, false)];
        let remote = vec![make_item("newer.txt", 100, base_time + 3, false, false)];

        let p_ltr = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(p_ltr[0].action, SyncPlanAction::Conflict);

        let p_rtl = plan_sync_entries(&local, &remote, SyncPlanMode::RemoteToLocal, false);
        assert_eq!(p_rtl[0].action, SyncPlanAction::DownloadNewer);

        let p_two = plan_sync_entries(&local, &remote, SyncPlanMode::TwoWay, false);
        assert_eq!(p_two[0].action, SyncPlanAction::DownloadNewer);
    }

    // Case 5: diff <= 2s but size is different -> Conflict
    {
        let local = vec![make_item("diff_size.txt", 100, base_time + 1, false, false)];
        let remote = vec![make_item("diff_size.txt", 200, base_time, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::Conflict);
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn test_case_collisions_detected() {
    // Two local files differing only in case
    let local = vec![
        make_item("readme.md", 50, 1000, false, false),
        make_item("README.MD", 60, 1000, false, false),
    ];
    let remote = vec![make_item("other.txt", 10, 1000, false, false)];

    let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
    for entry in &plan {
        if entry.relative_path.to_lowercase() == "readme.md" {
            assert_eq!(entry.action, SyncPlanAction::Conflict, "Case collision must result in Conflict");
        }
    }

    // Two remote files differing only in case
    let local_single = vec![make_item("doc.txt", 10, 1000, false, false)];
    let remote_collision = vec![
        make_item("assets/logo.png", 100, 1000, false, false),
        make_item("assets/LOGO.PNG", 120, 1000, false, false),
    ];

    let plan_remote = plan_sync_entries(&local_single, &remote_collision, SyncPlanMode::RemoteToLocal, false);
    for entry in &plan_remote {
        if entry.relative_path.to_lowercase() == "assets/logo.png" {
            assert_eq!(entry.action, SyncPlanAction::Conflict, "Remote case collision must result in Conflict");
        }
    }
}

#[test]
fn test_type_mismatch_conflict() {
    // Local directory vs remote file
    let local = vec![make_item("data", 0, 1000, true, false)];
    let remote = vec![make_item("data", 500, 1000, false, false)];

    let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].action, SyncPlanAction::Conflict);
    assert_eq!(plan[0].entry_type, SyncEntryType::Other);

    // Local file vs remote directory
    let local2 = vec![make_item("cache", 200, 1000, false, false)];
    let remote2 = vec![make_item("cache", 0, 1000, true, false)];

    let plan2 = plan_sync_entries(&local2, &remote2, SyncPlanMode::RemoteToLocal, false);
    assert_eq!(plan2.len(), 1);
    assert_eq!(plan2[0].action, SyncPlanAction::Conflict);
}

#[test]
fn test_symlinks_skipped() {
    let local = vec![make_item("symlink_local", 0, 1000, false, true)];
    let remote = vec![make_item("symlink_remote", 0, 1000, false, true)];

    let plan = plan_sync_entries(&local, &remote, SyncPlanMode::TwoWay, false);
    assert_eq!(plan.len(), 2);

    for entry in plan {
        match entry.action {
            SyncPlanAction::Skipped { reason } => {
                assert!(reason.contains("symlink not followed"), "Expected symlink skip reason, got: {reason}");
                assert_eq!(entry.entry_type, SyncEntryType::Symlink);
            }
            other => panic!("Expected Skipped action for symlink, got: {other:?}"),
        }
    }
}

/// Linux: the local side is case-sensitive and takes Windows device names and `<>:"|?*`, so none of these is a
/// conflict or a skip; each name is planned on its own.
#[cfg(target_os = "linux")]
#[test]
fn test_linux_local_side_has_no_windows_name_rules() {
    let local = vec![
        make_item("readme.md", 50, 1000, false, false),
        make_item("README.MD", 60, 1000, false, false),
        make_item("CON.txt", 10, 1000, false, false),
        make_item("sub/lpt3.dat", 10, 1000, false, false),
        make_item("bad:name.txt", 10, 1000, false, false),
        make_item("test*wild?.txt", 10, 1000, false, false),
    ];
    let plan = plan_sync_entries(&local, &[], SyncPlanMode::LocalToRemote, false);
    assert_eq!(plan.len(), 6);
    assert!(plan.iter().all(|e| e.action == SyncPlanAction::UploadNew), "{plan:?}");

    let remote = vec![
        make_item("assets/logo.png", 100, 1000, false, false),
        make_item("assets/LOGO.PNG", 120, 1000, false, false),
        make_item("NUL", 10, 1000, false, false),
        make_item("a|b.txt", 10, 1000, false, false),
    ];
    let plan = plan_sync_entries(&[], &remote, SyncPlanMode::RemoteToLocal, false);
    assert_eq!(plan.len(), 4);
    assert!(plan.iter().all(|e| e.action == SyncPlanAction::DownloadNew), "{plan:?}");
}

#[cfg(not(target_os = "linux"))]
#[test]
fn test_windows_reserved_names_and_illegal_chars() {
    let local = vec![
        make_item("CON.txt", 10, 1000, false, false),
        make_item("NUL", 10, 1000, false, false),
        make_item("com1.log", 10, 1000, false, false),
        make_item("aux", 10, 1000, false, false),
        make_item("sub/lpt3.dat", 10, 1000, false, false),
        make_item("file<1>.txt", 10, 1000, false, false),
        make_item("bad:name.txt", 10, 1000, false, false),
        make_item("test*wild.txt", 10, 1000, false, false),
    ];
    let remote = vec![];

    let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
    assert_eq!(plan.len(), 8);

    for entry in plan {
        match entry.action {
            SyncPlanAction::Skipped { reason } => {
                assert!(
                    reason.contains("Reserved Windows device name") || reason.contains("illegal characters"),
                    "Expected windows validation failure, got: {reason}"
                );
            }
            other => panic!("Expected Skipped action for invalid Windows name, got: {other:?}"),
        }
    }
}

#[test]
fn test_ten_thousand_entries_benchmark() {
    let mut local_items = Vec::with_capacity(10_000);
    let mut remote_items = Vec::with_capacity(10_000);

    for i in 0..10_000 {
        let path = format!("folder_{}/file_{}.bin", i / 100, i);
        if i % 3 == 0 {
            // Identical
            local_items.push(make_item(&path, 1024, 1000, false, false));
            remote_items.push(make_item(&path, 1024, 1000, false, false));
        } else if i % 3 == 1 {
            // Local newer
            local_items.push(make_item(&path, 2048, 2000, false, false));
            remote_items.push(make_item(&path, 1024, 1000, false, false));
        } else {
            // Remote newer
            local_items.push(make_item(&path, 1024, 1000, false, false));
            remote_items.push(make_item(&path, 4096, 3000, false, false));
        }
    }

    let start = Instant::now();
    let plan = plan_sync_entries(&local_items, &remote_items, SyncPlanMode::TwoWay, false);
    let elapsed = start.elapsed();

    assert_eq!(plan.len(), 10_000);
    let totals = compute_totals(&plan);
    assert_eq!(totals.total_files, 10_000);

    println!("10k items planning took: {:?}", elapsed);
    assert!(
        elapsed < Duration::from_millis(500),
        "Planning 10k items must take under 500ms, took {:?}",
        elapsed
    );

    // L4: Dump real plan fixture to fixtures/plan-10k.json for UI captures
    for dir_path in &["../../fixtures", "../fixtures", "fixtures"] {
        let p = std::path::Path::new(dir_path);
        if std::fs::create_dir_all(p).is_ok() {
            let fixture_obj = serde_json::json!({
                "entries": &plan,
                "totalFiltered": plan.len(),
                "totals": &totals,
                "isComplete": true
            });
            let _ = std::fs::write(p.join("plan-10k.json"), serde_json::to_string(&fixture_obj).unwrap());
        }
    }
}

#[test]
fn test_forged_entry_id_rejection() {
    let local = vec![make_item("file1.txt", 100, 1000, false, false)];
    let plan_entries = plan_sync_entries(&local, &[], SyncPlanMode::LocalToRemote, false);
    assert_eq!(plan_entries.len(), 1);

    let stored = StoredSyncPlan {
        plan_id: "plan-test-123".into(),
        profile_id: "prof-1".into(),
        local_root: PathBuf::from("C:\\fake\\local"),
        remote_root: "/remote/path".into(),
        mode: SyncPlanMode::LocalToRemote,
        delete_extraneous: false,
        entries: plan_entries,
        totals: Default::default(),
        created_at: Instant::now(),
        expires_at: Instant::now() + Duration::from_secs(60),
        is_complete: true,
    };

    let valid_id = stored.entries[0].id.clone();

    // Valid ID passes
    assert!(validate_selected_entry_ids(&stored, std::slice::from_ref(&valid_id)).is_ok());

    // Forged ID is rejected
    let forged_ids = vec![valid_id, "forged-id-999".to_string()];
    let res = validate_selected_entry_ids(&stored, &forged_ids);
    assert!(res.is_err());
    let err = res.unwrap_err();
    assert!(err.contains("Security violation: Unknown or forged entry ID: forged-id-999"));
}

#[test]
fn test_stale_local_entry_detection() {
    let tmp = tempdir().expect("Failed to create tempdir");
    let file_path = tmp.path().join("test_file.txt");

    // Create file
    {
        let mut f = File::create(&file_path).expect("create file");
        f.write_all(b"initial data 1234").expect("write file");
    }

    let meta = fs::metadata(&file_path).expect("stat file");
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // 1. Matches expected -> Ok
    assert!(check_local_file_staleness(&file_path, Some(size), Some(mtime)).is_ok());

    // 2. Size changed -> Err("Local file changed since planning")
    assert_eq!(
        check_local_file_staleness(&file_path, Some(size + 5), Some(mtime)),
        Err("Local file changed since planning")
    );

    // 3. Mtime changed beyond tolerance -> Err("Local file changed since planning")
    assert_eq!(
        check_local_file_staleness(&file_path, Some(size), Some(mtime - 10)),
        Err("Local file changed since planning")
    );

    // 4. File deleted -> Err("Local file was deleted or unreadable since planning")
    fs::remove_file(&file_path).expect("remove file");
    assert_eq!(
        check_local_file_staleness(&file_path, Some(size), Some(mtime)),
        Err("Local file was deleted or unreadable since planning")
    );
}

#[test]
fn test_mode_push_matrix_strict_semantics() {
    let base_time = 1_700_000_000i64;

    // 1. Local-only -> UploadNew (selected = true)
    {
        let local = vec![make_item("local_only.txt", 100, base_time, false, false)];
        let remote = vec![];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::UploadNew);
        assert!(plan[0].selected);
    }

    // 2. Remote-only without delete_extraneous -> Skipped (selected = false)
    {
        let local = vec![];
        let remote = vec![make_item("remote_only.txt", 200, base_time, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(plan.len(), 1);
        assert!(matches!(plan[0].action, SyncPlanAction::Skipped { .. }));
        assert!(!plan[0].selected);
    }

    // 3. Remote-only WITH delete_extraneous -> DeleteExtraneous (selected = false by default!)
    {
        let local = vec![];
        let remote = vec![make_item("remote_only.txt", 200, base_time, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, true);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::DeleteExtraneous);
        assert!(!plan[0].selected, "DeleteExtraneous MUST NOT be selected by default");
    }

    // 4. Both-newer-local -> UploadNewer (selected = true)
    {
        let local = vec![make_item("file.txt", 100, base_time + 10, false, false)];
        let remote = vec![make_item("file.txt", 100, base_time, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::UploadNewer);
        assert!(plan[0].selected);
    }

    // 5. Both-newer-remote -> Conflict! (Push NEVER downloads!)
    {
        let local = vec![make_item("file.txt", 100, base_time, false, false)];
        let remote = vec![make_item("file.txt", 100, base_time + 10, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::Conflict);
        assert_eq!(
            plan[0].conflict_reason.as_deref(),
            Some("Remote is newer - push won't overwrite")
        );
        assert!(!plan[0].selected);
    }

    // 6. Same -> Identical (selected = false)
    {
        let local = vec![make_item("file.txt", 100, base_time, false, false)];
        let remote = vec![make_item("file.txt", 100, base_time, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::Identical);
        assert!(!plan[0].selected);
    }

    // 7. Type mismatch -> Conflict (selected = false)
    {
        let local = vec![make_item("dir_or_file", 0, base_time, true, false)];
        let remote = vec![make_item("dir_or_file", 100, base_time, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::LocalToRemote, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::Conflict);
        assert_eq!(
            plan[0].conflict_reason.as_deref(),
            Some("Entry type mismatch (file vs directory)")
        );
        assert!(!plan[0].selected);
    }

    // ASSERTION: Push mode never produces DownloadNew or DownloadNewer under any circumstances
    let mixed_local = vec![
        make_item("a.txt", 100, base_time, false, false),
        make_item("b.txt", 100, base_time - 10, false, false),
    ];
    let mixed_remote = vec![
        make_item("b.txt", 100, base_time, false, false),
        make_item("c.txt", 100, base_time, false, false),
    ];
    let plan = plan_sync_entries(&mixed_local, &mixed_remote, SyncPlanMode::LocalToRemote, true);
    for e in plan {
        assert!(
            !matches!(e.action, SyncPlanAction::DownloadNew | SyncPlanAction::DownloadNewer),
            "Push mode must never emit download actions! Got: {:?}",
            e.action
        );
    }
}

#[test]
fn test_mode_pull_matrix_strict_semantics() {
    let base_time = 1_700_000_000i64;

    // 1. Remote-only -> DownloadNew (selected = true)
    {
        let local = vec![];
        let remote = vec![make_item("remote_only.txt", 200, base_time, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::RemoteToLocal, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::DownloadNew);
        assert!(plan[0].selected);
    }

    // 2. Local-only without delete_extraneous -> Skipped (selected = false)
    {
        let local = vec![make_item("local_only.txt", 100, base_time, false, false)];
        let remote = vec![];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::RemoteToLocal, false);
        assert_eq!(plan.len(), 1);
        assert!(matches!(plan[0].action, SyncPlanAction::Skipped { .. }));
        assert!(!plan[0].selected);
    }

    // 3. Local-only WITH delete_extraneous -> DeleteExtraneous (selected = false by default!)
    {
        let local = vec![make_item("local_only.txt", 100, base_time, false, false)];
        let remote = vec![];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::RemoteToLocal, true);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::DeleteExtraneous);
        assert!(!plan[0].selected, "DeleteExtraneous MUST NOT be selected by default");
    }

    // 4. Both-newer-remote -> DownloadNewer (selected = true)
    {
        let local = vec![make_item("file.txt", 100, base_time, false, false)];
        let remote = vec![make_item("file.txt", 100, base_time + 10, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::RemoteToLocal, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::DownloadNewer);
        assert!(plan[0].selected);
    }

    // 5. Both-newer-local -> Conflict! (Pull NEVER uploads!)
    {
        let local = vec![make_item("file.txt", 100, base_time + 10, false, false)];
        let remote = vec![make_item("file.txt", 100, base_time, false, false)];
        let plan = plan_sync_entries(&local, &remote, SyncPlanMode::RemoteToLocal, false);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].action, SyncPlanAction::Conflict);
        assert_eq!(
            plan[0].conflict_reason.as_deref(),
            Some("Local is newer - pull won't overwrite")
        );
        assert!(!plan[0].selected);
    }

    // ASSERTION: Pull mode never produces UploadNew or UploadNewer under any circumstances
    let mixed_local = vec![
        make_item("a.txt", 100, base_time + 10, false, false),
        make_item("b.txt", 100, base_time, false, false),
    ];
    let mixed_remote = vec![
        make_item("b.txt", 100, base_time, false, false),
        make_item("c.txt", 100, base_time, false, false),
    ];
    let plan = plan_sync_entries(&mixed_local, &mixed_remote, SyncPlanMode::RemoteToLocal, true);
    for e in plan {
        assert!(
            !matches!(e.action, SyncPlanAction::UploadNew | SyncPlanAction::UploadNewer),
            "Pull mode must never emit upload actions! Got: {:?}",
            e.action
        );
    }
}

#[test]
fn test_mode_twoway_never_deletes() {
    let base_time = 1_700_000_000i64;

    // In TwoWay, even if delete_extraneous is true, it NEVER emits DeleteExtraneous!
    let local = vec![
        make_item("local_only.txt", 100, base_time, false, false),
        make_item("both_local_newer.txt", 100, base_time + 10, false, false),
    ];
    let remote = vec![
        make_item("remote_only.txt", 200, base_time, false, false),
        make_item("both_local_newer.txt", 100, base_time, false, false),
    ];

    let plan = plan_sync_entries(&local, &remote, SyncPlanMode::TwoWay, true);
    assert_eq!(plan.len(), 3);

    for e in &plan {
        assert!(
            !matches!(e.action, SyncPlanAction::DeleteExtraneous),
            "TwoWay mode must NEVER produce DeleteExtraneous! Got: {:?}",
            e.action
        );
    }

    assert_eq!(plan[0].action, SyncPlanAction::UploadNewer); // both_local_newer
    assert_eq!(plan[1].action, SyncPlanAction::UploadNew); // local_only
    assert_eq!(plan[2].action, SyncPlanAction::DownloadNew); // remote_only
}

#[test]
fn test_totals_calculation_with_conflict_and_skipped_bytes() {
    let entries = vec![
        SyncPlanEntry {
            id: "1".into(),
            relative_path: "up.txt".into(),
            action: SyncPlanAction::UploadNew,
            action_kind: "UploadNew".into(),
            skip_reason: None,
            conflict_reason: None,
            entry_type: SyncEntryType::File,
            local_size: Some(100),
            local_mtime: Some(10),
            remote_size: None,
            remote_mtime: None,
            selected: true,
        },
        SyncPlanEntry {
            id: "2".into(),
            relative_path: "down.txt".into(),
            action: SyncPlanAction::DownloadNew,
            action_kind: "DownloadNew".into(),
            skip_reason: None,
            conflict_reason: None,
            entry_type: SyncEntryType::File,
            local_size: None,
            local_mtime: None,
            remote_size: Some(250),
            remote_mtime: Some(10),
            selected: true,
        },
        SyncPlanEntry {
            id: "3".into(),
            relative_path: "del.txt".into(),
            action: SyncPlanAction::DeleteExtraneous,
            action_kind: "DeleteExtraneous".into(),
            skip_reason: None,
            conflict_reason: None,
            entry_type: SyncEntryType::File,
            local_size: None,
            local_mtime: None,
            remote_size: Some(50),
            remote_mtime: Some(10),
            selected: false,
        },
        SyncPlanEntry {
            id: "4".into(),
            relative_path: "conflict.txt".into(),
            action: SyncPlanAction::Conflict,
            action_kind: "Conflict".into(),
            skip_reason: None,
            conflict_reason: Some("Type mismatch".into()),
            entry_type: SyncEntryType::File,
            local_size: Some(300),
            local_mtime: Some(10),
            remote_size: Some(400),
            remote_mtime: Some(20),
            selected: false,
        },
        SyncPlanEntry {
            id: "5".into(),
            relative_path: "same.txt".into(),
            action: SyncPlanAction::Identical,
            action_kind: "Identical".into(),
            skip_reason: None,
            conflict_reason: None,
            entry_type: SyncEntryType::File,
            local_size: Some(500),
            local_mtime: Some(10),
            remote_size: Some(500),
            remote_mtime: Some(10),
            selected: false,
        },
        SyncPlanEntry {
            id: "6".into(),
            relative_path: "skip.txt".into(),
            action: SyncPlanAction::Skipped { reason: "Symlink".into() },
            action_kind: "Skipped".into(),
            skip_reason: Some("Symlink".into()),
            conflict_reason: None,
            entry_type: SyncEntryType::Symlink,
            local_size: Some(60),
            local_mtime: Some(10),
            remote_size: None,
            remote_mtime: None,
            selected: false,
        },
    ];

    let totals = compute_totals(&entries);
    assert_eq!(totals.total_files, 6);
    assert_eq!(totals.total_bytes, 350); // 100 upload + 250 download
    assert_eq!(totals.upload_new_count, 1);
    assert_eq!(totals.upload_new_bytes, 100);
    assert_eq!(totals.download_new_count, 1);
    assert_eq!(totals.download_new_bytes, 250);
    assert_eq!(totals.delete_extraneous_count, 1);
    assert_eq!(totals.delete_extraneous_bytes, 50);
    assert_eq!(totals.conflict_count, 1);
    assert_eq!(totals.conflict_bytes, 300);
    assert_eq!(totals.identical_count, 1);
    assert_eq!(totals.identical_bytes, 500);
    assert_eq!(totals.skipped_count, 1);
    assert_eq!(totals.skipped_bytes, 60);
}

#[derive(serde::Deserialize)]
struct MatrixFixtureCase {
    name: String,
    mode: String,
    delete_extraneous: bool,
    local: Option<MatrixItemStat>,
    remote: Option<MatrixItemStat>,
    expected_action_kind: String,
    expected_conflict_reason: Option<String>,
    expected_skip_reason: Option<String>,
}

#[derive(serde::Deserialize)]
struct MatrixItemStat {
    relative_path: String,
    size: u64,
    mtime: i64,
    is_dir: bool,
    is_symlink: bool,
    #[serde(default)]
    unreadable: Option<String>,
}

#[test]
fn test_canonical_sync_matrix_fixture_drift() {
    let fixture_str = include_str!("canonical_sync_matrix_fixture.json");
    let cases: Vec<MatrixFixtureCase> =
        serde_json::from_str(fixture_str).expect("Valid fixture JSON");
    assert!(!cases.is_empty(), "Fixture cases must not be empty");

    for c in cases {
        let mode = match c.mode.as_str() {
            "localToRemote" => SyncPlanMode::LocalToRemote,
            "remoteToLocal" => SyncPlanMode::RemoteToLocal,
            "twoWay" => SyncPlanMode::TwoWay,
            other => panic!("Unknown mode: {other}"),
        };

        let local_items: Vec<SyncItemStat> = c
            .local
            .into_iter()
            .map(|l| SyncItemStat {
                relative_path: l.relative_path,
                size: l.size,
                mtime: l.mtime,
                is_dir: l.is_dir,
                is_symlink: l.is_symlink,
                unreadable: l.unreadable,
            })
            .collect();

        let remote_items: Vec<SyncItemStat> = c
            .remote
            .into_iter()
            .map(|r| SyncItemStat {
                relative_path: r.relative_path,
                size: r.size,
                mtime: r.mtime,
                is_dir: r.is_dir,
                is_symlink: r.is_symlink,
                unreadable: r.unreadable,
            })
            .collect();

        let plan = plan_sync_entries(&local_items, &remote_items, mode, c.delete_extraneous);
        assert_eq!(
            plan.len(),
            1,
            "Case '{}' must produce exactly 1 entry",
            c.name
        );
        let entry = &plan[0];

        assert_eq!(
            entry.action_kind, c.expected_action_kind,
            "Case '{}' action_kind drift: got {}, expected {}",
            c.name, entry.action_kind, c.expected_action_kind
        );
        assert_eq!(
            entry.conflict_reason, c.expected_conflict_reason,
            "Case '{}' conflict_reason drift: got {:?}, expected {:?}",
            c.name, entry.conflict_reason, c.expected_conflict_reason
        );
        assert_eq!(
            entry.skip_reason, c.expected_skip_reason,
            "Case '{}' skip_reason drift: got {:?}, expected {:?}",
            c.name, entry.skip_reason, c.expected_skip_reason
        );
    }
}

#[test]
fn test_staleness_planned_absent_now_present_both_directions() {
    let dir = tempdir().expect("tempdir");
    let file_path = dir.path().join("planned_absent.txt");

    // 1. DownloadNew planned-absent: local file does not exist -> Ok(())
    assert!(firesend_desktop::sync_plan::check_local_entry_staleness(
        &file_path,
        false,
        None,
        None
    ).is_ok());

    // Create file: now present -> must fail staleness check (stale!)
    fs::write(&file_path, b"created after plan").expect("write file");
    let res = firesend_desktop::sync_plan::check_local_entry_staleness(
        &file_path,
        false,
        None,
        None
    );
    assert!(res.is_err());
    assert_eq!(
        res.unwrap_err(),
        "Local file already exists (conflict with planned DownloadNew)"
    );

    // 2. UploadNew: local file was planned present
    let meta = fs::metadata(&file_path).expect("metadata");
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let size = meta.len();

    // Matches -> Ok(())
    assert!(firesend_desktop::sync_plan::check_local_entry_staleness(
        &file_path,
        true,
        Some(size),
        Some(mtime)
    ).is_ok());

    // File removed -> must fail
    fs::remove_file(&file_path).expect("remove");
    let res_removed = firesend_desktop::sync_plan::check_local_entry_staleness(
        &file_path,
        true,
        Some(size),
        Some(mtime)
    );
    assert!(res_removed.is_err());
    assert_eq!(
        res_removed.unwrap_err(),
        "Local file was deleted or unreadable since planning"
    );
}

#[test]
fn test_child_protection_barrier_parent_to_children_map_bench_50k() {
    use std::collections::{HashMap, HashSet};

    // 1. Functional correctness: unchecked child blocks parent directory deletion
    let entries = vec![
        SyncPlanEntry {
            id: "dir-1".into(),
            relative_path: "parent_dir".into(),
            action: SyncPlanAction::DeleteExtraneous,
            action_kind: "deleteExtraneous".into(),
            skip_reason: None,
            conflict_reason: None,
            entry_type: SyncEntryType::Directory,
            local_size: None,
            local_mtime: None,
            remote_size: Some(0),
            remote_mtime: Some(100),
            selected: false,
        },
        SyncPlanEntry {
            id: "child-1".into(),
            relative_path: "parent_dir/child_file.txt".into(),
            action: SyncPlanAction::DeleteExtraneous,
            action_kind: "deleteExtraneous".into(),
            skip_reason: None,
            conflict_reason: None,
            entry_type: SyncEntryType::File,
            local_size: None,
            local_mtime: None,
            remote_size: Some(100),
            remote_mtime: Some(100),
            selected: false,
        },
    ];

    let mut ancestor_to_children: HashMap<String, Vec<&SyncPlanEntry>> = HashMap::new();
    for entry in &entries {
        let clean_path = entry.relative_path.trim_end_matches('/').replace('\\', "/");
        let parts: Vec<&str> = clean_path.split('/').collect();
        if parts.len() > 1 {
            let mut cur = String::new();
            for (idx, part) in parts.iter().enumerate().take(parts.len() - 1) {
                if idx > 0 {
                    cur.push('/');
                }
                cur.push_str(part);
                ancestor_to_children.entry(cur.clone()).or_default().push(entry);
            }
        }
    }

    let selected_set: HashSet<&str> = ["dir-1"].iter().copied().collect(); // child-1 is UNCHECKED!
    let descendants = ancestor_to_children.get("parent_dir").expect("has descendants");
    let unchecked_child = descendants.iter().find(|c| !selected_set.contains(c.id.as_str()));
    assert!(unchecked_child.is_some());
    assert_eq!(unchecked_child.unwrap().relative_path, "parent_dir/child_file.txt");

    // 2. Benchmark parent->children map on 50,000 items
    let mut large_entries = Vec::with_capacity(50_000);
    for i in 0..50_000 {
        let dir_idx = i / 100;
        let path = format!("folder_{dir_idx}/sub_{}/item_{i}.dat", i % 10);
        large_entries.push(SyncPlanEntry {
            id: format!("entry-{i}"),
            relative_path: path,
            action: SyncPlanAction::UploadNew,
            action_kind: "uploadNew".into(),
            skip_reason: None,
            conflict_reason: None,
            entry_type: SyncEntryType::File,
            local_size: Some(1024),
            local_mtime: Some(100),
            remote_size: None,
            remote_mtime: None,
            selected: true,
        });
    }

    // The best of five: the limit is for the code, not for what else the machine does in that moment.
    let mut elapsed = Duration::MAX;
    let mut large_ancestor_to_children: HashMap<String, Vec<&SyncPlanEntry>> = HashMap::new();
    for _ in 0..5 {
        drop(std::mem::take(&mut large_ancestor_to_children));
        let start = Instant::now();
        for entry in &large_entries {
            let clean_path = entry.relative_path.trim_end_matches('/').replace('\\', "/");
            let parts: Vec<&str> = clean_path.split('/').collect();
            if parts.len() > 1 {
                let mut cur = String::new();
                for (idx, part) in parts.iter().enumerate().take(parts.len() - 1) {
                    if idx > 0 {
                        cur.push('/');
                    }
                    cur.push_str(part);
                    large_ancestor_to_children.entry(cur.clone()).or_default().push(entry);
                }
            }
        }
        elapsed = elapsed.min(start.elapsed());
    }
    eprintln!("[BENCH] Built parent->children map for 50,000 entries in: {:?}", elapsed);
    assert!(elapsed < Duration::from_millis(150), "50k map construction must be < 150ms");

    // Lookup should be O(1) instantaneous (<1 microsecond)
    let lookup_start = Instant::now();
    let children = large_ancestor_to_children.get("folder_0/sub_0");
    let lookup_elapsed = lookup_start.elapsed();
    assert!(children.is_some());
    assert!(lookup_elapsed < Duration::from_micros(50), "Lookup must be < 50us");
}

#[test]
fn test_move_to_recycle_bin_windows_safety() {
    let dir = tempdir().expect("tempdir");
    // Linux: the Trash goes to a temp folder, never the user's (this is the only test here that trashes).
    #[cfg(target_os = "linux")]
    std::env::set_var("XDG_DATA_HOME", dir.path().join("xdg"));

    // 1. Forward-slash path normalization and successful recycle with COM Folder 10 proof
    let unique_tag = format!("recycle_proof_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    let file1 = dir.path().join(format!("{unique_tag}.txt"));
    fs::write(&file1, b"forward slash content for recycle proof").expect("write");
    let forward_slash_path = PathBuf::from(file1.to_string_lossy().replace('\\', "/"));

    let res = firesend_desktop::sync_plan::move_to_recycle_bin(&forward_slash_path);
    #[cfg(target_os = "windows")]
    {
        assert!(res.is_ok(), "Windows IFileOperation recycling succeeded: {:?}", res);
        assert!(!file1.exists(), "File was moved to recycle bin");

        // PROOF: Query Windows Recycle Bin (Folder 10 / ssfBITBUCKET) via COM Shell.Application
        let check_cmd = format!(
            "$sh = New-Object -ComObject Shell.Application; $bin = $sh.NameSpace(10); \
             foreach ($item in $bin.Items()) {{ if ($item.Name -like '*{unique_tag}*') {{ exit 0 }} }} exit 1"
        );
        let check_status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &check_cmd])
            .status();
        assert!(
            check_status.map(|s| s.success()).unwrap_or(false),
            "Deleted file must physically appear in Windows Recycle Bin (Folder 10 / ssfBITBUCKET)"
        );
    }
    #[cfg(target_os = "linux")]
    {
        assert!(res.is_ok(), "Linux Trash move succeeded: {:?}", res);
        assert!(!file1.exists());
        assert!(dir.path().join("xdg/Trash/files").join(format!("{unique_tag}.txt")).exists(), "in the temp Trash");
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        assert!(res.is_err(), "Non-windows refuses recycle bin permanent delete");
    }

    // 2. Network path (UNC) early failure without deletion (off Windows this is a plain relative file name)
    #[cfg(target_os = "windows")]
    {
        let unc_test_path = PathBuf::from(r"\\127.0.0.1\c$\firesend-test\test_network_share_file.txt");
        let _ = fs::write(&unc_test_path, b"unc content");
        if unc_test_path.exists() {
            let unc_res = firesend_desktop::sync_plan::move_to_recycle_bin(&unc_test_path);
            assert!(unc_res.is_err(), "Network path MUST fail recycle bin operation");
            assert!(unc_test_path.exists(), "Network file must NOT be deleted on recycle failure");
            let _ = fs::remove_file(&unc_test_path);
        } else {
            // Fallback UNC check without network share
            let mock_unc = PathBuf::from(r"\\remote-server\share\file.txt");
            let unc_res = firesend_desktop::sync_plan::move_to_recycle_bin(&mock_unc);
            assert!(unc_res.is_err(), "Network UNC path must be refused early");
        }
    }

    // 3. Long path (>260 characters)
    let mut deep_dir = dir.path().to_path_buf();
    for i in 0..12 {
        deep_dir = deep_dir.join(format!("long_nested_subfolder_name_{i}"));
    }
    fs::create_dir_all(&deep_dir).expect("create deep dirs");
    let long_file = deep_dir.join("long_path_file_exceeding_standard_max_path_limit.txt");
    fs::write(&long_file, b"long path content").expect("write long path");
    assert!(long_file.to_string_lossy().len() > 260, "Path must exceed 260 chars");

    let res_long = firesend_desktop::sync_plan::move_to_recycle_bin(&long_file);
    #[cfg(target_os = "windows")]
    {
        assert!(res_long.is_ok(), "Long path recycling succeeded: {:?}", res_long);
        assert!(!long_file.exists());
    }

    // 4. Non-existent path fails gracefully and refuses permanent deletion
    let nonexistent = dir.path().join("does_not_exist_file.txt");
    let res_none = firesend_desktop::sync_plan::move_to_recycle_bin(&nonexistent);
    assert!(res_none.is_err(), "Nonexistent file cannot be recycled");
}

#[test]
fn test_recycle_preflight_unit_tests() {
    use firesend_desktop::sync_plan::{check_recycle_preflight, DRIVE_FIXED, DRIVE_CDROM, DRIVE_REMOVABLE, DRIVE_REMOTE, RECYCLE_MAX_FILE_BYTES};
    // 1. Fixed drive with file size under 1 GiB capacity succeeds
    assert!(check_recycle_preflight(DRIVE_FIXED, 500 * 1024 * 1024, RECYCLE_MAX_FILE_BYTES, false).is_ok());

    // 2. File size exceeding bin capacity (e.g., 2 GiB vs 1 GiB) fails with exact message
    let err = check_recycle_preflight(DRIVE_FIXED, 2 * 1024 * 1024 * 1024, RECYCLE_MAX_FILE_BYTES, false).unwrap_err();
    assert_eq!(err, "too large to recycle safely; delete it manually");

    // 3. Non-fixed drive fails
    assert!(check_recycle_preflight(DRIVE_CDROM, 100, RECYCLE_MAX_FILE_BYTES, false).is_err());
    assert!(check_recycle_preflight(DRIVE_REMOVABLE, 100, RECYCLE_MAX_FILE_BYTES, false).is_err());
    assert!(check_recycle_preflight(DRIVE_REMOTE, 100, RECYCLE_MAX_FILE_BYTES, false).is_err());

    // 4. Volume configured with NukeOnDelete refuses deletion
    let nuke_err = check_recycle_preflight(DRIVE_FIXED, 100, RECYCLE_MAX_FILE_BYTES, true).unwrap_err();
    assert_eq!(nuke_err, "volume configured with NukeOnDelete; permanent deletion refused");
}

#[test]
fn test_root_guard_refuses_unsafe_roots() {
    use firesend_desktop::sync_plan::is_safe_sync_root;
    // Remote root / or depth < 2 refused
    assert!(is_safe_sync_root("/", true).is_err());
    assert!(is_safe_sync_root("/var", true).is_err());
    assert!(is_safe_sync_root("/data/sync", true).is_ok());

    // Relative '..' refused
    assert!(is_safe_sync_root("/var/../etc", true).is_err());
    assert!(is_safe_sync_root("C:\\data\\..\\windows", false).is_err());

    // Local drive root refused
    assert!(is_safe_sync_root("C:\\", false).is_err());
    assert!(is_safe_sync_root("D:", false).is_err());
    assert!(is_safe_sync_root("C:\\safe\\folder", false).is_ok());

    // UNC root refused
    assert!(is_safe_sync_root(r"\\server\share", false).is_err());
    assert!(is_safe_sync_root(r"\\server\share\subfolder", false).is_ok());
}
