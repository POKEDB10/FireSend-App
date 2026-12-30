use super::stall_watchdog::tests::live::{live, pinned, Live};
use crate::{archive, local_fs, mcp, models::*, ssh, viewer};
use serde_json::json;
use std::{fs, io::Write, sync::Arc, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn connect(l: &Live) {
    let input = serde_json::from_value(json!({
        "profile": {"id": l.profile_id, "name": l.profile_id, "host": "127.0.0.1", "port": l.server_port(),
                    "username": "user", "authKind": "password", "defaultRemotePath": "/", "protocol": "sftp"},
        "secret": {"password": "pass"}, "fingerprint": null
    }))
    .unwrap();
    let opened = ssh::connection_open(&l.state, input);
    assert!(opened.ok, "{:?}", opened.error);
}

#[test]
fn rename_and_delete_keep_the_link_target() {
    let dir = crate::test_dir::tempdir().unwrap();
    let target = dir.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), b"safe").unwrap();
    let link = dir.path().join("two..dots");
    mcp::security::tests::make_dir_link(&link, &target);
    assert!(local_fs::rename_path(link.to_str().unwrap(), "new..link").ok);
    assert!(target.is_dir());
    let renamed = dir.path().join("new..link");
    assert!(local_fs::delete_path(renamed.to_str().unwrap()).ok);
    assert!(renamed.symlink_metadata().is_err());
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"safe");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing", &link).unwrap();
        assert!(local_fs::delete_path(link.to_str().unwrap()).ok);
        assert!(link.symlink_metadata().is_err());
    }
}

#[test]
fn listed_spaces_survive_stat_open_rename_and_delete() {
    let dir = crate::test_dir::tempdir().unwrap();
    let plain = dir.path().join("notes");
    let spaced = dir.path().join(if cfg!(windows) { " notes" } else { "notes " });
    fs::write(&plain, b"keep").unwrap();
    fs::write(&spaced, b"x").unwrap();
    let path = spaced.to_str().unwrap();
    assert_eq!(local_fs::stat(Some(path)).data.unwrap().size, 1);
    assert_eq!(fs::read(local_fs::secure_resolve_path(path).unwrap()).unwrap(), b"x");
    assert!(local_fs::rename_path(path, " renamed").ok);
    let renamed = dir.path().join(" renamed");
    assert_eq!(fs::read(&renamed).unwrap(), b"x");
    assert!(local_fs::delete_path(renamed.to_str().unwrap()).ok);
    fs::write(&spaced, b"x").unwrap();
    assert!(local_fs::delete_path(path).ok);
    assert!(!spaced.exists());
    assert_eq!(fs::read(plain).unwrap(), b"keep");
}

#[test]
fn empty_text_creates_exclusively() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, TIMEOUT);
    connect(&l);
    assert!(ssh::remote_write_text(&l.state, "/f.bin", "").ok);
    l.put("down", b"keep");
    let refused = ssh::remote_write_text(&l.state, "/f.bin", "");
    assert_eq!(refused.error.as_deref(), Some("A file with this name already exists"));
    assert_eq!(fs::read(l.server_root.join("f.bin")).unwrap(), b"keep");
}

fn local_zip(l: &Live, entry: &str) -> String {
    let path = l.local.join("source.zip");
    let mut zip = zip2::ZipWriter::new(fs::File::create(&path).unwrap());
    let options = zip2::write::SimpleFileOptions::default();
    if entry.ends_with('/') {
        zip.add_directory(entry, options).unwrap();
    } else {
        zip.start_file(entry, options).unwrap();
        zip.write_all(b"new contents").unwrap();
    }
    zip.finish().unwrap();
    path.to_string_lossy().into_owned()
}

fn extract_remote(l: &Live, entry: &str) -> ApiResponse<ArchiveExtractPayload> {
    archive::extract_archive(
        &l.state,
        ArchiveExtractRequest { profile_id: None,
            source: "local".into(),
            path: local_zip(l, entry),
            entries: vec![],
            destination_source: "remote".into(),
            destination: "/".into(),
            overwrite: Some(true),
        },
    )
}

#[test]
fn refused_archive_close_preserves_create_and_extract_targets() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--fail-close-matching", "keep"], false, TIMEOUT);
        let source = l.local.join("new.txt");
        fs::write(&source, b"new").unwrap();
        for name in ["keep.zip", "keep.txt"] {
            fs::write(l.server_root.join(name), b"original").unwrap();
        }
        let created = archive::create_archive(
            &l.state,
            ArchiveCreateRequest {
                source: "local".into(),
                source_paths: vec![source.to_string_lossy().into_owned()],
                destination_source: "remote".into(),
                archive_path: "/keep.zip".into(),
                overwrite: Some(true), profile_id: None
            },
        );
        assert!(!created.ok, "{engine}");
        assert!(!extract_remote(&l, "keep.txt").ok, "{engine}");
        for name in ["keep.zip", "keep.txt"] {
            assert_eq!(fs::read(l.server_root.join(name)).unwrap(), b"original");
        }
        assert_eq!(fs::read_dir(&l.server_root).unwrap().count(), 2);
    }
}

#[test]
fn edit_rechecks_the_server_after_streaming() {
    let _pin = pinned("russh");
    let l = live(&["--stall-on", "close", "--stall-secs", "2"], false, TIMEOUT);
    l.put("down", b"old");
    let target = l.server_root.join("f.bin");
    let state = Arc::clone(&l.state);
    let request = ViewerSaveRequest {
        source: "remote".into(),
        path: "/f.bin".into(),
        content: "mine".repeat(32768),
        profile_id: Some(l.profile_id.clone()),
        expected_size: Some(3),
        expected_mtime: None,
        force: None,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(viewer::save(&state, request));
    });
    let deadline = std::time::Instant::now() + TIMEOUT;
    while !fs::read_dir(&l.server_root).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains(".firesend-edit-tmp-")) {
        assert!(std::time::Instant::now() < deadline, "save did not create a temp");
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::write(&target, b"theirs").unwrap();
    let result = rx.recv_timeout(TIMEOUT).expect("save finished");
    assert_eq!(result.error.as_deref(), Some(viewer::CHANGED_ON_SERVER));
    assert_eq!(fs::read(target).unwrap(), b"theirs");
    assert_eq!(fs::read_dir(&l.server_root).unwrap().count(), 1);
}

/// "a.txt" and " a.txt" are two files; a linked folder's contents are never touched.
#[test]
fn a_server_delete_removes_exactly_the_listed_names() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        let tree = l.server_root.join("tree");
        fs::create_dir(&tree).unwrap();
        for name in ["a.txt", " a.txt"] {
            fs::write(tree.join(name), b"x").unwrap();
        }
        let delete = |path: &str| crate::delete_engine::run_delete_job_sync(Arc::clone(&l.state), &l.profile_id, vec![path.into()]).unwrap();
        let status = delete("/tree/ a.txt");
        assert_eq!((status.status.as_str(), status.deleted_files), ("completed", 1), "{engine}: {status:?}");
        assert!(tree.join("a.txt").exists() && !tree.join(" a.txt").exists(), "{engine}");
        fs::write(tree.join(" a.txt"), b"x").unwrap();
        let status = delete("/tree");
        assert_eq!((status.status.as_str(), status.deleted_files), ("completed", 2), "{engine}: {status:?}");
        assert!(!tree.exists(), "{engine}");
    }
    let l = live(&[], false, TIMEOUT);
    let (tree, kept) = (l.server_root.join("tree"), l.server_root.join("kept"));
    fs::create_dir(&tree).unwrap();
    fs::create_dir(&kept).unwrap();
    fs::write(kept.join("keep"), b"keep").unwrap();
    mcp::security::tests::make_dir_link(&tree.join("link"), &kept);
    let _ = ssh::with_transfer_sftp(&l.state, &l.profile_id, |sftp| ssh::remove_recursive(sftp, std::path::Path::new("/tree")));
    assert_eq!(fs::read(kept.join("keep")).unwrap(), b"keep", "the linked folder's files stay");
}

fn start_zip(l: &Live, size: u64) -> String {
    let manifest = super::download::encode_archive_manifest(
        &[super::types::ArchiveSourceEntry { remote_path: "/f.bin".into(), archive_path: "f.bin".into(), size, is_dir: false, mtime: None }],
        None,
    )
    .unwrap();
    let path = l.local.join("a.zip");
    fs::write(&path, b"old").unwrap();
    l.start_item(l.other("down_zip", "a.zip", Some(path), manifest, None, size))
}

#[test]
fn early_eof_cannot_publish_an_archive_or_zip_entry() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&["--eof-after-bytes", "1024"], false, TIMEOUT);
        l.put("down", &[42; 16384]);
        let target = l.local.join("saved.zip");
        fs::write(&target, b"old").unwrap();
        let result = archive::create_archive(
            &l.state,
            ArchiveCreateRequest {
                source: "remote".into(),
                source_paths: vec!["/f.bin".into()],
                destination_source: "local".into(),
                archive_path: target.to_string_lossy().into_owned(),
                overwrite: Some(true), profile_id: None
            },
        );
        assert!(!result.ok, "{engine}");
        assert_eq!(fs::read(target).unwrap(), b"old");
        let row = l.settle(&start_zip(&l, 16384));
        assert_eq!(row.status, "permanently_failed", "{:?}", row.error);
        assert_eq!(fs::read(l.local.join("a.zip")).unwrap(), b"old");
        if engine == "ssh2" {
            connect(&l);
            assert!(!ssh::remote_read_text(&l.state, "/f.bin").ok);
        }
    }
}

#[test]
fn a_zip_of_a_growing_file_holds_the_listed_bytes() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, TIMEOUT);
    l.put("down", &[42; 16384]);
    let row = l.settle(&start_zip(&l, 1000));
    assert_eq!(row.status, "completed", "{:?}", row.error);
    let mut zip = zip2::ZipArchive::new(fs::File::open(l.local.join("a.zip")).unwrap()).unwrap();
    assert_eq!(zip.by_name("f.bin").unwrap().size(), 1000);
}

#[test]
fn remote_stream_name_matches_listing_preview_and_extraction() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        let file = fs::File::create(l.server_root.join("report.txt.gz")).unwrap();
        let mut gzip = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        gzip.write_all(b"contents").unwrap();
        gzip.finish().unwrap();
        let listed = archive::open_archive(&l.state, ArchiveOpenRequest { profile_id: None, source: "remote".into(), path: "/report.txt.gz".into() });
        assert_eq!(listed.data.unwrap().entries[0].path, "report.txt");
        let read = archive::read_archive_entry(
            &l.state,
            ArchiveReadEntryRequest { profile_id: None,
                source: "remote".into(),
                path: "/report.txt.gz".into(),
                entry_path: "report.txt".into(),
                max_bytes: None,
            },
        );
        assert_eq!(read.data.unwrap().bytes, b"contents");
        let extracted = archive::extract_archive(
            &l.state,
            ArchiveExtractRequest { profile_id: None,
                source: "remote".into(),
                path: "/report.txt.gz".into(),
                entries: vec!["report.txt".into()],
                destination_source: "local".into(),
                destination: l.local.to_string_lossy().into_owned(),
                overwrite: None,
            },
        );
        assert!(extracted.ok, "{:?}", extracted.error);
        assert_eq!(fs::read(l.local.join("report.txt")).unwrap(), b"contents");
    }
}

#[test]
fn single_entry_zip_honours_pause_and_cancel_while_reading() {
    let _pin = pinned("ssh2");
    for (action, status) in [("pause", "paused"), ("cancel", "cancelled")] {
        let l = live(&["--stall-after-bytes", "1048576", "--stall-secs", "2"], false, TIMEOUT);
        let data = vec![42; 4 * 1024 * 1024];
        l.put("down", &data);
        let id = start_zip(&l, data.len() as u64);
        l.wait_moving(&id);
        assert!(super::bulk_action(l.observer(), Arc::clone(&l.state), action, Some(vec![id.clone()])).ok);
        let row = l.settle(&id);
        assert_eq!(row.status, status, "{:?}", row.error);
        assert_eq!(fs::read(l.local.join("a.zip")).unwrap(), b"old");
        assert_eq!(fs::read_dir(&l.local).unwrap().count(), 1);
    }
}

#[test]
fn recursive_mode_walk_reports_refusals_and_never_sends_size() {
    let _pin = pinned("ssh2");
    let l = live(&["--fail-setstat-matching", "denied", "--reject-setstat-size"], false, TIMEOUT);
    connect(&l);
    let tree = l.server_root.join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    for name in ["denied-one", "sub/denied-two", "sub/ok"] {
        fs::write(tree.join(name), b"keep").unwrap();
    }
    mcp::security::tests::make_dir_link(&tree.join("denied-folder"), &tree.join("sub"));
    #[cfg(unix)]
    std::os::unix::fs::symlink("sub/ok", tree.join("denied-link")).unwrap();
    let result = ssh::remote_set_permissions(&l.state, "/tree", Some(0o755), None, None, None, None, true, true, true);
    let err = result.error.unwrap();
    assert!(err.starts_with("2 ") && err.contains("denied-one") && err.contains("denied-two"), "{err}");
    let ctx = Arc::new(mcp::McpServerContext::new(Arc::clone(&l.state), None));
    let args = json!({"profile_id": l.profile_id, "path": "/tree", "mode_octal": "0755", "recursive": true});
    let err = tauri::async_runtime::block_on(mcp::tools::dispatch_tool_call(&ctx, "firesend_chmod", &args)).unwrap_err();
    assert!(err.starts_with("2 ") && err.contains("denied-one") && err.contains("denied-two"), "{err}");
    assert_eq!(fs::read(tree.join("sub/ok")).unwrap(), b"keep");
    // "Files only" leaves the chosen folder alone.
    fs::create_dir(l.server_root.join("denied-dir")).unwrap();
    fs::write(l.server_root.join("denied-dir").join("denied-f"), b"keep").unwrap();
    let scope = |dirs, files| ssh::remote_set_permissions(&l.state, "/denied-dir", Some(0o644), None, None, None, None, true, dirs, files).error;
    assert!(scope(true, false).unwrap().starts_with("1 "));
    let err = scope(false, true).unwrap();
    assert!(err.starts_with("1 ") && err.contains("denied-f"), "{err}");
    // One selected link is followed, as chmod does; a recursive change refuses it.
    mcp::security::tests::make_dir_link(&l.server_root.join("alias"), &tree.join("sub"));
    let set = |recursive| ssh::remote_set_permissions(&l.state, "/alias", Some(0o755), None, None, None, None, recursive, true, true);
    let single = set(false);
    assert!(single.ok, "{:?}", single.error);
    assert!(set(true).error.unwrap().contains("through a link"));
}

#[test]
fn server_copy_checks_real_paths_and_lists_before_mkdir() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, TIMEOUT);
    let src = l.server_root.join("src");
    fs::create_dir(&src).unwrap();
    fs::create_dir(l.server_root.join("other")).unwrap();
    let copy = |sources: &[&str], dest: &str| {
        super::enqueue_remote_copy(
            l.observer(),
            Arc::clone(&l.state),
            RemoteCopyRequest { remote_paths: sources.iter().map(|s| s.to_string()).collect(), remote_dest_dir: dest.into() },
        )
    };
    let failed = copy(&["/src", "/missing"], "/out");
    assert!(!failed.ok && !l.server_root.join("out").exists());
    let refused = copy(&["/src"], "/other/../src/new");
    assert!(refused.error.unwrap().contains("outside"));
    assert!(!src.join("new").exists());
    mcp::security::tests::make_dir_link(&l.server_root.join("alias"), &src);
    let refused = copy(&["/alias"], "/src/new/sub");
    assert!(refused.error.unwrap().contains("outside"));
    assert!(!src.join("new").exists());
}

#[test]
fn refused_mkdir_is_reported_by_batch_extract_and_folder_upload() {
    for engine in ["russh", "ssh2"] {
        let _pin = pinned(engine);
        let l = live(&[], false, TIMEOUT);
        fs::write(l.server_root.join("blocked"), b"keep").unwrap();
        fs::create_dir(l.server_root.join("exists")).unwrap();
        let ctx = Arc::new(mcp::McpServerContext::new(Arc::clone(&l.state), None));
        let batch = |dirs: &[&str]| {
            tauri::async_runtime::block_on(mcp::tools::dispatch_tool_call(
                &ctx,
                "firesend_mkdir_batch",
                &json!({"profile_id": l.profile_id, "directories": dirs}),
            ))
        };
        let result = batch(&["/made", "/exists", "/blocked"]).unwrap();
        assert_eq!(result["created"], json!(["/made"]));
        assert_eq!(result["existed"], json!(["/exists"]));
        assert_eq!(result["failed"][0]["path"], "/blocked");
        assert!(result["failed"][0]["error"].as_str().unwrap().contains("Mkdir"));
        assert!(batch(&["/exists", "/blocked"]).is_err());
        assert!(!extract_remote(&l, "blocked/").ok);
        let folder = l.local.join("tree");
        fs::create_dir_all(folder.join("blocked")).unwrap();
        fs::create_dir(l.server_root.join("tree")).unwrap();
        fs::write(l.server_root.join("tree/blocked"), b"keep").unwrap();
        let queued = super::enqueue_uploads_for_profile(l.observer(), Arc::clone(&l.state), &l.profile_id, UploadRequest {
            local_paths: vec![folder.to_string_lossy().into_owned()],
            remote_dir: "/".into(),
            conflict_policy: None,
            relative_paths: None,
        });
        let marker = queued.data.unwrap().remove(0);
        let row = l.settle(&marker.id);
        assert_eq!(row.status, "completed", "{:?}", row.error);
        // Round 58: the folder that could not be made has its own failed row, the rest of the upload goes on.
        let rows = crate::app_db::list_transfers(&l.state.db_path).unwrap();
        let refused = rows.iter().find(|row| row.name == "blocked").expect("a row for the refused folder");
        assert_eq!(refused.status, "permanently_failed");
        assert!(refused.error.as_deref().unwrap().starts_with("Could not create the folder on the server"), "{:?}", refused.error);
        assert_eq!(fs::read(l.server_root.join("tree/blocked")).unwrap(), b"keep");
    }
}
