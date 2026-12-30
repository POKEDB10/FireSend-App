/// The library's `eprintln!` lines are notes for developers; the command line hides them.
pub static HIDE_NOTES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

macro_rules! eprintln {
    ($($note:tt)*) => {
        if !$crate::HIDE_NOTES.load(std::sync::atomic::Ordering::Relaxed) {
            std::eprintln!($($note)*)
        }
    };
}

pub mod aligned_slab;
pub mod app_db;
#[doc(hidden)]
pub mod test_dir;
pub mod archive;
pub mod auto_sync;
pub mod cfapi_mount;
pub mod cli;
pub mod commands;
pub mod connection_state;
pub mod deep_link;
pub mod delta_sync;
pub mod delete_engine;
pub mod desktop_shell;
pub mod edit_external;
pub mod file_windows;
pub mod host_key_policy;
pub mod local_fs;
pub mod models;
pub mod profile_tree;
pub mod progress_batcher;
pub mod recheck;
pub mod remote;
pub mod russh_client;
pub(crate) mod server_commands;
pub mod sftp_lines;
pub mod sftp_pipeline;
pub mod ssh;
pub mod ssh_agent;
pub mod ssh_config;
pub mod state;
pub mod stats;
pub mod sync_config;
pub mod sync_plan;
pub mod terminal;
pub mod transfer;
pub mod transfer_observer;
pub mod updater;
pub mod viewer;
pub mod wizard;
pub mod mcp;

/// For the start of a program, before its first thread. On Linux the C library gives every thread a memory pool of its
/// own and keeps what is freed there: one minute of transfers held more than 500 MB. Two pools need about 100 MB.
pub fn share_memory_pools() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
}
