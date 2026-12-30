use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

use ssh2::{Session, Sftp};

use crate::models::{ProfileRecord, TransferSettings};
use crate::progress_batcher::ProgressBatcher;

use secrecy::SecretString;

pub const KEYCHAIN_SERVICE: &str = "FireSend Desktop";

pub struct ManagedSession {
    pub session_id: String,
    pub profile: ProfileRecord,
    pub password: Option<Arc<SecretString>>,
    pub private_key: Option<Arc<SecretString>>,
    pub passphrase: Option<Arc<SecretString>>,
    pub fingerprint: String,
    /// Where the host's keys are stored, so a reconnect checks them like the first connect.
    pub db_path: std::path::PathBuf,
    pub session: Session,
    pub sftp: Sftp,
    pub last_used: Instant,
}

pub struct RuntimeTransfer {
    #[allow(dead_code)]
    pub profile_id: String,
    pub paused: bool,
    pub cancelled: bool,
    /// Counts as a part of a transfer only (`lifecycle::slots`).
    pub small: bool,
}

pub struct TransferAutotuneState {
    pub current_parallel_limit: usize,
    pub current_session_pool_size: usize,
    pub last_sample_at: Option<Instant>,
    pub last_bytes_per_sec: u64,
    pub last_retry_pressure: u64,
    pub plateau_windows: u8,
}

impl Default for TransferAutotuneState {
    fn default() -> Self {
        Self {
            current_parallel_limit: 16,
            current_session_pool_size: 8,
            last_sample_at: None,
            last_bytes_per_sec: 0,
            last_retry_pressure: 0,
            plateau_windows: 0,
        }
    }
}

use crate::russh_client::FireSendSshHandler;

pub struct PooledRusshHandle {
    pub handle: Arc<russh::client::Handle<FireSendSshHandler>>,
    /// How long this connection took to log in: an answer on it that takes longer is not likely to come.
    pub login_took: Duration,
    /// Held once here and once by each channel of the pool on this connection, those being opened included.
    pub channels: Arc<()>,
    /// Channels being opened, and whether one ever opened.
    pub opening: usize,
    pub served: bool,
    /// Nobody has used it since (see `russh_pool_end_idle`).
    pub idle_since: Option<Instant>,
    /// The jump hosts it goes through, signed in as long as it is.
    pub jump_hosts: Vec<Arc<russh::client::Handle<FireSendSshHandler>>>,
}

impl PooledRusshHandle {
    pub fn channel_count(&self) -> usize {
        Arc::strong_count(&self.channels) - 1
    }
    /// Channels the server did open.
    pub fn open_count(&self) -> usize {
        self.channel_count().saturating_sub(self.opening)
    }
}

pub struct PooledSessionEntry {
    #[allow(dead_code)]
    pub session: Session,
    pub sftp: Sftp,
    /// Timestamp when this session was created; used by pooled_session_is_healthy.
    pub created_at: Instant,
}

pub struct SessionPoolState {
    pub idle: Vec<PooledSessionEntry>,
    pub total: usize,
    /// ssh2 logins in flight (capped by `ssh::MAX_POOL_HANDSHAKES`) and the most seen at once.
    pub creating: usize,
    pub peak_creating: usize,
    /// Set when the server refused a login while the pool had sessions: until then the pool does not grow.
    pub growth_paused_until: Option<Instant>,
    /// When and why the server last refused the password or key (see `ssh::refused_login`).
    pub login_refused: Option<(Instant, String)>,
    /// When the connection ended during the last sign-in. Once is a bad line; some servers say "wrong password" that way.
    pub sign_in_ended: Option<Instant>,
    pub russh_handles: Vec<PooledRusshHandle>,
    pub russh_rr_index: usize,
    /// How many channels this server serves on one connection, once it left one more unanswered or refused it.
    pub russh_channel_limit: Option<usize>,
    /// A connection had two channels open at once. Before that only one more is asked for at a time: servers written in
    /// Go that serve one stop reading the connection when more than 16 questions wait.
    pub russh_shares_connection: bool,
    /// russh logins in flight.
    pub russh_growing: usize,
    pub russh_sftp_channels: Vec<crate::russh_client::RusshSftpStream>,
    /// Channels that many small files use at the same time.
    pub russh_shared: Vec<crate::sftp_lines::SharedChannel>,
}

/// Drops pooled russh SFTP channels inside a Tokio runtime: a russh channel's Drop calls `tokio::spawn` and panics
/// ("there is no reactor running") on a thread without one (a sync Tauri command, a transfer thread, a test).
pub fn drop_russh_sftp_channels(channels: Vec<crate::russh_client::RusshSftpStream>) {
    if channels.is_empty() {
        return;
    }
    // The app's own runtime, so the queued Close message is really sent.
    let runtime = tauri::async_runtime::handle();
    let _guard = runtime.inner().enter();
    drop(channels);
}

impl SessionPoolState {
    /// Forgets closed russh connections and their idle channels: a dead one fails the next transfer.
    pub fn evict_closed_russh(&mut self) {
        let before = self.russh_handles.len();
        self.russh_handles.retain(|entry| !entry.handle.is_closed());
        if self.russh_handles.len() < before {
            let (live, dead) = std::mem::take(&mut self.russh_sftp_channels).into_iter().partition(|channel| self.russh_handles.iter().any(|entry| channel.is_on(entry)));
            self.russh_sftp_channels = live;
            drop_russh_sftp_channels(dead);
        }
    }
}

impl Drop for SessionPoolState {
    fn drop(&mut self) {
        drop_russh_sftp_channels(std::mem::take(&mut self.russh_sftp_channels));
    }
}

pub struct SessionPool {
    pub profile: ProfileRecord,
    pub db_path: PathBuf,
    pub password: Option<Arc<SecretString>>,
    pub private_key: Option<Arc<SecretString>>,
    pub passphrase: Option<Arc<SecretString>>,
    pub target_size: usize,
    pub keepalive_interval_secs: u32,
    #[allow(dead_code)]
    pub connect_timeout: Duration,
    pub state: Mutex<SessionPoolState>,
    pub available: Condvar,
    pub shutdown: AtomicBool,
    pub russh_shutdown: AtomicBool,
    /// A channel came back, or a connection or channel was opened or refused.
    pub russh_changed: tokio::sync::Notify,
    /// A connection opened ahead waits here before it sends the password or key, until the server has taken it once.
    pub may_sign_in: Option<tokio::sync::watch::Receiver<bool>>,
}

pub struct AutoSyncRuntime {
    #[allow(dead_code)]
    pub id: String,
    #[allow(dead_code)]
    pub profile_id: String,
    #[allow(dead_code)]
    pub local_path: String,
    #[allow(dead_code)]
    pub remote_path: String,
    #[allow(dead_code)]
    pub mirror_deletions: bool,
    pub stop: Arc<AtomicBool>,
}

#[derive(Debug, Clone)]
pub enum TerminalCommand {
    Input(Vec<u8>),
    Resize { cols: u32, rows: u32 },
    Close,
}

pub struct TerminalHandle {
    pub id: String,
    pub profile_id: String,
    pub cmd_tx: flume::Sender<TerminalCommand>,
    pub stop: Arc<tokio::sync::Notify>,
}

pub struct AppState {
    pub db_path: PathBuf,
    pub started_at: i64,
    pub sessions: Mutex<HashMap<String, Arc<Mutex<ManagedSession>>>>,
    pub session_pools: Mutex<HashMap<String, Arc<SessionPool>>>,
    pub active_session_id: Mutex<Option<String>>,
    pub active_profile_id: Mutex<Option<String>>,
    /// Optional second connected session (relay target). Distinct profile from primary.
    pub secondary_session_id: Mutex<Option<String>>,
    pub active_transfers: Mutex<HashMap<String, Arc<Mutex<RuntimeTransfer>>>>,
    pub queue_enqueue_lock: Mutex<()>,
    pub auto_sync_jobs: Mutex<HashMap<String, AutoSyncRuntime>>,
    pub active_terminals: Mutex<HashMap<String, TerminalHandle>>,
    pub active_transfer_count: AtomicUsize,
    pub is_quitting: AtomicBool,
    pub close_to_tray_when_idle: AtomicBool,
    pub default_transfer_settings: Mutex<TransferSettings>,
    pub transfer_autotune: Mutex<TransferAutotuneState>,
    /// PERF: Non-blocking progress batcher — coalesces IPC events into 50ms batches.
    pub progress_batcher: Arc<ProgressBatcher>,
    /// Token Bucket rate limiter shared across all concurrent download streams/transfers.
    pub global_download_limiter: Arc<Mutex<(Instant, u64)>>,
    /// Token Bucket rate limiter shared across all concurrent upload streams/transfers.
    pub global_upload_limiter: Arc<Mutex<(Instant, u64)>>,
    /// Counter for successful transfers completed via pure-Rust russh engine.
    pub russh_success_count: AtomicUsize,
    /// Counter for transfers that encountered a russh error and fell back to legacy ssh2.
    pub russh_fallback_count: AtomicUsize,
}
