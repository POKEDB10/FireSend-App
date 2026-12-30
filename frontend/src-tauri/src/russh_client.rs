//! Pure-Rust SSH client implementation backed by `russh`.
//!
//! Provides `FireSendSshHandler` with pre-auth TOFU (Trust-On-First-Use) host key verification,
//! credential zeroization via `secrecy::SecretString`, and robust error handling.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use secrecy::{ExposeSecret, SecretString};
use tokio::io::AsyncWriteExt;

use crate::{
    app_db,
    models::{RemoteEntry, RemoteExecPayload, RemoteListPayload, RemoteStat},
    sftp_pipeline::{
        decode_attrs, decode_bytes, decode_string, encode_attrs_permissions, encode_bytes,
        encode_string, read_sftp_packet_async, read_sftp_packet_framed, sftp_close_remote_handle_async,
        sftp_init_subsystem_async, sftp_open_remote_file_async,
        write_sftp_packet_async, write_sftp_packet_unflushed, SSH_FXF_CREAT, SSH_FXF_READ,
        SSH_FXF_EXCL, SSH_FXF_WRITE, SSH_FXP_ATTRS, SSH_FXP_CLOSE, SSH_FXP_HANDLE, SSH_FXP_MKDIR,
        SSH_FXP_NAME, SSH_FXP_OPENDIR, SSH_FXP_READDIR,
        SSH_FXP_LSTAT, SSH_FXP_REALPATH, SSH_FXP_REMOVE, SSH_FXP_RENAME, SSH_FXP_RMDIR, SSH_FXP_STAT,
        SSH_FXP_STATUS, SSH_FX_EOF, SSH_FX_FAILURE, SSH_FX_NO_SUCH_FILE, SSH_FX_OK,
    },
    ssh::normalize_fingerprint,
};

/// Errors originating from the russh client subsystem.
#[derive(Debug)]
pub enum RusshClientError {
    /// Server host key does not match the stored or expected fingerprint. Displayed as the `payload` JSON (D1), whose
    /// `error` is the plain text this variant always showed.
    HostKeyMismatch {
        host: String,
        expected: String,
        received: String,
        payload: Box<crate::models::HostKeyMismatch>,
    },
    /// No trusted key is stored for this host; the user must trust it first (trust_host_key).
    HostKeyUnknown { host: String, received: String },
    /// Failure accessing the host key database.
    HostKeyDatabaseError(String),
    /// Failed to establish TCP connection or resolve host.
    ConnectionFailed(String),
    /// Authentication was rejected by the SSH server.
    AuthenticationFailed(String),
    /// Failed to open an SSH channel.
    ChannelOpenFailed(String),
    /// Failed to decode or parse private key.
    KeyError(String),
    /// Underlying russh protocol or transport error.
    Russh(russh::Error),
    /// Underlying I/O error.
    Io(std::io::Error),
}

impl std::fmt::Display for RusshClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HostKeyMismatch { payload, .. } => {
                write!(f, "{}", serde_json::to_string(payload).unwrap_or_else(|_| payload.error.clone()))
            }
            Self::HostKeyUnknown { host, received } => {
                write!(f, "{}", crate::ssh::host_key_unknown_error(host, received))
            }
            Self::HostKeyDatabaseError(e) => write!(f, "Host key database error: {e}"),
            Self::ConnectionFailed(e) => write!(f, "SSH connection failed: {e}"),
            Self::AuthenticationFailed(e) => write!(f, "SSH authentication failed: {e}"),
            Self::ChannelOpenFailed(e) => write!(f, "SSH channel open failed: {e}"),
            Self::KeyError(e) => write!(f, "SSH key error: {e}"),
            Self::Russh(e) => write!(f, "Russh error: {e}"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

impl std::error::Error for RusshClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Russh(e) => Some(e),
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<russh::Error> for RusshClientError {
    fn from(e: russh::Error) -> Self {
        Self::Russh(e)
    }
}

impl From<std::io::Error> for RusshClientError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Client handler enforcing pre-auth TOFU host key verification.
#[derive(Clone, Debug)]
pub struct FireSendSshHandler {
    pub db_path: PathBuf,
    pub host: String,
    pub port: u16,
    pub expected_fingerprint: Option<String>,
    /// Set on a refused key the policy says another key type may still match (legacy row or supplied
    /// fingerprint): the key type the server answered with, so the connect can try the next type.
    pub typeless_refusal: Arc<std::sync::Mutex<Option<String>>>,
    /// Round 36: the pin (key type, SHA-256) this handshake's key matched; only such a connection learns keys.
    anchor: Option<(String, String)>,
    /// Round 36: where the keys the server announces after login go (`learn_announced_keys`); None = not learning.
    announced: Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Announced>>>>,
    /// Round 39 item 13: the key this handshake accepted, kept for the connection (`remember_server_key`).
    accepted: Arc<std::sync::Mutex<Option<ServerKey>>>,
}

/// A server's host key as the policy reads it: key type, SHA-256 (hex), MD5 (hex, if any).
pub(crate) type ServerKey = (String, String, Option<String>);

/// The key each open russh connection accepted at its handshake. A `Weak` keeps the entry's address from being
/// reused while it is listed; entries of closed connections are dropped when the next one is added.
#[allow(clippy::type_complexity)]
static SERVER_KEYS: std::sync::Mutex<Vec<(std::sync::Weak<russh::client::Handle<FireSendSshHandler>>, ServerKey)>> =
    std::sync::Mutex::new(Vec::new());

fn remember_server_key(handle: &Arc<russh::client::Handle<FireSendSshHandler>>, accepted: &Arc<std::sync::Mutex<Option<ServerKey>>>) {
    let Some(key) = accepted.lock().ok().and_then(|key| key.clone()) else { return };
    if let Ok(mut keys) = SERVER_KEYS.lock() {
        keys.retain(|(connection, _)| connection.strong_count() > 0);
        keys.push((Arc::downgrade(handle), key));
    }
}

/// The host key `handle`'s server proved at its handshake.
pub(crate) fn server_key_of(handle: &Arc<russh::client::Handle<FireSendSshHandler>>) -> Option<ServerKey> {
    let handle = Arc::downgrade(handle);
    SERVER_KEYS.lock().ok()?.iter().find(|(connection, _)| connection.ptr_eq(&handle)).map(|(_, key)| key.clone())
}

/// Host keys a server announced (`hostkeys-00@openssh.com`) on a connection whose key matched the pin `anchor`.
#[derive(Debug)]
struct Announced {
    anchor: (String, String),
    keys: Vec<russh::keys::PublicKey>,
}

pub type RusshClientHandler = FireSendSshHandler;

impl FireSendSshHandler {
    pub fn new(db_path: PathBuf, host: String, expected_fingerprint: Option<String>) -> Self {
        Self::new_with_port(db_path, host, 22, expected_fingerprint)
    }

    pub fn new_with_port(
        db_path: PathBuf,
        host: String,
        port: u16,
        expected_fingerprint: Option<String>,
    ) -> Self {
        Self {
            db_path,
            host,
            port,
            expected_fingerprint,
            typeless_refusal: Arc::new(std::sync::Mutex::new(None)),
            anchor: None,
            announced: Arc::new(std::sync::Mutex::new(None)),
            accepted: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// The keys this connection's server announces, if its key matched a pin (round 36, `learn_host_keys`).
    fn learn_announced_keys(&mut self) -> tokio::sync::oneshot::Receiver<Announced> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.announced = Arc::new(std::sync::Mutex::new(Some(sender)));
        receiver
    }
}

impl russh::client::Handler for FireSendSshHandler {
    type Error = RusshClientError;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        use crate::host_key_policy::{self as policy, ReceivedKey, Verdict};
        let pubkey = server_public_key.public_key();
        let fp = pubkey.fingerprint(russh::keys::HashAlg::Sha256);
        let received = normalize_fingerprint(&hex::encode(fp.as_bytes()));
        let key_type = policy::russh_key_type(&pubkey);
        let md5 = pubkey.to_bytes().ok().and_then(|blob| policy::md5_hex(&blob));
        let host_id = app_db::canonical_host_key_id(&self.host, self.port);
        // One read: the check's pins and a refusal's payload come from the same rows.
        let rows = policy::load_pin_rows(&self.db_path, &host_id).map_err(RusshClientError::HostKeyDatabaseError)?;
        let key = ReceivedKey { key_type: &key_type, sha256: &received, md5: md5.as_deref() };
        let mismatch = |expected: String| {
            let text = format!(
                "HOST_KEY_MISMATCH: Host key changed before authentication for host {host_id}. Expected {expected}, received {received}"
            );
            let payload = Box::new(policy::mismatch(&host_id, &rows, &key, text));
            RusshClientError::HostKeyMismatch { host: host_id.clone(), expected, received: received.clone(), payload }
        };
        // One policy for both engines (host_key_policy::check); a supplied fingerprint is never saved here.
        match policy::check(&policy::pins_of(&rows), self.expected_fingerprint.as_deref(), &key) {
            verdict @ (Verdict::Accept | Verdict::AcceptLegacy { .. }) => {
                policy::record(&self.db_path, &host_id, &verdict, &key).map_err(RusshClientError::HostKeyDatabaseError)?;
                // Round 36: a typed pin of this host id, not a supplied fingerprint or a legacy row.
                let pinned = policy::pins_of(&rows)
                    .iter()
                    .any(|pin| pin.key_type.as_deref() == Some(key_type.as_str()) && policy::normalize(&pin.fingerprint) == policy::normalize(&received));
                self.anchor = (verdict == Verdict::Accept && pinned).then(|| (key_type.clone(), policy::normalize(&received)));
                if let Ok(mut accepted) = self.accepted.lock() {
                    *accepted = Some((key_type.clone(), received.clone(), md5.clone()));
                }
                Ok(true)
            }
            Verdict::Unknown => {
                policy::remember_unknown(&host_id, &key);
                Err(RusshClientError::HostKeyUnknown { host: host_id, received })
            }
            Verdict::Refused(reason) => Err(mismatch(reason)),
            Verdict::Mismatch { expected, try_other_types } => {
                policy::remember_unknown(&host_id, &key);
                if try_other_types {
                    if let Ok(mut slot) = self.typeless_refusal.lock() {
                        *slot = Some(key_type.clone());
                    }
                }
                Err(mismatch(expected))
            }
        }
    }

    /// Round 36: hands the announced keys to `learn_host_keys`, only on a connection whose key matched a pin; nothing
    /// is trusted here (an announcement proves nothing). Only the first announcement counts.
    async fn openssh_ext_host_keys_announced(
        &mut self,
        keys: Vec<russh::keys::PublicKey>,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        let sender = self.announced.lock().ok().and_then(|mut slot| slot.take());
        if let (Some(sender), Some(anchor)) = (sender, self.anchor.clone()) {
            let _ = sender.send(Announced { anchor, keys });
        }
        Ok(())
    }
}

/// Round 36 (human scope, russh only): add-only learning of a server's other host keys. On a connection whose key
/// matched a pin of `host_id`, each key the server announces after login of a type the host id has no pin for is
/// asked for its proof (`hostkeys-prove-00@openssh.com`; russh checks the signature over this session's id, and an
/// RSA one only with a hash this connection offers, so SHA-1 only with the per-host override) and only a proven key
/// is stored (`host_key_policy::learn`). It runs beside the connection: it never fails or delays it, holds it only
/// while a proof is out (bounded), and stores nothing on a refusal, a bad signature, a timeout or no announcement.
fn learn_host_keys(
    handle: &Arc<russh::client::Handle<FireSendSshHandler>>,
    announced: tokio::sync::oneshot::Receiver<Announced>,
    db_path: &Path,
    host_id: String,
) {
    use crate::host_key_policy as policy;
    const ANNOUNCE_WAIT: Duration = Duration::from_secs(10);
    const PROOF_WAIT: Duration = Duration::from_secs(5);
    let connection = Arc::downgrade(handle);
    let db_path = db_path.to_path_buf();
    tokio::spawn(async move {
        let Ok(Ok(Announced { anchor, keys })) = tokio::time::timeout(ANNOUNCE_WAIT, announced).await else {
            return; // no announcement (not OpenSSH, or not a pinned key): nothing to learn
        };
        let Ok(pins) = policy::load_pins(&db_path, &host_id) else { return };
        let announced: Vec<(String, String)> = keys
            .iter()
            .map(|key| (policy::russh_key_type(key), hex::encode(key.fingerprint(russh::keys::HashAlg::Sha256).as_bytes())))
            .collect();
        for index in policy::learnable(&host_id, &pins, &announced) {
            let (key_type, sha256) = &announced[index];
            let Some(connection) = connection.upgrade() else { return };
            match tokio::time::timeout(PROOF_WAIT, connection.hostkeys_prove(vec![keys[index].clone()])).await {
                Ok(Ok(())) => match policy::learn(&db_path, &host_id, (&anchor.0, &anchor.1), key_type, sha256) {
                    Ok(true) => eprintln!(
                        "[HOST_KEY] learned {host_id} {key_type} {} (proven by the server)",
                        policy::openssh_sha256(sha256).unwrap_or_default()
                    ),
                    Ok(false) => {}
                    Err(e) => eprintln!("[HOST_KEY] learning {host_id} {key_type} not stored: {e}"),
                },
                Ok(Err(russh::Error::WrongServerSig)) => eprintln!("[HOST_KEY] proof failed: {host_id} {key_type} (bad signature)"),
                // Refused, malformed, connection gone or no answer: stop asking on this connection.
                Ok(Err(e)) => {
                    eprintln!("[HOST_KEY] proof not given: {host_id} {key_type}: {e}");
                    return;
                }
                Err(_) => {
                    eprintln!("[HOST_KEY] proof not given: {host_id} {key_type}: no answer in {}s", PROOF_WAIT.as_secs());
                    return;
                }
            }
        }
    });
}

pub const FIRESEND_SSH_WINDOW_SIZE: u32 = 32 * 1024 * 1024; // 32 MiB channel window
pub const FIRESEND_SSH_MAX_PACKET_SIZE: u32 = 256 * 1024;   // 256 KiB max packet
pub const FIRESEND_CHANNEL_BUFFER_SIZE: usize = 2048;

/// `keepalive`: send keepalive@openssh.com after this long without server traffic. The reply counts as traffic, so idle
/// pooled connections outlive `inactivity_timeout`; 3 unanswered keepalives close the connection (russh `keepalive_max`).
pub fn build_firesend_russh_config(keepalive: Option<Duration>) -> Arc<russh::client::Config> {
    Arc::new(firesend_russh_config(keepalive))
}

/// `build_firesend_russh_config` with the host-key algorithms of one connect (host_key_policy), Ed25519 first by default.
fn firesend_russh_config_offering(keepalive: Option<Duration>, host_key_algorithms: &[&str]) -> Arc<russh::client::Config> {
    let mut config = firesend_russh_config(keepalive);
    config.preferred.key = std::borrow::Cow::Owned(crate::host_key_policy::russh_algorithms(host_key_algorithms));
    Arc::new(config)
}

fn firesend_russh_config(keepalive: Option<Duration>) -> russh::client::Config {
    let mut config = russh::client::Config {
        channel_buffer_size: FIRESEND_CHANNEL_BUFFER_SIZE,
        nodelay: true,
        inactivity_timeout: Some(Duration::from_secs(60)),
        keepalive_interval: keepalive,
        window_size: FIRESEND_SSH_WINDOW_SIZE,
        maximum_packet_size: FIRESEND_SSH_MAX_PACKET_SIZE,
        ..Default::default()
    };
    config.limits.rekey_write_limit = usize::MAX;
    config.limits.rekey_read_limit = usize::MAX;
    config.limits.rekey_time_limit = Duration::from_secs(86400 * 365);
    config.preferred.cipher = std::borrow::Cow::Borrowed(&[
        russh::cipher::AES_128_GCM,
        russh::cipher::AES_256_GCM,
        russh::cipher::CHACHA20_POLY1305,
    ]);
    config.preferred.key = std::borrow::Cow::Owned(crate::host_key_policy::russh_algorithms(&crate::host_key_policy::DEFAULT_ALGORITHMS));
    config
}

pub async fn connect_tuned_tcp_stream(
    host: &str,
    port: u16,
    connect_timeout: Duration,
) -> Result<tokio::net::TcpStream, String> {
    use socket2::{Domain, Protocol, Socket, Type};
    let mut addrs: Vec<std::net::SocketAddr> = tokio::time::timeout(
        connect_timeout,
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| format!("DNS lookup timed out for {host}:{port}"))?
    .map_err(|e| format!("DNS resolution failed for {host}:{port}: {e}"))?
    .collect();

    if addrs.is_empty() {
        return Err(format!("No socket addresses resolved for {host}:{port}"));
    }
    // Prefer IPv4 first to avoid Windows 300ms IPv6 ::1 WSAECONNREFUSED timeout on localhost
    addrs.sort_by_key(|a| if a.is_ipv4() { 0 } else { 1 });

    let mut last_err = String::from("Connect failed");
    for addr in addrs {
        let domain = if addr.is_ipv4() { Domain::IPV4 } else { Domain::IPV6 };
        let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))
            .map_err(|e| format!("Failed to create socket: {e}"))?;

        let _ = socket.set_tcp_nodelay(true);
        let _ = socket.set_keepalive(true);
        let _ = crate::ssh::apply_tcp_keepalive(socket2::SockRef::from(&socket));

        #[cfg(target_os = "windows")]
        {
            if addr.ip().is_loopback() {
                enable_windows_loopback_fast_path(&socket);
            }
            // CRITICAL: Do NOT call socket.set_recv_buffer_size() or socket.set_send_buffer_size() on Windows!
            // Setting SO_RCVBUF or SO_SNDBUF disables Windows kernel TCP Auto-Tuning (Dynamic Send Buffering & Dynamic Receive Window).
        }

        socket
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to set nonblocking socket: {e}"))?;

        match socket.connect(&addr.into()) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(10035)
                || e.kind() == std::io::ErrorKind::WouldBlock
                || e.raw_os_error() == Some(115) => {}
            Err(e) => {
                last_err = format!("Connect error to {addr}: {e}");
                continue;
            }
        }

        let std_stream: std::net::TcpStream = socket.into();
        let tokio_stream = tokio::net::TcpStream::from_std(std_stream)
            .map_err(|e| format!("Tokio TcpStream conversion failed: {e}"))?;

        match tokio::time::timeout(connect_timeout, tokio_stream.writable()).await {
            Ok(Ok(())) => {
                if let Ok(Some(err)) = tokio_stream.take_error() {
                    last_err = format!("Socket error on {addr}: {err}");
                    continue;
                }
                return Ok(tokio_stream);
            }
            Ok(Err(e)) => last_err = format!("Socket writable check failed: {e}"),
            Err(_) => last_err = format!("Connection to {addr} timed out"),
        }
    }
    Err(last_err)
}

#[cfg(target_os = "windows")]
fn enable_windows_loopback_fast_path(socket: &socket2::Socket) {
    use std::os::windows::io::AsRawSocket;
    const SIO_LOOPBACK_FAST_PATH: u32 = 0x98000010;
    let raw = socket.as_raw_socket();
    let enabled: i32 = 1;
    let mut bytes_returned: u32 = 0;
    #[link(name = "ws2_32")]
    extern "system" {
        fn WSAIoctl(
            s: usize,
            dwIoControlCode: u32,
            lpvInBuffer: *const std::ffi::c_void,
            cbInBuffer: u32,
            lpvOutBuffer: *mut std::ffi::c_void,
            cbOutBuffer: u32,
            lpcbBytesReturned: *mut u32,
            lpOverlapped: *mut std::ffi::c_void,
            lpCompletionRoutine: *mut std::ffi::c_void,
        ) -> i32;
    }
    // SAFETY: WSAIoctl is invoked on a valid socket handle with valid buffer pointers.
    unsafe {
        let _ = WSAIoctl(
            raw as usize,
            SIO_LOOPBACK_FAST_PATH,
            &enabled as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
}


/// russh calls it "refused" when the line ends before the answer: a good password then counted as a wrong one and was not
/// sent again for 30 s. It names no methods in that case.
async fn accepted(handle: &russh::client::Handle<FireSendSshHandler>, answer: &russh::client::AuthResult) -> Result<bool, RusshClientError> {
    if matches!(answer, russh::client::AuthResult::Failure { remaining_methods, .. } if remaining_methods.is_empty()) {
        // The end of the connection shows a moment after the missing answer.
        tokio::time::sleep(Duration::from_millis(20)).await;
        if handle.is_closed() {
            return Err(RusshClientError::ConnectionFailed(crate::ssh::ENDED_DURING_SIGN_IN.into()));
        }
    }
    Ok(answer.success())
}

pub async fn authenticate_russh_handle(
    handle: &mut russh::client::Handle<FireSendSshHandler>,
    username: &str,
    password: Option<&SecretString>,
    private_key: Option<&SecretString>,
    passphrase: Option<&SecretString>,
) -> Result<(), RusshClientError> {
    // Attempt Public Key authentication if private key provided
    if let Some(pk_secret) = private_key {
        let pk_str = pk_secret.expose_secret();
        let pass_opt = passphrase.map(|p| p.expose_secret());
        let key = russh::keys::decode_secret_key(pk_str, pass_opt)
            .map_err(|e| match crate::ssh::old_russh_ed25519_key_hint(pk_str) {
                Some(hint) => RusshClientError::KeyError(format!("{e}. {hint}")),
                None => RusshClientError::KeyError(e.to_string()),
            })?;

        let hash_alg = match key.algorithm() {
            russh::keys::Algorithm::Rsa { .. } => {
                handle.best_supported_rsa_hash().await?.flatten()
            }
            _ => None,
        };
        let key_with_alg = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
        let auth_res = handle.authenticate_publickey(username, key_with_alg).await?;
        if accepted(handle, &auth_res).await? {
            return Ok(());
        } else if password.is_none() {
            return Err(RusshClientError::AuthenticationFailed(
                "Public key authentication rejected by server".into(),
            ));
        }
    }

    // Attempt Password authentication if password provided
    if let Some(pw_secret) = password {
        let auth_res = handle
            .authenticate_password(username, pw_secret.expose_secret())
            .await?;
        if accepted(handle, &auth_res).await? {
            return Ok(());
        }
        // Servers that only offer keyboard-interactive prompt for the password there (same fallback as ssh2).
        let refused = matches!(&auth_res, russh::client::AuthResult::Failure { remaining_methods, .. } if remaining_methods.contains(&russh::MethodKind::Password));
        match authenticate_keyboard_interactive_with_password(handle, username, pw_secret).await {
            Ok(true) => return Ok(()),
            // Nobody has judged the password: the connection ended before the answer.
            Err(_) if !refused => return Err(RusshClientError::ConnectionFailed(crate::ssh::ENDED_DURING_SIGN_IN.into())),
            _ => {}
        }
        return Err(RusshClientError::AuthenticationFailed("The server refused the user name or password".into()));
    }

    // No credentials: 'none', then the SSH agent (same as ssh2, which goes straight to the agent).
    if private_key.is_none() && password.is_none() {
        let auth_res = handle.authenticate_none(username).await?;
        if accepted(handle, &auth_res).await? {
            return Ok(());
        }
        return authenticate_via_agent(handle, username).await;
    }

    Err(RusshClientError::AuthenticationFailed(
        "Authentication failed for all provided methods".into(),
    ))
}

/// Answers every keyboard-interactive prompt like ssh2's `PasswordKeyboardPrompter` (`ssh::asks_for_user_name`).
/// Returns false when the server refuses.
async fn authenticate_keyboard_interactive_with_password(
    handle: &mut russh::client::Handle<FireSendSshHandler>,
    username: &str,
    password: &SecretString,
) -> Result<bool, RusshClientError> {
    use russh::client::KeyboardInteractiveAuthResponse as Reply;
    let mut reply = handle.authenticate_keyboard_interactive_start(username, None).await?;
    // A server may send several info requests (e.g. an empty one after the password); bound the rounds.
    for _ in 0..5 {
        match reply {
            Reply::Success => return Ok(true),
            Reply::Failure { .. } => return Ok(false),
            Reply::InfoRequest { prompts, .. } => {
                let answers = prompts
                    .iter()
                    .map(|p| {
                        if crate::ssh::asks_for_user_name(&p.prompt, p.echo) {
                            username.to_string()
                        } else {
                            password.expose_secret().to_string()
                        }
                    })
                    .collect();
                reply = handle.authenticate_keyboard_interactive_respond(answers).await?;
            }
        }
    }
    Ok(false)
}

/// Agent auth: the Windows OpenSSH agent pipe, then Pageant; `SSH_AUTH_SOCK` elsewhere.
async fn authenticate_via_agent(
    handle: &mut russh::client::Handle<FireSendSshHandler>,
    username: &str,
) -> Result<(), RusshClientError> {
    use russh::keys::agent::client::AgentClient;
    let unavailable = no_sign_in;
    #[cfg(windows)]
    {
        match AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
            Ok(agent) => authenticate_with_agent_client(handle, username, agent).await,
            Err(pipe_err) => match AgentClient::connect_pageant().await {
                Ok(agent) => authenticate_with_agent_client(handle, username, agent).await,
                Err(pageant_err) => Err(unavailable(format!("OpenSSH agent: {pipe_err}; Pageant: {pageant_err}"))),
            },
        }
    }
    #[cfg(not(windows))]
    {
        let agent = AgentClient::connect_env().await.map_err(|e| unavailable(e.to_string()))?;
        authenticate_with_agent_client(handle, username, agent).await
    }
}

async fn authenticate_with_agent_client<R>(
    handle: &mut russh::client::Handle<FireSendSshHandler>,
    username: &str,
    mut agent: russh::keys::agent::client::AgentClient<R>,
) -> Result<(), RusshClientError>
where
    R: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let identities = agent
        .request_identities()
        .await
        .map_err(|e| no_sign_in(format!("SSH agent: {e}")))?;
    let mut last_error = None;
    for identity in identities {
        // shortcut: agent certificates are skipped; add authenticate_certificate_with if someone needs them.
        let russh::keys::agent::AgentIdentity::PublicKey { key, .. } = identity else {
            continue;
        };
        let hash_alg = match key.algorithm() {
            russh::keys::Algorithm::Rsa { .. } => handle.best_supported_rsa_hash().await?.flatten(),
            _ => None,
        };
        match handle.authenticate_publickey_with(username, key, hash_alg, &mut agent).await {
            Ok(result) if result.success() => return Ok(()),
            Ok(_) => {}
            Err(e) => last_error = Some(e.to_string()),
        }
    }
    Err(no_sign_in(last_error.map_or("it holds no key the server accepts".into(), |e| format!("SSH agent: {e}"))))
}

fn no_sign_in(detail: String) -> RusshClientError {
    RusshClientError::AuthenticationFailed(format!("No password or key is given or saved for this server, and the SSH agent did not help ({detail})."))
}

#[allow(clippy::too_many_arguments)] // flat connection/transfer parameters mirror the callers; a struct adds churn, not clarity
pub async fn open_russh_session_raw_verified(
    host: &str,
    port: u16,
    username: &str,
    password: Option<&SecretString>,
    private_key: Option<&SecretString>,
    passphrase: Option<&SecretString>,
    db_path: &Path,
    expected_fingerprint: Option<&str>,
) -> Result<Arc<russh::client::Handle<FireSendSshHandler>>, RusshClientError> {
    open_russh_session_configured(
        None,
        host,
        port,
        username,
        password,
        private_key,
        passphrase,
        db_path,
        expected_fingerprint,
        Duration::from_secs(12),
        None,
    )
    .await
}

/// `connect_timeout` bounds the TCP connect and, separately, the SSH handshake. The host-key offer comes from
/// host_key_policy: the pinned key type first; for a legacy row or a supplied fingerprint a refused key is retried
/// once per other key type, offering that type alone (6 handshakes at most), and only the exact key is accepted.
#[allow(clippy::too_many_arguments)] // connect settings (timeout, keepalive, jump hop) are passed through unchanged
async fn open_russh_session_configured(
    keepalive: Option<Duration>,
    host: &str,
    port: u16,
    username: &str,
    password: Option<&SecretString>,
    private_key: Option<&SecretString>,
    passphrase: Option<&SecretString>,
    db_path: &Path,
    expected_fingerprint: Option<&str>,
    connect_timeout: Duration,
    may_sign_in: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<Arc<russh::client::Handle<FireSendSshHandler>>, RusshClientError> {
    use crate::host_key_policy as policy;
    let host_id = app_db::canonical_host_key_id(host, port);
    let pins = policy::load_pins(db_path, &host_id).map_err(RusshClientError::HostKeyDatabaseError)?;
    let allow_sha1 = policy::allow_sha1(db_path, &host_id);
    let mut tried: Vec<String> = Vec::new();
    let mut single: Option<&str> = None;
    let mut refusal: Option<RusshClientError> = None;
    let (mut handle, announced, accepted) = loop {
        let config = firesend_russh_config_offering(keepalive, &policy::attempt_algorithms(&pins, allow_sha1, single));
        let mut handler = FireSendSshHandler::new_with_port(
            db_path.to_path_buf(),
            host.to_string(),
            port,
            expected_fingerprint.map(|s| s.to_string()),
        );
        let announced = handler.learn_announced_keys();
        let typeless_refusal = Arc::clone(&handler.typeless_refusal);
        let accepted = Arc::clone(&handler.accepted);
        let tokio_stream = connect_tuned_tcp_stream(host, port, connect_timeout)
            .await
            .map_err(RusshClientError::ConnectionFailed)?;
        let attempt = tokio::time::timeout(connect_timeout, russh::client::connect_stream(config, tokio_stream, handler))
            .await
            .map_err(|_| {
                RusshClientError::ConnectionFailed(format!(
                    "Connection to {host}:{port} timed out after {}s",
                    connect_timeout.as_secs()
                ))
            })?;
        let refused_type = typeless_refusal.lock().ok().and_then(|slot| slot.clone());
        match attempt {
            Ok(handle) => break (handle, announced, accepted),
            Err(error) => {
                match (&error, refused_type, single) {
                    (RusshClientError::HostKeyMismatch { .. }, Some(answered), _) => tried.push(answered),
                    // A single-type offer the server cannot answer: it has no key of that type.
                    (_, None, Some(offered)) => tried.push(offered.to_string()),
                    _ => return Err(error),
                }
                // The key the user is asked about is the last one shown: only that one can be trusted.
                if refusal.is_none() || matches!(error, RusshClientError::HostKeyMismatch { .. }) {
                    refusal = Some(error);
                }
                single = policy::next_key_type(&tried);
                if single.is_none() {
                    return Err(refusal.expect("set above"));
                }
            }
        }
    };

    if let Some(mut may_sign_in) = may_sign_in {
        may_sign_in.wait_for(|may| *may).await.map_err(|_| RusshClientError::ConnectionFailed("The connection is not needed any more".into()))?;
    }
    authenticate_russh_handle(&mut handle, username, password, private_key, passphrase).await?;
    let handle = Arc::new(handle);
    remember_server_key(&handle, &accepted);
    learn_host_keys(&handle, announced, db_path, host_id);
    Ok(handle)
}

/// The policy offer for a host reached through a ProxyJump tunnel (pinned type first; no retry per key type there).
fn russh_config_for_host(db_path: &Path, host: &str, port: u16, keepalive: Option<Duration>) -> Arc<russh::client::Config> {
    use crate::host_key_policy as policy;
    let host_id = app_db::canonical_host_key_id(host, port);
    let pins = policy::load_pins(db_path, &host_id).unwrap_or_default();
    firesend_russh_config_offering(keepalive, &policy::offered_algorithms(&pins, policy::allow_sha1(db_path, &host_id)))
}

type RusshHandle = Arc<russh::client::Handle<FireSendSshHandler>>;

/// Names the jump host in an error, which otherwise reads as if the server itself had answered.
fn at_jump_host(error: RusshClientError, hop: &crate::ssh_config::JumpHopSpec) -> RusshClientError {
    let named = |text: String| format!("jump host {}:{}: {text}", hop.host, hop.port);
    match error {
        RusshClientError::AuthenticationFailed(text) => RusshClientError::AuthenticationFailed(named(text)),
        RusshClientError::ConnectionFailed(text) => RusshClientError::ConnectionFailed(named(text)),
        other => other,
    }
}

/// Signs in to every jump host, each through the one before it. The last one leads to the target; all of them must be
/// kept as long as the connection behind them.
#[allow(clippy::too_many_arguments)] // flat connection parameters mirror the callers; a struct adds churn, not clarity
async fn open_jump_hosts(
    hops: &[crate::ssh_config::JumpHopSpec],
    username: &str,
    password: Option<&SecretString>,
    private_key: Option<&SecretString>,
    passphrase: Option<&SecretString>,
    db_path: &Path,
    connect_timeout: Duration,
    keepalive: Option<Duration>,
) -> Result<Vec<RusshHandle>, RusshClientError> {
    let mut opened: Vec<RusshHandle> = Vec::new();
    for hop in hops {
        let hop_user = hop.user.as_deref().unwrap_or(username);
        let Some(previous) = opened.last() else {
            let first = open_russh_session_configured(
                keepalive, &hop.host, hop.port, hop_user, password, private_key, passphrase, db_path, None, connect_timeout, None,
            )
            .await
            .map_err(|e| at_jump_host(e, hop))?;
            opened.push(first);
            continue;
        };
        let channel = previous
            .channel_open_direct_tcpip(&hop.host, hop.port as u32, "127.0.0.1", 0)
            .await
            .map_err(|e| RusshClientError::ChannelOpenFailed(format!("ProxyJump to {}:{} failed: {e}", hop.host, hop.port)))?;
        let stream = ReadAhead::new(channel.into_stream());
        let config = russh_config_for_host(db_path, &hop.host, hop.port, keepalive);
        let mut handler = FireSendSshHandler::new_with_port(
            db_path.to_path_buf(),
            hop.host.clone(),
            hop.port,
            None,
        );
        let announced = handler.learn_announced_keys();
        let mut next_handle = tokio::time::timeout(
            connect_timeout,
            russh::client::connect_stream(config, stream, handler),
        )
        .await
        .map_err(|_| RusshClientError::ConnectionFailed(format!("Timed out connecting to ProxyJump hop {}:{}", hop.host, hop.port)))?
        .map_err(|e| host_key_or(e, |e| format!("Failed to connect to ProxyJump hop {}:{}: {e}", hop.host, hop.port)))?;

        authenticate_russh_handle(&mut next_handle, hop_user, password, private_key, passphrase)
            .await
            .map_err(|e| at_jump_host(e, hop))?;
        let next_handle = Arc::new(next_handle);
        learn_host_keys(&next_handle, announced, db_path, app_db::canonical_host_key_id(&hop.host, hop.port));
        opened.push(next_handle);
    }
    Ok(opened)
}

/// The way through jump hosts for the ssh2 engine, which can only work on a socket.
pub(crate) struct JumpTunnel {
    jump_hosts: Vec<RusshHandle>,
    host: String,
    port: u16,
    timeout: Duration,
}

/// Runs `work` on the app's runtime and waits for it; allowed on any thread, unlike `block_on`.
fn wait_for<T: Send + 'static>(work: impl std::future::Future<Output = T> + Send + 'static) -> Result<T, String> {
    let (done, answer) = std::sync::mpsc::channel();
    tauri::async_runtime::spawn(async move {
        let _ = done.send(work.await);
    });
    answer.recv().map_err(|_| "The connection task ended early".to_string())
}

impl JumpTunnel {
    /// `None` when `jump` names no jump host.
    #[allow(clippy::too_many_arguments)] // flat connection parameters mirror the callers; a struct adds churn, not clarity
    pub(crate) fn open(
        jump: &str,
        host: &str,
        port: u16,
        username: &str,
        password: Option<SecretString>,
        private_key: Option<SecretString>,
        passphrase: Option<SecretString>,
        db_path: &Path,
        timeout: Duration,
    ) -> Result<Option<Self>, String> {
        let hops = crate::ssh_config::parse_proxy_jump_chain(jump).map_err(|e| format!("Invalid jump host: {e}"))?;
        if hops.is_empty() {
            return Ok(None);
        }
        let (username, db_path) = (username.to_string(), db_path.to_path_buf());
        let jump_hosts = wait_for(async move {
            let keepalive = Some(Duration::from_secs(20)); // as the transfer pool's default
            open_jump_hosts(&hops, &username, password.as_ref(), private_key.as_ref(), passphrase.as_ref(), &db_path, timeout, keepalive).await
        })?
        .map_err(|e| pool_error_text("ProxyJump connection failed", &e))?;
        Ok(Some(Self { jump_hosts, host: host.to_string(), port, timeout }))
    }

    /// A new connection to the target. The jump hosts stay signed in until it is closed.
    pub(crate) fn connect(&self) -> Result<std::net::TcpStream, String> {
        let pair = || -> std::io::Result<_> {
            let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
            let near = std::net::TcpStream::connect(listener.local_addr()?)?;
            // Another program on this computer may have connected first: only our own end gets through.
            let far = loop {
                let (socket, peer) = listener.accept()?;
                if peer == near.local_addr()? {
                    break socket;
                }
            };
            near.set_nodelay(true)?;
            far.set_nodelay(true)?;
            far.set_nonblocking(true)?;
            Ok((near, far))
        };
        let (near, far) = pair().map_err(|e| format!("The way through the jump host could not be set up: {e}"))?;
        let (jump_hosts, host, port, timeout) = (self.jump_hosts.clone(), self.host.clone(), self.port, self.timeout);
        wait_for(async move {
            let last = jump_hosts.last().ok_or("no jump host")?;
            let channel = tokio::time::timeout(timeout, last.channel_open_direct_tcpip(host.as_str(), port as u32, "127.0.0.1", 0))
                .await
                .map_err(|_| format!("The jump host did not reach {host}:{port} within {} s", timeout.as_secs()))?
                .map_err(|e| format!("The jump host could not connect to {host}:{port}: {e}"))?;
            let far = tokio::net::TcpStream::from_std(far).map_err(|e| e.to_string())?;
            tauri::async_runtime::spawn(async move {
                let _signed_in = jump_hosts;
                let (from_server, mut to_server) = tokio::io::split(ReadAhead::new(channel.into_stream()));
                let (from_app, mut to_app) = far.into_split();
                let mut from_server = tokio::io::BufReader::with_capacity(64 * 1024, from_server);
                let mut from_app = tokio::io::BufReader::with_capacity(64 * 1024, from_app);
                // Either side closing ends both.
                tokio::select! {
                    _ = tokio::io::copy_buf(&mut from_server, &mut to_app) => {}
                    _ = tokio::io::copy_buf(&mut from_app, &mut to_server) => {}
                }
            });
            Ok::<_, String>(())
        })??;
        Ok(near)
    }
}

/// Connects to a target host through an arbitrary chain of ProxyJump bastions.
/// Preserves intermediate bastion handles so that tunnels remain open.
#[allow(clippy::too_many_arguments)] // flat connection/transfer parameters mirror the callers; a struct adds churn, not clarity
pub async fn open_russh_session_with_jump(
    target_host: &str,
    target_port: u16,
    target_username: &str,
    target_password: Option<&SecretString>,
    target_private_key: Option<&SecretString>,
    target_passphrase: Option<&SecretString>,
    proxy_jump: Option<&str>,
    db_path: &Path,
    expected_fingerprint: Option<&str>,
    connect_timeout: Duration,
    keepalive: Option<Duration>,
    may_sign_in: Option<tokio::sync::watch::Receiver<bool>>,
) -> Result<(RusshHandle, Vec<RusshHandle>), RusshClientError> {
    let hops = if let Some(jump) = proxy_jump {
        crate::ssh_config::parse_proxy_jump_chain(jump)
            .map_err(|e| RusshClientError::ConnectionFailed(format!("Invalid ProxyJump: {e}")))?
    } else {
        Vec::new()
    };

    if hops.is_empty() {
        let handle = open_russh_session_configured(
            keepalive,
            target_host,
            target_port,
            target_username,
            target_password,
            target_private_key,
            target_passphrase,
            db_path,
            expected_fingerprint,
            connect_timeout,
            may_sign_in,
        ).await?;
        return Ok((handle, Vec::new()));
    }

    let bastion_handles = open_jump_hosts(
        &hops, target_username, target_password, target_private_key, target_passphrase, db_path, connect_timeout, keepalive,
    )
    .await?;
    let last = bastion_handles.last().expect("at least one hop");

    // Tunnel from final bastion to target
    let target_channel = last
        .channel_open_direct_tcpip(target_host, target_port as u32, "127.0.0.1", 0)
        .await
        .map_err(|e| RusshClientError::ChannelOpenFailed(format!("ProxyJump tunnel to target {target_host}:{target_port} failed: {e}")))?;
    let target_stream = ReadAhead::new(target_channel.into_stream());
    let config = russh_config_for_host(db_path, target_host, target_port, keepalive);
    let mut handler = FireSendSshHandler::new_with_port(
        db_path.to_path_buf(),
        target_host.to_string(),
        target_port,
        expected_fingerprint.map(|s| s.to_string()),
    );
    let announced = handler.learn_announced_keys();
    let accepted = Arc::clone(&handler.accepted);
    let mut target_handle = tokio::time::timeout(
        connect_timeout,
        russh::client::connect_stream(config, target_stream, handler),
    )
    .await
    .map_err(|_| RusshClientError::ConnectionFailed("Timed out connecting to target via ProxyJump".into()))?
    .map_err(|e| host_key_or(e, |e| format!("Failed to connect to target via ProxyJump: {e}")))?;

    authenticate_russh_handle(&mut target_handle, target_username, target_password, target_private_key, target_passphrase).await?;
    let target_handle = Arc::new(target_handle);
    remember_server_key(&target_handle, &accepted);
    learn_host_keys(&target_handle, announced, db_path, app_db::canonical_host_key_id(target_host, target_port));

    Ok((target_handle, bastion_handles))
}

/// A refused host key passes unchanged (its JSON must reach the UI whole); any other error becomes `ConnectionFailed`.
fn host_key_or(err: RusshClientError, context: impl FnOnce(&RusshClientError) -> String) -> RusshClientError {
    match err {
        RusshClientError::HostKeyUnknown { .. } | RusshClientError::HostKeyMismatch { .. } => err,
        other => RusshClientError::ConnectionFailed(context(&other)),
    }
}

/// A channel that also reads while a write waits for the server's permission to send more. russh never wakes such a
/// write when the connection ends, and an uploader that does not read meanwhile would stand still for ever; the end is
/// seen on the reading side. What is read early is kept for the reader.
struct ReadAhead<S> {
    inner: S,
    ahead: std::collections::VecDeque<u8>,
    /// The reader the waiting write took the wake-up from.
    reader: Option<std::task::Waker>,
}

impl<S> ReadAhead<S> {
    fn new(inner: S) -> Self {
        Self { inner, ahead: std::collections::VecDeque::new(), reader: None }
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for ReadAhead<S> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if !this.ahead.is_empty() {
            let (first, _) = this.ahead.as_slices();
            let n = first.len().min(buf.remaining());
            buf.put_slice(&first[..n]);
            this.ahead.drain(..n);
            return std::task::Poll::Ready(Ok(()));
        }
        let polled = std::pin::Pin::new(&mut this.inner).poll_read(cx, buf);
        this.reader = polled.is_pending().then(|| cx.waker().clone());
        polled
    }
}

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for ReadAhead<S> {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<Result<usize, std::io::Error>> {
        use std::task::Poll;
        use tokio::io::AsyncRead;
        let this = self.get_mut();
        let polled = std::pin::Pin::new(&mut this.inner).poll_write(cx, bytes);
        if polled.is_ready() {
            // The wake-up for the next answer may be this write's: the reader has to ask again.
            if let Some(reader) = this.reader.take() {
                reader.wake();
            }
            return polled;
        }
        let mut chunk = [0u8; 4096];
        loop {
            let mut buf = tokio::io::ReadBuf::new(&mut chunk);
            match std::pin::Pin::new(&mut this.inner).poll_read(cx, &mut buf) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(read) => {
                    if let Some(reader) = this.reader.take() {
                        reader.wake();
                    }
                    read?;
                    if buf.filled().is_empty() {
                        return Poll::Ready(Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "The connection was closed")));
                    }
                    this.ahead.extend(buf.filled());
                }
            }
        }
    }

    fn poll_flush(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), std::io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), std::io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// An SFTP channel that counts its requests and answers (every SFTP request gets exactly one answer), so the pool can
/// tell when an answer is still on its way: the channel's next user would take it for its own.
pub struct RusshSftpStream {
    inner: Inner,
    sent: Packets,
    received: Packets,
    /// Its place among the channels of its pooled connection.
    place: Option<Arc<()>>,
}

enum Inner {
    Channel(Box<ReadAhead<russh::ChannelStream<russh::client::Msg>>>),
    /// A part of a channel that small files share.
    Line(crate::sftp_lines::Line),
}

trait Both: tokio::io::AsyncRead + tokio::io::AsyncWrite {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite> Both for T {}

impl Inner {
    fn stream(&mut self) -> std::pin::Pin<&mut (dyn Both + Unpin)> {
        match self {
            Inner::Channel(channel) => std::pin::Pin::new(channel),
            Inner::Line(line) => std::pin::Pin::new(line),
        }
    }
}

impl RusshSftpStream {
    pub fn on_line(line: crate::sftp_lines::Line) -> Self {
        Self { inner: Inner::Line(line), sent: Packets::default(), received: Packets::default(), place: None }
    }

    pub fn is_on(&self, connection: &PooledRusshHandle) -> bool {
        self.place.as_ref().is_some_and(|place| Arc::ptr_eq(place, &connection.channels))
    }

    /// Every request is answered, and no packet is cut off halfway.
    pub(crate) fn in_step(&self) -> bool {
        self.sent.whole == self.received.whole && self.sent.header_len == 0 && self.received.header_len == 0
    }
}

/// Counts the SFTP packets (4 bytes length, then the content) in a stream of bytes.
#[derive(Default)]
struct Packets {
    whole: u64,
    header: [u8; 4],
    header_len: usize,
    left: usize,
}

impl Packets {
    fn feed(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let n = if self.header_len < 4 {
                let n = bytes.len().min(4 - self.header_len);
                self.header[self.header_len..self.header_len + n].copy_from_slice(&bytes[..n]);
                self.header_len += n;
                self.left = u32::from_be_bytes(self.header) as usize;
                n
            } else {
                let n = bytes.len().min(self.left);
                self.left -= n;
                n
            };
            bytes = &bytes[n..];
            if self.header_len == 4 && self.left == 0 {
                self.whole += 1;
                self.header_len = 0;
            }
        }
    }
}

impl tokio::io::AsyncRead for RusshSftpStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let polled = this.inner.stream().poll_read(cx, buf);
        this.received.feed(&buf.filled()[before..]);
        polled
    }
}

impl tokio::io::AsyncWrite for RusshSftpStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<Result<usize, std::io::Error>> {
        let this = self.get_mut();
        let polled = this.inner.stream().poll_write(cx, buf);
        if let std::task::Poll::Ready(Ok(n)) = &polled {
            this.sent.feed(&buf[..*n]);
        }
        polled
    }

    fn poll_flush(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), std::io::Error>> {
        self.get_mut().inner.stream().poll_flush(cx)
    }

    fn poll_shutdown(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), std::io::Error>> {
        self.get_mut().inner.stream().poll_shutdown(cx)
    }
}

/// Opens an SFTP session channel on an authenticated russh connection and returns
/// a bidirectionally streamed `RusshSftpStream`.
pub async fn open_russh_sftp_stream(
    handle: &russh::client::Handle<FireSendSshHandler>,
) -> Result<RusshSftpStream, RusshClientError> {
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| RusshClientError::ChannelOpenFailed(e.to_string()))?;

    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| RusshClientError::ChannelOpenFailed(e.to_string()))?;
    Ok(RusshSftpStream { inner: Inner::Channel(Box::new(ReadAhead::new(channel.into_stream()))), sent: Packets::default(), received: Packets::default(), place: None })
}

static SFTP_REQ_COUNTER: AtomicU32 = AtomicU32::new(1000);

pub fn next_req_id() -> u32 {
    SFTP_REQ_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Opens and initializes an active SFTP session over an authenticated russh connection.
pub async fn open_russh_sftp_session(
    handle: &russh::client::Handle<FireSendSshHandler>,
) -> Result<RusshSftpStream, RusshClientError> {
    let mut stream = open_russh_sftp_stream(handle).await?;
    sftp_init_subsystem_async(&mut stream)
        .await
        .map_err(|e| RusshClientError::ChannelOpenFailed(e.to_string()))?;
    Ok(stream)
}

/// Executes a remote command asynchronously over a channel of its own on one of the pool's connections.
///
/// Wraps the command in `cd -- <cwd> && <command>` if `cwd` is specified, collects
/// stdout/stderr output chunks, and awaits the remote process exit code.
/// Only `Err(Russh)` and `Err(Io)` mean it may have run: after 15 s `Err(Io(TimedOut))`, and it may still be running.
pub async fn russh_remote_exec(
    pool: &Arc<SessionPool>,
    cwd: &str,
    command: &str,
) -> Result<RemoteExecPayload, RusshClientError> {
    let (mut channel, _place) = russh_pool_open_exec(pool).await?;

    let wrapped = if cwd.is_empty() || cwd == "." {
        command.to_string()
    } else {
        format!("cd -- {} && {}", crate::ssh::shell_quote_posix(cwd), command)
    };

    channel
        .exec(true, crate::sftp_pipeline::name_to_bytes(&wrapped).into_owned())
        .await
        .map_err(RusshClientError::Russh)?;

    const KEPT_OUTPUT: usize = 4 * 1024 * 1024;
    let mut output = Vec::new(); // read as text at the end: a packet may end in the middle of a letter
    let mut exit_code: i32 = -1;

    let wait_loop = async {
        while let Some(msg) = channel.wait().await {
            match msg {
                russh::ChannelMsg::Data { data } | russh::ChannelMsg::ExtendedData { data, .. } => {
                    output.extend_from_slice(&data[..data.len().min(KEPT_OUTPUT - output.len())]);
                }
                russh::ChannelMsg::ExitStatus { exit_status } => {
                    exit_code = exit_status as i32;
                }
                russh::ChannelMsg::Close => {
                    break;
                }
                _ => {}
            }
        }
    };

    let ended = tokio::time::timeout(std::time::Duration::from_secs(15), wait_loop).await.is_ok();
    let _ = channel.close().await;
    let output = String::from_utf8_lossy(&output).into_owned();
    if !ended {
        return Err(RusshClientError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("The command did not end within 15 seconds and may still be running on the server. Its output so far:\n{output}"),
        )));
    }
    Ok(RemoteExecPayload { output, exit_code })
}

/// Resolves the canonical remote path via SFTP `SSH_FXP_REALPATH`.
pub async fn russh_remote_realpath<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    path: &str,
) -> Result<String, String> {
    let req_id = next_req_id();
    let mut payload = Vec::new();
    payload.push(SSH_FXP_REALPATH);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string(path, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on realpath: expected {req_id}, got {resp_id}"));
    }
    if msg_type == SSH_FXP_NAME {
        let mut offset = 5;
        if offset + 4 > body.len() {
            return Err("Truncated SSH_FXP_NAME packet".into());
        }
        let count = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
        offset += 4;
        if count >= 1 {
            let real = decode_string(&body, &mut offset)?;
            return Ok(real);
        }
        Ok(path.to_string())
    } else if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        let code = if offset + 4 <= body.len() {
            u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap())
        } else {
            SSH_FX_FAILURE
        };
        offset += 4;
        let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Realpath failure".into());
        Err(format!("SFTP Realpath failed (code {code}): {msg}"))
    } else {
        Err(format!("Unexpected response to SSH_FXP_REALPATH: {msg_type}"))
    }
}

/// Whether `path` exists on the server, links included (`SSH_FXP_LSTAT`). A refused question is an error, never an answer.
pub async fn russh_remote_exists(stream: &mut RusshSftpStream, path: &str) -> Result<bool, String> {
    let req_id = next_req_id();
    let mut payload = vec![SSH_FXP_LSTAT];
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string(path, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;
    let (msg_type, id, body) = read_sftp_packet_async(stream).await?;
    let status = body.get(5..9).map(|b| u32::from_be_bytes(b.try_into().unwrap_or_default()));
    match (msg_type, status) {
        (SSH_FXP_ATTRS, _) if id == req_id => Ok(true),
        (SSH_FXP_STATUS, Some(SSH_FX_NO_SUCH_FILE)) if id == req_id => Ok(false),
        (_, code) => Err(format!("The server does not say whether {path} is there (answer {msg_type}, code {code:?})")),
    }
}

pub(crate) fn type_of_mode(permissions: Option<u32>) -> &'static str {
    match permissions.unwrap_or(0) {
        mode if crate::ssh::is_dir_mode(mode) => "d",
        mode if crate::ssh::is_special_mode(mode) => "s",
        _ => "f",
    }
}

/// Retrieves metadata and attributes for a remote path via SFTP `SSH_FXP_STAT`.
pub async fn russh_remote_stat(
    stream: &mut RusshSftpStream,
    remote_path: &str,
) -> Result<RemoteStat, String> {
    Ok(stat_of(remote_path, &russh_remote_attrs(stream, remote_path).await?))
}

pub(crate) const NO_SIZE: &str = "The server does not say how big this file is, so FireSend cannot tell whether it has all of it.";

/// `russh_remote_stat` of a file that is about to be read: without a size it would look empty, and saving it would empty it.
pub(crate) async fn russh_remote_file_stat(stream: &mut RusshSftpStream, remote_path: &str) -> Result<RemoteStat, String> {
    let attrs = russh_remote_attrs(stream, remote_path).await?;
    let stat = stat_of(remote_path, &attrs);
    if attrs.size.is_none() && stat.entry_type == "f" {
        return Err(NO_SIZE.into());
    }
    Ok(stat)
}

fn stat_of(remote_path: &str, attrs: &crate::sftp_pipeline::SftpAttrs) -> RemoteStat {
    RemoteStat {
        path: remote_path.to_string(),
        entry_type: type_of_mode(attrs.permissions).to_string(),
        size: attrs.size.unwrap_or_default(),
        mtime: attrs.mtime.map(|v| v as i64).unwrap_or_default(),
        permissions: attrs.permissions.map(|p| p & 0o7777),
        permissions_octal: attrs.permissions.map(|p| format!("{:04o}", p & 0o7777)),
        uid: attrs.uid,
        gid: attrs.gid,
    }
}

/// What the server says about a path: a size it does not tell is not 0.
pub(crate) async fn russh_remote_attrs(stream: &mut RusshSftpStream, remote_path: &str) -> Result<crate::sftp_pipeline::SftpAttrs, String> {
    let req_id = next_req_id();
    let mut payload = Vec::new();
    payload.push(SSH_FXP_STAT);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string(remote_path, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on stat: expected {req_id}, got {resp_id}"));
    }
    if msg_type == SSH_FXP_ATTRS {
        decode_attrs(&body, &mut 5)
    } else if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        let code = if offset + 4 <= body.len() {
            u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap())
        } else {
            SSH_FX_FAILURE
        };
        offset += 4;
        let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Stat failure".into());
        Err(format!("SFTP Stat failed (code {code}): {msg}"))
    } else {
        Err(format!("Unexpected response to SSH_FXP_STAT: {msg_type}"))
    }
}

/// Lists remote directory entries via SFTP `SSH_FXP_OPENDIR` and repeated `SSH_FXP_READDIR`.
/// Lists remote directory entries via SFTP `SSH_FXP_OPENDIR` and repeated `SSH_FXP_READDIR`.
pub async fn russh_remote_list(
    stream: &mut RusshSftpStream,
    remote_path: &str,
) -> Result<RemoteListPayload, String> {
    russh_remote_list_fast(stream, remote_path, true).await
}

/// READDIRs kept in flight for a folder once it turns out big.
const LIST_READDIR_WINDOW: usize = 32;

pub async fn russh_remote_list_fast<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    remote_path: &str,
    resolve_realpath: bool,
) -> Result<RemoteListPayload, String> {
    let (payload, dir_handle) = list_and_leave_open(stream, remote_path, resolve_realpath).await?;
    let _ = sftp_close_remote_handle_async(stream, next_req_id(), &dir_handle).await;
    Ok(payload)
}

/// `russh_remote_list` for whoever waits for the names: the folder is closed after they have them, which saves a round
/// trip each time a folder is opened. The channel goes back to its pool when the server has answered.
pub async fn russh_remote_list_quick(mut stream: PooledRusshSftpStream, remote_path: &str) -> Result<RemoteListPayload, String> {
    let (payload, dir_handle) = match list_and_leave_open(&mut *stream, remote_path, true).await {
        Ok(listed) => listed,
        Err(err) => {
            // An answer nobody can read may leave the folder open.
            stream.discard();
            return Err(err);
        }
    };
    tokio::spawn(async move {
        if crate::sftp_pipeline::close_in_time(&mut *stream, next_req_id(), &dir_handle).await.is_err() {
            stream.discard();
        }
    });
    Ok(payload)
}

/// The names in a folder and its handle, which the caller closes. After an error nothing is left open.
async fn list_and_leave_open<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    remote_path: &str,
    resolve_realpath: bool,
) -> Result<(RemoteListPayload, Vec<u8>), String> {
    // An absolute path opens the same folder before and after REALPATH, so both go out in one round trip.
    let realpath_id = (resolve_realpath && remote_path.starts_with('/')).then(next_req_id);
    let mut real_path = if resolve_realpath && realpath_id.is_none() {
        russh_remote_realpath(stream, remote_path)
            .await
            .unwrap_or_else(|_| remote_path.to_string())
    } else {
        remote_path.to_string()
    };

    let open_req_id = next_req_id();
    let mut batch = Vec::with_capacity(64 + 2 * real_path.len());
    if let Some(id) = realpath_id {
        let mut payload = vec![SSH_FXP_REALPATH];
        payload.extend_from_slice(&id.to_be_bytes());
        encode_string(remote_path, &mut payload);
        write_sftp_packet_unflushed(&mut batch, &payload)?;
    }
    let mut payload = Vec::with_capacity(16 + real_path.len());
    payload.push(SSH_FXP_OPENDIR);
    payload.extend_from_slice(&open_req_id.to_be_bytes());
    encode_string(&real_path, &mut payload);
    write_sftp_packet_unflushed(&mut batch, &payload)?;
    stream.write_all(&batch).await.map_err(|e| format!("Write error: {e}"))?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let mut frame_buf = Vec::with_capacity(65536);
    let mut open_frame = Vec::with_capacity(512);
    let mut msg_type = None;
    let mut realpath_pending = realpath_id.is_some();
    while msg_type.is_none() || realpath_pending {
        frame_buf.clear();
        let (resp_type, resp_id) = crate::sftp_pipeline::read_sftp_frame_zero_copy(stream, &mut frame_buf).await?;
        if realpath_pending && Some(resp_id) == realpath_id {
            realpath_pending = false;
            // A failed REALPATH keeps the path as given, like the single-request path.
            let mut offset = 13;
            if resp_type == SSH_FXP_NAME && frame_buf.get(9..13).is_some_and(|c| c != [0, 0, 0, 0]) {
                if let Ok(real) = decode_string(&frame_buf, &mut offset) {
                    real_path = real;
                }
            }
        } else if resp_id == open_req_id && msg_type.is_none() {
            msg_type = Some(resp_type);
            std::mem::swap(&mut open_frame, &mut frame_buf);
        } else {
            return Err(format!("Request ID mismatch on opendir: expected {open_req_id}, got {resp_id}"));
        }
    }
    let msg_type = msg_type.unwrap_or_default();
    frame_buf = open_frame;

    let dir_handle = if msg_type == SSH_FXP_HANDLE {
        let mut offset = 9; // 4-byte len + 1-byte type + 4-byte req_id
        decode_bytes(&frame_buf, &mut offset)?
    } else if msg_type == SSH_FXP_STATUS {
        let mut offset = 9;
        let code = if offset + 4 <= frame_buf.len() {
            u32::from_be_bytes(frame_buf[offset..offset + 4].try_into().unwrap())
        } else {
            SSH_FX_FAILURE
        };
        offset += 4;
        let msg = decode_string(&frame_buf, &mut offset).unwrap_or_else(|_| "Opendir failure".into());
        return Err(format!("SFTP Opendir failed (code {code}): {msg}"));
    } else {
        return Err(format!("Unexpected response to SSH_FXP_OPENDIR: {msg_type}"));
    };

    let mut target_inflight = 2usize;
    let mut inflight_readdir: std::collections::VecDeque<u32> = std::collections::VecDeque::with_capacity(10);
    let mut batch_buf = Vec::with_capacity(512);

    for _ in 0..target_inflight {
        let req_id = next_req_id();
        let mut pkt = Vec::with_capacity(9 + dir_handle.len());
        pkt.push(SSH_FXP_READDIR);
        pkt.extend_from_slice(&req_id.to_be_bytes());
        encode_bytes(&dir_handle, &mut pkt);
        let _ = write_sftp_packet_unflushed(&mut batch_buf, &pkt);
        inflight_readdir.push_back(req_id);
    }
    stream.write_all(&batch_buf).await.map_err(|e| format!("Write error: {e}"))?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let mut list = Vec::with_capacity(512);
    #[allow(unused_assignments)]
    let mut eof_seen = false;

    while let Some(expected_id) = inflight_readdir.pop_front() {
        frame_buf.clear();
        let (resp_msg_type, resp_read_id) =
            crate::sftp_pipeline::read_sftp_frame_zero_copy(stream, &mut frame_buf).await?;
        if resp_read_id != expected_id {
            let _ = sftp_close_remote_handle_async(stream, next_req_id(), &dir_handle).await;
            return Err(format!("Request ID mismatch on readdir: expected {expected_id}, got {resp_read_id}"));
        }

        if resp_msg_type == SSH_FXP_NAME {
            let mut offset = 9;
            if offset + 4 > frame_buf.len() {
                let _ = sftp_close_remote_handle_async(stream, next_req_id(), &dir_handle).await;
                return Err("Truncated SSH_FXP_NAME packet in readdir".into());
            }
            let count = u32::from_be_bytes(frame_buf[offset..offset + 4].try_into().unwrap());
            offset += 4;

            // A big folder (OpenSSH answers 100 names per READDIR): keep many READDIRs in flight, so 10,000 names
            // take a few round trips; the extra ones past the end only answer EOF.
            if count >= 64 && target_inflight < LIST_READDIR_WINDOW {
                target_inflight = LIST_READDIR_WINDOW;
            } else if count < 32 {
                target_inflight = 1;
            }

            for _ in 0..count {
                let name = decode_string(&frame_buf, &mut offset)?;
                let _longname = decode_string(&frame_buf, &mut offset)?;
                let attrs = decode_attrs(&frame_buf, &mut offset)?;
                if name == "." || name == ".." {
                    continue;
                }
                let full_path = if real_path.ends_with('/') {
                    format!("{real_path}{name}")
                } else {
                    format!("{real_path}/{name}")
                };
                let perm = attrs.permissions.unwrap_or(0);
                let entry_type = if crate::ssh::is_dir_mode(perm) { "d".to_string() } else { "f".to_string() };
                list.push(RemoteEntry {
                    is_hidden: name.starts_with('.'),
                    name,
                    entry_type,
                    path: full_path,
                    size: attrs.size.unwrap_or_default(),
                    mtime: attrs.mtime.map(|v| v as i64).unwrap_or_default(),
                    permissions: attrs.permissions.map(|p| p & 0o7777),
                    permissions_octal: attrs.permissions.map(|p| format!("{:04o}", p & 0o7777)),
                    uid: attrs.uid,
                    gid: attrs.gid,
                });
            }

            let low_watermark = (target_inflight / 2).max(1);
            if !eof_seen && inflight_readdir.len() < low_watermark {
                batch_buf.clear();
                while inflight_readdir.len() < target_inflight {
                    let req_id = next_req_id();
                    let mut pkt = Vec::with_capacity(9 + dir_handle.len());
                    pkt.push(SSH_FXP_READDIR);
                    pkt.extend_from_slice(&req_id.to_be_bytes());
                    encode_bytes(&dir_handle, &mut pkt);
                    let _ = write_sftp_packet_unflushed(&mut batch_buf, &pkt);
                    inflight_readdir.push_back(req_id);
                }
                if !batch_buf.is_empty() {
                    stream.write_all(&batch_buf).await.map_err(|e| format!("Write error: {e}"))?;
                    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;
                }
            }
        } else if resp_msg_type == SSH_FXP_STATUS {
            let mut offset = 9;
            let code = if offset + 4 <= frame_buf.len() {
                u32::from_be_bytes(frame_buf[offset..offset + 4].try_into().unwrap())
            } else {
                SSH_FX_FAILURE
            };
            if code == SSH_FX_EOF {
                eof_seen = true;
                while inflight_readdir.pop_front().is_some() {
                    frame_buf.clear();
                    let _ = crate::sftp_pipeline::read_sftp_frame_zero_copy(stream, &mut frame_buf).await;
                }
                break;
            }
            offset += 4;
            let msg = decode_string(&frame_buf, &mut offset).unwrap_or_else(|_| "Readdir error".into());
            // Every answer is read before this returns: a leftover one would go to the channel's next user.
            while inflight_readdir.pop_front().is_some() {
                frame_buf.clear();
                crate::sftp_pipeline::read_sftp_frame_zero_copy(stream, &mut frame_buf).await?;
            }
            let _ = sftp_close_remote_handle_async(stream, next_req_id(), &dir_handle).await;
            return Err(format!("SFTP Readdir failed (code {code}): {msg}"));
        } else {
            let _ = sftp_close_remote_handle_async(stream, next_req_id(), &dir_handle).await;
            return Err(format!("Unexpected response to SSH_FXP_READDIR: {resp_msg_type}"));
        }
    }

    let _ = eof_seen;
    Ok((RemoteListPayload { list, real_path }, dir_handle))
}

/// A walked folder tree. `unreadable`: folders below the root whose listing was refused or broke off, with the reason;
/// what is in them is unknown, never "nothing".
#[derive(Default)]
pub struct RemoteTree {
    pub entries: Vec<RemoteEntry>,
    pub unreadable: Vec<(String, String)>,
}

/// What a walk does with the entry it just read.
#[derive(Clone, Copy, PartialEq)]
pub enum Visit {
    Keep,
    Skip,
    /// Skip it and end the walk. Answers still under way are read, so the channel stays usable.
    Stop,
}

/// The whole tree below `root_path`.
pub async fn russh_walk_tree_multiplexed_bfs<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    root_path: &str,
) -> Result<RemoteTree, String> {
    russh_walk_tree_visit(stream, root_path, |_| Visit::Keep).await
}

/// Multi-channel multiplexed SFTP BFS tree crawler. A link is listed ("l") and never entered; "s" is a pipe,
/// socket or device, which must not be opened (reading a pipe never ends).
/// Concurrently keeps up to 32 open directories and pipelines readdir requests on a single stream.
pub async fn russh_walk_tree_visit<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    root_path: &str,
    mut visit: impl FnMut(&RemoteEntry) -> Visit,
) -> Result<RemoteTree, String> {
    russh_walk_tree_folders(stream, root_path, |entry, _| visit(entry), |_, _| {}).await
}

/// `russh_walk_tree_visit` for a caller that works folder by folder while the walk runs ahead: `visit` also gets the
/// attributes as sent, and `done` is told each folder whose entries were all visited, with the error if it broke off.
pub async fn russh_walk_tree_folders<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    root_path: &str,
    mut visit: impl FnMut(&RemoteEntry, &crate::sftp_pipeline::SftpAttrs) -> Visit,
    mut done: impl FnMut(&str, Option<&str>),
) -> Result<RemoteTree, String> {
    enum ReqKind {
        Opendir(String),
        Readdir { handle: Vec<u8> },
        Close,
    }

    struct DirHandleState {
        dir_path: String,
        inflight_readdir: usize,
        /// Requests to keep on their way, more once the folder turns out big: each answer holds about 100 names.
        ahead: usize,
        eof_seen: bool,
    }

    let root = root_path.trim_end_matches('/').to_string();
    let root_str = if root.is_empty() { "/".to_string() } else { root };

    let mut pending_dirs: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    pending_dirs.push_back(root_str.clone());

    let mut req_map: std::collections::HashMap<u32, ReqKind> = std::collections::HashMap::new();
    let mut active_handles: std::collections::HashMap<Vec<u8>, DirHandleState> = std::collections::HashMap::new();
    let mut inflight_opendirs = 0usize;

    let mut results: Vec<RemoteEntry> = Vec::with_capacity(1024);
    let mut unreadable: Vec<(String, String)> = Vec::new();
    let mut stopped = false;
    let status = |frame: &[u8]| {
        let code = frame.get(9..13).map_or(SSH_FX_FAILURE, |b| u32::from_be_bytes(b.try_into().unwrap()));
        (code, decode_string(frame, &mut 13).unwrap_or_default())
    };
    let mut batch_buf = Vec::with_capacity(16384);
    let mut frame_buf = Vec::with_capacity(65536);

    // Initial burst of opendirs (up to 32)
    while inflight_opendirs + active_handles.len() < 32 {
        if let Some(dir) = pending_dirs.pop_front() {
            let req_id = next_req_id();
            let mut pkt = Vec::with_capacity(16 + dir.len());
            pkt.push(SSH_FXP_OPENDIR);
            pkt.extend_from_slice(&req_id.to_be_bytes());
            encode_string(&dir, &mut pkt);
            let _ = write_sftp_packet_unflushed(&mut batch_buf, &pkt);
            req_map.insert(req_id, ReqKind::Opendir(dir));
            inflight_opendirs += 1;
        } else {
            break;
        }
    }

    if !batch_buf.is_empty() {
        stream.write_all(&batch_buf).await.map_err(|e| format!("Write error: {e}"))?;
        stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;
        batch_buf.clear();
    }

    while !req_map.is_empty() {
        frame_buf.clear();
        let (msg_type, resp_id) =
            crate::sftp_pipeline::read_sftp_frame_zero_copy(stream, &mut frame_buf).await?;

        let req_kind = match req_map.remove(&resp_id) {
            Some(k) => k,
            None => continue,
        };

        match req_kind {
            ReqKind::Opendir(dir_path) => {
                inflight_opendirs = inflight_opendirs.saturating_sub(1);
                if msg_type == SSH_FXP_HANDLE {
                    let mut offset = 9;
                    let handle = decode_bytes(&frame_buf, &mut offset)?;
                    active_handles.insert(
                        handle.clone(),
                        DirHandleState {
                            dir_path: dir_path.clone(),
                            inflight_readdir: 2,
                            ahead: 2,
                            eof_seen: false,
                        },
                    );
                    // Send 2 initial readdir packets for this handle
                    for _ in 0..2 {
                        let r_id = next_req_id();
                        let mut pkt = Vec::with_capacity(9 + handle.len());
                        pkt.push(SSH_FXP_READDIR);
                        pkt.extend_from_slice(&r_id.to_be_bytes());
                        encode_bytes(&handle, &mut pkt);
                        let _ = write_sftp_packet_unflushed(&mut batch_buf, &pkt);
                        req_map.insert(r_id, ReqKind::Readdir { handle: handle.clone() });
                    }
                } else {
                    let (code, msg) = status(&frame_buf);
                    let error = format!("SFTP Opendir failed for {dir_path} (code {code}): {msg}");
                    done(&dir_path, Some(&error));
                    unreadable.push((dir_path, error));
                }
            }
            ReqKind::Readdir { handle } => {
                let mut should_close = false;
                if let Some(state) = active_handles.get_mut(&handle) {
                    state.inflight_readdir = state.inflight_readdir.saturating_sub(1);

                    if msg_type == SSH_FXP_NAME {
                        let mut offset = 9;
                        if offset + 4 <= frame_buf.len() {
                            let count = u32::from_be_bytes(frame_buf[offset..offset + 4].try_into().unwrap());
                            offset += 4;
                            if count >= 64 {
                                state.ahead = LIST_READDIR_WINDOW;
                            }
                            for _ in 0..count {
                                let name = decode_string(&frame_buf, &mut offset)?;
                                decode_string(&frame_buf, &mut offset)?; // the long name
                                let attrs = decode_attrs(&frame_buf, &mut offset)?;
                                if name == "." || name == ".." {
                                    continue;
                                }
                                let full_path = if state.dir_path.ends_with('/') {
                                    format!("{}{name}", state.dir_path)
                                } else {
                                    format!("{}/{name}", state.dir_path)
                                };
                                let perm = attrs.permissions.unwrap_or(0);
                                let is_dir = crate::ssh::is_dir_mode(perm);
                                let entry_type = if is_dir {
                                    pending_dirs.push_back(full_path.clone());
                                    "d"
                                } else if perm & 0o170000 == 0o120000 {
                                    "l"
                                } else if crate::ssh::is_special_mode(perm) {
                                    "s"
                                } else {
                                    "f"
                                };
                                let entry = RemoteEntry {
                                    is_hidden: name.starts_with('.'),
                                    name,
                                    entry_type: entry_type.into(),
                                    path: full_path,
                                    size: attrs.size.unwrap_or_default(),
                                    mtime: attrs.mtime.map(|v| v as i64).unwrap_or_default(),
                                    permissions: attrs.permissions.map(|p| p & 0o7777),
                                    permissions_octal: attrs.permissions.map(|p| format!("{:04o}", p & 0o7777)),
                                    uid: attrs.uid,
                                    gid: attrs.gid,
                                };
                                match visit(&entry, &attrs) {
                                    Visit::Keep => results.push(entry),
                                    Visit::Skip => {}
                                    Visit::Stop => {
                                        stopped = true;
                                        break;
                                    }
                                }
                            }
                        }
                        if stopped {
                            pending_dirs.clear();
                            state.eof_seen = true;
                        }
                        // A small folder has probably ended: one more question would only hold up the end of the scan.
                        let ask = state.ahead == LIST_READDIR_WINDOW || state.inflight_readdir == 0;
                        while ask && !state.eof_seen && state.inflight_readdir < state.ahead {
                            let r_id = next_req_id();
                            let mut pkt = Vec::with_capacity(9 + handle.len());
                            pkt.push(SSH_FXP_READDIR);
                            pkt.extend_from_slice(&r_id.to_be_bytes());
                            encode_bytes(&handle, &mut pkt);
                            let _ = write_sftp_packet_unflushed(&mut batch_buf, &pkt);
                            req_map.insert(r_id, ReqKind::Readdir { handle: handle.clone() });
                            state.inflight_readdir += 1;
                        }
                    } else {
                        let (code, msg) = status(&frame_buf);
                        // Only EOF ends a listing; after the first end or error the other request in flight says nothing new.
                        if !state.eof_seen && !(msg_type == SSH_FXP_STATUS && code == SSH_FX_EOF) {
                            let error = format!("SFTP Readdir failed for {} (code {code}): {msg}", state.dir_path);
                            unreadable.push((state.dir_path.clone(), error));
                        }
                        state.eof_seen = true;
                    }

                    if state.eof_seen && state.inflight_readdir == 0 {
                        should_close = true;
                    }
                }
                if should_close {
                    if let Some(folder) = active_handles.remove(&handle).filter(|_| !stopped) {
                        let broke_off = unreadable.iter().rev().find(|(dir, _)| *dir == folder.dir_path);
                        done(&folder.dir_path, broke_off.map(|(_, error)| error.as_str()));
                    }
                    let c_id = next_req_id();
                    let mut pkt = Vec::with_capacity(9 + handle.len());
                    pkt.push(SSH_FXP_CLOSE);
                    pkt.extend_from_slice(&c_id.to_be_bytes());
                    encode_bytes(&handle, &mut pkt);
                    let _ = write_sftp_packet_unflushed(&mut batch_buf, &pkt);
                    req_map.insert(c_id, ReqKind::Close);
                }
            }
            ReqKind::Close => {}
        }

        while inflight_opendirs + active_handles.len() < 32 {
            if let Some(dir) = pending_dirs.pop_front() {
                let req_id = next_req_id();
                let mut pkt = Vec::with_capacity(16 + dir.len());
                pkt.push(SSH_FXP_OPENDIR);
                pkt.extend_from_slice(&req_id.to_be_bytes());
                encode_string(&dir, &mut pkt);
                let _ = write_sftp_packet_unflushed(&mut batch_buf, &pkt);
                req_map.insert(req_id, ReqKind::Opendir(dir));
                inflight_opendirs += 1;
            } else {
                break;
            }
        }

        if !batch_buf.is_empty() {
            stream.write_all(&batch_buf).await.map_err(|e| format!("Write error: {e}"))?;
            stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;
            batch_buf.clear();
        }
    }

    // Every request is answered here, so the stream stays usable.
    if let Some((_, error)) = unreadable.iter().find(|(dir, _)| *dir == root_str) {
        return Err(error.clone());
    }
    Ok(RemoteTree { entries: results, unreadable })
}

/// Creates a new remote directory via SFTP `SSH_FXP_MKDIR` with permissions `0o755`.
pub async fn russh_remote_mkdir(
    stream: &mut RusshSftpStream,
    remote_path: &str,
    new_dir_name: &str,
) -> Result<serde_json::Value, String> {
    let target = if remote_path.ends_with('/') {
        format!("{remote_path}{new_dir_name}")
    } else {
        format!("{remote_path}/{new_dir_name}")
    };

    let req_id = next_req_id();
    let mut payload = Vec::new();
    payload.push(SSH_FXP_MKDIR);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string(&target, &mut payload);
    encode_attrs_permissions(0o755, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on mkdir: expected {req_id}, got {resp_id}"));
    }
    if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        let code = if offset + 4 <= body.len() {
            u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap())
        } else {
            SSH_FX_FAILURE
        };
        if code == SSH_FX_OK {
            return Ok(serde_json::json!({ "path": target }));
        }
        offset += 4;
        let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Mkdir failure".into());
        Err(format!("SFTP Mkdir failed (code {code}): {msg}"))
    } else {
        Err(format!("Unexpected response to SSH_FXP_MKDIR: {msg_type}"))
    }
}

/// Creates a directory at the exact specified path.
pub async fn russh_remote_mkdir_path(
    stream: &mut RusshSftpStream,
    target_path: &str,
) -> Result<(), String> {
    let req_id = next_req_id();
    let mut payload = Vec::new();
    payload.push(SSH_FXP_MKDIR);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string(target_path, &mut payload);
    encode_attrs_permissions(0o755, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on mkdir: expected {req_id}, got {resp_id}"));
    }
    if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        let code = if offset + 4 <= body.len() {
            u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap())
        } else {
            SSH_FX_FAILURE
        };
        if code == SSH_FX_OK {
            return Ok(());
        }
        offset += 4;
        let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Mkdir failure".into());
        Err(format!("SFTP Mkdir failed (code {code}): {msg}"))
    } else {
        Err(format!("Unexpected response to SSH_FXP_MKDIR: {msg_type}"))
    }
}

/// Creates `remote_dir` and every folder above it; an error when it is not there afterwards.
pub async fn russh_create_remote_parent_dirs(
    stream: &mut RusshSftpStream,
    remote_dir: &str,
) -> Result<(), String> {
    let normalized = crate::ssh::normalize_remote_path(remote_dir);
    if russh_remote_stat(stream, &normalized).await.is_ok_and(|stat| stat.entry_type == "d") {
        return Ok(());
    }
    let is_absolute = normalized.starts_with('/');
    let mut acc = String::new();
    if is_absolute {
        acc.push('/');
    }

    let mut last = Ok(());
    for component in normalized.split('/').filter(|part| !part.is_empty()) {
        if !acc.is_empty() && !acc.ends_with('/') {
            acc.push('/');
        }
        acc.push_str(component);
        last = russh_remote_mkdir_path(stream, &acc).await;
    }
    match last {
        Err(err) if !russh_remote_stat(stream, &normalized).await.is_ok_and(|stat| stat.entry_type == "d") => {
            Err(format!("Could not create the folder {normalized}: {err}"))
        }
        _ => Ok(()),
    }
}

/// Renames a remote file or directory via SFTP `SSH_FXP_RENAME`.
pub async fn russh_remote_rename(
    stream: &mut RusshSftpStream,
    remote_path: &str,
    old_name: &str,
    new_name: &str,
) -> Result<serde_json::Value, String> {
    let old_target = if remote_path.ends_with('/') {
        format!("{remote_path}{old_name}")
    } else {
        format!("{remote_path}/{old_name}")
    };
    let new_target = if remote_path.ends_with('/') {
        format!("{remote_path}{new_name}")
    } else {
        format!("{remote_path}/{new_name}")
    };
    // The protocol refuses a name in use, but some servers replace that file. (Letter case only: it may be the same file.)
    if old_name.to_lowercase() != new_name.to_lowercase() && russh_remote_exists(stream, &new_target).await? {
        return Err(crate::ssh::name_in_use(new_name));
    }

    let req_id = next_req_id();
    let mut payload = Vec::new();
    payload.push(SSH_FXP_RENAME);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string(&old_target, &mut payload);
    encode_string(&new_target, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on rename: expected {req_id}, got {resp_id}"));
    }
    if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        let code = if offset + 4 <= body.len() {
            u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap())
        } else {
            SSH_FX_FAILURE
        };
        if code == SSH_FX_OK {
            return Ok(serde_json::json!({ "path": new_target }));
        }
        offset += 4;
        let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Rename failure".into());
        Err(format!("SFTP Rename failed (code {code}): {msg}"))
    } else {
        Err(format!("Unexpected response to SSH_FXP_RENAME: {msg_type}"))
    }
}

/// Renames `old_path` to `new_path`, replacing a file there the way uploads finalize
/// (`transfer::upload::framed_rename_direct`: posix-rename, else move the old file aside and put it back on
/// failure). Never removes what is at `new_path`; a folder there is refused and left alone.
pub async fn russh_remote_rename_direct(
    stream: &mut RusshSftpStream,
    old_path: &str,
    new_path: &str,
) -> Result<(), String> {
    // Moving a folder aside (or posix-renaming onto an empty one) would replace it; REMOVE never could.
    if matches!(russh_remote_stat(stream, new_path).await, Ok(stat) if stat.entry_type == "d") {
        return Err(format!("SFTP Rename failed: {new_path} is a folder on the server; nothing was renamed."));
    }
    crate::transfer::upload::framed_rename_direct(stream, &mut Vec::new(), old_path, new_path).await
}

/// Puts our finished temp in the place of `path`, like `russh_remote_rename_direct`. A file that is already there keeps its
/// permissions: with those of a new file a private one could be read by everyone and a script could not be run any more.
pub async fn russh_remote_replace(stream: &mut RusshSftpStream, temp: &str, path: &str) -> Result<(), String> {
    if let Some(mode) = russh_remote_stat(stream, path).await.ok().filter(|stat| stat.entry_type != "d").and_then(|stat| stat.permissions) {
        // A server that refuses it (or knows no permissions) still gets the file.
        let _ = crate::transfer::upload::framed_status_request(stream, &mut Vec::new(), |id, payload| {
            payload.push(crate::viewer::SSH_FXP_SETSTAT);
            payload.extend_from_slice(&id.to_be_bytes());
            encode_string(temp, payload);
            crate::sftp_pipeline::encode_attrs_permissions(mode & 0o777, payload);
        })
        .await?;
    }
    russh_remote_rename_direct(stream, temp, path).await
}

/// Removes a single remote file via SFTP `SSH_FXP_REMOVE`.
pub async fn russh_remote_remove_file(
    stream: &mut RusshSftpStream,
    path: &str,
) -> Result<(), String> {
    let req_id = next_req_id();
    let mut payload = Vec::new();
    payload.push(SSH_FXP_REMOVE);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string(path, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on remove: expected {req_id}, got {resp_id}"));
    }
    if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        let code = if offset + 4 <= body.len() {
            u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap())
        } else {
            SSH_FX_FAILURE
        };
        if code == SSH_FX_OK {
            return Ok(());
        }
        offset += 4;
        let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Remove failure".into());
        Err(format!("SFTP Remove failed (code {code}): {msg}"))
    } else {
        Err(format!("Unexpected response to SSH_FXP_REMOVE: {msg_type}"))
    }
}

/// Free bytes on the file system that holds `path` (`statvfs@openssh.com`). Not every server offers it: then an error.
pub async fn russh_remote_free_bytes(stream: &mut RusshSftpStream, path: &str) -> Result<u64, String> {
    const SSH_FXP_EXTENDED: u8 = 200;
    const SSH_FXP_EXTENDED_REPLY: u8 = 201;
    let req_id = next_req_id();
    let mut payload = vec![SSH_FXP_EXTENDED];
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string("statvfs@openssh.com", &mut payload);
    encode_string(path, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;
    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    // f_bsize, f_frsize, f_blocks, f_bfree, f_bavail, ...
    let field = |n: usize| body.get(5 + 8 * n..13 + 8 * n).and_then(|b| b.try_into().ok()).map(u64::from_be_bytes);
    match (field(1), field(4)) {
        (Some(unit), Some(free)) if msg_type == SSH_FXP_EXTENDED_REPLY && resp_id == req_id => Ok(unit.saturating_mul(free)),
        _ => Err(format!("The server does not tell its free space (answer {msg_type})")),
    }
}

/// Removes an empty remote directory via SFTP `SSH_FXP_RMDIR`.
pub async fn russh_remote_rmdir(
    stream: &mut RusshSftpStream,
    path: &str,
) -> Result<(), String> {
    let req_id = next_req_id();
    let mut payload = Vec::new();
    payload.push(SSH_FXP_RMDIR);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string(path, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on rmdir: expected {req_id}, got {resp_id}"));
    }
    if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        let code = if offset + 4 <= body.len() {
            u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap())
        } else {
            SSH_FX_FAILURE
        };
        if code == SSH_FX_OK {
            return Ok(());
        }
        offset += 4;
        let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Rmdir failure".into());
        Err(format!("SFTP Rmdir failed (code {code}): {msg}"))
    } else {
        Err(format!("Unexpected response to SSH_FXP_RMDIR: {msg_type}"))
    }
}

/// Deletes multiple remote files concurrently using pipelined SSH_FXP_REMOVE in bursts of up to 64.
pub async fn russh_remote_remove_files_pipelined(
    stream: &mut RusshSftpStream,
    paths: &[String],
) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }

    const BATCH_SIZE: usize = 64;
    let mut stream_read_buf = Vec::with_capacity(65536);
    for chunk in paths.chunks(BATCH_SIZE) {
        let mut burst_buf = Vec::new();
        let mut req_ids = Vec::with_capacity(chunk.len());

        for path in chunk {
            let req_id = next_req_id();
            req_ids.push(req_id);
            let mut payload = Vec::new();
            payload.push(SSH_FXP_REMOVE);
            payload.extend_from_slice(&req_id.to_be_bytes());
            encode_string(path, &mut payload);
            let _ = write_sftp_packet_unflushed(&mut burst_buf, &payload);
        }

        stream.write_all(&burst_buf).await.map_err(|e| format!("Remove burst write error: {e}"))?;
        stream.flush().await.map_err(|e| format!("Remove burst flush error: {e}"))?;

        // Every answer is read, also after a refusal: one left over would answer the channel's next request.
        let mut refused = None;
        for _ in &req_ids {
            let (msg_type, _, body) = read_sftp_packet_framed(stream, &mut stream_read_buf).await?;
            if msg_type == SSH_FXP_STATUS {
                let code = if body.len() >= 9 {
                    u32::from_be_bytes(body[5..9].try_into().unwrap_or([0, 0, 0, 1]))
                } else {
                    1
                };
                if code != SSH_FX_OK && code != SSH_FX_NO_SUCH_FILE {
                    let mut offset = 9;
                    let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Remove failure".into());
                    refused.get_or_insert(format!("SFTP pipelined remove failed (code {code}): {msg}"));
                }
            }
        }
        if let Some(error) = refused {
            return Err(error);
        }
    }

    Ok(())
}

/// What `russh_remove_tree` reports, in the order it happens.
pub enum RemoveTreeEvent<'a> {
    /// The walk is done: this many files (links included) and folders (the root included) are to be removed.
    Found { files: u64, dirs: u64 },
    Removed { dir: bool },
    Failed { path: &'a str, error: String },
}

/// Requests `russh_pipelined_path_ops` keeps unanswered on one channel (each a path, each answer a short STATUS).
const PATH_OPS_WINDOW: usize = 256;

/// The result of a STATUS answer to `SSH_FXP_<label>`; "no such file" counts as done.
fn path_op_status(label: &str, msg_type: u8, frame: &[u8]) -> Result<(), String> {
    if msg_type != SSH_FXP_STATUS {
        return Err(format!("Unexpected response to SSH_FXP_{}: {msg_type}", label.to_uppercase()));
    }
    let code = frame.get(9..13).map_or(SSH_FX_FAILURE, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    if code == SSH_FX_OK || code == SSH_FX_NO_SUCH_FILE {
        return Ok(());
    }
    let mut offset = 13;
    let msg = decode_string(frame, &mut offset).unwrap_or_else(|_| format!("{label} failure"));
    Err(format!("SFTP {label} failed (code {code}): {msg}"))
}

/// `pipelined_path_requests` for `SSH_FXP_REMOVE` or `SSH_FXP_RMDIR`: `done(index, result)` once per path.
pub async fn russh_pipelined_path_ops<S, F>(stream: &mut S, op: u8, paths: &[String], mut done: F) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: FnMut(usize, Result<(), String>),
{
    let label = if op == SSH_FXP_RMDIR { "Rmdir" } else { "Remove" };
    pipelined_path_requests(stream, op, label, paths, |i, msg_type, frame| done(i, path_op_status(label, msg_type, frame))).await
}

/// Sends one `op` request per path with up to `PATH_OPS_WINDOW` unanswered, matches the answers by request id and calls
/// `answer(index, message type, frame)` once per path. Err only when the channel fails: answers may still be in flight
/// then, so the caller must not reuse the stream.
async fn pipelined_path_requests<S, F>(stream: &mut S, op: u8, label: &str, paths: &[String], mut answer: F) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: FnMut(usize, u8, &[u8]),
{
    let mut inflight: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    let mut next = 0;
    let mut out = Vec::new();
    let mut frame = Vec::with_capacity(512);
    while next < paths.len() || !inflight.is_empty() {
        // Refill once half the window is answered, so one write carries many requests.
        if next < paths.len() && inflight.len() <= PATH_OPS_WINDOW / 2 {
            out.clear();
            while next < paths.len() && inflight.len() < PATH_OPS_WINDOW {
                let id = next_req_id();
                let mut pkt = Vec::with_capacity(9 + paths[next].len());
                pkt.push(op);
                pkt.extend_from_slice(&id.to_be_bytes());
                encode_string(&paths[next], &mut pkt);
                write_sftp_packet_unflushed(&mut out, &pkt)?;
                inflight.insert(id, next);
                next += 1;
            }
            stream.write_all(&out).await.map_err(|e| format!("SFTP {label} write error: {e}"))?;
            stream.flush().await.map_err(|e| format!("SFTP {label} flush error: {e}"))?;
        }
        frame.clear();
        let (msg_type, id) = crate::sftp_pipeline::read_sftp_frame_zero_copy(stream, &mut frame).await?;
        // An answer to a request this call did not send (left over on a reused channel) is skipped.
        if let Some(index) = inflight.remove(&id) {
            answer(index, msg_type, &frame);
        }
    }
    Ok(())
}

/// Marks the folders from `path`'s parent up to `root` as kept: something below them stays.
fn keep_parent_folders(kept: &mut std::collections::HashSet<String>, root: &str, path: &str) {
    let mut p = path;
    while let Some(i) = p.rfind('/') {
        p = &p[..i];
        // Parents of a folder already kept are kept too.
        if p.len() < root.len() || !kept.insert(p.to_string()) {
            break;
        }
    }
}

/// Removes `root` and everything below it over one SFTP channel. The root is looked at with LSTAT, so a link is
/// removed, never followed; below it the READDIR attributes are not followed either, so links are removed as files.
/// Files go first, then the folders deepest level first, each level only after every answer of the level below, so
/// a folder is removed only after its contents. Up to `PATH_OPS_WINDOW` requests are in flight. A failed item is
/// reported and the rest goes on; the folders above it are left and not reported again. Err only when the channel
/// fails (the caller must not reuse the stream then).
pub async fn russh_remove_tree<S, F>(stream: &mut S, root: &str, on: F) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: FnMut(RemoveTreeEvent<'_>),
{
    russh_remove_trees(stream, &[root.to_string()], on).await
}

/// `russh_remove_tree` for many roots: all are looked at together, then the files among them go together (one by one, each
/// file of a large selection cost two round trips), then the folders one after the other.
pub async fn russh_remove_trees<S, F>(stream: &mut S, roots: &[String], mut on: F) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: FnMut(RemoveTreeEvent<'_>),
{
    let mut files = Vec::new();
    let mut folders = Vec::new();
    let mut broken = None;
    pipelined_path_requests(stream, SSH_FXP_LSTAT, "Lstat", roots, |i, msg_type, frame| {
        if msg_type != SSH_FXP_ATTRS {
            if let Err(error) = path_op_status("Lstat", msg_type, frame) {
                on(RemoveTreeEvent::Failed { path: &roots[i], error });
            }
            return;
        }
        match decode_attrs(frame, &mut 9) {
            Ok(attrs) if crate::ssh::is_dir_mode(attrs.permissions.unwrap_or(0)) => folders.push(roots[i].clone()),
            Ok(_) => files.push(roots[i].clone()),
            Err(error) => broken = Some(error),
        }
    })
    .await?;
    if let Some(error) = broken {
        return Err(error);
    }
    if !files.is_empty() {
        on(RemoveTreeEvent::Found { files: files.len() as u64, dirs: 0 });
    }
    russh_pipelined_path_ops(stream, SSH_FXP_REMOVE, &files, |i, result| match result {
        Ok(()) => on(RemoveTreeEvent::Removed { dir: false }),
        Err(error) => on(RemoveTreeEvent::Failed { path: &files[i], error }),
    })
    .await?;
    for folder in &folders {
        remove_folder_tree(stream, folder, &mut on).await?;
    }
    Ok(())
}

async fn remove_folder_tree<S, F>(stream: &mut S, root: &str, on: &mut F) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: FnMut(RemoveTreeEvent<'_>),
{
    let entries = match russh_walk_tree_multiplexed_bfs(stream, root).await {
        // An unreadable folder below stays in `entries`; the server refuses its RMDIR unless it is empty.
        Ok(tree) => tree.entries,
        // The root folder cannot be listed (gone meanwhile, or no permission): an item result, not a channel failure.
        Err(error) if error.starts_with("SFTP Opendir failed") || error.starts_with("SFTP Readdir failed") => {
            if !error.contains("(code 2)") {
                on(RemoveTreeEvent::Failed { path: root, error });
            }
            return Ok(());
        }
        Err(error) => return Err(error),
    };

    let root_trim = root.trim_end_matches('/');
    let depth = |p: &str| p.matches('/').count();
    let mut files = Vec::new();
    let mut levels: std::collections::BTreeMap<usize, Vec<String>> = std::collections::BTreeMap::new();
    for entry in entries {
        if entry.entry_type == "d" {
            levels.entry(depth(&entry.path)).or_default().push(entry.path);
        } else {
            files.push(entry.path);
        }
    }
    let dirs = levels.values().map(Vec::len).sum::<usize>() as u64 + 1;
    let root_dir = if root_trim.is_empty() { "/" } else { root_trim };
    levels.entry(depth(root_trim)).or_default().push(root_dir.to_string());
    on(RemoveTreeEvent::Found { files: files.len() as u64, dirs });

    let mut kept = std::collections::HashSet::new();
    russh_pipelined_path_ops(stream, SSH_FXP_REMOVE, &files, |i, result| match result {
        Ok(()) => on(RemoveTreeEvent::Removed { dir: false }),
        Err(error) => {
            keep_parent_folders(&mut kept, root_trim, &files[i]);
            on(RemoveTreeEvent::Failed { path: &files[i], error });
        }
    })
    .await?;
    for (_, level) in levels.into_iter().rev() {
        let level: Vec<String> = level.into_iter().filter(|dir| !kept.contains(dir)).collect();
        russh_pipelined_path_ops(stream, SSH_FXP_RMDIR, &level, |i, result| match result {
            Ok(()) => on(RemoveTreeEvent::Removed { dir: true }),
            Err(error) => {
                keep_parent_folders(&mut kept, root_trim, &level[i]);
                on(RemoveTreeEvent::Failed { path: &level[i], error });
            }
        })
        .await?;
    }
    Ok(())
}

/// Recursively removes a remote file or directory hierarchy (`russh_remove_tree`); the first failed item is the error.
pub fn russh_remove_recursive<'a, S>(
    stream: &'a mut S,
    path: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    Box::pin(async move {
        let mut first = None;
        russh_remove_tree(stream, path, |event| {
            if let RemoveTreeEvent::Failed { error, .. } = event {
                first.get_or_insert(error);
            }
        })
        .await?;
        first.map_or(Ok(()), Err)
    })
}

/// Recursively deletes a remote target file or directory via SFTP, matching `ssh::remote_delete`.
pub async fn russh_remote_delete(
    stream: &mut RusshSftpStream,
    remote_path: &str,
    target_name: &str,
) -> Result<serde_json::Value, String> {
    let target = if remote_path.ends_with('/') {
        format!("{remote_path}{target_name}")
    } else {
        format!("{remote_path}/{target_name}")
    };
    russh_remove_recursive(stream, &target).await?;
    Ok(serde_json::json!({ "deleted": target }))
}

/// Sends a file in pieces of at most `piece` bytes, each with the size the file had when opened; an empty file is one
/// empty piece. Ends with an error when nobody receives any more.
pub async fn russh_remote_send_file(
    stream: &mut RusshSftpStream,
    remote_path: &str,
    piece: u64,
    chunks: &tokio::sync::mpsc::Sender<Result<(u64, Vec<u8>), String>>,
) -> Result<(), String> {
    let stat = russh_remote_file_stat(stream, remote_path).await?;
    if stat.entry_type == "s" {
        return Err(format!("{remote_path}: {}", crate::ssh::SPECIAL_FILE));
    }
    let size = stat.size;
    let handle = sftp_open_remote_file_async(stream, next_req_id(), remote_path, SSH_FXF_READ).await?;
    const SMALLEST: u64 = 256 * 1024;
    let mut offset = 0;
    // Small while the connection is slow: only a piece that arrived counts as progress.
    let mut step = piece.min(SMALLEST);
    loop {
        let started = Instant::now();
        let want = (size - offset).min(step);
        let data = if want == 0 { Vec::new() } else { crate::viewer::read_handle_bytes(stream, &handle, offset, want).await? };
        if data.len() as u64 != want {
            return Err(format!("Unexpected EOF reading {remote_path}: {} of {size} bytes", offset + data.len() as u64));
        }
        let took = started.elapsed().as_secs();
        offset += want;
        if offset == size {
            // Before the last piece: with that, the receiver may leave, and the channel would be lost.
            sftp_close_remote_handle_async(stream, next_req_id(), &handle).await?;
        }
        chunks.send(Ok((size, data))).await.map_err(|_| "The archive ended early.".to_string())?;
        if offset == size {
            return Ok(());
        }
        step = match took {
            0 => step * 2,
            1..=3 => step,
            _ => step / 2,
        }
        .clamp(piece.min(SMALLEST), piece);
    }
}

/// Reads an entire remote file via SFTP and writes bytes to any synchronous writer (e.g. File, NamedTempFile, Vec<u8>).
pub async fn russh_remote_read_file_to_writer<W: Write>(
    stream: &mut RusshSftpStream,
    remote_path: &str,
    writer: &mut W,
) -> Result<u64, String> {
    let stat = russh_remote_file_stat(stream, remote_path).await?;
    if stat.entry_type == "s" {
        return Err(format!("{remote_path}: {}", crate::ssh::SPECIAL_FILE));
    }
    let size = stat.size;
    let handle = sftp_open_remote_file_async(stream, next_req_id(), remote_path, SSH_FXF_READ).await?;
    let mut offset = 0;
    while offset < size {
        // A borrowed archive writer cannot move into the pipeline's disk task.
        let want = (size - offset).min(8 * 1024 * 1024);
        let data = crate::viewer::read_handle_bytes(stream, &handle, offset, want).await?;
        if data.len() as u64 != want {
            return Err(format!("Unexpected EOF reading {remote_path}: {} of {size} bytes", offset + data.len() as u64));
        }
        writer.write_all(&data).map_err(|e| e.to_string())?;
        offset += want;
    }
    sftp_close_remote_handle_async(stream, next_req_id(), &handle).await?;
    Ok(size)
}

/// Creates a new upload temp from a synchronous reader.
pub async fn russh_remote_write_file_from_reader<R: Read + Send>(
    stream: &mut RusshSftpStream,
    remote_path: &str,
    reader: &mut R,
) -> Result<u64, String> {
    let handle = sftp_open_remote_file_async(
        stream,
        next_req_id(),
        remote_path,
        SSH_FXF_WRITE | SSH_FXF_CREAT | SSH_FXF_EXCL,
    )
    .await?;
    let written = crate::sftp_pipeline::sftp_write_remote_all_async(stream, &handle, reader).await;
    let closed = sftp_close_remote_handle_async(stream, next_req_id(), &handle).await;
    let result = written.and_then(|size| closed.map(|()| size));
    if result.is_err() {
        let _ = russh_remote_remove_file(stream, remote_path).await;
    }
    result
}

use crate::state::{AppState, PooledRusshHandle, SessionPool};

/// The longest wait for the answer to one channel open.
const CHANNEL_OPEN_WAIT: Duration = Duration::from_secs(5);
/// The longest wait for a free channel when the server allows no more connections.
const FREE_CHANNEL_WAIT: Duration = Duration::from_secs(60);

pub(crate) type PooledHandle = Arc<russh::client::Handle<FireSendSshHandler>>;

#[derive(Clone, Copy, PartialEq)]
enum For {
    /// An idle SFTP channel will do.
    Sftp,
    /// A channel before anybody needs one: an error when a connection has one already.
    Ahead,
    Command,
    /// Only the connection: no channel of the pool.
    Connection,
}

enum Room {
    /// An SFTP channel nobody uses.
    Idle(Box<RusshSftpStream>),
    /// A connection that takes one more channel, and that channel's place on it.
    On(PooledHandle, Arc<()>),
}

/// Transfers per connection from which on another one is worth its login.
const SPREAD_AFTER: usize = 4;
/// So many connections share the work at most. Measured at 100 ms with 4, 6 and 8, medians of 3: 1 GiB down 14.8, 11.7,
/// 11.9 s, up 18.2, 14.2, 14.2 s, 200 files of 5 MiB 16.0, 15.1, 14.7 s; without a delay all the same.
pub(crate) const SPREAD_OVER: usize = 6;

/// Logs in once more; the caller has counted it in `russh_growing`. A task, so that it ends in the pool also when
/// nobody waits for it.
fn russh_pool_grow(pool: &Arc<SessionPool>) -> tokio::task::JoinHandle<Result<PooledHandle, RusshClientError>> {
    let pool = Arc::clone(pool);
    tokio::spawn(async move {
        let _growing = Growing(&pool);
        let done = russh_pool_create_new_handle(&pool).await;
        if done.is_err() {
            if let Ok(mut pool_state) = pool.state.lock() {
                pool_state.growth_paused_until = Some(Instant::now() + crate::ssh::POOL_GROWTH_PAUSE);
            }
        }
        done
    })
}

/// A login in flight; the others look again when it ended, also when it was given up halfway.
struct Growing<'a>(&'a Arc<SessionPool>);

impl Drop for Growing<'_> {
    fn drop(&mut self) {
        if let Ok(mut pool_state) = self.0.state.lock() {
            pool_state.russh_growing -= 1;
        }
        self.0.russh_changed.notify_waiters();
    }
}

fn russh_pool_state(pool: &SessionPool) -> Result<std::sync::MutexGuard<'_, crate::state::SessionPoolState>, RusshClientError> {
    pool.state.lock().map_err(|_| RusshClientError::ConnectionFailed("Session pool lock poisoned".into()))
}

/// Finds a connection with room for one more channel, in turn, or logs in once more when every one is full. Some
/// servers serve one channel per connection (game host panels), so up to `MAX_POOL_HANDSHAKES` channels' worth of
/// connections open at the same time.
async fn russh_pool_room(pool: &Arc<SessionPool>, wanted: For) -> Result<Room, RusshClientError> {
    let give_up = Instant::now() + FREE_CHANNEL_WAIT;
    loop {
        let changed = pool.russh_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let growing = {
            if pool.shutdown.load(Ordering::SeqCst) || pool.russh_shutdown.load(Ordering::SeqCst) {
                return Err(RusshClientError::ConnectionFailed("Transfer session pool is shutting down".into()));
            }
            let mut pool_state = russh_pool_state(pool)?;
            pool_state.evict_closed_russh();
            // Whoever waited for the same connection may have been first.
            if wanted == For::Ahead && pool_state.russh_handles.iter().any(|entry| entry.channel_count() > 0) {
                return Err(RusshClientError::ConnectionFailed("There is a channel already".into()));
            }
            let limit = pool_state.russh_channel_limit.unwrap_or(usize::MAX);
            let len = pool_state.russh_handles.len();
            let paused = pool_state.growth_paused_until.is_some_and(|until| Instant::now() < until);
            let busy: Vec<usize> = pool_state.russh_handles.iter().map(|entry| {
                entry.channel_count().saturating_sub(pool_state.russh_sftp_channels.iter().filter(|channel| channel.is_on(entry)).count())
            }).collect();
            if wanted == For::Sftp {
                // One connection carries about 25 MiB/s at 100 ms, so many transfers get some more. Nobody waits for them.
                if pool_state.russh_shares_connection && limit >= SPREAD_AFTER && !paused {
                    let worth_it = SPREAD_OVER.min(busy.iter().sum::<usize>() / SPREAD_AFTER + 1);
                    // All at once: one after the other, the last one came seconds later on a slow line.
                    for _ in len + pool_state.russh_growing..worth_it {
                        pool_state.russh_growing += 1;
                        russh_pool_grow(pool);
                    }
                }
                let load = |channel: &RusshSftpStream| pool_state.russh_handles.iter().position(|entry| channel.is_on(entry)).map_or(0, |n| busy[n]);
                let idle = pool_state.russh_sftp_channels.iter().enumerate().map(|(n, channel)| (load(channel), n)).min();
                if let Some((load, n)) = idle {
                    // A new channel costs two round trips, once; on a connection with much less to do it pays.
                    let freer = pool_state.russh_handles.iter().zip(&busy).any(|(entry, busy)| entry.opening == 0 && entry.channel_count() < limit && busy + 1 < load);
                    if !freer || !pool_state.russh_shares_connection {
                        return Ok(Room::Idle(Box::new(pool_state.russh_sftp_channels.swap_remove(n))));
                    }
                }
            }
            let start = pool_state.russh_rr_index;
            let mut has_room: Vec<usize> = (0..len).map(|n| (start + n) % len).filter(|&n| pool_state.russh_handles[n].channel_count() < limit).collect();
            has_room.sort_by_key(|&n| busy[n]);
            // Until a connection had two channels open nobody knows whether it takes many.
            let shares = pool_state.russh_shares_connection;
            if let Some(&n) = has_room.iter().find(|&&n| pool_state.russh_handles[n].opening == 0 || shares && pool_state.russh_handles[n].open_count() > 0) {
                pool_state.russh_rr_index = n + 1;
                let entry = &mut pool_state.russh_handles[n];
                entry.opening += usize::from(wanted != For::Connection); // `russh_pool_open_on` takes it back
                return Ok(Room::On(Arc::clone(&entry.handle), Arc::clone(&entry.channels)));
            }
            // A command cannot use an idle SFTP channel, but when the server allows no more connections it takes its place.
            let paused = len > 0 && paused;
            if paused && has_room.is_empty() && wanted == For::Command {
                if let Some(idle) = pool_state.russh_sftp_channels.pop() {
                    drop(pool_state);
                    crate::state::drop_russh_sftp_channels(vec![idle]);
                    continue;
                }
            }
            let at_once = (crate::ssh::MAX_POOL_HANDSHAKES / limit).max(1);
            (has_room.is_empty() && !paused && pool_state.russh_growing < at_once).then(|| {
                pool_state.russh_growing += 1;
                Growing(pool)
            })
        };
        let Some(growing) = growing else {
            if Instant::now() > give_up {
                return Err(RusshClientError::ConnectionFailed("Transfer session pool timed out waiting for an available connection".into()));
            }
            // The timer: a channel that was closed instead of returned tells nobody.
            let _ = tokio::time::timeout(Duration::from_secs(1), changed).await;
            continue;
        };
        if let Err(err) = russh_pool_create_new_handle(pool).await {
            use RusshClientError::{AuthenticationFailed, HostKeyDatabaseError, HostKeyMismatch, HostKeyUnknown, KeyError};
            let final_answer = matches!(err, AuthenticationFailed(_) | HostKeyDatabaseError(_) | HostKeyMismatch { .. } | HostKeyUnknown { .. } | KeyError(_));
            let mut pool_state = russh_pool_state(pool)?;
            if final_answer || !pool_state.russh_handles.iter().any(|entry| entry.open_count() > 0) {
                return Err(err);
            }
            // The server allows no more connections: wait for one of the open channels instead of failing this transfer.
            eprintln!("[RUSSH_POOL] login refused while the pool has {} connections; reusing them: {err}", pool_state.russh_handles.len());
            pool_state.growth_paused_until = Some(Instant::now() + crate::ssh::POOL_GROWTH_PAUSE);
        }
        drop(growing);
    }
}

/// Opens a channel on a connection `russh_pool_room` chose. `None`: this connection takes no more, look for room again.
/// `late` gets a channel that opened after this function had moved on.
async fn russh_pool_open_on<T: Send + 'static>(
    pool: &Arc<SessionPool>,
    handle: PooledHandle,
    opening: impl std::future::Future<Output = Result<T, RusshClientError>> + Send + 'static,
    late: fn(&Arc<SessionPool>, T),
) -> Result<Option<T>, RusshClientError> {
    let expected = {
        let pool_state = russh_pool_state(pool)?;
        let Some(entry) = pool_state.russh_handles.iter().find(|entry| Arc::ptr_eq(&entry.handle, &handle)) else { return Ok(None) };
        entry.login_took.clamp(Duration::from_secs(1), CHANNEL_OPEN_WAIT)
    };
    // A task, so the count stays right whatever happens to the caller.
    let mut task = tokio::spawn({
        let (pool, handle) = (Arc::clone(pool), Arc::clone(&handle));
        async move {
            let answer = tokio::time::timeout(CHANNEL_OPEN_WAIT, opening)
                .await
                .unwrap_or_else(|_| Err(RusshClientError::ChannelOpenFailed("Timed out opening a channel".into())));
            if let Ok(mut pool_state) = pool.state.lock() {
                let pool_state = &mut *pool_state;
                if let Some(entry) = pool_state.russh_handles.iter_mut().find(|entry| Arc::ptr_eq(&entry.handle, &handle)) {
                    entry.opening -= 1;
                    entry.served |= answer.is_ok();
                    pool_state.russh_shares_connection |= answer.is_ok() && entry.open_count() > 1;
                    // It was only slow: the limit was a wrong guess.
                    if let Some(limit) = pool_state.russh_channel_limit.as_mut().filter(|_| answer.is_ok()) {
                        *limit = entry.open_count().max(*limit);
                    }
                }
            }
            pool.russh_changed.notify_waiters();
            answer
        }
    });
    let answer = match tokio::time::timeout(expected, &mut task).await {
        Ok(answer) => answer,
        Err(_) if russh_pool_connection_is_full(pool, &handle)? => {
            let pool = Arc::clone(pool);
            tokio::spawn(async move {
                if let Ok(Ok(channel)) = task.await {
                    late(&pool, channel);
                }
            });
            return Ok(None);
        }
        Err(_) => task.await,
    };
    if matches!(answer, Ok(Err(_))) {
        // Channels asked for at the same time may still be on their way: only then the count is right.
        loop {
            let changed = pool.russh_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if russh_pool_state(pool)?.russh_handles.iter().all(|entry| !Arc::ptr_eq(&entry.handle, &handle) || entry.opening == 0) {
                break;
            }
            changed.await;
        }
    }
    match answer.map_err(|err| RusshClientError::ChannelOpenFailed(err.to_string()))? {
        Ok(channel) => Ok(Some(channel)),
        Err(_) if russh_pool_connection_is_full(pool, &handle)? => Ok(None),
        Err(err) => {
            let mut pool_state = russh_pool_state(pool)?;
            let before = pool_state.russh_handles.len();
            // It served channels before and has none now: its place is taken by something that never ends.
            pool_state.russh_handles.retain(|entry| !(entry.served && Arc::ptr_eq(&entry.handle, &handle)));
            if pool_state.russh_handles.len() < before { Ok(None) } else { Err(err) }
        }
    }
}

/// After an unanswered or refused channel: remembers how many channels a connection of this server takes. False when
/// this one has none open, so nothing can be said.
fn russh_pool_connection_is_full(pool: &SessionPool, handle: &PooledHandle) -> Result<bool, RusshClientError> {
    let mut pool_state = russh_pool_state(pool)?;
    let open = pool_state.russh_handles.iter().find(|entry| Arc::ptr_eq(&entry.handle, handle)).map_or(0, |entry| entry.open_count());
    if open > 0 {
        pool_state.russh_channel_limit = Some(pool_state.russh_channel_limit.map_or(open, |limit| limit.min(open)));
        pool.russh_changed.notify_waiters();
    }
    Ok(open > 0)
}

/// A live connection of the pool with room for a channel, in turn; logs in when there is none.
pub async fn russh_pool_get_handle(pool: &Arc<SessionPool>) -> Result<PooledHandle, RusshClientError> {
    match russh_pool_room(pool, For::Connection).await? {
        Room::On(handle, _) => Ok(handle),
        Room::Idle(_) => unreachable!("not asked for"),
    }
}

async fn russh_pool_create_new_handle(
    pool: &Arc<SessionPool>,
) -> Result<Arc<russh::client::Handle<FireSendSshHandler>>, RusshClientError> {
    // russh_pool_open_sftp reaches here after russh_pool_get_handle refused a shut-down pool; never reconnect one.
    if pool.shutdown.load(Ordering::SeqCst) || pool.russh_shutdown.load(Ordering::SeqCst) {
        return Err(RusshClientError::ConnectionFailed("Transfer session pool is shutting down".into()));
    }
    if let Some(error) = pool.state.lock().ok().and_then(|state| crate::ssh::refused_login(&state)) {
        return Err(match error.strip_prefix("SSH connection failed: ") {
            Some(ended) => RusshClientError::ConnectionFailed(ended.into()),
            None => RusshClientError::AuthenticationFailed(error.trim_start_matches("SSH authentication failed: ").into()),
        });
    }

    let started = Instant::now();
    // As on the ssh2 engine: an empty password is none, and with a password a key stored earlier is not tried.
    let password = pool.password.as_ref().map(|s| s.as_ref()).filter(|password: &&SecretString| !password.expose_secret().trim().is_empty());
    let by_password = crate::ssh::signs_in_by_password(&pool.profile.auth_kind, password.map(|password| password.expose_secret()));
    let login_key = {
        let pool = Arc::clone(pool);
        tauri::async_runtime::spawn_blocking(move || {
            use crate::ssh::{expose_opt_arc_secret, login_key};
            login_key(&(&pool.profile).into(), expose_opt_arc_secret(pool.private_key.as_ref()).filter(|_| !by_password), expose_opt_arc_secret(pool.passphrase.as_ref()))
        })
        .await
        .map_err(|e| RusshClientError::KeyError(e.to_string()))?
        .map_err(RusshClientError::KeyError)?
    };
    let opened = open_russh_session_with_jump(
        &pool.profile.host,
        pool.profile.port as u16,
        &pool.profile.username,
        password,
        login_key.as_ref(),
        pool.passphrase.as_ref().map(|s| s.as_ref()),
        pool.profile.proxy_jump.as_deref(),
        &pool.db_path,
        // D9: the handler checks the pins as they are at this handshake; a key read here earlier would be taken
        // for a host whose pin was removed in between.
        None,
        pool.connect_timeout,
        Some(Duration::from_secs(pool.keepalive_interval_secs.max(2) as u64)),
        pool.may_sign_in.clone(),
    )
    .await;

    let mut pool_state = pool
        .state
        .lock()
        .map_err(|_| RusshClientError::ConnectionFailed("Session pool lock poisoned".into()))?;
    let ended = matches!(&opened, Err(RusshClientError::ConnectionFailed(why)) if why.contains(crate::ssh::ENDED_DURING_SIGN_IN));
    // Several sign-ins at once end together when a server goes down: that is one time, not many in a row.
    let ended_before = std::mem::replace(&mut pool_state.sign_in_ended, ended.then(Instant::now)).is_some_and(|before| before <= started);
    match &opened {
        Err(error) if matches!(error, RusshClientError::AuthenticationFailed(_)) || ended && ended_before => {
            pool_state.login_refused = Some((Instant::now(), error.to_string()));
        }
        // Another sign-in that failed some other way does not make the refused password right.
        Err(_) => {}
        Ok(_) => pool_state.login_refused = None,
    }
    let (handle_arc, bastions) = opened?;

    pool_state.russh_handles.push(PooledRusshHandle {
        handle: Arc::clone(&handle_arc),
        login_took: started.elapsed(),
        channels: Arc::new(()),
        opening: 0,
        served: false,
        idle_since: None,
        jump_hosts: bastions,
    });

    Ok(handle_arc)
}

/// As many as transfers run at the same time by default (24), and some: with fewer, half of them closed their channel
/// after each file and opened a new one for the next. russh 0.66 also keeps about 1.5 KiB for each channel we close.
const IDLE_SFTP_CHANNELS: usize = 32;

/// Returns an initialized SFTP channel stream back to the session pool for reuse; closes it when the pool is full or
/// shut down. Callable from any thread.
pub fn russh_pool_return_sftp(pool: &Arc<SessionPool>, mut stream: RusshSftpStream) {
    let in_step = stream.in_step();
    if let Inner::Line(line) = &mut stream.inner {
        if in_step {
            line.leaves_clean();
        }
        return;
    }
    if !stream.in_step() {
        eprintln!("[RUSSH_POOL] SFTP channel closed: {} requests, {} answers", stream.sent.whole, stream.received.whole);
        return crate::state::drop_russh_sftp_channels(vec![stream]);
    }
    if !pool.shutdown.load(Ordering::SeqCst) && !pool.russh_shutdown.load(Ordering::SeqCst) {
        if let Ok(mut pool_state) = pool.state.lock() {
            if pool_state.russh_sftp_channels.len() < pool.target_size.max(IDLE_SFTP_CHANNELS) {
                pool_state.russh_sftp_channels.push(stream);
                pool.russh_changed.notify_waiters();
                return;
            }
        }
    }
    crate::state::drop_russh_sftp_channels(vec![stream]);
}

/// Ends the connection `stream` is on unless something else uses it: for the further connections of one big file.
pub async fn russh_pool_end_connection(pool: &Arc<SessionPool>, stream: RusshSftpStream) {
    let entry = pool.state.lock().ok().and_then(|mut pool_state| {
        let n = pool_state.russh_handles.iter().position(|entry| stream.is_on(entry) && entry.channel_count() == 1)?;
        Some(pool_state.russh_handles.remove(n))
    });
    let Some(entry) = entry else { return russh_pool_return_sftp(pool, stream) };
    crate::state::drop_russh_sftp_channels(vec![stream]);
    let _ = entry.handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
}

/// SFTP channels that stay open on a connection nobody has used for a while.
const CHANNELS_KEPT: usize = 2;

/// Ends what nobody has used for `after`: each connection and each SFTP channel is a process on the server, and some
/// hosts count them. One connection stays, so the next transfer starts at once.
pub(crate) fn russh_pool_end_idle(pool: &SessionPool, after: Duration) {
    let (connections, channels) = {
        let Ok(mut pool_state) = pool.state.lock() else { return };
        let pool_state = &mut *pool_state;
        pool_state.evict_closed_russh();
        let (handles, idle) = (&mut pool_state.russh_handles, &mut pool_state.russh_sftp_channels);
        for entry in handles.iter_mut() {
            let waiting = idle.iter().filter(|channel| channel.is_on(entry)).count();
            let unused = Arc::strong_count(&entry.handle) == 1 && entry.opening == 0 && entry.channel_count() == waiting;
            entry.idle_since = unused.then(|| entry.idle_since.unwrap_or_else(Instant::now));
        }
        let long_idle = |entry: &PooledRusshHandle| entry.idle_since.is_some_and(|since| since.elapsed() >= after);
        let mut connections = Vec::new();
        while handles.len() > 1 {
            let Some(n) = handles.iter().rposition(long_idle) else { break };
            connections.push(handles.remove(n));
        }
        let mut channels = Vec::new();
        for entry in connections.iter().chain(handles.iter().filter(|entry| long_idle(entry))) {
            let kept = if handles.iter().any(|other| Arc::ptr_eq(&other.handle, &entry.handle)) { CHANNELS_KEPT } else { 0 };
            let (on_it, others): (Vec<_>, Vec<_>) = std::mem::take(idle).into_iter().partition(|channel| channel.is_on(entry));
            *idle = others;
            let mut on_it = on_it.into_iter();
            idle.extend(on_it.by_ref().take(kept));
            channels.extend(on_it);
        }
        (connections, channels)
    };
    crate::state::drop_russh_sftp_channels(channels);
    for entry in connections {
        // `entry` holds the jump hosts until the goodbye is out.
        tauri::async_runtime::spawn(async move {
            let _ = entry.handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
        });
    }
}

/// Opens an SFTP channel ahead of the first use, unless one waits already.
pub async fn russh_pool_prewarm_sftp(pool: &Arc<SessionPool>) {
    // Somebody was faster: one more channel would only cost.
    if russh_pool_state(pool).is_ok_and(|state| state.russh_growing > 0 || state.russh_handles.iter().any(|entry| entry.channel_count() > 0)) {
        return;
    }
    for _ in 0..CHANNEL_TRIES {
        let (handle, place) = match russh_pool_room(pool, For::Ahead).await {
            Ok(Room::On(handle, place)) => (handle, place),
            Ok(Room::Idle(stream)) => return russh_pool_return_sftp(pool, *stream),
            Err(_) => return,
        };
        // The channel lies ready before those who wait for the connection are woken: they would open one more.
        let opening = {
            let (handle, pool) = (Arc::clone(&handle), Arc::clone(pool));
            async move {
                let mut stream = open_russh_sftp_session(&handle).await?;
                stream.place = Some(place);
                russh_pool_return_sftp(&pool, stream);
                Ok(())
            }
        };
        if !matches!(russh_pool_open_on(pool, handle, opening, |_, ()| {}).await, Ok(None)) {
            return;
        }
    }
}

/// How often a channel that did not open is tried on another connection.
const CHANNEL_TRIES: usize = 10;

/// An SFTP channel of the pool: an idle one at once, else a new one on a connection with room.
pub async fn russh_pool_open_sftp(pool: &Arc<SessionPool>) -> Result<RusshSftpStream, RusshClientError> {
    for _ in 0..CHANNEL_TRIES {
        let (handle, place) = match russh_pool_room(pool, For::Sftp).await? {
            Room::Idle(stream) => return Ok(*stream),
            Room::On(handle, place) => (handle, place),
        };
        let opening = {
            let handle = Arc::clone(&handle);
            async move {
                let mut stream = open_russh_sftp_session(&handle).await?;
                stream.place = Some(place);
                Ok(stream)
            }
        };
        if let Some(stream) = russh_pool_open_on(pool, handle, opening, russh_pool_return_sftp).await? {
            return Ok(stream);
        }
    }
    Err(RusshClientError::ChannelOpenFailed("The server opened no SFTP channel".into()))
}

/// The pooled connection a channel is on.
pub fn russh_pool_connection_of(pool: &SessionPool, stream: &RusshSftpStream) -> Option<PooledHandle> {
    let pool_state = pool.state.lock().ok()?;
    pool_state.russh_handles.iter().find(|entry| stream.is_on(entry)).map(|entry| Arc::clone(&entry.handle))
}

/// An SFTP channel on a connection that is not in `taken`, and now is: for one big file over several connections. Logs in
/// when the pool has no such connection and fewer than `most`. An error only means one connection less.
pub async fn russh_pool_open_apart(pool: &Arc<SessionPool>, taken: &std::sync::Mutex<Vec<PooledHandle>>, most: usize) -> Result<RusshSftpStream, RusshClientError> {
    let no_more = || RusshClientError::ConnectionFailed("No further connection for this file".into());
    for _ in 0..CHANNEL_TRIES {
        let room = {
            let mut pool_state = russh_pool_state(pool)?;
            pool_state.evict_closed_russh();
            let pool_state = &mut *pool_state;
            let mut taken = taken.lock().map_err(|_| no_more())?;
            let limit = pool_state.russh_channel_limit.unwrap_or(usize::MAX);
            if pool.shutdown.load(Ordering::SeqCst) || pool.russh_shutdown.load(Ordering::SeqCst) {
                return Err(no_more());
            }
            let idle = &mut pool_state.russh_sftp_channels;
            let usable = |entry: &PooledRusshHandle| entry.channel_count() < limit || idle.iter().any(|channel| channel.is_on(entry));
            if let Some(entry) = pool_state.russh_handles.iter_mut().find(|entry| !taken.iter().any(|t| Arc::ptr_eq(t, &entry.handle)) && usable(entry)) {
                taken.push(Arc::clone(&entry.handle));
                if let Some(n) = idle.iter().position(|channel| channel.is_on(entry)) {
                    return Ok(idle.swap_remove(n));
                }
                entry.opening += 1; // `russh_pool_open_on` takes it back
                Some((Arc::clone(&entry.handle), Arc::clone(&entry.channels)))
            } else {
                let paused = pool_state.growth_paused_until.is_some_and(|until| Instant::now() < until);
                if paused || pool_state.russh_handles.len() + pool_state.russh_growing >= most {
                    return Err(no_more());
                }
                pool_state.russh_growing += 1;
                None
            }
        };
        let Some((handle, place)) = room else {
            russh_pool_grow(pool).await.map_err(|e| RusshClientError::ConnectionFailed(e.to_string()))??;
            continue;
        };
        let opening = {
            let handle = Arc::clone(&handle);
            async move {
                let mut stream = open_russh_sftp_session(&handle).await?;
                stream.place = Some(place);
                Ok(stream)
            }
        };
        return russh_pool_open_on(pool, handle, opening, russh_pool_return_sftp).await?.ok_or_else(no_more);
    }
    Err(no_more())
}

/// Opens a session channel for one remote command or a terminal on the pool's connections, with its place there: keep
/// that as long as the channel is in use.
pub async fn russh_pool_open_exec(pool: &Arc<SessionPool>) -> Result<(russh::Channel<russh::client::Msg>, Arc<()>), RusshClientError> {
    for _ in 0..CHANNEL_TRIES {
        // A login that fails has run no command: only a sent one may answer `Russh` or `Io`.
        let room = russh_pool_room(pool, For::Command).await.map_err(|e| match e {
            RusshClientError::Russh(_) | RusshClientError::Io(_) => RusshClientError::ConnectionFailed(e.to_string()),
            e => e,
        })?;
        let Room::On(handle, place) = room else { continue };
        let opening = {
            let handle = Arc::clone(&handle);
            async move {
                let channel = handle.channel_open_session().await.map_err(|e| RusshClientError::ChannelOpenFailed(e.to_string()))?;
                Ok((channel, place))
            }
        };
        let close = |_: &Arc<SessionPool>, (channel, place): (russh::Channel<russh::client::Msg>, Arc<()>)| {
            tokio::spawn(async move {
                let _ = channel.close().await;
                drop(place);
            });
        };
        if let Some(opened) = russh_pool_open_on(pool, handle, opening, close).await? {
            return Ok(opened);
        }
    }
    Err(RusshClientError::ChannelOpenFailed("The server opened no command channel".into()))
}

/// What a remote command printed, stdout and stderr apart, and its exit code (-1: the server sent none).
pub struct PooledExecOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

/// Runs `command` on an open connection of the pool instead of a login of its own. `Err(ChannelOpenFailed)` or
/// `Err(ConnectionFailed)` means it did not run; `Err(Io(TimedOut))` that it had not ended after `wait`.
pub async fn russh_pool_exec(pool: &Arc<SessionPool>, command: String, wait: Option<Duration>) -> Result<PooledExecOutput, RusshClientError> {
    match wait {
        Some(wait) => russh_pool_exec_until(pool, command, tokio::time::sleep(wait)).await,
        None => russh_pool_exec_until(pool, command, std::future::pending()).await,
    }
}

/// `russh_pool_exec`; `wanted` is asked when the channel is there, right before the command: `Err(Io(Interrupted))` when it says no.
pub async fn russh_pool_exec_if(
    pool: &Arc<SessionPool>,
    command: String,
    wait: Duration,
    wanted: impl FnOnce() -> bool,
) -> Result<PooledExecOutput, RusshClientError> {
    exec_until(pool, command, tokio::time::sleep(wait), false, wanted).await
}

/// `russh_pool_exec` that gives up (`Err(Io(TimedOut))`) and closes the command's channel when `stop` ends first.
pub async fn russh_pool_exec_until(
    pool: &Arc<SessionPool>,
    command: String,
    stop: impl std::future::Future<Output = ()>,
) -> Result<PooledExecOutput, RusshClientError> {
    exec_until(pool, command, stop, false, || true).await
}

/// `russh_pool_exec` for a question to a server that may not run commands at all. After `END_INPUT` its input ends, so
/// what a server started in its place (an SFTP-only account) ends, too. Never at once: a server that has already
/// answered may take that for a protocol error and end the connection. A game console never ends and goes on printing:
/// the answer is complete soon after it has repeated the command (`AFTER_REPEAT`).
pub async fn russh_pool_ask(pool: &Arc<SessionPool>, command: String, wait: Duration) -> Result<PooledExecOutput, RusshClientError> {
    exec_until(pool, command, tokio::time::sleep(wait), true, || true).await
}

pub const END_INPUT: Duration = Duration::from_secs(3);
/// A server that shows each command before it runs it still gives its answer after that.
pub const AFTER_REPEAT: Duration = Duration::from_millis(500);

/// What `ChannelOpenFailed` says when the channel is there and the server does not take the command.
pub const COMMAND_REFUSED: &str = "The server refused the command";

async fn exec_until(
    pool: &Arc<SessionPool>,
    command: String,
    stop: impl std::future::Future<Output = ()>,
    question: bool,
    wanted: impl FnOnce() -> bool,
) -> Result<PooledExecOutput, RusshClientError> {
    let (mut channel, _place) = russh_pool_open_exec(pool).await?;
    if !wanted() {
        let _ = channel.close().await;
        return Err(RusshClientError::Io(std::io::ErrorKind::Interrupted.into()));
    }
    channel.exec(true, crate::sftp_pipeline::name_to_bytes(&command).into_owned()).await.map_err(RusshClientError::Russh)?;
    let answer = tokio::select! {
        answer = read_exec_output(&mut channel, question.then_some(command.as_bytes())) => answer,
        () = stop => Err(RusshClientError::Io(std::io::ErrorKind::TimedOut.into())),
    };
    let _ = channel.close().await; // also after a timeout: it must not keep one of the connection's channels
    answer
}

async fn read_exec_output(channel: &mut russh::Channel<russh::client::Msg>, question: Option<&[u8]>) -> Result<PooledExecOutput, RusshClientError> {
    let (mut stdout, mut stderr, mut exit_code) = (Vec::new(), Vec::new(), None);
    let mut closed = false;
    let mut end_input = question.map(|_| tokio::time::Instant::now() + END_INPUT);
    let mut enough: Option<tokio::time::Instant> = None;
    loop {
        if enough.is_some_and(|at| tokio::time::Instant::now() >= at) {
            closed = true;
            break;
        }
        let next = match enough.or(end_input) {
            Some(at) => match tokio::time::timeout_at(at, channel.wait()).await {
                Ok(msg) => msg,
                Err(_) if enough.is_some() => continue,
                Err(_) => {
                    end_input = None;
                    channel.eof().await.map_err(RusshClientError::Russh)?;
                    continue;
                }
            },
            None => channel.wait().await,
        };
        let Some(msg) = next else { break };
        match msg {
            russh::ChannelMsg::Data { data } => {
                stdout.extend_from_slice(&data);
                if let Some(question) = question.filter(|_| enough.is_none()) {
                    let new = &stdout[stdout.len().saturating_sub(data.len() + question.len())..];
                    if new.windows(question.len()).any(|part| part == question) {
                        enough = Some(tokio::time::Instant::now() + AFTER_REPEAT);
                    }
                }
            }
            russh::ChannelMsg::ExtendedData { data, .. } => stderr.extend_from_slice(&data),
            russh::ChannelMsg::ExitStatus { exit_status } => exit_code = Some(exit_status as i32),
            russh::ChannelMsg::Failure => return Err(RusshClientError::ChannelOpenFailed(COMMAND_REFUSED.into())),
            russh::ChannelMsg::Close => {
                closed = true;
                break;
            }
            _ => {}
        }
    }
    if !closed && exit_code.is_none() {
        return Err(RusshClientError::Russh(russh::Error::Disconnect));
    }
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    Ok(PooledExecOutput { stdout: text(stdout), stderr: text(stderr), exit_code: exit_code.unwrap_or(-1) })
}

/// RAII wrapper for pooled SFTP streams that returns healthy channels to the pool on drop.
pub struct PooledRusshSftpStream {
    stream: Option<RusshSftpStream>,
    pool: Arc<SessionPool>,
}

impl std::ops::Deref for PooledRusshSftpStream {
    type Target = RusshSftpStream;
    fn deref(&self) -> &Self::Target {
        self.stream.as_ref().expect("Pooled stream already extracted")
    }
}

impl std::ops::DerefMut for PooledRusshSftpStream {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.stream.as_mut().expect("Pooled stream already extracted")
    }
}

impl PooledRusshSftpStream {
    /// Closes the channel instead of returning it to the pool: after a failed pipelined read, replies may still be
    /// in flight on it.
    pub fn discard(mut self) {
        crate::state::drop_russh_sftp_channels(self.stream.take().into_iter().collect());
    }
}

impl Drop for PooledRusshSftpStream {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            russh_pool_return_sftp(&self.pool, stream);
        }
    }
}

impl tokio::io::AsyncRead for PooledRusshSftpStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut **self).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for PooledRusshSftpStream {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<Result<usize, std::io::Error>> {
        std::pin::Pin::new(&mut **self).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), std::io::Error>> {
        std::pin::Pin::new(&mut **self).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), std::io::Error>> {
        std::pin::Pin::new(&mut **self).poll_shutdown(cx)
    }
}

/// `context: err`, except a refused host key: that error is the JSON string the UI's trust dialog parses
/// (HOST_KEY_UNKNOWN, HOST_KEY_MISMATCH), so it must reach the UI unchanged.
pub fn pool_error_text(context: &str, err: &RusshClientError) -> String {
    match err {
        RusshClientError::HostKeyUnknown { .. } | RusshClientError::HostKeyMismatch { .. } => err.to_string(),
        other => format!("{context}: {other}"),
    }
}

/// Asynchronously runs a closure with an initialized pooled SFTP stream for the given profile.
pub async fn with_russh_transfer_sftp<T, F, Fut>(
    state: &AppState,
    profile_id: &str,
    func: F,
) -> Result<T, String>
where
    F: FnOnce(PooledRusshSftpStream) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let pool = crate::ssh::ensure_session_pool(state, profile_id)?;
    let stream = russh_pool_open_sftp(&pool)
        .await
        .map_err(|e| pool_error_text("Failed to open pooled SFTP session", &e))?;
    let pooled = PooledRusshSftpStream {
        stream: Some(stream),
        pool: Arc::clone(&pool),
    };
    func(pooled).await
}

/// Synchronously runs a closure with an initialized pooled SFTP stream for the given profile.
///
/// Designed as a bridge for legacy worker threads running on OS threads (`thread::spawn`).
/// Executes the future to completion via `tauri::async_runtime::block_on`.
pub fn with_russh_transfer_sftp_sync<T, F, Fut>(
    state: &AppState,
    profile_id: &str,
    func: F,
) -> Result<T, String>
where
    F: FnOnce(PooledRusshSftpStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    with_russh_pool_sync(state, profile_id, |pool| async move { func(russh_pool_checkout_sftp(&pool).await?).await })
}

/// A channel that goes back to its pool when dropped.
pub async fn russh_pool_checkout_sftp(pool: &Arc<SessionPool>) -> Result<PooledRusshSftpStream, String> {
    // Where small files have all the channels the server allows, a line on one of them comes sooner.
    let stream = tokio::select! {
        biased;
        stream = russh_pool_open_sftp(pool) => stream.map_err(|e| pool_error_text("Failed to open pooled SFTP session", &e))?,
        line = crate::sftp_lines::join(pool) => line,
    };
    Ok(PooledRusshSftpStream { stream: Some(stream), pool: Arc::clone(pool) })
}

/// `with_russh_transfer_sftp_sync` for work that takes its own channels from the pool.
pub fn with_russh_pool_sync<T, F, Fut>(state: &AppState, profile_id: &str, func: F) -> Result<T, String>
where
    F: FnOnce(Arc<SessionPool>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    let pool = crate::ssh::ensure_session_pool(state, profile_id)?;
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(move || tauri::async_runtime::block_on(func(pool)))
            .join()
            .map_err(|_| "Worker thread panicked in with_russh_pool_sync".to_string())?
    } else {
        tauri::async_runtime::block_on(func(pool))
    }
}

/// Asynchronously runs a closure with two pooled SFTP streams, acquiring pools in strict
/// lexicographical order to prevent cross-profile ABBA deadlocks.
#[allow(dead_code)]
pub async fn with_two_russh_transfer_sftps<T, F, Fut>(
    state: &AppState,
    src_profile: &str,
    dst_profile: &str,
    func: F,
) -> Result<T, String>
where
    F: FnOnce(PooledRusshSftpStream, PooledRusshSftpStream) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    if src_profile == dst_profile {
        return Err("Source and destination profiles must differ for cross-server relay.".into());
    }

    let a_first = src_profile < dst_profile;
    let (first_profile, second_profile) = if a_first {
        (src_profile, dst_profile)
    } else {
        (dst_profile, src_profile)
    };

    let pool_first = crate::ssh::ensure_session_pool(state, first_profile)?;
    let pool_second = crate::ssh::ensure_session_pool(state, second_profile)?;

    let stream_first = russh_pool_open_sftp(&pool_first)
        .await
        .map_err(|e| pool_error_text(&format!("Failed to open pooled SFTP session for {first_profile}"), &e))?;
    let stream_second = russh_pool_open_sftp(&pool_second)
        .await
        .map_err(|e| pool_error_text(&format!("Failed to open pooled SFTP session for {second_profile}"), &e))?;

    let pooled_first = PooledRusshSftpStream {
        stream: Some(stream_first),
        pool: pool_first,
    };
    let pooled_second = PooledRusshSftpStream {
        stream: Some(stream_second),
        pool: pool_second,
    };

    let (src_stream, dst_stream) = if a_first {
        (pooled_first, pooled_second)
    } else {
        (pooled_second, pooled_first)
    };

    func(src_stream, dst_stream).await
}

/// Synchronously runs a closure with two pooled SFTP streams (lexicographical lock order).
pub fn with_two_russh_transfer_sftps_sync<T, F, Fut>(
    state: &AppState,
    src_profile: &str,
    dst_profile: &str,
    func: F,
) -> Result<T, String>
where
    F: FnOnce(PooledRusshSftpStream, PooledRusshSftpStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    if src_profile == dst_profile {
        return Err("Source and destination profiles must differ for cross-server relay.".into());
    }

    let a_first = src_profile < dst_profile;
    let (first_profile, second_profile) = if a_first {
        (src_profile, dst_profile)
    } else {
        (dst_profile, src_profile)
    };

    let pool_first = crate::ssh::ensure_session_pool(state, first_profile)?;
    let pool_second = crate::ssh::ensure_session_pool(state, second_profile)?;
    let p1 = Arc::clone(&pool_first);
    let p2 = Arc::clone(&pool_second);

    let first_name = first_profile.to_string();
    let second_name = second_profile.to_string();

    let runner = async move {
        let stream_first = russh_pool_open_sftp(&p1)
            .await
            .map_err(|e| pool_error_text(&format!("Failed to open pooled SFTP session for {first_name}"), &e))?;
        let stream_second = russh_pool_open_sftp(&p2)
            .await
            .map_err(|e| pool_error_text(&format!("Failed to open pooled SFTP session for {second_name}"), &e))?;

        let pooled_first = PooledRusshSftpStream {
            stream: Some(stream_first),
            pool: p1,
        };
        let pooled_second = PooledRusshSftpStream {
            stream: Some(stream_second),
            pool: p2,
        };

        let (src_stream, dst_stream) = if a_first {
            (pooled_first, pooled_second)
        } else {
            (pooled_second, pooled_first)
        };

        func(src_stream, dst_stream).await
    };

    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(move || {
            tauri::async_runtime::block_on(runner)
        })
        .join()
        .map_err(|_| "Worker thread panicked in with_two_russh_transfer_sftps_sync".to_string())?
    } else {
        tauri::async_runtime::block_on(runner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::client::Handler;
    use russh::keys::parse_public_key_base64;

    #[tokio::test]
    async fn pool_connect_gives_up_after_the_configured_connect_timeout() {
        // Accepts TCP and never sends an SSH banner.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let _held = listener.accept();
            std::thread::sleep(Duration::from_secs(30));
        });
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("timeout.sqlite");
        crate::app_db::init(&db).unwrap();
        let profile = crate::models::ProfileRecord {
            id: "p1".into(),
            host: "127.0.0.1".into(),
            port: port as i64,
            username: "u".into(),
            ..Default::default()
        };
        let settings = crate::models::TransferSettings { connect_timeout_secs: Some(1), ..Default::default() };
        let pool = crate::ssh::create_session_pool(db, profile, None, None, None, &settings);

        let started = std::time::Instant::now();
        let err = russh_pool_create_new_handle(&pool).await.err().expect("handshake never completes");
        let elapsed = started.elapsed();

        assert!(elapsed < Duration::from_secs(5), "connect waited {elapsed:?}, not the configured 1 s");
        assert!(err.to_string().contains("timed out after 1s"), "{err}");
    }

    /// Connects over an in-memory pipe to a russh server that accepts 'none' auth and then stays silent, and reports
    /// whether the client connection is still open after 2.5 s with a 1 s inactivity timeout.
    async fn idle_connection_survives(keepalive: Option<Duration>) -> bool {
        struct SilentServer;
        impl russh::server::Handler for SilentServer {
            type Error = russh::Error;
            async fn auth_none(&mut self, _user: &str) -> Result<russh::server::Auth, Self::Error> {
                Ok(russh::server::Auth::Accept)
            }
        }
        let server_key = russh::keys::PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]));
        let fingerprint = hex::encode(server_key.public_key().fingerprint(russh::keys::HashAlg::Sha256).as_bytes());
        let mut server_config = russh::server::Config::default();
        server_config.keys.push(server_key);
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            if let Ok(session) = russh::server::run_stream(Arc::new(server_config), server_io, SilentServer).await {
                let _ = session.await;
            }
        });

        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("keepalive.sqlite");
        crate::app_db::init(&db).unwrap();
        // Unknown host keys are refused before auth (B3): pin the server's key first (Trust itself needs a refused
        // connect that showed the key, round 34).
        assert!(crate::app_db::add_host_key(&db, "127.0.0.1", "ssh-ed25519", &fingerprint, "dialog", false).unwrap());
        let mut config = Arc::try_unwrap(build_firesend_russh_config(keepalive)).unwrap();
        config.inactivity_timeout = Some(Duration::from_secs(1)); // 60 s in production
        let handler = FireSendSshHandler::new_with_port(db, "127.0.0.1".into(), 22, None);
        let mut handle = russh::client::connect_stream(Arc::new(config), client_io, handler).await.unwrap();
        assert!(handle.authenticate_none("u").await.unwrap().success());

        tokio::time::sleep(Duration::from_millis(2500)).await;
        !handle.is_closed()
    }

    #[tokio::test]
    async fn keepalives_keep_an_idle_connection_open() {
        assert!(!idle_connection_survives(None).await, "control: an idle connection must hit the inactivity timeout");
        assert!(idle_connection_survives(Some(Duration::from_millis(300))).await, "keepalive replies must count as traffic");
    }

    /// The connection opened ahead shakes hands at once, but a password that may be wrong reaches the server only once.
    #[tokio::test]
    async fn a_connection_opened_ahead_waits_with_the_password() {
        struct Counts(Arc<std::sync::atomic::AtomicUsize>);
        impl russh::server::Handler for Counts {
            type Error = russh::Error;
            async fn auth_password(&mut self, _: &str, _: &str) -> Result<russh::server::Auth, Self::Error> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(russh::server::Auth::Accept)
            }
        }
        let server_key = russh::keys::PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]));
        let fingerprint = hex::encode(server_key.public_key().fingerprint(russh::keys::HashAlg::Sha256).as_bytes());
        let mut server_config = russh::server::Config::default();
        server_config.keys.push(server_key);
        let server_config = Arc::new(server_config);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let passwords = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (counted, shaken) = (Arc::clone(&passwords), Arc::new(tokio::sync::Semaphore::new(0)));
        let done = Arc::clone(&shaken);
        tokio::spawn(async move {
            while let Ok((line, _)) = listener.accept().await {
                let (config, counts, done) = (Arc::clone(&server_config), Counts(Arc::clone(&counted)), Arc::clone(&done));
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, line, counts).await {
                        done.add_permits(1);
                        let _ = session.await;
                    }
                });
            }
        });
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("ahead.sqlite");
        crate::app_db::init(&db).unwrap();
        let host = crate::app_db::canonical_host_key_id("127.0.0.1", port);
        assert!(crate::app_db::add_host_key(&db, &host, "ssh-ed25519", &fingerprint, "dialog", false).unwrap());
        let open = |may_sign_in| {
            let db = db.clone();
            tokio::spawn(async move {
                let password = SecretString::from("p".to_owned());
                open_russh_session_configured(None, "127.0.0.1", port, "u", Some(&password), None, None, &db, None, Duration::from_secs(10), Some(may_sign_in)).await
            })
        };
        let (allow, may_sign_in) = tokio::sync::watch::channel(false);
        let ahead = open(may_sign_in);
        shaken.acquire().await.unwrap().forget();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(passwords.load(Ordering::SeqCst), 0);
        assert!(!ahead.is_finished());
        allow.send_replace(true);
        assert!(ahead.await.unwrap().is_ok());
        assert_eq!(passwords.load(Ordering::SeqCst), 1);

        let (allow, may_sign_in) = tokio::sync::watch::channel(false);
        let ahead = open(may_sign_in);
        shaken.acquire().await.unwrap().forget();
        drop(allow);
        assert!(ahead.await.unwrap().is_err(), "the first login failed: nothing is sent");
        assert_eq!(passwords.load(Ordering::SeqCst), 1);
    }

    /// One line that ends during the sign-in is no wrong password. Some servers answer a wrong one that way, so after two
    /// in a row the next sign-ins wait, or every queued file would try.
    #[tokio::test]
    async fn a_line_that_ends_during_the_sign_in_is_tried_once_more() {
        struct HangsUp;
        impl russh::server::Handler for HangsUp {
            type Error = russh::Error;
            async fn auth_password(&mut self, _: &str, _: &str) -> Result<russh::server::Auth, Self::Error> {
                tokio::time::sleep(Duration::from_millis(300)).await;
                Err(russh::Error::Disconnect)
            }
        }
        let server_key = russh::keys::PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]));
        let fingerprint = hex::encode(server_key.public_key().fingerprint(russh::keys::HashAlg::Sha256).as_bytes());
        let mut server_config = russh::server::Config::default();
        server_config.keys.push(server_key);
        let server_config = Arc::new(server_config);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&tries);
        tokio::spawn(async move {
            while let Ok((line, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                let config = Arc::clone(&server_config);
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, line, HangsUp).await {
                        let _ = session.await;
                    }
                });
            }
        });
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("ended.sqlite");
        crate::app_db::init(&db).unwrap();
        let host = crate::app_db::canonical_host_key_id("127.0.0.1", port);
        assert!(crate::app_db::add_host_key(&db, &host, "ssh-ed25519", &fingerprint, "dialog", false).unwrap());
        let input: crate::models::ProfileInput =
            serde_json::from_value(serde_json::json!({ "name": "n", "host": "127.0.0.1", "port": port, "username": "u", "authKind": "password", "defaultRemotePath": "/" })).unwrap();
        let profile = crate::app_db::save_profile(&db, &input).unwrap();
        let pool = crate::ssh::create_session_pool(db, profile, Some(Arc::new("right".to_owned().into())), None, None, &Default::default());
        // One big file signs in several times at once: they end together, which counts once.
        let (one, two, three) = tokio::join!(russh_pool_create_new_handle(&pool), russh_pool_create_new_handle(&pool), russh_pool_create_new_handle(&pool));
        assert!(one.is_err() && two.is_err() && three.is_err());
        assert!( crate::ssh::refused_login(&pool.state.lock().unwrap()).is_none());
        for (try_number, reached) in [(2, 4), (3, 4)] {
            let error = russh_pool_create_new_handle(&pool).await.err().unwrap();
            assert!(matches!(&error, RusshClientError::ConnectionFailed(why) if why == crate::ssh::ENDED_DURING_SIGN_IN), "try {try_number}: {error}");
            assert_eq!(tries.load(Ordering::SeqCst), reached, "try {try_number}");
        }
    }

    #[test]
    fn test_russh_client_error_display() {
        // D1: the error displays as the payload JSON; its `error` is the plain text this variant always showed.
        let text = "HOST_KEY_MISMATCH: Host key changed before authentication for host 10.0.0.1. Expected aabbcc, received ddeeff";
        let received = crate::host_key_policy::ReceivedKey { key_type: "ssh-ed25519", sha256: "ddeeff", md5: None };
        let rows = vec![(Some("ssh-ed25519".to_string()), "aabbcc".to_string(), Some(1), Some(2))];
        let payload = Box::new(crate::host_key_policy::mismatch("10.0.0.1", &rows, &received, text.to_string()));
        let err = RusshClientError::HostKeyMismatch { host: "10.0.0.1".into(), expected: "aabbcc".into(), received: "ddeeff".into(), payload };
        let formatted = format!("{err}");
        let parsed = crate::host_key_policy::parse_mismatch(&formatted).expect("payload JSON");
        assert_eq!(parsed.error, text);
        assert_eq!(parsed.to_string(), text);
        assert_eq!((parsed.host.as_str(), parsed.port, parsed.received_fingerprint.as_str()), ("10.0.0.1", 22, "ddeeff"));
        assert_eq!(pool_error_text("context", &err), formatted, "no prefix: the UI must be able to parse it");

        let auth_err = RusshClientError::AuthenticationFailed("bad password".into());
        assert!(format!("{auth_err}").contains("bad password"));
    }

    #[tokio::test]
    async fn test_fire_send_ssh_handler_refuses_unknown_and_mismatch() {
        let tmp = crate::test_dir::tempdir().expect("Failed to create tempdir");
        let db_path = tmp.path().join("handler_test.sqlite");
        app_db::init(&db_path).expect("Failed to init SQLite db");

        // Key A (ed25519)
        let key_a = parse_public_key_base64(
            "AAAAC3NzaC1lZDI1NTE5AAAAILagOJFgwaMNhBWQINinKOXmqS4Gh5NgxgriXwdOoINJ",
        )
        .expect("Failed to parse key A");
        let pk_a = russh::keys::PublicKeyOrCertificate::from(key_a);

        // Key B (p256)
        let key_b = parse_public_key_base64(
            "AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBMxBTpMIGvo7CnordO7wP0QQRqpBwUjOLl4eMhfucfE1sjTYyK5wmTl1UqoSDS1PtRVTBdl+0+9pquFb46U7fwg=",
        )
        .expect("Failed to parse key B");
        let pk_b = russh::keys::PublicKeyOrCertificate::from(key_b);

        let mut handler = FireSendSshHandler::new(db_path.clone(), "192.168.1.100".into(), None);

        // Handshake 1: unknown host is refused before auth, and nothing is stored
        let received_a = match handler.check_server_key(&pk_a).await {
            Err(RusshClientError::HostKeyUnknown { host, received }) => {
                assert_eq!(host, "192.168.1.100");
                received
            }
            other => panic!("Expected HostKeyUnknown on first contact, got: {other:?}"),
        };
        assert_eq!(app_db::get_host_key(&db_path, "192.168.1.100").expect("DB query failed"), None);

        // A fingerprint the user supplied for this connect is accepted but not stored either
        let mut confirmed = FireSendSshHandler::new(db_path.clone(), "192.168.1.100".into(), Some(received_a.clone()));
        assert!(confirmed.check_server_key(&pk_a).await.expect("supplied fingerprint matches"));
        assert_eq!(app_db::get_host_key(&db_path, "192.168.1.100").expect("DB query failed"), None);

        // The UI trust step (ssh::trust_host_key) is the only writer
        app_db::save_host_key(&db_path, "192.168.1.100", &received_a).expect("trust");
        let stored = app_db::get_host_key(&db_path, "192.168.1.100")
            .expect("DB query failed")
            .expect("Host key must be recorded in DB");

        // Handshake 2: Subsequent connection with same key must succeed
        let res2 = handler.check_server_key(&pk_a).await;
        assert!(res2.is_ok(), "Subsequent connection with same key must succeed");
        assert!(res2.unwrap());

        // Handshake 3: Connection with rotated/different key must fail with HostKeyMismatch
        let res3 = handler.check_server_key(&pk_b).await;
        match res3 {
            Err(RusshClientError::HostKeyMismatch {
                host,
                expected,
                received,
                ..
            }) => {
                assert_eq!(host, "192.168.1.100");
                assert_eq!(expected, stored);
                assert_ne!(expected, received);
            }
            other => panic!("Expected HostKeyMismatch error, got: {other:?}"),
        }

        // Handshake 4: Handler with explicit expected_fingerprint mismatch
        let mut strict_handler = FireSendSshHandler::new(
            db_path.clone(),
            "unseen.host".into(),
            Some("expected_fake_fingerprint_12345".into()),
        );
        let res4 = strict_handler.check_server_key(&pk_a).await;
        match res4 {
            Err(RusshClientError::HostKeyMismatch {
                host,
                expected,
                received,
                ..
            }) => {
                assert_eq!(host, "unseen.host");
                assert_eq!(expected, "expected_fake_fingerprint_12345");
                assert_ne!(expected, received);
            }
            other => panic!("Expected HostKeyMismatch on explicit expected mismatch, got: {other:?}"),
        }
    }

    #[test]
    fn test_russh_remote_exec_command_wrapping() {
        let cmd = "uname -a";
        let empty_cwd = "";
        let wrapped_empty = if empty_cwd.is_empty() || empty_cwd == "." {
            cmd.to_string()
        } else {
            format!("cd -- {} && {}", crate::ssh::shell_quote_posix(empty_cwd), cmd)
        };
        assert_eq!(wrapped_empty, "uname -a");

        let dot_cwd = ".";
        let wrapped_dot = if dot_cwd.is_empty() || dot_cwd == "." {
            cmd.to_string()
        } else {
            format!("cd -- {} && {}", crate::ssh::shell_quote_posix(dot_cwd), cmd)
        };
        assert_eq!(wrapped_dot, "uname -a");

        let real_cwd = "/var/log/app's data";
        let wrapped_real = if real_cwd.is_empty() || real_cwd == "." {
            cmd.to_string()
        } else {
            format!("cd -- {} && {}", crate::ssh::shell_quote_posix(real_cwd), cmd)
        };
        assert_eq!(wrapped_real, "cd -- '/var/log/app'\\''s data' && uname -a");
    }

    #[test]
    fn test_sftp_attrs_decoding_and_permissions_extraction() {
        let mut raw = Vec::new();
        // Flags: SIZE (0x1) | PERMISSIONS (0x4) | ACMODTIME (0x8)
        let flags: u32 = 0x0000_0001 | 0x0000_0004 | 0x0000_0008;
        raw.extend_from_slice(&flags.to_be_bytes());
        // Size: 10485760 (10 MB)
        raw.extend_from_slice(&10485760u64.to_be_bytes());
        // Permissions: 0o040755 (directory, rwxr-xr-x)
        raw.extend_from_slice(&0o040755u32.to_be_bytes());
        // atime: 1600000000, mtime: 1700000000
        raw.extend_from_slice(&1600000000u32.to_be_bytes());
        raw.extend_from_slice(&1700000000u32.to_be_bytes());

        let mut offset = 0;
        let attrs = decode_attrs(&raw, &mut offset).expect("Failed to decode valid ATTRS");
        assert_eq!(offset, raw.len());
        assert_eq!(attrs.size, Some(10485760));
        assert_eq!(attrs.permissions, Some(0o040755));
        assert_eq!(attrs.atime, Some(1600000000));
        assert_eq!(attrs.mtime, Some(1700000000));
        assert_eq!(attrs.uid, None);
        assert_eq!(attrs.gid, None);

        let perm = attrs.permissions.unwrap();
        let entry_type = if crate::ssh::is_dir_mode(perm) { "d" } else { "f" };
        assert_eq!(entry_type, "d");
    }

    #[test]
    fn test_russh_pool_round_robin_indexing_logic() {
        let mut rr_index = 0usize;
        let pool_len = 3usize;

        let mut selected = Vec::new();
        for _ in 0..6 {
            let idx = rr_index % pool_len;
            rr_index = (idx + 1) % pool_len;
            selected.push(idx);
        }
        assert_eq!(selected, vec![0, 1, 2, 0, 1, 2]);

        // When a connection is dropped and pool shrinks to 2
        let pool_len = 2usize;
        let mut selected_after_drop = Vec::new();
        for _ in 0..4 {
            let idx = rr_index % pool_len;
            rr_index = (idx + 1) % pool_len;
            selected_after_drop.push(idx);
        }
        assert_eq!(selected_after_drop, vec![0, 1, 0, 1]);
    }

    const FOLDER: u32 = 0o040755;
    const FILE: u32 = 0o100644;
    const LINK: u32 = 0o120777;

    /// In-memory SFTP server for tree tests over a pipe. `nodes` maps a path to its mode; READDIR answers at most 100
    /// names (like OpenSSH); REMOVE/RMDIR of a path in `deny` answers permission denied; RMDIR of a folder that is not
    /// empty fails, so removing a folder before its contents would show up as a failure.
    async fn fake_tree_server(
        mut srv: tokio::io::DuplexStream,
        nodes: Arc<std::sync::Mutex<std::collections::BTreeMap<String, u32>>>,
        deny: Vec<String>,
    ) {
        let children = |nodes: &std::collections::BTreeMap<String, u32>, dir: &str| -> Vec<(String, u32)> {
            nodes
                .iter()
                .filter_map(|(p, m)| match p.rsplit_once('/') {
                    Some((parent, name)) if parent == dir => Some((name.to_string(), *m)),
                    _ => None,
                })
                .collect()
        };
        let mut buf = Vec::new();
        let mut handles: std::collections::HashMap<Vec<u8>, (String, usize)> = std::collections::HashMap::new();
        while let Ok((msg_type, id, body)) = read_sftp_packet_framed(&mut srv, &mut buf).await {
            let reply = {
                let mut reply = Vec::new();
                let status = |reply: &mut Vec<u8>, code: u32| {
                    reply.push(SSH_FXP_STATUS);
                    reply.extend_from_slice(&id.to_be_bytes());
                    reply.extend_from_slice(&code.to_be_bytes());
                    encode_string("fake", reply);
                    encode_string("", reply);
                };
                let mut at = 5;
                let mut nodes = nodes.lock().unwrap();
                match msg_type {
                    SSH_FXP_LSTAT => match nodes.get(&decode_string(&body, &mut at).unwrap()) {
                        Some(mode) => {
                            reply.push(SSH_FXP_ATTRS);
                            reply.extend_from_slice(&id.to_be_bytes());
                            reply.extend_from_slice(&4u32.to_be_bytes());
                            reply.extend_from_slice(&mode.to_be_bytes());
                        }
                        None => status(&mut reply, SSH_FX_NO_SUCH_FILE),
                    },
                    SSH_FXP_REALPATH => {
                        reply.push(SSH_FXP_NAME);
                        reply.extend_from_slice(&id.to_be_bytes());
                        reply.extend_from_slice(&1u32.to_be_bytes());
                        encode_string(&format!("/real{}", decode_string(&body, &mut at).unwrap()), &mut reply);
                        encode_string("", &mut reply);
                        reply.extend_from_slice(&0u32.to_be_bytes());
                    }
                    SSH_FXP_OPENDIR => {
                        let path = decode_string(&body, &mut at).unwrap();
                        if nodes.get(&path).is_some_and(|m| m & 0o170000 == 0o040000) {
                            let handle = format!("h{id}").into_bytes();
                            handles.insert(handle.clone(), (path, 0));
                            reply.push(SSH_FXP_HANDLE);
                            reply.extend_from_slice(&id.to_be_bytes());
                            encode_bytes(&handle, &mut reply);
                        } else {
                            status(&mut reply, SSH_FX_NO_SUCH_FILE);
                        }
                    }
                    SSH_FXP_READDIR => {
                        let (dir, cursor) = handles.get_mut(&decode_bytes(&body, &mut at).unwrap()).unwrap();
                        let page: Vec<(String, u32)> = children(&nodes, dir).into_iter().skip(*cursor).take(100).collect();
                        *cursor += page.len();
                        if page.is_empty() {
                            status(&mut reply, SSH_FX_EOF);
                        } else {
                            reply.push(SSH_FXP_NAME);
                            reply.extend_from_slice(&id.to_be_bytes());
                            reply.extend_from_slice(&(page.len() as u32).to_be_bytes());
                            for (name, mode) in page {
                                encode_string(&name, &mut reply);
                                encode_string(&name, &mut reply);
                                reply.extend_from_slice(&4u32.to_be_bytes());
                                reply.extend_from_slice(&mode.to_be_bytes());
                            }
                        }
                    }
                    SSH_FXP_REMOVE | SSH_FXP_RMDIR => {
                        let path = decode_string(&body, &mut at).unwrap();
                        let code = match nodes.get(&path) {
                            _ if deny.contains(&path) => 3,
                            None => SSH_FX_NO_SUCH_FILE,
                            Some(mode) if (mode & 0o170000 == 0o040000) != (msg_type == SSH_FXP_RMDIR) => SSH_FX_FAILURE,
                            Some(_) if !children(&nodes, &path).is_empty() => SSH_FX_FAILURE,
                            Some(_) => {
                                nodes.remove(&path);
                                SSH_FX_OK
                            }
                        };
                        status(&mut reply, code);
                    }
                    _ => status(&mut reply, SSH_FX_OK),
                }
                reply
            };
            if write_sftp_packet_async(&mut srv, &reply).await.is_err() || srv.flush().await.is_err() {
                break;
            }
        }
    }

    fn fake_tree(entries: &[(&str, u32)], deny: &[&str]) -> (tokio::io::DuplexStream, Arc<std::sync::Mutex<std::collections::BTreeMap<String, u32>>>) {
        let nodes = Arc::new(std::sync::Mutex::new(entries.iter().map(|(p, m)| (p.to_string(), *m)).collect()));
        let (client, srv) = tokio::io::duplex(1 << 20);
        tokio::spawn(fake_tree_server(srv, Arc::clone(&nodes), deny.iter().map(|d| d.to_string()).collect()));
        (client, nodes)
    }

    /// `ms` on the way there and back again, like a distant server.
    fn far_away(near: tokio::io::DuplexStream, ms: u64) -> tokio::io::DuplexStream {
        use tokio::io::AsyncReadExt;
        async fn carry(mut from: impl tokio::io::AsyncRead + Unpin, mut to: impl tokio::io::AsyncWrite + Unpin, wait: Duration) {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(tokio::time::Instant, Vec<u8>)>();
            tokio::join!(
                async move {
                    let mut buf = vec![0; 1 << 16];
                    while let Ok(n @ 1..) = from.read(&mut buf).await {
                        let _ = tx.send((tokio::time::Instant::now() + wait, buf[..n].to_vec()));
                    }
                },
                async move {
                    while let Some((at, data)) = rx.recv().await {
                        tokio::time::sleep_until(at).await;
                        if to.write_all(&data).await.is_err() {
                            break;
                        }
                    }
                }
            );
        }
        let (client, line) = tokio::io::duplex(1 << 20);
        let ((line_out, line_in), (near_out, near_in)) = (tokio::io::split(line), tokio::io::split(near));
        tokio::spawn(carry(line_out, near_in, Duration::from_millis(ms)));
        tokio::spawn(carry(near_out, line_in, Duration::from_millis(ms)));
        client
    }

    /// The scan of a sync asked for one page of 100 names after the other: 5,000 files at 100 ms took over 6 seconds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_scan_reads_a_big_folder_ahead() {
        let names: Vec<String> = (0..5000).map(|i| format!("/r/f{i:04}")).collect();
        let mut entries = vec![("/r", FOLDER), ("/r/sub", FOLDER), ("/r/sub/x", FILE)];
        entries.extend(names.iter().map(|p| (p.as_str(), FILE)));
        let (near, _) = fake_tree(&entries, &[]);
        let mut stream = far_away(near, 25);
        let start = std::time::Instant::now();
        let tree = russh_walk_tree_multiplexed_bfs(&mut stream, "/r").await.unwrap();
        let took = start.elapsed();
        assert_eq!((tree.entries.len(), tree.unreadable.len()), (5002, 0));
        assert!(took < Duration::from_millis(1250), "50 pages at 50 ms each would be 2.5 s: {took:?}");
        // Nothing is left on the way for the next one who uses the channel.
        assert_eq!(russh_walk_tree_multiplexed_bfs(&mut stream, "/r/sub").await.unwrap().entries.len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remove_tree_goes_on_past_a_failed_item_keeps_its_folders_and_never_follows_a_root_link() {
        let mut entries = vec![
            ("/r", FOLDER), ("/r/a", FOLDER), ("/r/a/locked.txt", FILE), ("/r/a/x.txt", FILE), ("/r/a/deep", FOLDER),
            ("/r/a/deep/y", FILE), ("/r/b", FOLDER), ("/r/b/ln", LINK), ("/r/empty", FOLDER), ("/r/top.txt", FILE),
            ("/target", FOLDER), ("/target/keep.txt", FILE), ("/link", LINK),
        ];
        // More files than the request window, so the window refills while answers come back.
        let many: Vec<String> = (0..600).map(|i| format!("/r/b/f{i:03}")).collect();
        entries.extend(many.iter().map(|p| (p.as_str(), FILE)));
        let (mut stream, nodes) = fake_tree(&entries, &["/r/a/locked.txt"]);

        let (mut found, mut files, mut dirs, mut failed) = ((0, 0), 0, 0, Vec::new());
        russh_remove_tree(&mut stream, "/r", |event| match event {
            RemoveTreeEvent::Found { files, dirs } => found = (files, dirs),
            RemoveTreeEvent::Removed { dir: false } => files += 1,
            RemoveTreeEvent::Removed { dir: true } => dirs += 1,
            RemoveTreeEvent::Failed { path, error } => failed.push((path.to_string(), error)),
        })
        .await
        .unwrap();
        assert_eq!(found, (605, 5), "files (the link counts as one) and folders (the root counts as one)");
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0].0, "/r/a/locked.txt");
        assert_eq!(failed[0].1, "SFTP Remove failed (code 3): fake");
        // /r/a and /r keep the failed file, so they stay and are not reported as failures of their own.
        assert_eq!((files, dirs), (604, 3));
        let left: Vec<String> = nodes.lock().unwrap().keys().cloned().collect();
        assert_eq!(left, ["/link", "/r", "/r/a", "/r/a/locked.txt", "/target", "/target/keep.txt"]);

        // A root that is a link (here to a folder) is removed itself; what it points at is not touched.
        russh_remove_recursive(&mut stream, "/link").await.unwrap();
        let left: Vec<String> = nodes.lock().unwrap().keys().cloned().collect();
        assert_eq!(left, ["/r", "/r/a", "/r/a/locked.txt", "/target", "/target/keep.txt"]);
        // A missing root is not an error; a kept item is the error of the plain recursive remove.
        russh_remove_recursive(&mut stream, "/gone").await.unwrap();
        assert_eq!(russh_remove_recursive(&mut stream, "/r").await.unwrap_err(), "SFTP Remove failed (code 3): fake");
    }

    /// A socket (0o140000) and a block device (0o060000) carry the folder bit 0o040000 among their type bits: the
    /// walk and the listing take them as files, so the remove deletes them (REMOVE) instead of an RMDIR that fails.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remove_tree_and_listing_take_sockets_and_devices_as_files() {
        let entries = [
            ("/r", FOLDER), ("/r/sock", 0o140755), ("/r/blk", 0o060660), ("/r/fifo", 0o010644), ("/r/chr", 0o020666),
            ("/r/sub", FOLDER), ("/r/sub/sock", 0o140755), ("/r/sub/f", FILE),
        ];
        let (mut stream, nodes) = fake_tree(&entries, &[]);
        let listed = russh_remote_list_fast(&mut stream, "/r", false).await.unwrap();
        let dirs: Vec<&str> = listed.list.iter().filter(|e| e.entry_type == "d").map(|e| e.name.as_str()).collect();
        assert_eq!(dirs, ["sub"]);
        let (mut found, mut failed) = ((0, 0), Vec::new());
        russh_remove_tree(&mut stream, "/r", |event| match event {
            RemoveTreeEvent::Found { files, dirs } => found = (files, dirs),
            RemoveTreeEvent::Failed { path, error } => failed.push((path.to_string(), error)),
            RemoveTreeEvent::Removed { .. } => {}
        })
        .await
        .unwrap();
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(found, (6, 2));
        assert!(nodes.lock().unwrap().is_empty(), "{:?}", nodes.lock().unwrap());
    }

    /// A search must end early on a big server, and leave the channel usable.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_walk_can_stop_early_and_leaves_the_channel_clean() {
        let folders: Vec<String> = (0..300).map(|i| format!("/r/d{i:03}")).collect();
        let files: Vec<String> = folders.iter().flat_map(|d| (0..250).map(move |i| format!("{d}/f{i:03}"))).collect();
        let mut entries = vec![("/r", FOLDER)];
        entries.extend(folders.iter().map(|p| (p.as_str(), FOLDER)));
        entries.extend(files.iter().map(|p| (p.as_str(), FILE)));
        let (mut stream, _nodes) = fake_tree(&entries, &[]);
        let mut seen = 0;
        let tree = russh_walk_tree_visit(&mut stream, "/r", |entry| {
            seen += 1;
            match entry.name.as_str() {
                _ if seen > 1000 => Visit::Stop,
                "f007" => Visit::Keep,
                _ => Visit::Skip,
            }
        })
        .await
        .unwrap();
        assert!(!tree.entries.is_empty() && tree.entries.iter().all(|e| e.name == "f007"));
        assert!(seen < 10_000, "{seen} of {} entries were still read after the stop", files.len());
        let after = russh_remote_list_fast(&mut stream, "/r/d000", false).await.unwrap();
        assert_eq!(after.list.len(), 250);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn listing_a_big_folder_returns_every_entry_with_the_real_path_in_one_round_trip_less() {
        let names: Vec<String> = (0..1234).map(|i| format!("/big/f{i:04}")).collect();
        let mut entries = vec![("/big", FOLDER), ("/big/sub", FOLDER)];
        entries.extend(names.iter().map(|p| (p.as_str(), FILE)));
        let (mut stream, _nodes) = fake_tree(&entries, &[]);
        // Absolute path: REALPATH and OPENDIR go out together; the fake server's REALPATH answer is "/real<path>".
        let payload = russh_remote_list_fast(&mut stream, "/big", true).await.unwrap();
        assert_eq!(payload.real_path, "/real/big");
        assert_eq!(payload.list.len(), 1235);
        assert!(payload.list.iter().any(|e| e.name == "sub" && e.entry_type == "d" && e.path == "/real/big/sub"));
        // The channel is clean afterwards: the next request gets its own answer.
        let again = russh_remote_list_fast(&mut stream, "/big", false).await.unwrap();
        assert_eq!((again.real_path.as_str(), again.list.len()), ("/big", 1235));
    }
}

#[cfg(test)]
mod packet_count_tests {
    use super::{Packets, ReadAhead};
    use std::time::Duration;

    /// A reader and a writer in tasks of their own, the write stuck until the other side reads: the answers that arrive
    /// meanwhile reach the reader in order, and the end of the connection ends the write.
    #[tokio::test]
    async fn a_waiting_write_passes_answers_on_and_ends_with_the_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (near, far) = tokio::io::duplex(8);
        let (mut read, mut write) = tokio::io::split(ReadAhead::new(near));
        let (mut far_read, mut far_write) = tokio::io::split(far);
        let reader = tokio::spawn(async move {
            let mut got = vec![0u8; 1000];
            read.read_exact(&mut got).await.map(|_| got)
        });
        let writer = tokio::spawn(async move { write.write_all(&[7; 10_000]).await });
        let sent: Vec<u8> = (0..1000u32).map(|n| n as u8).collect();
        let limit = Duration::from_secs(5);
        tokio::time::timeout(limit, far_write.write_all(&sent)).await.unwrap().unwrap();
        assert_eq!(tokio::time::timeout(limit, reader).await.unwrap().unwrap().unwrap(), sent);
        let mut some = [0u8; 100];
        far_read.read_exact(&mut some).await.unwrap();
        assert!(!writer.is_finished());
        far_write.shutdown().await.unwrap();
        assert!(tokio::time::timeout(limit, writer).await.expect("the write waits for ever").unwrap().is_err());
    }

    #[test]
    fn packets_are_counted_however_the_bytes_are_cut() {
        let bytes: Vec<u8> = [&[0, 0, 0, 3, 7, 8, 9][..], &[0, 0, 0, 0], &[0, 0, 1, 0], &[5; 256]].concat();
        for piece in 1..=bytes.len() {
            let mut packets = Packets::default();
            bytes.chunks(piece).for_each(|chunk| packets.feed(chunk));
            assert_eq!((packets.whole, packets.header_len), (3, 0), "{piece}");
            packets.feed(&bytes[..6]);
            assert_eq!((packets.whole, packets.header_len), (3, 4), "{piece}: half a packet");
        }
    }
}
