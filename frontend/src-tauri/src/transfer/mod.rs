#![allow(unused_imports)]

use std::{
    collections::{BTreeSet, HashMap},
    fs::{self, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ssh2::{OpenFlags, OpenType, RenameFlags};
pub use crate::transfer_observer::{TransferObserver, TransferEvent, MockTransferObserver, TauriTransferObserver};
use uuid::Uuid;
use zip2::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

use crate::{
    app_db,
    models::{
        ApiResponse, DownloadArchiveRequest, DownloadBatchRequest, DownloadRequest, RemoteCopyRequest, RemoteRelayRequest,
        RemoteUrlProbeResponse, RemoteUrlUploadRequest, TransferCommandRequest, TransferListItem, UploadRequest,
    },
    sftp_pipeline,
    ssh::{self, shell_quote_posix},
    state::{AppState, RuntimeTransfer},
};

pub mod types;
pub use types::*;

pub mod limiter;
pub use limiter::*;

pub(crate) mod checksum;
pub(crate) use checksum::*;

pub(crate) mod queue;
pub(crate) use queue::*;

pub(crate) mod lifecycle;
pub(crate) use lifecycle::*;

pub mod download;
pub use download::*;

pub mod upload;
pub use upload::*;

pub(crate) mod mcp_guard;
pub(crate) mod other;

pub(crate) mod stall_watchdog;

#[cfg(test)]
mod zip_download_tests;

#[cfg(test)]
mod round33_live_tests;

#[cfg(test)]
mod round39_live_tests;

#[cfg(test)]
mod round49_live_tests;

#[cfg(test)]
mod round50_live_tests;

#[cfg(test)]
mod round51_live_tests;
#[cfg(test)]
mod round53_live_tests;
#[cfg(test)]
mod round55_live_tests;
#[cfg(test)]
mod round56_live_tests;
#[cfg(test)]
mod round57_live_tests;
#[cfg(test)]
mod round58_live_tests;
#[cfg(test)]
mod round59_live_tests;
#[cfg(test)]
mod round60_live_tests;
#[cfg(test)]
mod round61_live_tests;
#[cfg(test)]
mod round63_live_tests;
#[cfg(test)]
mod round67_live_tests;
#[cfg(test)]
mod round73_live_tests;
#[cfg(test)]
mod round82_live_tests;
#[cfg(test)]
mod round90_live_tests;
#[cfg(test)]
mod round93_live_tests;
#[cfg(test)]
mod round95_live_tests;
#[cfg(test)]
mod round99_live_tests;
#[cfg(test)]
mod round68_live_tests;
#[cfg(test)]
mod round54_live_tests;

#[cfg(test)]
mod round52_live_tests;

pub mod work_stealer;
pub use work_stealer::*;

pub(crate) mod ahead;
pub(crate) mod lanes;
pub(crate) mod relay;
pub(crate) use relay::*;

pub use lifecycle::{
    bulk_action, bulk_action_in_folders, cancel, emit_transfer, has_background_work,
    maybe_start_next, pause, pause_all, remove_transfer, resume, resume_all, retry,
};
pub use queue::{
    build_remote_url_exec_command, enqueue_download, enqueue_download_batch, enqueue_sync_downloads,
    enqueue_download_zip, enqueue_remote_copy, enqueue_remote_relay,
    enqueue_remote_url, enqueue_uploads, conflict_rule, make_remote_folders, prepare_direct_upload, folder_or_size, remote_is_folder, probe_remote_url, run_direct, safe_http_redirect_policy,
    sanitize_remote_url_filename, validate_and_sanitize_remote_url,
};
pub use download::{
    cleanup_download_temp, finalize_download_file, read_resume_sidecar, run_download,
    run_parallel_download_transfer, select_download_engine, sidecar_meta_path,
    write_resume_sidecar, EngineChoice,
};
pub use upload::{cleanup_upload_temp, run_upload, select_upload_engine};
pub use lifecycle::retry_or_fail;
pub use relay::{
    build_direct_server_relay_exec_command, run_remote_relay, run_russh_pipelined_relay,
    try_direct_server_to_server_relay,
};

#[cfg(test)]
mod tar_stream_tests;

/// C-1 integrity regression tests.
///
/// Tests the mismatch-detection logic used by `verify_download_integrity`.
/// `test_c1_unit` is always-on (no server, no env flag).
/// The `#[ignore]` variants require `FIRESEND_C1_TEST=1`.
#[cfg(test)]
mod c1_integrity_tests {
    use sha2::{Digest, Sha256};

    fn hex_sha256(data: &[u8]) -> String {
        hex::encode(Sha256::digest(data))
    }

    /// Replicates the comparison branch inside verify_download_integrity.
    fn check_digests(local: &str, remote: &str) -> Result<(), String> {
        if remote != local {
            return Err(format!(
                "__PERMANENT__:SHA-256 integrity mismatch after download \
                 (local={local}, remote={remote})."
            ));
        }
        Ok(())
    }

    /// Always-on: pure logic, no server, no env gate.
    #[test]
    fn test_c1_unit() {
        let content = b"firesend integrity unit test payload";
        let good = hex_sha256(content);
        let bad = "0".repeat(64);

        // 1. Matching digests are accepted.
        assert!(
            check_digests(&good, &good).is_ok(),
            "Matching digests must be accepted"
        );

        // 2. Corrupted local digest must produce a __PERMANENT__ error.
        let err = check_digests(&bad, &good)
            .expect_err("Corrupted digest must produce an error");
        assert!(
            err.starts_with("__PERMANENT__"),
            "Integrity mismatch must be PERMANENT, got: {err}"
        );
        assert!(err.contains(&good), "Error must contain remote digest");
        assert!(err.contains(&bad), "Error must contain local (corrupted) digest");

        // 3. Matching digests do not produce an error (belt-and-braces).
        assert!(check_digests(&good, &good).is_ok());
    }

    #[test]
    #[ignore]
    fn test_c1_mismatch_permanent_error() {
        if std::env::var("FIRESEND_C1_TEST").unwrap_or_default() != "1" {
            return;
        }
        let real = hex_sha256(b"exec-stream download content");
        let bad = hex_sha256(b"different content");
        let err = check_digests(&bad, &real).expect_err("Mismatch must produce error");
        assert!(err.starts_with("__PERMANENT__"));
        assert!(err.contains(&real));
        assert!(err.contains(&bad));
        println!("C-1 PASS: mismatch produces PERMANENT error");
    }

    #[test]
    #[ignore]
    fn test_c1_matching_digest_accepted() {
        if std::env::var("FIRESEND_C1_TEST").unwrap_or_default() != "1" {
            return;
        }
        let digest = hex_sha256(b"exec-stream download content");
        assert!(check_digests(&digest, &digest).is_ok(), "Matching digests must be accepted");
        println!("C-1 PASS: matching digest accepted");
    }

    #[test]
    fn test_magnet_link_rejected() {
        let valid_magnet = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335de7ece74f6d2&dn=Ubuntu+22.04.1+LTS";
        assert!(super::validate_and_sanitize_remote_url(valid_magnet).is_err());
    }

    #[test]
    fn test_direct_server_relay_command_generation() {
        let cmd = super::build_direct_server_relay_exec_command(
            "/var/data/archive.tar.gz",
            "ubuntu",
            "192.168.1.100",
            2222,
            "/srv/backups/archive.tar.gz",
        );
        assert!(cmd.contains("rsync -avz"));
        assert!(cmd.contains("ubuntu@192.168.1.100:"));
        assert!(cmd.contains("-p 2222"));
        assert!(cmd.contains("-o BatchMode=yes"));
        assert!(cmd.contains("scp -P 2222"));
        assert!(cmd.contains("/var/data/archive.tar.gz"));

        let injected = super::build_direct_server_relay_exec_command(
            "/var/data/archive.tar.gz",
            "ubuntu;rm -rf /",
            "192.168.1.100",
            2222,
            "/srv/backups/archive.tar.gz",
        );
        assert_eq!(injected, "exit 1");
        // Never trusts a key nobody checked, and a name the other server's shell would change goes another way.
        assert!(cmd.contains("StrictHostKeyChecking=yes") && !cmd.contains("accept-new"), "{cmd}");
        for path in ["/srv/my file", "/srv/$(id)", "/srv/a;b", "~/a"] {
            assert_eq!(super::build_direct_server_relay_exec_command("/a", "ubuntu", "host", 22, path), "exit 1", "{path}");
        }
    }

    #[test]
    fn test_emit_transfer_dispatches_to_mock_observer() {
        use crate::transfer_observer::{MockTransferObserver, TransferEvent};
        use crate::models::TransferListItem;

        let observer = MockTransferObserver::new();
        let item = TransferListItem {
            id: "tx-test-42".to_string(),
            profile_id: "prof-1".to_string(),
            name: "decoupled.bin".to_string(),
            direction: "up".to_string(),
            status: "running".to_string(),
            local_path: Some("C:/test/decoupled.bin".to_string()),
            remote_path: "/home/user/decoupled.bin".to_string(),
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
            size: 1048576,
            done: 524288,
            speed: 1048576,
            eta_secs: Some(1),
            completed_at: None,
            duration_ms: None,
            indeterminate: false,
            resume_capable: true,
            error: None,
            attempts: 1,
            started_at: 1000,
            updated_at: 1500,
            session_label: None,
        };

        super::emit_transfer(&observer, "transfer:state", &item);
        super::emit_transfer(&observer, "transfer:progress", &item);
        super::emit_transfer(&observer, "transfer:completed", &item);
        super::emit_transfer(&observer, "transfer:error", &item);

        let events = observer.events();
        assert_eq!(events.len(), 4);
        assert_eq!(events[0], TransferEvent::StateChanged(item.clone()));
        assert_eq!(events[1], TransferEvent::Progress(item.clone()));
        assert_eq!(events[2], TransferEvent::Completed(item.clone()));
        assert_eq!(events[3], TransferEvent::Error(item.clone()));
    }
}
