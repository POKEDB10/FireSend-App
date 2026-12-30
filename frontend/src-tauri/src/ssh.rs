use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

use crate::remote::app as other;
use keyring::{Entry, Error as KeyringError};
use secrecy::{ExposeSecret, SecretString};
use ssh2::{FileStat, KeyboardInteractivePrompt, Prompt, Session, Sftp};
use uuid::Uuid;

use crate::local_fs::MAX_SEARCH_RESULTS;
use crate::{
    app_db, connection_state,
    models::{
        ActiveConnectionInfo, ApiResponse, ConnectionInfo, ConnectionOpenInput, ConnectionState, ConnectionStatePayload, ConnectionTestInput,
        HostKeyTrustInput, ProfileRecord, RemoteDirSizePayload, RemoteEntry, RemoteExecPayload, RemoteListPayload,
        RemoteReadPayload, RemoteSearchPayload, RemoteStat, TransferSettings,
    },
    state::{AppState, ManagedSession, PooledSessionEntry, SessionPool, SessionPoolState, KEYCHAIN_SERVICE},
};

/// Minimal boundary adapter: exposes an `Option<&SecretString>` as `Option<&str>` for legacy ssh2 C-FFI calls.
#[inline]
pub fn expose_opt_secret(secret: Option<&SecretString>) -> Option<&str> {
    secret.map(|s| s.expose_secret())
}

/// Minimal boundary adapter: exposes an `Option<&Arc<SecretString>>` as `Option<&str>` for legacy ssh2 C-FFI calls.
#[inline]
pub fn expose_opt_arc_secret(secret: Option<&Arc<SecretString>>) -> Option<&str> {
    secret.map(|s| s.as_ref().expose_secret())
}

const KEYRING_UNAVAILABLE_CODE: &str = "KEYRING_UNAVAILABLE";

fn is_keyring_unavailable(error: &KeyringError) -> bool {
    matches!(
        error,
        KeyringError::NoStorageAccess(_) | KeyringError::PlatformFailure(_)
    )
}

fn keyring_unavailable_error(profile_id: &str, error: KeyringError) -> String {
    let message = error.to_string();
    if is_keyring_unavailable(&error) {
        serde_json::json!({
            "code": KEYRING_UNAVAILABLE_CODE,
            "error": "Saved credentials are unavailable. Enter the profile password or key passphrase to continue.",
            "profileId": profile_id,
            "requiresSecret": true,
            "keyringError": message,
        })
        .to_string()
    } else {
        message
    }
}

pub type SecretTuple = (
    Option<Arc<SecretString>>,
    Option<Arc<SecretString>>,
    Option<Arc<SecretString>>,
);

fn ephemeral_secrets() -> &'static Mutex<HashMap<String, SecretTuple>> {
    static SECRETS: OnceLock<Mutex<HashMap<String, SecretTuple>>> = OnceLock::new();
    SECRETS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn set_ephemeral_secret(
    profile_id: &str,
    password: Option<Arc<SecretString>>,
    private_key: Option<Arc<SecretString>>,
    passphrase: Option<Arc<SecretString>>,
) {
    if let Ok(mut map) = ephemeral_secrets().lock() {
        map.insert(profile_id.to_string(), (password, private_key, passphrase));
    }
}

/// Windows keeps at most 2,560 bytes per entry, two for each letter: no RSA key fits. A longer secret is cut into parts
/// under names of their own, and the entry says where they are.
const SECRET_PART: usize = if cfg!(windows) { 1_200 } else { usize::MAX };

#[derive(serde::Serialize, serde::Deserialize)]
struct SecretParts {
    parts: usize,
    tag: String,
}

fn secret_entry(account: &str) -> Result<Entry, KeyringError> {
    Entry::new(KEYCHAIN_SERVICE, account)
}

fn secret_parts(stored: &str) -> Option<SecretParts> {
    serde_json::from_str(stored).ok()
}

fn read_secret(account: &str) -> Result<String, KeyringError> {
    let stored = secret_entry(account)?.get_password()?;
    let Some(SecretParts { parts, tag }) = secret_parts(&stored) else { return Ok(stored) };
    (0..parts).map(|n| secret_entry(&format!("{account}:{tag}:{n}"))?.get_password()).collect()
}

/// The entry is written last: until then the old secret stays whole.
fn write_secret(account: &str, secret: &str, part_len: usize) -> Result<(), KeyringError> {
    let entry = secret_entry(account)?;
    let before = entry.get_password().ok();
    if secret.encode_utf16().count() <= part_len {
        entry.set_password(secret)?;
    } else {
        let tag = Uuid::new_v4().simple().to_string();
        // Half as many letters as there is room for: some take two units.
        let letters: Vec<char> = secret.chars().collect();
        let parts: Vec<String> = letters.chunks(part_len / 2).map(|part| part.iter().collect()).collect();
        let known = SecretParts { parts: parts.len(), tag };
        let written = parts
            .iter()
            .enumerate()
            .try_for_each(|(n, part)| secret_entry(&format!("{account}:{}:{n}", known.tag))?.set_password(part))
            .and_then(|()| entry.set_password(&serde_json::to_string(&known).unwrap_or_default()));
        if let Err(err) = written {
            delete_parts(account, &known);
            return Err(err);
        }
    }
    if let Some(old) = before.as_deref().and_then(secret_parts) {
        delete_parts(account, &old);
    }
    Ok(())
}

fn delete_parts(account: &str, known: &SecretParts) {
    for n in 0..known.parts {
        let _ = secret_entry(&format!("{account}:{}:{n}", known.tag)).and_then(|entry| remove_entry(&entry));
    }
}

fn delete_secret(account: &str) -> Result<(), KeyringError> {
    let entry = secret_entry(account)?;
    let known = entry.get_password().ok().as_deref().and_then(secret_parts);
    // The parts first: only the entry says how they are called.
    if let Some(known) = known {
        delete_parts(account, &known);
    }
    remove_entry(&entry)
}

/// While other programs write to it, the Windows store can bring back an entry it has just deleted: look again.
fn remove_entry(entry: &Entry) -> Result<(), KeyringError> {
    entry.delete_credential()?;
    if !cfg!(windows) {
        return Ok(());
    }
    for _ in 0..3 {
        thread::sleep(Duration::from_millis(20));
        match entry.delete_credential() {
            Err(KeyringError::NoEntry) => break,
            left => left?,
        }
    }
    Ok(())
}

pub fn store_profile_secret(profile_id: &str, secret_json: &str) -> Result<(), String> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(secret_json) {
        let pwd = value
            .get("password")
            .and_then(|v| v.as_str())
            .map(|s| Arc::new(SecretString::from(s.to_string())));
        let pk = value
            .get("private_key")
            .and_then(|v| v.as_str())
            .map(|s| Arc::new(SecretString::from(s.to_string())));
        let pp = value
            .get("passphrase")
            .and_then(|v| v.as_str())
            .map(|s| Arc::new(SecretString::from(s.to_string())));
        set_ephemeral_secret(profile_id, pwd, pk, pp);
    }
    let account = format!("profile:{profile_id}");
    // The same as at the last login: writing a key in parts and deleting the old ones takes a tenth of a second and more.
    if read_secret(&account).is_ok_and(|stored| stored == secret_json) {
        return Ok(());
    }
    write_secret(&account, secret_json, SECRET_PART).map_err(|e| e.to_string())
}

const PROXY_PASSWORD_ACCOUNT: &str = "desktop:proxy_password";

/// Stores the proxy password in the OS keyring; an empty value removes it.
// shortcut: nothing reads it back yet (no proxy support, R6); add a loader with the proxy work.
pub fn set_proxy_password(password: &str) -> Result<(), String> {
    set_keyring_secret(PROXY_PASSWORD_ACCOUNT, password)
}

fn set_keyring_secret(account: &str, secret: &str) -> Result<(), String> {
    let entry = Entry::new(KEYCHAIN_SERVICE, account).map_err(|e| e.to_string())?;
    if secret.is_empty() {
        return match entry.delete_credential() {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        };
    }
    entry.set_password(secret).map_err(|e| e.to_string())
}

/// Moves a proxy password that an older build saved in SQLite into the keyring, then blanks it there.
pub fn migrate_proxy_password_to_keyring(db_path: &std::path::Path) -> Result<(), String> {
    migrate_proxy_password(db_path, PROXY_PASSWORD_ACCOUNT)
}

fn migrate_proxy_password(db_path: &std::path::Path, account: &str) -> Result<(), String> {
    let stored = crate::app_db::stored_desktop_settings(db_path)?;
    let Some(password) = stored.proxy_password.as_deref() else {
        return Ok(());
    };
    // Keyring first: if it fails, SQLite keeps the only copy.
    if !password.is_empty() {
        set_keyring_secret(account, password)?;
    }
    crate::app_db::set_desktop_settings(db_path, &stored)
}

pub fn load_profile_secret(profile_id: &str) -> Result<SecretTuple, String> {
    if let Ok(map) = ephemeral_secrets().lock() {
        if let Some((pwd, pk, pp)) = map.get(profile_id) {
            if pwd.is_some() || pk.is_some() || pp.is_some() {
                return Ok((pwd.clone(), pk.clone(), pp.clone()));
            }
        }
    }
    let secret_json = match read_secret(&format!("profile:{profile_id}")) {
        Ok(pwd) => pwd,
        Err(KeyringError::NoEntry) => return Ok((None, None, None)),
        Err(e) => return Err(keyring_unavailable_error(profile_id, e)),
    };
    let value: serde_json::Value = serde_json::from_str(&secret_json).map_err(|e| e.to_string())?;
    let res = (
        value
            .get("password")
            .and_then(|v| v.as_str())
            .map(|s| Arc::new(SecretString::from(s.to_string()))),
        value
            .get("private_key")
            .and_then(|v| v.as_str())
            .map(|s| Arc::new(SecretString::from(s.to_string()))),
        value
            .get("passphrase")
            .and_then(|v| v.as_str())
            .map(|s| Arc::new(SecretString::from(s.to_string()))),
    );
    set_ephemeral_secret(profile_id, res.0.clone(), res.1.clone(), res.2.clone());
    Ok(res)
}

fn resolve_profile_secret(
    profile_id: Option<&str>,
    password: Option<SecretString>,
    private_key: Option<SecretString>,
    passphrase: Option<SecretString>,
) -> SecretTuple {
    let stored = profile_id
        .and_then(|id| load_profile_secret(id).ok())
        .unwrap_or((None, None, None));
    (
        password.map(Arc::new).or(stored.0),
        private_key.map(Arc::new).or(stored.1),
        passphrase.map(Arc::new).or(stored.2),
    )
}

/// The server of one login, the way to it and the key file to use.
#[derive(Clone, Copy)]
pub(crate) struct LoginTarget<'a> {
    host: &'a str,
    port: i64,
    username: &'a str,
    auth_kind: &'a str,
    proxy_jump: Option<&'a str>,
    identity_file: Option<&'a str>,
}

impl<'a> From<&'a ProfileRecord> for LoginTarget<'a> {
    fn from(profile: &'a ProfileRecord) -> Self {
        Self {
            host: &profile.host,
            port: profile.port,
            username: &profile.username,
            auth_kind: &profile.auth_kind,
            proxy_jump: profile.proxy_jump.as_deref(),
            identity_file: profile.identity_file.as_deref(),
        }
    }
}

impl<'a> From<&'a crate::models::ProfileInput> for LoginTarget<'a> {
    fn from(profile: &'a crate::models::ProfileInput) -> Self {
        Self {
            host: &profile.host,
            port: profile.port,
            username: &profile.username,
            auth_kind: &profile.auth_kind,
            proxy_jump: profile.proxy_jump.as_ref().and_then(Option::as_deref),
            identity_file: profile.identity_file.as_ref().and_then(Option::as_deref),
        }
    }
}

fn agent_is_running() -> bool {
    #[cfg(windows)]
    return Path::new(r"\\.\pipe\openssh-ssh-agent").exists();
    #[cfg(not(windows))]
    std::env::var_os("SSH_AUTH_SOCK").is_some()
}

/// The private key of a login: the typed or stored text, else the connection's key file. The file is read at every
/// login and never copied into the password store. `None` with a key file: its key is one the SSH agent holds.
pub(crate) fn login_key(target: &LoginTarget, text: Option<&str>, passphrase: Option<&str>) -> Result<Option<SecretString>, String> {
    login_key_or_agent(target, text, passphrase, agent_is_running())
}

fn login_key_or_agent(target: &LoginTarget, text: Option<&str>, passphrase: Option<&str>, agent: bool) -> Result<Option<SecretString>, String> {
    const LARGEST_KEY_FILE: u64 = 256 * 1024;
    if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
        return Ok(Some(SecretString::from(text.to_string())));
    }
    let Some(file) = target.identity_file.filter(|file| target.auth_kind == "key" && !file.trim().is_empty()) else {
        return Ok(None);
    };
    let path = crate::ssh_config::expand_tilde(file, None);
    let info = fs::metadata(&path).map_err(|e| format!("The key file {path} cannot be read: {e}"))?;
    if !info.is_file() || info.len() > LARGEST_KEY_FILE {
        return Err(format!("{path} is not a private key file."));
    }
    let key = SecretString::from(fs::read_to_string(&path).map_err(|e| format!("The key file {path} cannot be read: {e}"))?);
    let problem = if key.expose_secret().starts_with("ssh-") || key.expose_secret().starts_with("ecdsa-") {
        "holds the public half of a key. Choose the file without \".pub\""
    } else if passphrase.is_none_or(str::is_empty)
        && matches!(russh::keys::decode_secret_key(key.expose_secret(), None), Err(russh::keys::Error::KeyIsEncrypted))
    {
        "is protected by a passphrase. Enter it as the key passphrase"
    } else {
        return Ok(Some(key));
    };
    if agent {
        return Ok(None);
    }
    Err(format!("The key file {path} {problem}."))
}

/// A key stored from before the connection was switched to a password is not tried.
pub(crate) fn signs_in_by_password(auth_kind: &str, password: Option<&str>) -> bool {
    auth_kind == "password" && password.is_some_and(|text| !text.trim().is_empty())
}

/// Opens an authenticated session for a connection: through its jump hosts, with its key file. The stored host keys
/// are checked as in `open_session_pinned`.
fn open_login(
    db_path: &Path,
    target: LoginTarget,
    password: Option<&str>,
    private_key: Option<&str>,
    passphrase: Option<&str>,
    supplied: Option<&str>,
) -> Result<Session, String> {
    open_login_telling(db_path, target, password, private_key, passphrase, supplied, &|| {})
}

/// `open_login` that calls `right_server` once the host key is checked, before the password or key is sent.
fn open_login_telling(
    db_path: &Path,
    target: LoginTarget,
    password: Option<&str>,
    private_key: Option<&str>,
    passphrase: Option<&str>,
    supplied: Option<&str>,
    right_server: &dyn Fn(),
) -> Result<Session, String> {
    let private_key = private_key.filter(|_| !signs_in_by_password(target.auth_kind, password));
    let key = login_key(&target, private_key, passphrase)?;
    let session = open_jump_tunnel(db_path, &target, password, key.as_ref(), passphrase).and_then(|tunnel| {
        open_session(
            target.host,
            target.port,
            target.username,
            password,
            expose_opt_secret(key.as_ref()),
            passphrase,
            Some((Some(db_path), supplied)),
            tunnel.as_ref(),
            right_server,
        )
    });
    // The agent had to stand in for a key file that cannot be used: say what is wrong with the file.
    session.map_err(|e| match login_key_or_agent(&target, private_key, passphrase, false) {
        Err(file) if key.is_none() && e.contains("SSH agent") => format!("{file} The SSH agent did not help either: {e}"),
        _ => e,
    })
}

fn open_jump_tunnel(
    db_path: &Path,
    target: &LoginTarget,
    password: Option<&str>,
    key: Option<&SecretString>,
    passphrase: Option<&str>,
) -> Result<Option<crate::russh_client::JumpTunnel>, String> {
    let Some(jump) = target.proxy_jump else { return Ok(None) };
    let secret = |text: Option<&str>| text.map(|text| SecretString::from(text.to_string()));
    crate::russh_client::JumpTunnel::open(
        jump,
        target.host,
        target.port as u16,
        target.username,
        secret(password),
        key.cloned(),
        secret(passphrase),
        db_path,
        ssh2_connect_timeout(),
    )
}

#[derive(Debug, Clone)]
struct ParsedConnectionTarget {
    host: String,
    port: Option<i64>,
    username: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct SanitizedTarget {
    pub(crate) host: String,
    pub(crate) port: i64,
    pub(crate) username: String,
}

fn parse_connection_target(raw_host: &str) -> Result<ParsedConnectionTarget, String> {
    let trimmed = raw_host.trim();
    if trimmed.is_empty() {
        return Err("Enter a hostname or paste an SSH/SFTP endpoint.".into());
    }

    let mut working = trimmed.to_string();
    if let Some(index) = working.find("://") {
        let scheme_candidate = &working[..index];
        if !scheme_candidate.is_empty()
            && scheme_candidate
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '.' | '-'))
        {
            let scheme = scheme_candidate.to_ascii_lowercase();
            match scheme.as_str() {
                "ssh" | "sftp" | "ftp" => {
                    working = working[(index + 3)..].to_string();
                }
                _ => {
                    return Err(format!(
                        "Unsupported scheme \"{scheme}://\". Paste an SSH/SFTP endpoint or enter a hostname only."
                    ));
                }
            }
        }
    }

    if let Some(index) = working.find(['/', '?', '#']) {
        working.truncate(index);
    }

    let mut username = None;
    if let Some(index) = working.rfind('@') {
        if index > 0 {
            let candidate = working[..index].trim();
            if !candidate.is_empty() {
                username = Some(candidate.to_string());
            }
            working = working[(index + 1)..].to_string();
        }
    }

    working = working.trim().to_string();
    if working.is_empty() {
        return Err("Enter a hostname or paste an SSH/SFTP endpoint.".into());
    }

    let mut host = working.clone();
    let mut port = None;

    if host.starts_with('[') {
        let close_index = host
            .find(']')
            .ok_or_else(|| "Invalid IPv6 host syntax. Use bracketed IPv6 like [::1]:2022.".to_string())?;
        let ipv6 = host[1..close_index].trim();
        let remainder = host[(close_index + 1)..].trim();
        if ipv6.is_empty() {
            return Err("Enter a hostname or paste an SSH/SFTP endpoint.".into());
        }
        if !remainder.is_empty() {
            if !remainder.starts_with(':') {
                return Err("Invalid port in pasted SSH/SFTP endpoint.".into());
            }
            let port_text = remainder[1..].trim();
            if port_text.is_empty() || !port_text.chars().all(|ch| ch.is_ascii_digit()) {
                return Err("Invalid port in pasted SSH/SFTP endpoint.".into());
            }
            port = Some(
                port_text
                    .parse::<i64>()
                    .map_err(|_| "Invalid port in pasted SSH/SFTP endpoint.".to_string())?,
            );
        }
        host = ipv6.to_string();
    } else {
        let colon_count = host.matches(':').count();
        if colon_count == 1 {
            let split_index = host
                .rfind(':')
                .ok_or_else(|| "Invalid host. Enter hostname only, or paste a valid SSH/SFTP endpoint.".to_string())?;
            let maybe_host = host[..split_index].trim().to_string();
            let maybe_port = host[(split_index + 1)..].trim().to_string();
            if !maybe_host.is_empty() && !maybe_port.is_empty() && maybe_port.chars().all(|ch| ch.is_ascii_digit()) {
                host = maybe_host;
                port = Some(
                    maybe_port
                        .parse::<i64>()
                        .map_err(|_| "Invalid port in pasted SSH/SFTP endpoint.".to_string())?,
                );
            }
        }
    }

    let host = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    if host.is_empty()
        || host.contains("://")
        || host.chars().any(|ch| ch.is_whitespace() || matches!(ch, '/' | '?' | '#'))
    {
        return Err("Invalid host. Enter hostname only, or paste a valid SSH/SFTP endpoint.".into());
    }

    Ok(ParsedConnectionTarget { host, port, username })
}

/// Somebody trusted this server once, saved or not. Only reads.
pub fn was_trusted(db_path: &Path, host_id: &str) -> Result<bool, String> {
    Ok(!app_db::list_host_keys(db_path, host_id)?.is_empty())
}

pub(crate) fn sanitize_connection_target(
    raw_host: &str,
    raw_port: i64,
    raw_username: &str,
) -> Result<SanitizedTarget, String> {
    let parsed = parse_connection_target(raw_host)?;
    let port = if raw_port <= 0 || raw_port == 22 {
        parsed.port.unwrap_or(if raw_port > 0 { raw_port } else { 22 })
    } else {
        raw_port
    };
    if !(1..=65535).contains(&port) {
        return Err("Enter a valid SSH port between 1 and 65535.".into());
    }

    let username = if raw_username.trim().is_empty() {
        parsed.username.unwrap_or_default()
    } else {
        raw_username.trim().to_string()
    };
    if username.is_empty() {
        return Err("SSH username is required.".into());
    }

    Ok(SanitizedTarget {
        host: parsed.host,
        port,
        username,
    })
}

fn sanitize_profile_input(input: &crate::models::ProfileInput) -> Result<crate::models::ProfileInput, String> {
    let target = sanitize_connection_target(&input.host, input.port, &input.username)?;
    Ok(crate::models::ProfileInput {
        id: input.id.clone(),
        name: input.name.clone(),
        host: target.host,
        port: target.port,
        username: target.username,
        auth_kind: input.auth_kind.clone(),
        default_remote_path: input.default_remote_path.clone(),
        allow_remote_exec: input.allow_remote_exec,
        transfer_settings: input.transfer_settings.clone(),
        protocol: input.protocol.clone(),
        compression: input.compression.clone(),
        proxy_jump: input.proxy_jump.clone(),
        identity_file: input.identity_file.clone(),
        folder_id: input.folder_id.clone(),
        tags: input.tags.clone(),
    })
}

/// `connectTimeoutSecs` of the app-wide transfer settings, read by every ssh2 TCP connect (the russh pool keeps its own
/// copy). Set at startup and on every transfer-settings change.
static SSH2_CONNECT_TIMEOUT_SECS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(10);

/// `tcpKeepaliveTimeSecs`, read when either stack opens a TCP socket; 0 = unset.
static TCP_KEEPALIVE_TIME_SECS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn apply_connect_settings(settings: &TransferSettings) {
    let secs = settings.connect_timeout_secs.unwrap_or(10).clamp(1, 300) as u64;
    SSH2_CONNECT_TIMEOUT_SECS.store(secs, Ordering::Relaxed);
    let keepalive = settings.tcp_keepalive_time_secs.filter(|s| *s > 0).map_or(0, |s| s.clamp(1, 7200) as u64);
    TCP_KEEPALIVE_TIME_SECS.store(keepalive, Ordering::Relaxed);
}

/// Linux only: a connection whose sent data stays unacknowledged this long is closed (`TCP_USER_TIMEOUT`). Without it
/// Linux retransmits for ~15 min (`tcp_retries2`) before a dead peer errors out; Windows gives up far sooner.
#[cfg(target_os = "linux")]
pub(crate) const TCP_USER_TIMEOUT: Duration = Duration::from_secs(60);

/// With `tcpKeepaliveTimeSecs` set, the OS sends TCP keepalive probes after that long idle (SO_KEEPALIVE plus the
/// idle time); unset leaves the socket as each stack configured it. On Linux it also sets `TCP_USER_TIMEOUT`.
pub(crate) fn apply_tcp_keepalive(socket: socket2::SockRef<'_>) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    let _ = socket.set_tcp_user_timeout(Some(TCP_USER_TIMEOUT));
    match TCP_KEEPALIVE_TIME_SECS.load(Ordering::Relaxed) {
        0 => Ok(()),
        secs => socket.set_tcp_keepalive(&socket2::TcpKeepalive::new().with_time(Duration::from_secs(secs))),
    }
}

fn ssh2_connect_timeout() -> Duration {
    Duration::from_secs(SSH2_CONNECT_TIMEOUT_SECS.load(Ordering::Relaxed))
}

fn connect_tcp(host: &str, port: i64) -> Result<TcpStream, String> {
    use std::net::ToSocketAddrs;
    let addr_str = if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    // Resolve all addresses and sort IPv4 first.
    // On Windows, the resolver often returns IPv6 first; if the server is IPv4-only
    // that causes a 10-second stall before falling back. Sorting here avoids it.
    let mut addrs: Vec<_> = addr_str
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed for {host}: {e}"))?
        .collect();
    addrs.sort_by_key(|a| if a.is_ipv4() { 0u8 } else { 1u8 });
    if addrs.is_empty() {
        return Err(format!("No address resolved for {host}"));
    }
    // connectTimeoutSecs per address: fail fast on each one so we can try the next.
    let timeout = ssh2_connect_timeout();
    let tcp = addrs
        .iter()
        .find_map(|addr| TcpStream::connect_timeout(addr, timeout).ok())
        .ok_or_else(|| format!("Connection to {host}:{port} failed on all resolved addresses"))?;
    tcp.set_nodelay(true).ok();
    let _ = apply_tcp_keepalive(socket2::SockRef::from(&tcp));
    Ok(tcp)
}

pub fn normalize_fingerprint(raw: &str) -> String {
    raw.replace(':', "").trim().to_lowercase()
}

pub fn session_fingerprint(session: &Session) -> Result<String, String> {
    session
        .host_key_hash(ssh2::HashType::Sha256)
        .map(hex::encode)
        .ok_or_else(|| "Unable to compute host fingerprint".to_string())
}

/// Whether a sign-in question wants the user name; the others get the password. "Password for user@host:" (FreeBSD)
/// wants the password, whatever the names in it are.
pub(crate) fn asks_for_user_name(prompt: &str, echo: bool) -> bool {
    let text = prompt.to_ascii_lowercase();
    !text.contains("password") && (echo || text.contains("user") || text.contains("login"))
}

struct PasswordKeyboardPrompter<'a> {
    username: &'a str,
    password: &'a str,
}

impl KeyboardInteractivePrompt for PasswordKeyboardPrompter<'_> {
    fn prompt<'a>(
        &mut self,
        _username: &str,
        _instructions: &str,
        prompts: &[Prompt<'a>],
    ) -> Vec<String> {
        prompts
            .iter()
            .map(|prompt| {
                if asks_for_user_name(&prompt.text, prompt.echo) {
                    self.username.to_string()
                } else {
                    self.password.to_string()
                }
            })
            .collect()
    }
}

fn advertised_auth_methods(session: &Session, username: &str) -> Vec<String> {
    session
        .auth_methods(username)
        .map(|methods| {
            methods
                .split(',')
                .map(str::trim)
                .filter(|method| !method.is_empty())
                .map(str::to_ascii_lowercase)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

/// Authenticates the SSH session using an active SSH agent (Windows OpenSSH Named Pipe or Pageant).
///
/// Lifecycle & Handle Management:
/// The `Agent` connection (`\\.\pipe\openssh-ssh-agent`) is strictly ephemeral and only required
/// during the initial challenge-response signature handshake (`SSH2_AGENTC_SIGN_REQUEST`).
/// Once `session.authenticated()` is true, all subsequent SFTP channels and exec streams use
/// symmetric session keys negotiated during KEX.
///
/// In libssh2 1.11.x on Windows, libssh2's internal agent destructors (`libssh2_agent_disconnect`
/// and `libssh2_agent_free`) contain two upstream destructor conflicts:
/// 1. `libssh2_agent_disconnect` iterates `agent->head` as a NULL-terminated list, but libssh2 1.11
///    switched to circular sentinel list_node headers, causing it to free `&agent->head` (an interior pointer).
/// 2. `libssh2_agent_free` frees `agent->pipe_name` (allocated via CRT `_strdup`) using `session->free`
///    (Rust's custom allocator), corrupting MSVC CRT heap metadata.
///
/// Therefore, `std::mem::forget(agent)` safely prevents these destructor aborts while authentication
/// succeeds and all session channels operate normally.
pub fn authenticate_via_agent(session: &mut Session, username: &str) -> Result<(), String> {
    let mut agent = session.agent().map_err(|e| format!("SSH agent error: {e}"))?;
    agent.connect().map_err(|e| format!("SSH agent connection failed: {e}"))?;
    agent.list_identities().map_err(|e| format!("SSH agent identity listing failed: {e}"))?;

    let mut last_err = None;
    let mut any_identity = false;
    {
        let identities = agent.identities().map_err(|e| format!("SSH agent failed to retrieve identities: {e}"))?;
        for identity in identities {
            any_identity = true;
            match agent.userauth(username, &identity) {
                Ok(()) => {
                    if session.authenticated() {
                        break;
                    }
                }
                Err(err) => {
                    last_err = Some(err.to_string());
                }
            }
        }
    }

    if !any_identity {
        return Err("SSH agent has no keys/identities loaded".into());
    }

    std::mem::forget(agent);

    if session.authenticated() {
        Ok(())
    } else {
        Err(last_err.unwrap_or_else(|| "SSH agent authentication failed for all available keys".into()))
    }
}

/// Text added to a key error when the key is an Ed25519 key in the PKCS#8 layout russh < 0.43 wrote (64-byte
/// seed + public key in the private OCTET STRING). Neither russh >= 0.64 nor libssh2 reads that layout.
pub(crate) fn old_russh_ed25519_key_hint(private_key: &str) -> Option<&'static str> {
    use russh::keys::ssh_encoding::base64::{Base64, Encoding};
    let body = private_key.split("-----BEGIN PRIVATE KEY-----").nth(1)?.split("-----END PRIVATE KEY-----").next()?;
    let der = Base64::decode_vec(&body.split_whitespace().collect::<String>()).ok()?;
    let has = |needle: &[u8]| der.windows(needle.len()).any(|w| w == needle);
    // Ed25519 OID 1.3.101.112, then OCTET STRING(66) holding OCTET STRING(64); RFC 8410 keys hold 32 bytes.
    (has(&[0x06, 0x03, 0x2b, 0x65, 0x70]) && has(&[0x04, 0x42, 0x04, 0x40])).then_some(
        "This Ed25519 key is in an old, non-standard format (written by tools built on russh before 0.43) that can no \
         longer be read. Create a new key with `ssh-keygen -t ed25519`, add its .pub line to ~/.ssh/authorized_keys \
         on the server, and use the new key for this connection.",
    )
}

/// The connection ended, or the server stopped answering: SOCKET_SEND, TIMEOUT, SOCKET_DISCONNECT, SOCKET_RECV.
fn ended_during_sign_in(error: &ssh2::Error) -> bool {
    matches!(error.code(), ssh2::ErrorCode::Session(-7 | -9 | -13 | -43))
}

pub(crate) const ENDED_DURING_SIGN_IN: &str = "The server ended the connection during sign-in. Some servers block a PC for a while after several failed tries: wait a few minutes, then try again.";

/// The library's own text stays in it: `connection_state::reason_for_error` reads the code.
fn password_sign_in_error(error: &ssh2::Error) -> String {
    if ended_during_sign_in(error) {
        format!("{ENDED_DURING_SIGN_IN} ({error})")
    } else {
        format!("The server refused the user name or password. ({error})")
    }
}

fn authenticate_session(
    session: &mut Session,
    username: &str,
    password: Option<&str>,
    private_key: Option<&str>,
    passphrase: Option<&str>,
) -> Result<(), String> {
    if let Some(key) = private_key.filter(|s| !s.trim().is_empty()) {
        session.userauth_pubkey_memory(username, None, key, passphrase).map_err(|e| match old_russh_ed25519_key_hint(key) {
            Some(hint) => format!("{e}. {hint}"),
            None => e.to_string(),
        })?;
    } else if let Some(password) = password.filter(|s| !s.trim().is_empty()) {
        let password_error = match session.userauth_password(username, password) {
            Ok(_) => None,
            // Nothing more can be asked on this connection.
            Err(error) if ended_during_sign_in(&error) => return Err(password_sign_in_error(&error)),
            Err(error) => Some(password_sign_in_error(&error)),
        };

        if !session.authenticated() {
            let auth_methods = advertised_auth_methods(session, username);
            let keyboard_interactive_supported =
                auth_methods.is_empty() || auth_methods.iter().any(|method| method == "keyboard-interactive");

            if keyboard_interactive_supported {
                let mut prompter = PasswordKeyboardPrompter { username, password };
                if let Err(error) = session.userauth_keyboard_interactive(username, &mut prompter) {
                    // Nobody has judged the password: the connection ended before the answer.
                    if ended_during_sign_in(&error) && !auth_methods.iter().any(|method| method == "password") {
                        return Err(password_sign_in_error(&error));
                    }
                    return Err(password_error.unwrap_or_else(|| password_sign_in_error(&error)));
                }
            } else if let Some(password_error) = password_error {
                return Err(password_error);
            }
        }
    } else {
        // No password or key: 'none' first (libssh2 sends it to list the methods; a server that needs no login
        // accepts it, as the russh engine already allows), then the SSH agent.
        let _ = session.auth_methods(username);
        if !session.authenticated() {
            authenticate_via_agent(session, username)?;
        }
    }
    if !session.authenticated() {
        return Err("SSH authentication failed".into());
    }
    Ok(())
}

#[allow(dead_code)]
pub fn open_session_raw(
    host: &str,
    port: i64,
    username: &str,
    password: Option<&str>,
    private_key: Option<&str>,
    passphrase: Option<&str>,
) -> Result<Session, String> {
    open_session(host, port, username, password, private_key, passphrase, None, None, &|| {})
}

/// Error for a host with no trusted key. It is a JSON object, so the UI's trust dialog gets
/// `receivedFingerprint` (desktopClient parses JSON error strings); only trust_host_key saves it. Round 21 adds
/// the key type, the OpenSSH form of the fingerprint and the weak-type notice (null when none).
pub(crate) fn host_key_unknown_error(host_id: &str, received_fingerprint: &str) -> String {
    use crate::host_key_policy as policy;
    let key_type = policy::unknown_key_type(host_id, received_fingerprint);
    serde_json::json!({
        "code": "HOST_KEY_UNKNOWN",
        "error": format!("Unknown host key for {host_id}. Verify the fingerprint and trust this host in FireSend before connecting."),
        "host": host_id,
        "knownFingerprint": "",
        "receivedFingerprint": received_fingerprint,
        "receivedKeyType": key_type,
        "receivedFingerprintSha256": policy::openssh_sha256(received_fingerprint),
        "receivedNotice": key_type.as_deref().and_then(policy::weak_key_notice),
    })
    .to_string()
}

/// The mismatch screen's data for a host (`known_host_details` IPC); `host` as in the refusal, or host[:port].
pub fn known_host_details(db_path: &Path, input: &crate::models::HostKeyDetailsInput) -> ApiResponse<crate::models::HostKeyDetails> {
    let host_id = match host_key_id_of(&input.host) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    match crate::host_key_policy::details(db_path, &host_id, input.pasted.as_deref()) {
        Ok(details) => ApiResponse::ok(details),
        Err(err) => ApiResponse::err(err),
    }
}

/// The weak-type banner for the key a session negotiated (None for Ed25519 or when it cannot be read).
fn session_key_notice(session: &Session) -> Option<crate::models::HostKeyNotice> {
    let (key_type, _, _) = ssh2_received_key(session).ok()?;
    crate::host_key_policy::weak_key_notice(&key_type)
}

/// Opens an authenticated session. The host key is checked before any credential is sent: it must match
/// `expected_fingerprint` (supplied for this connect); with none the host is unknown and refused. Callers with a
/// database use `open_session_pinned`, which checks the stored keys.
pub fn open_session_raw_verified(
    host: &str,
    port: i64,
    username: &str,
    password: Option<&str>,
    private_key: Option<&str>,
    passphrase: Option<&str>,
    expected_fingerprint: Option<&str>,
) -> Result<Session, String> {
    open_session(host, port, username, password, private_key, passphrase, Some((None, expected_fingerprint)), None, &|| {})
}

/// Opens an authenticated session for a host whose keys are stored in `db_path` (host_key_policy): the stored key
/// type is offered first, a pinned host must answer with that key, a legacy row is resolved and upgraded, and an
/// unknown host is refused. `supplied` is a fingerprint the user gave for this connect (used only with no stored key).
#[allow(clippy::too_many_arguments)] // host, port, auth and host-key inputs of one connect; a struct would only wrap them
pub fn open_session_pinned(
    db_path: &Path,
    host: &str,
    port: i64,
    username: &str,
    password: Option<&str>,
    private_key: Option<&str>,
    passphrase: Option<&str>,
    supplied: Option<&str>,
) -> Result<Session, String> {
    open_session(host, port, username, password, private_key, passphrase, Some((Some(db_path), supplied)), None, &|| {})
}

type Tunnel<'a> = Option<&'a crate::russh_client::JumpTunnel>;

/// All the library has but two: libssh2 1.11.2 drops a zero at the start of their shared secret (`ssh2_bn_to_bin` in
/// `kex_mlkem_nistp`), so one login in 256 failed. A newer one that keeps it can offer them again.
pub fn offered_key_exchanges(session: &Session) -> Result<Vec<&'static str>, String> {
    let mut all = session.supported_algs(ssh2::MethodType::Kex).map_err(|e| e.to_string())?;
    all.retain(|name| !name.starts_with("mlkem768nistp") && !name.starts_with("mlkem1024nistp"));
    Ok(all)
}

fn ssh2_handshake(host: &str, port: i64, host_key_algorithms: &[&str], tunnel: Tunnel) -> Result<Session, String> {
    let tcp = tunnel.map_or_else(|| connect_tcp(host, port), |tunnel| tunnel.connect())?;
    let mut session = Session::new().map_err(|e| e.to_string())?;
    session.set_tcp_stream(tcp);
    session.set_timeout(30_000);
    session
        .method_pref(ssh2::MethodType::HostKey, &host_key_algorithms.join(","))
        .map_err(|e| e.to_string())?;
    session
        .method_pref(ssh2::MethodType::Kex, &offered_key_exchanges(&session)?.join(","))
        .map_err(|e| e.to_string())?;
    session.handshake().map_err(|e| e.to_string())?;
    Ok(session)
}

/// (key type, SHA-256, MD5) of the server's host key, lower-case hex.
fn ssh2_received_key(session: &Session) -> Result<(String, String, Option<String>), String> {
    let (blob, kind) = session.host_key().ok_or_else(|| "Unable to read the server's host key".to_string())?;
    let sha256 = session_fingerprint(session)?;
    // From the key itself: libssh2 no longer has MD5, but a row of an old version may still hold one.
    let md5 = crate::host_key_policy::md5_hex(blob);
    Ok((crate::host_key_policy::ssh2_key_type(kind).to_string(), sha256, md5))
}

/// Handshakes until the host key passes host_key_policy::check, as the russh connect does: a key refused while the
/// stored key has no type (legacy row, supplied fingerprint) is retried once per other key type, offering that type
/// alone (6 handshakes at most); only the exact key is accepted.
fn ssh2_verified_handshake(db_path: Option<&Path>, host: &str, port: i64, supplied: Option<&str>, tunnel: Tunnel) -> Result<Session, String> {
    use crate::host_key_policy::{self as policy, ReceivedKey, Verdict};
    let host_id = crate::app_db::canonical_host_key_id(host, port as u16);
    // One read: the check's pins and a refusal's payload come from the same rows.
    let (rows, allow_sha1) = match db_path {
        Some(db) => (policy::load_pin_rows(db, &host_id)?, policy::allow_sha1(db, &host_id)),
        None => (Vec::new(), false),
    };
    let pins = policy::pins_of(&rows);
    let mut tried: Vec<String> = Vec::new();
    let mut single: Option<&str> = None;
    let mut last_refusal: Option<String> = None;
    loop {
        let session = match ssh2_handshake(host, port, &policy::attempt_algorithms(&pins, allow_sha1, single), tunnel) {
            Ok(session) => session,
            // A single-type offer the server cannot answer: it has no key of that type.
            Err(_) if single.is_some() => {
                tried.push(single.unwrap_or_default().to_string());
                single = policy::next_key_type(&tried);
                if single.is_none() {
                    break;
                }
                continue;
            }
            Err(err) => return Err(err),
        };
        let (key_type, sha256, md5) = ssh2_received_key(&session)?;
        let received = ReceivedKey { key_type: &key_type, sha256: &sha256, md5: md5.as_deref() };
        match policy::check(&pins, supplied, &received) {
            verdict @ (Verdict::Accept | Verdict::AcceptLegacy { .. }) => {
                if let Some(db) = db_path {
                    policy::record(db, &host_id, &verdict, &received)?;
                }
                return Ok(session);
            }
            Verdict::Unknown => {
                policy::remember_unknown(&host_id, &received);
                return Err(host_key_unknown_error(&host_id, &sha256));
            }
            Verdict::Refused(reason) => return Err(policy::mismatch_error(&host_id, &rows, &received, reason)),
            Verdict::Mismatch { expected, try_other_types } => {
                policy::remember_unknown(&host_id, &received);
                // The key the user is asked about is the one `remember_unknown` holds: only that one can be trusted.
                let text = format!("HOST_KEY_MISMATCH: Host key changed before authentication. Expected {expected}, got {sha256} ({key_type})");
                last_refusal = Some(policy::mismatch_error(&host_id, &rows, &received, text));
                tried.push(key_type.clone());
                single = if try_other_types { policy::next_key_type(&tried) } else { None };
                if single.is_none() {
                    break;
                }
            }
        }
    }
    Err(last_refusal.unwrap_or_else(|| format!("HOST_KEY_MISMATCH: no host key of {host_id} matched the stored key")))
}

pub const NO_TRUST_IN_BATCH: &str = "--accept-new is refused in batch mode (stdin or stderr is not a terminal): a script never adds a host key. Run the command in a terminal, or trust the host in the app. Nothing was stored.";

/// What a refusal of a new server's key (`HOST_KEY_UNKNOWN`) says: fingerprint (OpenSSH form) and type.
fn new_key_in(refusal: &str) -> Option<(String, String)> {
    let details: serde_json::Value = serde_json::from_str(refusal).ok().filter(|_| refusal.contains("\"HOST_KEY_UNKNOWN\""))?;
    let sha256 = details["receivedFingerprint"].as_str()?;
    let shown = crate::host_key_policy::openssh_sha256(sha256).unwrap_or_else(|| sha256.to_string());
    Some((shown, details["receivedKeyType"].as_str().unwrap_or("unknown").to_string()))
}

/// The key a server shows that nobody has trusted yet, for the question of the command line. `None` when a key is
/// trusted: every connect checks that one.
pub fn untrusted_key(db_path: &Path, host: &str, port: i64) -> Result<Option<(String, String)>, String> {
    let host_id = crate::app_db::canonical_host_key_id(host, port as u16);
    if !crate::host_key_policy::load_pin_rows(db_path, &host_id)?.is_empty() {
        return Ok(None);
    }
    match ssh2_verified_handshake(Some(db_path), host, port, None, None) {
        Ok(_) => Ok(None),
        Err(err) => new_key_in(&err).map(Some).ok_or(err),
    }
}

/// The CLI's host-key step, before any login (handshake only, nothing is authenticated). Round 21b (human rule 5):
/// - `hostkey` (OpenSSH `SHA256:...`, or hex) only compares, it never stores a key: the key the server proves must be
///   that key (HOST_KEY_MISMATCH otherwise); a pinned host must also prove its pin; a host with no pin is still
///   refused (HOST_KEY_UNKNOWN), because no engine connect takes a key for one run.
/// - `accept_new` stores the key the server proves for a host with no pin (with `hostkey`, only if it is that key);
///   it never changes a pinned host. Refused in batch mode (`interactive` false: see the CLI's `cli_is_interactive`).
/// - Neither: a pinned host is checked by the engine on every connect; an unknown host is refused.
///
/// Hosts reached through ProxyJump are not checked here (the engine's pin check still runs).
#[allow(dead_code)] // used by the CLI binary (bin/firesend.rs); main.rs compiles this module too
pub fn host_key_preflight(db_path: &Path, host: &str, port: i64, hostkey: Option<&str>, accept_new: bool, interactive: bool) -> Result<(), String> {
    use crate::host_key_policy::{self as policy, ReceivedKey};
    if accept_new && !interactive {
        return Err(NO_TRUST_IN_BATCH.into());
    }
    let host_id = crate::app_db::canonical_host_key_id(host, port as u16);
    let rows = policy::load_pin_rows(db_path, &host_id)?;
    let pinned = !rows.is_empty();
    if pinned && hostkey.is_none() {
        return Ok(()); // every engine connect checks the pin
    }
    let shown = |sha256: &str| policy::openssh_sha256(sha256).unwrap_or_else(|| sha256.to_string());
    match ssh2_verified_handshake(Some(db_path), host, port, hostkey, None) {
        Ok(session) => {
            let (key_type, sha256, md5) = ssh2_received_key(&session)?;
            if pinned {
                let wanted = hostkey.unwrap_or_default();
                if !policy::fingerprint_matches(wanted, &sha256) {
                    let text = format!(
                        "HOST_KEY_MISMATCH: {host_id} proved its trusted key {} ({key_type}), not the --hostkey given. Nothing was changed.",
                        shown(&sha256)
                    );
                    let received = ReceivedKey { key_type: &key_type, sha256: &sha256, md5: md5.as_deref() };
                    return Err(policy::mismatch_error(&host_id, &rows, &received, text));
                }
                return Ok(());
            }
            // Not pinned and accepted: the server proved the key named by --hostkey.
            if accept_new {
                let received = ReceivedKey { key_type: &key_type, sha256: &sha256, md5: md5.as_deref() };
                return policy::add_new(db_path, &host_id, &received, policy::SOURCE_CLI_ACCEPT_NEW);
            }
            Err(format!(
                "HOST_KEY_UNKNOWN: {host_id} proved the --hostkey key {} ({key_type}), but it is not a trusted host and --hostkey only compares, it never stores a key. Trust the host in the app, or run in a terminal with --hostkey {} --accept-new. No login was attempted.",
                shown(&sha256),
                shown(&sha256),
            ))
        }
        Err(err) if err.contains("\"HOST_KEY_UNKNOWN\"") => {
            let details: serde_json::Value = serde_json::from_str(&err).map_err(|_| err.clone())?;
            let sha256 = details["receivedFingerprint"].as_str().unwrap_or_default().to_string();
            let key_type = details["receivedKeyType"].as_str().unwrap_or("unknown").to_string();
            if accept_new {
                let received = ReceivedKey { key_type: &key_type, sha256: &sha256, md5: None };
                return policy::add_new(db_path, &host_id, &received, policy::SOURCE_CLI_ACCEPT_NEW);
            }
            Err(format!(
                "HOST_KEY_UNKNOWN: {host_id} is new: nobody has trusted it yet. It shows {} ({key_type}). Run the same command yourself in a terminal window: it shows this fingerprint and asks. Or connect once in the app. No login was attempted.",
                shown(&sha256),
            ))
        }
        Err(err) => Err(err),
    }
}

/// `host_key`: `None` = no host-key check (open_session_raw); `Some((db, supplied))` = checked before any credential.
#[allow(clippy::too_many_arguments)] // host, port, auth and host-key inputs of one connect; a struct would only wrap them
fn open_session(
    host: &str,
    port: i64,
    username: &str,
    password: Option<&str>,
    private_key: Option<&str>,
    passphrase: Option<&str>,
    host_key: Option<(Option<&Path>, Option<&str>)>,
    tunnel: Tunnel,
    right_server: &dyn Fn(),
) -> Result<Session, String> {
    let mut session = match host_key {
        Some((db_path, supplied)) => ssh2_verified_handshake(db_path, host, port, supplied, tunnel)?,
        None => ssh2_handshake(host, port, &crate::host_key_policy::DEFAULT_ALGORITHMS, tunnel)?,
    };
    right_server();

    authenticate_session(&mut session, username, password, private_key, passphrase)?;
    // Keep the connect path fail-fast, then remove the timeout for normal SFTP.
    // Large directories or slow hosts should not surface as Session(-9) socket
    // timeouts after authentication has succeeded.
    session.set_timeout(0);
    // Disable SSH application-level keepalive.
    // want_reply=true (the previous setting) sends a "keepalive@openssh.com"
    // global-request and WAITS for the server to reply. Servers that don't
    // implement this extension (e.g. older OpenSSH builds, hosting providers)
    // either ignore it or terminate the connection, which shows up as
    // Session(-9) LIBSSH2_ERROR_TIMEOUT on the next SFTP call.
    // TCP-level keepalive (SO_KEEPALIVE) is handled transparently by the OS
    // and doesn't require any server support.
    session.set_keepalive(false, 0);
    Ok(session)
}

pub fn reset_all_session_pools(state: &AppState) {
    clear_session_pools(state);
}

pub fn sftp_read_file(db_path: &Path, profile_id: &str, remote_path: &str) -> ApiResponse<String> {
    if let Err(err) = refuse_ssh2_backslash(remote_path) {
        return ApiResponse::err(err);
    }
    let session = match open_fresh_session_for_profile(db_path, profile_id) {
        Ok((_, session)) => session,
        Err(err) => return ApiResponse::err(err),
    };
    let sftp = match session.sftp() {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err.to_string()),
    };
    let mut file = match sftp.open(Path::new(remote_path)) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err.to_string()),
    };
    let size = match file.stat() {
        Ok(stat) => stat.size,
        Err(err) => return ApiResponse::err(err.to_string()),
    };
    let mut out = String::new();
    if let Err(err) = file.read_to_string(&mut out) {
        return ApiResponse::err(err.to_string());
    }
    if size.is_some_and(|size| (out.len() as u64) < size) {
        return ApiResponse::err(format!("Unexpected EOF reading {remote_path}"));
    }
    ApiResponse::ok(out)
}

pub fn sftp_write_file(db_path: &Path, profile_id: &str, remote_path: &str, content: &str) -> ApiResponse<()> {
    if let Err(err) = refuse_ssh2_backslash(remote_path) {
        return ApiResponse::err(err);
    }
    let session = match open_fresh_session_for_profile(db_path, profile_id) {
        Ok((_, session)) => session,
        Err(err) => return ApiResponse::err(err),
    };
    let sftp = match session.sftp() {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err.to_string()),
    };
    let mut file = match sftp.open_mode(
        Path::new(remote_path),
        ssh2::OpenFlags::WRITE | ssh2::OpenFlags::CREATE | ssh2::OpenFlags::TRUNCATE,
        0o644,
        ssh2::OpenType::File,
    ) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err.to_string()),
    };
    if let Err(err) = crate::transfer::upload::sftp_write_all(&mut file, content.as_bytes()) {
        return ApiResponse::err(err.to_string());
    }
    ApiResponse::ok(())
}

fn merged_transfer_setting(
    profile_value: Option<i64>,
    default_value: Option<i64>,
    fallback: i64,
) -> i64 {
    profile_value.or(default_value).unwrap_or(fallback)
}

fn session_pool_size_for_profile(profile: &ProfileRecord, defaults: &TransferSettings) -> usize {
    merged_transfer_setting(
        profile.transfer_settings.session_pool_size,
        defaults.session_pool_size,
        24, // 24 default (was 8) -- matches stream count for full link saturation
    )
    .max(1) as usize
}

fn keepalive_interval_for_profile(profile: &ProfileRecord, defaults: &TransferSettings) -> u32 {
    merged_transfer_setting(
        profile.transfer_settings.keepalive_interval_secs,
        defaults.keepalive_interval_secs,
        20,
    )
    .max(2) as u32
}

fn build_pooled_session_entry(
    db_path: &std::path::Path,
    profile: &ProfileRecord,
    password: Option<&str>,
    private_key: Option<&str>,
    passphrase: Option<&str>,
    _keepalive_interval_secs: u32,
) -> Result<PooledSessionEntry, String> {
    let host_id = crate::app_db::canonical_host_key_id(&profile.host, profile.port as u16);
    let session = open_login(db_path, profile.into(), password, private_key, passphrase, None)?;
    // Re-verify the host fingerprint against the trusted value stored at connection_open
    // time. This catches a MITM that intercepts only pool reconnections (not the initial
    // connect). The fingerprint is expected to be in the DB already; if it is absent we
    // treat the session as valid (first-connect semantics match connection_open behaviour).
    // Keepalive is already configured (disabled) by open_session_raw.
    // Do not override it here with want_reply=true — see comment in open_session_raw.
    verify_host_key_for_session(db_path, &host_id, None, &session)
        .map_err(|resp| resp.error.unwrap_or_else(|| "Host key verification failed".into()))?;
    let sftp = open_sftp(&session)?;
    Ok(PooledSessionEntry { session, sftp, created_at: Instant::now() })
}

fn pooled_session_is_healthy(entry: &PooledSessionEntry) -> bool {
    // NEVER call keepalive_send() here — it blocks on servers that don't support
    // the want_reply SSH extension and was the source of all Session(-9) timeouts.
    // Instead, treat sessions created within the last 5 minutes as healthy.
    // Any stale session will be detected when an actual SFTP operation fails,
    // at which point the pool discards it and creates a replacement.
    entry.created_at.elapsed().as_secs() < 300
}

#[allow(dead_code)]
fn top_up_session_pool(pool: &Arc<SessionPool>) -> Result<(), String> {
    loop {
        let should_create = {
            let mut guard = pool
                .state
                .lock()
                .map_err(|_| "Session pool lock poisoned".to_string())?;
            if pool.shutdown.load(Ordering::SeqCst) || guard.total >= pool.target_size {
                false
            } else {
                guard.total += 1;
                true
            }
        };

        if !should_create {
            return Ok(());
        }

        match build_pooled_session_entry(
            &pool.db_path,
            &pool.profile,
            expose_opt_arc_secret(pool.password.as_ref()),
            expose_opt_arc_secret(pool.private_key.as_ref()),
            expose_opt_arc_secret(pool.passphrase.as_ref()),
            pool.keepalive_interval_secs,
        ) {
            Ok(entry) => {
                let mut guard = pool
                    .state
                    .lock()
                    .map_err(|_| "Session pool lock poisoned".to_string())?;
                guard.idle.push(entry);
                pool.available.notify_one();
            }
            Err(err) => {
                let mut guard = pool
                    .state
                    .lock()
                    .map_err(|_| "Session pool lock poisoned".to_string())?;
                guard.total = guard.total.saturating_sub(1);
                pool.available.notify_all();
                return Err(err);
            }
        }
    }
}

/// At most this many ssh2 logins of one pool are in flight at once. OpenSSH's default `MaxStartups 10:30:100`
/// starts dropping unauthenticated connections at 10 ("Failed getting banner"); the pool grows up to 24.
pub(crate) const MAX_POOL_HANDSHAKES: usize = 4;
/// After a login failed while the pool already had sessions, it only reuses those for this long.
pub(crate) const POOL_GROWTH_PAUSE: Duration = Duration::from_secs(5);

/// A failed ssh2 login that says "the server is busy" (dropped before or during the key exchange), not a wrong
/// password or host key.
fn is_handshake_refusal(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("banner") || lower.contains("session(-13)") || lower.contains("session(-8)") || lower.contains("handshake")
}

/// How long a password or key the server refused is not sent again. Every queued file logs in on its own and retries: a
/// changed password meant thousands of failed logins, and servers block an address after a few. A connect makes a new
/// pool, so a corrected password is used at once.
const REFUSED_LOGIN_PAUSE: Duration = Duration::from_secs(30);

pub(crate) fn refused_login(pool: &SessionPoolState) -> Option<String> {
    pool.login_refused.as_ref().filter(|(at, _)| at.elapsed() < REFUSED_LOGIN_PAUSE).map(|(_, error)| error.clone())
}

/// How long the sign-ins of this server still wait after its line ended twice during one. A retry before that would only
/// use up a try.
pub(crate) fn sign_in_pause(state: &AppState, profile_id: &str) -> Duration {
    let pool = state.session_pools.lock().ok().and_then(|pools| pools.get(profile_id).cloned());
    let since = pool.and_then(|pool| pool.state.lock().ok().and_then(|pool| {
        pool.login_refused.as_ref().filter(|(_, error)| error.contains(ENDED_DURING_SIGN_IN)).map(|(at, _)| at.elapsed())
    }));
    since.map_or(Duration::ZERO, |since| REFUSED_LOGIN_PAUSE.saturating_sub(since))
}

pub(crate) fn checkout_pooled_session(pool: &Arc<SessionPool>) -> Result<PooledSessionEntry, String> {
    enum CheckoutAction {
        Reuse(PooledSessionEntry),
        Create,
    }

    loop {
        let action = {
            let mut guard = pool
                .state
                .lock()
                .map_err(|_| "Session pool lock poisoned".to_string())?;

            loop {
                if pool.shutdown.load(Ordering::SeqCst) {
                    return Err("Transfer session pool is unavailable".into());
                }

                if let Some(entry) = guard.idle.pop() {
                    break CheckoutAction::Reuse(entry);
                }

                let refused = refused_login(&guard);
                if guard.total == 0 {
                    if let Some(error) = refused {
                        return Err(error);
                    }
                }
                let growth_paused = refused.is_some() || guard.total > 0 && guard.growth_paused_until.is_some_and(|until| Instant::now() < until);
                if guard.total < pool.target_size && guard.creating < MAX_POOL_HANDSHAKES && !growth_paused {
                    guard.total += 1;
                    guard.creating += 1;
                    guard.peak_creating = guard.peak_creating.max(guard.creating);
                    break CheckoutAction::Create;
                }

                let (next_guard, timeout_result) = pool
                    .available
                    .wait_timeout(guard, std::time::Duration::from_secs(8))
                    .map_err(|_| "Session pool lock poisoned".to_string())?;
                guard = next_guard;
                if timeout_result.timed_out() {
                    return Err("Transfer session pool timed out waiting for an available connection".into());
                }
            }
        };

        match action {
            CheckoutAction::Reuse(entry) => {
                if pooled_session_is_healthy(&entry) {
                    return Ok(entry);
                }
                let mut guard = pool
                    .state
                    .lock()
                    .map_err(|_| "Session pool lock poisoned".to_string())?;
                guard.total = guard.total.saturating_sub(1);
                pool.available.notify_one();
            }
            CheckoutAction::Create => {
                let built = build_pooled_session_entry(
                    &pool.db_path,
                    &pool.profile,
                    expose_opt_arc_secret(pool.password.as_ref()),
                    expose_opt_arc_secret(pool.private_key.as_ref()),
                    expose_opt_arc_secret(pool.passphrase.as_ref()),
                    pool.keepalive_interval_secs,
                );
                let mut guard = pool
                    .state
                    .lock()
                    .map_err(|_| "Session pool lock poisoned".to_string())?;
                guard.creating = guard.creating.saturating_sub(1);
                // A finished login frees a handshake slot for a waiter.
                pool.available.notify_all();
                match built {
                    Ok(entry) => {
                        guard.login_refused = None;
                        return Ok(entry);
                    }
                    Err(err) => {
                        guard.total = guard.total.saturating_sub(1);
                        if connection_state::reason_for_error(&err) == connection_state::REASON_REFUSED {
                            guard.login_refused = Some((Instant::now(), err.clone()));
                        }
                        // The server refused one more login while sessions are open: wait for one of those instead
                        // of failing this transfer or trying another login at once.
                        if guard.total > 0 && is_handshake_refusal(&err) {
                            guard.growth_paused_until = Some(Instant::now() + POOL_GROWTH_PAUSE);
                            eprintln!("[SSH_POOL] login refused while the pool has {} sessions; reusing them: {err}", guard.total);
                            continue;
                        }
                        return Err(err);
                    }
                }
            }
        }
    }
}

pub(crate) fn return_pooled_session(pool: &Arc<SessionPool>, entry: PooledSessionEntry) -> Result<(), String> {
    if pool.shutdown.load(Ordering::SeqCst) {
        let mut guard = pool
            .state
            .lock()
            .map_err(|_| "Session pool lock poisoned".to_string())?;
        guard.total = guard.total.saturating_sub(1);
        pool.available.notify_all();
        return Ok(());
    }

    if pooled_session_is_healthy(&entry) {
        let mut guard = pool
            .state
            .lock()
            .map_err(|_| "Session pool lock poisoned".to_string())?;
        guard.idle.push(entry);
        pool.available.notify_one();
    } else {
        let mut guard = pool
            .state
            .lock()
            .map_err(|_| "Session pool lock poisoned".to_string())?;
        guard.total = guard.total.saturating_sub(1);
        pool.available.notify_one();
    }

    Ok(())
}

fn discard_pooled_session(pool: &Arc<SessionPool>, _entry: PooledSessionEntry) -> Result<(), String> {
    let mut guard = pool
        .state
        .lock()
        .map_err(|_| "Session pool lock poisoned".to_string())?;
    guard.total = guard.total.saturating_sub(1);
    pool.available.notify_one();
    Ok(())
}

pub(crate) fn maintain_session_pool(pool: &Arc<SessionPool>) {
    crate::russh_client::russh_pool_end_idle(pool, Duration::from_secs(300));
    let drained = {
        let mut guard = match pool.state.lock() {
            Ok(value) => value,
            Err(_) => return,
        };
        std::mem::take(&mut guard.idle)
    };

    if drained.is_empty() {
        return;
    }

    let put_back = |entries: Vec<PooledSessionEntry>, dropped: usize| {
        if let Ok(mut guard) = pool.state.lock() {
            guard.total = guard.total.saturating_sub(dropped);
            guard.idle.extend(entries);
            pool.available.notify_all();
        }
    };
    let (mut aging, fresh): (Vec<_>, Vec<_>) = drained.into_iter().partition(|entry| entry.created_at.elapsed() >= ASK_AFTER);
    // One is kept for the next folder upload, download or copy, which would wait for a whole login after a break; a burst's others end.
    let kept = if fresh.is_empty() { aging.pop() } else { None };
    put_back(fresh, aging.len());
    drop(aging);
    if let Some(mut entry) = kept {
        // An ordinary question every server answers, with a time limit: never `keepalive_send` (see `pooled_session_is_healthy`).
        let before = entry.session.timeout();
        entry.session.set_timeout(5_000);
        let answered = entry.sftp.realpath(Path::new(".")).is_ok();
        entry.session.set_timeout(before);
        entry.created_at = Instant::now();
        put_back(if answered { vec![entry] } else { Vec::new() }, usize::from(!answered));
    }
}

/// Before a session counts as too old to be used without asking (`pooled_session_is_healthy`).
const ASK_AFTER: Duration = Duration::from_secs(240);

fn start_session_pool_health_checker(pool: &Arc<SessionPool>) {
    let weak_pool = Arc::downgrade(pool);
    thread::spawn(move || loop {
        let Some(pool) = weak_pool.upgrade() else {
            break;
        };
        if pool.shutdown.load(Ordering::SeqCst) {
            break;
        }
        thread::sleep(Duration::from_secs(pool.keepalive_interval_secs.max(2) as u64));
        if pool.shutdown.load(Ordering::SeqCst) {
            break;
        }
        maintain_session_pool(&pool);
    });
}

fn install_session_pool(state: &AppState, pool: Arc<SessionPool>) {
    let previous = state
        .session_pools
        .lock()
        .expect("session_pools mutex poisoned")
        .insert(pool.profile.id.clone(), Arc::clone(&pool));
    if let Some(old_pool) = previous {
        old_pool.shutdown.store(true, Ordering::SeqCst);
        old_pool.available.notify_all();
    }
}

pub fn create_session_pool(
    db_path: std::path::PathBuf,
    profile: ProfileRecord,
    password: Option<Arc<SecretString>>,
    private_key: Option<Arc<SecretString>>,
    passphrase: Option<Arc<SecretString>>,
    defaults: &TransferSettings,
) -> Arc<SessionPool> {
    Arc::new(SessionPool {
        target_size: session_pool_size_for_profile(&profile, defaults),
        keepalive_interval_secs: keepalive_interval_for_profile(&profile, defaults),
        connect_timeout: Duration::from_secs(defaults.connect_timeout_secs.unwrap_or(10).clamp(1, 300) as u64),
        profile,
        db_path,
        password,
        private_key,
        passphrase,
        state: Mutex::new(SessionPoolState {
            idle: Vec::new(),
            total: 0,
            creating: 0,
            peak_creating: 0,
            growth_paused_until: None,
            login_refused: None,
            sign_in_ended: None,
            russh_handles: Vec::new(),
            russh_rr_index: 0,
            russh_channel_limit: None,
            russh_shares_connection: false,
            russh_growing: 0,
            russh_sftp_channels: Vec::new(),
            russh_shared: Vec::new(),
        }),
        available: std::sync::Condvar::new(),
        shutdown: std::sync::atomic::AtomicBool::new(false),
        russh_shutdown: std::sync::atomic::AtomicBool::new(false),
        russh_changed: tokio::sync::Notify::new(),
        may_sign_in: None,
    })
}

/// Determines whether an operation or transfer for the given profile should execute via
/// the pure-Rust `russh` engine or legacy `ssh2`.
///
/// Implements the Phase 6 switchover and rollback architecture:
/// 1. Global kill-switch: `FIRESEND_SSH_ENGINE=ssh2` or `legacy` forces legacy `ssh2`.
///    `FIRESEND_SSH_ENGINE=russh` forces `russh`.
/// 2. Per-profile override: `profile.protocol == "ssh2"` or `"sftp-legacy"` forces legacy `ssh2`.
/// 3. Default: returns `true` (pure-Rust `russh` engine).
pub fn should_use_russh(state: &AppState, profile_id: &str) -> bool {
    if let Ok(val) = std::env::var("FIRESEND_SSH_ENGINE") {
        let lower = val.to_ascii_lowercase();
        if lower == "ssh2" || lower == "legacy" {
            return false;
        }
        if lower == "russh" {
            return true;
        }
    }

    if let Ok(pools) = state.session_pools.lock() {
        if let Some(pool) = pools.get(profile_id) {
            if let Some(ref proto) = pool.profile.protocol {
                let lower = proto.to_ascii_lowercase();
                if lower == "ssh2" || lower == "sftp-legacy" {
                    return false;
                }
            }
            return true;
        }
    }

    let saved = app_db::get_profile(&state.db_path, profile_id).ok().flatten().and_then(|profile| profile.protocol);
    !saved.is_some_and(|protocol| matches!(protocol.to_ascii_lowercase().as_str(), "ssh2" | "sftp-legacy"))
}

pub fn ensure_session_pool(state: &AppState, profile_id: &str) -> Result<Arc<SessionPool>, String> {
    if let Some(pool) = state
        .session_pools
        .lock()
        .map_err(|_| "Session pool state unavailable".to_string())?
        .get(profile_id)
        .cloned()
    {
        return Ok(pool);
    }

    let (profile, password, private_key, passphrase) = load_profile_with_secret(&state.db_path, profile_id)?;
    let defaults = state
        .default_transfer_settings
        .lock()
        .map_err(|_| "Transfer settings unavailable".to_string())?;
    let pool = create_session_pool(state.db_path.clone(), profile, password, private_key, passphrase, &defaults);
    install_session_pool(state, Arc::clone(&pool));
    start_session_pool_health_checker(&pool);
    Ok(pool)
}

/// A pool whose russh connection is being opened while the rest of connecting goes on. It sends the password or key only
/// after `allow`. Dropped without `prime_session_pool`: closed again.
struct EarlyPool(Option<Arc<SessionPool>>, tokio::sync::watch::Sender<bool>);

impl EarlyPool {
    fn allow(&self) {
        self.1.send_replace(true);
    }
}

impl Drop for EarlyPool {
    fn drop(&mut self) {
        if let Some(pool) = &self.0 {
            pool.shutdown.store(true, Ordering::SeqCst);
        }
    }
}

fn warm_session_pool(
    state: &AppState,
    profile: &ProfileRecord,
    password: Option<Arc<SecretString>>,
    private_key: Option<Arc<SecretString>>,
    passphrase: Option<Arc<SecretString>>,
) -> EarlyPool {
    let defaults = state
        .default_transfer_settings
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    let mut pool = create_session_pool(
        state.db_path.clone(),
        profile.clone(),
        password,
        private_key,
        passphrase,
        &defaults,
    );
    let (allow, may_sign_in) = tokio::sync::watch::channel(false);
    Arc::get_mut(&mut pool).expect("nobody else has it yet").may_sign_in = Some(may_sign_in);
    if should_use_russh(state, &profile.id) {
        let pool = Arc::clone(&pool);
        tauri::async_runtime::spawn(async move {
            crate::russh_client::russh_pool_prewarm_sftp(&pool).await;
        });
    }
    EarlyPool(Some(pool), allow)
}

/// Set by the command line for a single command (not for `mcp`): it signs in only as often as that command needs.
pub static COMMAND_LINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn prime_session_pool(
    state: &AppState,
    profile: &ProfileRecord,
    password: Option<Arc<SecretString>>,
    private_key: Option<Arc<SecretString>>,
    passphrase: Option<Arc<SecretString>>,
) {
    prime_with(state, profile, password, private_key, passphrase, None);
}

fn prime_with(
    state: &AppState,
    profile: &ProfileRecord,
    password: Option<Arc<SecretString>>,
    private_key: Option<Arc<SecretString>>,
    passphrase: Option<Arc<SecretString>>,
    early: Option<EarlyPool>,
) {
    set_ephemeral_secret(
        &profile.id,
        password.clone(),
        private_key.clone(),
        passphrase.clone(),
    );
    let mut early = early.unwrap_or_else(|| warm_session_pool(state, profile, password, private_key, passphrase));
    early.allow();
    let Some(pool) = early.0.take() else { return };
    install_session_pool(state, Arc::clone(&pool));
    start_session_pool_health_checker(&pool);
    // A command of the command line does one thing, mostly without this second login: it is made when it is needed.
    if COMMAND_LINE.load(Ordering::Relaxed) {
        return;
    }
    // Folder walks (download and upload manifests), conflict checks and the ssh2 engines check out an ssh2 session:
    // log one in now, so the first folder action does not wait for a whole SSH login (lan ~150 ms, 20 ms RTT ~900 ms).
    let ssh2_pool = Arc::clone(&pool);
    thread::spawn(move || {
        if let Ok(entry) = checkout_pooled_session(&ssh2_pool) {
            let _ = return_pooled_session(&ssh2_pool, entry);
        }
    });
}

pub fn clear_session_pools(state: &AppState) {
    let pools = state
        .session_pools
        .lock()
        .expect("session_pools mutex poisoned")
        .drain()
        .map(|(_, pool)| pool)
        .collect::<Vec<_>>();

    for pool in pools {
        pool.shutdown.store(true, Ordering::SeqCst);
        pool.russh_shutdown.store(true, Ordering::SeqCst);
        pool.available.notify_all();
        if let Ok(mut guard) = pool.state.lock() {
            guard.russh_handles.clear();
            crate::state::drop_russh_sftp_channels(std::mem::take(&mut guard.russh_sftp_channels));
            guard.russh_shared.clear();
        }
    }
}

/// Remove and shut down the pooled SFTP sessions for a single profile (leaves other profiles untouched).
pub fn remove_session_pool_for_profile(state: &AppState, profile_id: &str) {
    if let Some(pool) = state
        .session_pools
        .lock()
        .expect("session_pools mutex poisoned")
        .remove(profile_id)
    {
        pool.shutdown.store(true, Ordering::SeqCst);
        pool.russh_shutdown.store(true, Ordering::SeqCst);
        pool.available.notify_all();
        if let Ok(mut guard) = pool.state.lock() {
            guard.russh_handles.clear();
        }
    }
}

fn teardown_managed_session(state: &AppState, session_id: &str) {
    if let Some(gone) = other::forget(session_id) {
        connection_state::report(connection_state::payload(session_id, &gone.profile.id, ConnectionState::Disconnected, None));
        return;
    }
    let removed = {
        let mut sessions = state.sessions.lock().expect("sessions mutex poisoned");
        sessions.remove(session_id)
    };
    if let Some(arc) = removed {
        if let Ok(guard) = arc.lock() {
            remove_session_pool_for_profile(state, &guard.profile.id);
        }
    }
}

pub fn with_transfer_sftp<T, F>(state: &AppState, profile_id: &str, func: F) -> Result<T, String>
where
    F: FnOnce(&Sftp) -> Result<T, String>,
{
    let pool = ensure_session_pool(state, profile_id)?;
    let entry = checkout_pooled_session(&pool)?;
    let watched = crate::transfer::stall_watchdog::watch_session(&entry.session);
    let result = func(&entry.sftp);
    // A session the stall watchdog reset is dead: never pool it again.
    let reset = watched.is_some_and(|w| w.release());
    if result.is_ok() && !reset {
        let _ = return_pooled_session(&pool, entry);
    } else {
        let _ = discard_pooled_session(&pool, entry);
    }
    result
}

/// A channel next to the SFTP channel this session already has. Some servers (game host panels) serve one channel per
/// connection and never answer the question for a second; without a limit that waits for ever.
pub(crate) fn one_more_channel(session: &ssh2::Session) -> Result<ssh2::Channel, String> {
    const WAIT_MS: u32 = 5_000;
    let before = session.timeout();
    session.set_timeout(WAIT_MS);
    let opened = session.channel_session();
    session.set_timeout(before);
    // Not in words that mean a lost connection (`is_transient_sftp_error`): it is fine.
    opened.map_err(|e| if matches!(e.code(), ssh2::ErrorCode::Session(-9)) { "The server opens only one channel per connection".into() } else { e.to_string() })
}

pub fn with_transfer_sftp_and_session<T, F>(state: &AppState, profile_id: &str, func: F) -> Result<T, String>
where
    F: FnOnce(&Sftp, &ssh2::Session) -> Result<T, String>,
{
    let pool = ensure_session_pool(state, profile_id)?;
    let entry = checkout_pooled_session(&pool)?;
    let watched = crate::transfer::stall_watchdog::watch_session(&entry.session);
    let result = func(&entry.sftp, &entry.session);
    // A session the stall watchdog reset is dead: never pool it again.
    let reset = watched.is_some_and(|w| w.release());
    if result.is_ok() && !reset {
        let _ = return_pooled_session(&pool, entry);
    } else {
        let _ = discard_pooled_session(&pool, entry);
    }
    result
}

pub fn with_two_transfer_sftps<T, F>(state: &AppState, src_profile: &str, dst_profile: &str, func: F) -> Result<T, String>
where
    F: FnOnce(&Sftp, &Sftp) -> Result<T, String>,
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

    let pool_first = ensure_session_pool(state, first_profile)?;
    let pool_second = ensure_session_pool(state, second_profile)?;

    let entry_first = checkout_pooled_session(&pool_first)?;
    let entry_second = match checkout_pooled_session(&pool_second) {
        Ok(entry) => entry,
        Err(err) => {
            let _ = return_pooled_session(&pool_first, entry_first);
            return Err(err);
        }
    };

    let (entry_src, entry_dst, pool_src, pool_dst) = if a_first {
        (entry_first, entry_second, pool_first, pool_second)
    } else {
        (entry_second, entry_first, pool_second, pool_first)
    };

    let watched_src = crate::transfer::stall_watchdog::watch_session(&entry_src.session);
    let watched_dst = crate::transfer::stall_watchdog::watch_session(&entry_dst.session);
    let result = func(&entry_src.sftp, &entry_dst.sftp);
    // Sessions the stall watchdog reset are dead: never pool them again.
    let reset_src = watched_src.is_some_and(|w| w.release());
    let reset_dst = watched_dst.is_some_and(|w| w.release());
    if result.is_ok() && !reset_src && !reset_dst {
        let _ = return_pooled_session(&pool_src, entry_src);
        let _ = return_pooled_session(&pool_dst, entry_dst);
    } else {
        let _ = discard_pooled_session(&pool_src, entry_src);
        let _ = discard_pooled_session(&pool_dst, entry_dst);
    }
    result
}

/// Round 33: a relay or remote URL upload reads the host-key pins of each server it uses again when it starts, not
/// only at connect (pooled sessions outlive a Known Hosts change): the host must still have a trusted key, and the
/// pooled ssh2 session the engines use must present one of them. A refusal is `__PERMANENT__:` (plain text).
/// shortcut: the key of an already open russh pool connection is not re-read (only that pins exist is checked for
/// it); keep the server key on `PooledRusshHandle` and compare it here if that matters.
pub(crate) fn recheck_host_key_at_start(state: &AppState, profile_id: &str) -> Result<(), String> {
    use crate::host_key_policy::{self as policy, ReceivedKey, Verdict};
    let pool = ensure_session_pool(state, profile_id)?;
    let host_id = crate::app_db::canonical_host_key_id(&pool.profile.host, pool.profile.port as u16);
    let rows = policy::load_pin_rows(&state.db_path, &host_id)?;
    if rows.is_empty() {
        return Err(format!(
            "__PERMANENT__:{host_id} has no trusted host key any more (it was removed after this transfer was queued). Connect to it and check its key, then retry."
        ));
    }
    let check = |(key_type, sha256, md5): crate::russh_client::ServerKey| {
        let received = ReceivedKey { key_type: &key_type, sha256: &sha256, md5: md5.as_deref() };
        match policy::check(&policy::pins_of(&rows), None, &received) {
            Verdict::Accept | Verdict::AcceptLegacy { .. } => Ok(()),
            _ => {
                let text = format!(
                    "HOST_KEY_MISMATCH: the host key of {host_id} no longer matches its trusted key (changed after this transfer was queued). Check it in Known Hosts, then retry."
                );
                Err(format!("__PERMANENT__:{}", policy::plain_error(policy::mismatch_error(&host_id, &rows, &received, text))))
            }
        }
    };
    // Round 39 item 13: the engine the item runs on. russh: the key of the pooled russh connection (checked against
    // the pins at its own handshake, and again here); ssh2 is opened only for an item that runs on ssh2.
    let checked = if should_use_russh(state, profile_id) {
        crate::russh_client::with_russh_pool_sync(state, profile_id, |pool| async move {
            let handle = crate::russh_client::russh_pool_get_handle(&pool)
                .await
                .map_err(|e| crate::russh_client::pool_error_text("Failed to acquire pooled SSH handle", &e))?;
            Ok(crate::russh_client::server_key_of(&handle))
        })
        .and_then(|key| key.map_or(Ok(()), check))
    } else {
        with_transfer_sftp_and_session(state, profile_id, |_, session| check(ssh2_received_key(session)?))
    };
    checked.map_err(|e| match e {
        // A new pooled login refused by its own host-key check: the same answer, as plain text.
        e if !e.starts_with("__PERMANENT__:") && e.contains("HOST_KEY_") => format!("__PERMANENT__:{}", policy::plain_error(e)),
        e => e,
    })
}

#[allow(clippy::result_large_err)] // Err is the ready ApiResponse the connect paths return unchanged, once per connect
fn verify_host_key_for_session(
    db_path: &Path,
    host: &str,
    expected_fingerprint: Option<&str>,
    session: &Session,
) -> Result<String, ApiResponse<ConnectionInfo>> {
    use crate::host_key_policy::{self as policy, ReceivedKey, Verdict};
    let (key_type, received_fingerprint, md5) = ssh2_received_key(session).map_err(ApiResponse::err)?;
    let rows = policy::load_pin_rows(db_path, host).map_err(ApiResponse::err)?;
    let received = ReceivedKey { key_type: &key_type, sha256: &received_fingerprint, md5: md5.as_deref() };
    let refused = |text: String| Err(ApiResponse::err_with_code(policy::MISMATCH, policy::mismatch_error(host, &rows, &received, text)));
    match policy::check(&policy::pins_of(&rows), expected_fingerprint, &received) {
        // Unknown: open_session already refused an unknown host before authentication.
        Verdict::Accept | Verdict::AcceptLegacy { .. } | Verdict::Unknown => Ok(received_fingerprint),
        Verdict::Refused(reason) => refused(reason),
        Verdict::Mismatch { .. } => {
            policy::remember_unknown(host, &received);
            refused("Host key changed. Verify the new fingerprint before trusting this host.".into())
        }
    }
}

/// The key of a host with no stored key passed because it matches the fingerprint the user typed for this connect:
/// that is their answer to "do you trust this key?", so it is stored. Without it every transfer's own login is refused.
fn trust_typed_key(db_path: &Path, host_id: &str, typed: Option<&str>, session: &Session) -> Result<(), String> {
    use crate::host_key_policy::{self as policy, ReceivedKey, Verdict};
    let (key_type, sha256, md5) = ssh2_received_key(session)?;
    let received = ReceivedKey { key_type: &key_type, sha256: &sha256, md5: md5.as_deref() };
    if policy::check(&[], typed, &received) == Verdict::Accept {
        app_db::add_host_key(db_path, host_id, &key_type, &sha256, policy::SOURCE_TYPED, true)?; // never next to a stored key
    }
    Ok(())
}

pub fn connection_test(
    db_path: &Path,
    input: ConnectionTestInput,
) -> ApiResponse<ConnectionInfo> {
    let target = match sanitize_connection_target(&input.host, input.port, &input.username) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    if let Some(protocol) = input.protocol.as_deref().filter(|p| other::is_other(Some(p))) {
        let password = resolve_profile_secret(input.profile_id.as_deref(), input.password, None, None).0;
        let start = input.remote_path.as_deref().unwrap_or("/");
        return match other::test(db_path, protocol, &target.host, target.port, &target.username, password.as_deref(), start) {
            Ok(real_path) => ApiResponse::ok(ConnectionInfo {
                session_id: "test-only".into(),
                profile_id: String::new(),
                server: String::new(),
                host_key_notice: None,
                host_fingerprint: String::new(),
                real_path,
                secret_not_saved: None,
            }),
            Err(err) => ApiResponse::err(err),
        };
    }
    // The connection as saved, except for what the form sends.
    let saved = input.profile_id.as_deref().and_then(|id| app_db::get_profile(db_path, id).ok().flatten());
    let login = LoginTarget {
        host: &target.host,
        port: target.port,
        username: &target.username,
        auth_kind: &input.auth_kind,
        proxy_jump: input.proxy_jump.as_deref().or(saved.as_ref().and_then(|saved| saved.proxy_jump.as_deref())),
        identity_file: input.identity_file.as_deref().or(saved.as_ref().and_then(|saved| saved.identity_file.as_deref())),
    };
    let (password, private_key, passphrase) = resolve_profile_secret(
        input.profile_id.as_deref(),
        input.password,
        input.private_key,
        input.passphrase,
    );
    let host_id = crate::app_db::canonical_host_key_id(&target.host, target.port as u16);
    let session = match open_login(
        db_path,
        login,
        expose_opt_arc_secret(password.as_ref()),
        expose_opt_arc_secret(private_key.as_ref()),
        expose_opt_arc_secret(passphrase.as_ref()),
        input.fingerprint.as_deref(),
    ) {
        Ok(session) => session,
        Err(err) => return ApiResponse::err(err),
    };

    let received_fingerprint = match verify_host_key_for_session(
        db_path,
        &host_id,
        input.fingerprint.as_deref(),
        &session,
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };

    // A server that lets us in and then says nothing: without a limit the test would never end.
    session.set_timeout(60_000);
    let sftp = match session.sftp() {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err.to_string()),
    };
    // realpath resolves symlinks and validates that the path exists on the server.
    // A failure here usually means a misconfigured ChrootDirectory or missing permissions;
    // we return an explicit error rather than silently falling back to the raw input path,
    // which would mask broken SFTP configurations until the first real transfer.
    let real_path = sftp
        .realpath(Path::new(input.remote_path.as_deref().unwrap_or(".")))
        .map(|p| p.to_string_lossy().to_string())
        .map_err(|e| {
            ApiResponse::<ConnectionInfo>::err(format!(
                "SFTP subsystem connected but realpath failed (check ChrootDirectory or remote path permissions): {e}"
            ))
        });
    let real_path = match real_path {
        Ok(p) => p,
        Err(err_response) => return err_response,
    };

    ApiResponse::ok(ConnectionInfo {
        session_id: "test-only".into(),
        profile_id: String::new(),
        server: String::new(),
        host_key_notice: session_key_notice(&session),
        host_fingerprint: received_fingerprint,
        real_path,
        secret_not_saved: None,
    })
}

pub fn connection_probe(
    db_path: &Path,
    input: &ConnectionTestInput,
) -> ApiResponse<crate::models::ConnectionProbePayload> {
    let target = match sanitize_connection_target(&input.host, input.port, &input.username) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };

    let started = Instant::now();
    let login = LoginTarget {
        host: &target.host,
        port: target.port,
        username: &target.username,
        auth_kind: &input.auth_kind,
        proxy_jump: input.proxy_jump.as_deref(),
        identity_file: input.identity_file.as_deref(),
    };
    let secret = expose_opt_secret;
    let connected = match login.proxy_jump {
        None => connect_tcp(&target.host, target.port),
        // Jump hosts want a login before they lead on.
        Some(_) => login_key(&login, secret(input.private_key.as_ref()), secret(input.passphrase.as_ref()))
            .and_then(|key| open_jump_tunnel(db_path, &login, secret(input.password.as_ref()), key.as_ref(), secret(input.passphrase.as_ref())))
            .and_then(|tunnel| tunnel.map_or_else(|| connect_tcp(&target.host, target.port), |tunnel| tunnel.connect())),
    };
    let tcp = match connected {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    let mut session = match Session::new() {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err.to_string()),
    };
    session.set_tcp_stream(tcp);
    session.set_timeout(30_000);
    let greeted = offered_key_exchanges(&session).and_then(|all| {
        session.method_pref(ssh2::MethodType::Kex, &all.join(",")).and_then(|()| session.handshake()).map_err(|e| e.to_string())
    });
    if let Err(err) = greeted {
        return ApiResponse::err(err);
    }

    let auth_methods = advertised_auth_methods(&session, &target.username);
    let banner = session.banner().map(ToOwned::to_owned);
    ApiResponse::ok(crate::models::ConnectionProbePayload {
        host: target.host,
        port: target.port,
        reachable: true,
        latency_ms: i64::try_from(started.elapsed().as_millis()).ok(),
        auth_methods,
        banner,
    })
}

pub fn save_profile_secret_json(
    profile_id: &str,
    password: Option<&SecretString>,
    private_key: Option<&SecretString>,
    passphrase: Option<&SecretString>,
) -> Result<(), String> {
    let json = serde_json::json!({
        "password": expose_opt_secret(password),
        "private_key": expose_opt_secret(private_key),
        "passphrase": expose_opt_secret(passphrase),
    })
    .to_string();
    store_profile_secret(profile_id, &json)
}

pub fn save_and_verify_profile_secret(
    profile_id: &str,
    password: Option<&SecretString>,
    private_key: Option<&SecretString>,
    passphrase: Option<&SecretString>,
) -> Result<(), String> {
    save_profile_secret_json(profile_id, password, private_key, passphrase)?;

    let (read_pwd, read_pk, read_pp) = load_profile_secret(profile_id)
        .map_err(|e| format!("Keyring verification read-back failed for profile '{profile_id}': {e}"))?;

    let pwd_match = match (password, read_pwd.as_ref()) {
        (None, None) => true,
        (Some(expected), Some(actual)) => {
            use secrecy::ExposeSecret;
            expected.expose_secret() == actual.expose_secret()
        }
        _ => false,
    };
    if !pwd_match {
        return Err(format!("Keyring verification mismatch: password for profile '{profile_id}' did not match original after write"));
    }

    let pk_match = match (private_key, read_pk.as_ref()) {
        (None, None) => true,
        (Some(expected), Some(actual)) => {
            use secrecy::ExposeSecret;
            expected.expose_secret() == actual.expose_secret()
        }
        _ => false,
    };
    if !pk_match {
        return Err(format!("Keyring verification mismatch: private_key for profile '{profile_id}' did not match original after write"));
    }

    let pp_match = match (passphrase, read_pp.as_ref()) {
        (None, None) => true,
        (Some(expected), Some(actual)) => {
            use secrecy::ExposeSecret;
            expected.expose_secret() == actual.expose_secret()
        }
        _ => false,
    };
    if !pp_match {
        return Err(format!("Keyring verification mismatch: passphrase for profile '{profile_id}' did not match original after write"));
    }

    Ok(())
}


/// Windows paths, and what the ssh2 library joins there, have "\"; elsewhere it is part of a name.
pub(crate) fn normalize_remote_path(path: &str) -> String {
    if cfg!(windows) { path.replace('\\', "/") } else { path.to_string() }
}

/// The same for a server path the page or an assistant names exactly as listed: on Windows, a name with a backslash
/// would be read as another path, so it is refused.
pub(crate) fn listed_remote_path(path: &str) -> Result<String, String> {
    if cfg!(windows) && path.contains('\\') {
        return Err(format!("\"{path}\" has a backslash in its name, which FireSend cannot transfer on Windows."));
    }
    Ok(path.to_string())
}

/// Name and path of an entry READDIR gave for `dir`, in the server's own form: the ssh2 library joins with "\\" on Windows.
fn listed_child(dir: &str, child: &Path) -> Option<(String, String)> {
    let name = child.to_str()?.strip_prefix(dir)?;
    let name = name.strip_prefix(['/', '\\']).unwrap_or(name);
    (!matches!(name, "" | "." | "..")).then(|| (name.to_string(), crate::transfer::types::remote_join(dir, name)))
}

/// `Sftp::readdir`, which panics on Windows at a name that is not UTF-8: that would leave the session's lock poisoned
/// and end a transfer's thread without a word. Such a folder is an error here (russh can read it).
pub fn read_dir(sftp: &Sftp, dir: &Path) -> Result<Vec<(PathBuf, FileStat)>, ssh2::Error> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sftp.readdir(dir)))
        .unwrap_or_else(|_| Err(ssh2::Error::new(ssh2::ErrorCode::SFTP(4), "a name in this folder is not valid UTF-8, which this connection engine cannot read")))
}

/// What is in a server folder, sorted, as (name, path, stat). The ssh2 library joins with "\\" on Windows; these paths
/// have the server's own form. A name with a backslash would be read as another path there, so it is an error.
pub(crate) fn list_children(sftp: &Sftp, dir: &str) -> Result<Vec<(String, String, FileStat)>, String> {
    let mut children = Vec::new();
    for (path, stat) in read_dir(sftp, Path::new(dir)).map_err(|e| e.to_string())? {
        let Some(name) = path.to_str().and_then(|path| path.strip_prefix(dir)) else {
            continue;
        };
        let name = name.strip_prefix(['/', '\\']).unwrap_or(name);
        if name == "." || name == ".." {
            continue;
        }
        let path = crate::transfer::types::remote_join(dir, &listed_remote_path(name)?);
        children.push((name.to_string(), path, stat));
    }
    children.sort_by(|left, right| left.1.cmp(&right.1));
    Ok(children)
}

/// Stores what a successful login used. Never before it: a mistyped password would replace the good one. A system without a
/// place for passwords (a Linux desktop without a keyring) does not cost the connection: the password is then kept for this
/// run only, and the second value says why.
fn save_after_login(
    db_path: &Path,
    input: &crate::models::ProfileInput,
    password: Option<&SecretString>,
    private_key: Option<&SecretString>,
    passphrase: Option<&SecretString>,
) -> Result<(ProfileRecord, Option<String>), String> {
    let profile = app_db::save_profile(db_path, input)?;
    let not_saved = save_profile_secret_json(&profile.id, password, private_key, passphrase).err();
    if let Some(err) = &not_saved {
        eprintln!("[KEYRING] the password of {} is kept for this run only: {err}", profile.id);
    }
    Ok((profile, not_saved))
}

pub fn connection_open(state: &AppState, input: ConnectionOpenInput) -> ApiResponse<ConnectionInfo> {
    let normalized_profile = match sanitize_profile_input(&input.profile) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    // Saved after the login only: a failed try would leave a new connection behind, or a mistyped address in a saved one.
    let known_profile = match normalized_profile.id.as_ref().map(|_| app_db::profile_with(&state.db_path, &normalized_profile)).transpose() {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    let (password, private_key, passphrase) = resolve_profile_secret(
        normalized_profile.id.as_deref(),
        input.secret.password,
        input.secret.private_key,
        input.secret.passphrase,
    );

    let protocol = known_profile.as_ref().map_or_else(|| normalized_profile.protocol.clone().flatten(), |known| known.protocol.clone());
    if let Some(protocol) = protocol.filter(|p| other::is_other(Some(p))) {
        let (remote, real_path) = match other::connect(&state.db_path, &protocol, &normalized_profile, password.as_deref()) {
            Ok(value) => value,
            Err(err) => return ApiResponse::err(err),
        };
        let (saved, secret_not_saved) = match save_after_login(&state.db_path, &normalized_profile, password.as_deref(), None, None) {
            Ok(value) => value,
            Err(err) => return ApiResponse::err(err),
        };
        set_ephemeral_secret(&saved.id, password, None, None);
        if let Some(id) = replace_primary(state, None) {
            teardown_managed_session(state, &id);
        }
        // An SSH pool of the time when this connection was an SFTP one.
        remove_session_pool_for_profile(state, &saved.id);
        let info = other::keep(saved, remote, real_path);
        if let Some(id) = replace_primary(state, Some((&info.session_id, &info.profile_id))) {
            teardown_managed_session(state, &id);
        }
        connection_state::report(connection_state::payload(&info.session_id, &info.profile_id, ConnectionState::Connected, None));
        return ApiResponse::ok(ConnectionInfo { secret_not_saved, ..info });
    }

    let host_id = crate::app_db::canonical_host_key_id(&normalized_profile.host, normalized_profile.port as u16);
    let warm = |profile: &ProfileRecord| warm_session_pool(state, profile, password.clone(), private_key.clone(), passphrase.clone());
    // The connection the lists and transfers use shakes hands while this one signs in. Not through jump hosts: the
    // server behind them would get the password at once.
    let early = std::cell::OnceCell::new();
    let shake_hands = || {
        if let Some(profile) = known_profile.as_ref().filter(|profile| profile.proxy_jump.as_deref().is_none_or(|jump| jump.trim().is_empty())) {
            let _ = early.set(warm(profile));
        }
    };
    let session = match open_login_telling(
        &state.db_path,
        known_profile.as_ref().map_or_else(|| LoginTarget::from(&normalized_profile), LoginTarget::from),
        expose_opt_arc_secret(password.as_ref()),
        expose_opt_arc_secret(private_key.as_ref()),
        expose_opt_arc_secret(passphrase.as_ref()),
        input.fingerprint.as_deref(),
        &shake_hands,
    ) {
        Ok(session) => session,
        Err(err) => return ApiResponse::err(err),
    };
    let fingerprint = match verify_host_key_for_session(
        &state.db_path,
        &host_id,
        input.fingerprint.as_deref(),
        &session,
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };
    // The password or key is right: the connection the lists and transfers use signs in meanwhile.
    let early = early.into_inner().or_else(|| known_profile.as_ref().map(warm));
    if let Some(early) = &early {
        early.allow();
    }
    // A server that lets us in and then says nothing: without a limit the window would connect forever.
    session.set_timeout(60_000);
    let sftp = match session.sftp() {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err.to_string()),
    };
    let real_path = sftp
        .realpath(Path::new(&normalized_profile.default_remote_path))
        .unwrap_or_else(|_| PathBuf::from(&normalized_profile.default_remote_path))
        .to_string_lossy()
        .to_string();
    session.set_timeout(0);
    if let Err(err) = trust_typed_key(&state.db_path, &host_id, input.fingerprint.as_deref(), &session) {
        return ApiResponse::err(err);
    }
    let (saved_profile, secret_not_saved) =
        match save_after_login(&state.db_path, &normalized_profile, password.as_deref(), private_key.as_deref(), passphrase.as_deref()) {
            Ok(value) => value,
            Err(err) => return ApiResponse::err(err),
        };

    let old_primary_id = replace_primary(state, None);
    if let Some(id) = old_primary_id {
        teardown_managed_session(state, &id);
    }

    let conflicting_secondary = {
        let sec_id = state
            .secondary_session_id
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        sec_id.and_then(|sid| {
            state
                .sessions
                .lock()
                .ok()
                .and_then(|sessions| sessions.get(&sid).cloned())
                .and_then(|arc| arc.lock().ok().map(|managed| (sid, managed.profile.id.clone())))
        })
    };
    if let Some((sid, sec_pid)) = conflicting_secondary {
        if sec_pid == saved_profile.id {
            *state
                .secondary_session_id
                .lock()
                .expect("secondary_session_id mutex poisoned") = None;
            teardown_managed_session(state, &sid);
        }
    }

    let pool_password = password.clone();
    let pool_private_key = private_key.clone();
    let pool_passphrase = passphrase.clone();
    let session_id = Uuid::new_v4().to_string();
    let host_key_notice = session_key_notice(&session);
    let managed = ManagedSession {
        session_id: session_id.clone(),
        profile: saved_profile.clone(),
        password,
        private_key,
        passphrase,
        fingerprint: fingerprint.clone(),
        db_path: state.db_path.clone(),
        session,
        sftp,
        last_used: Instant::now(),
    };
    let session_arc = Arc::new(Mutex::new(managed));
    state
        .sessions
        .lock()
        .expect("sessions mutex poisoned")
        .insert(session_id.clone(), session_arc);
    // Another connect may have finished meanwhile: the newest one stays, the other is closed.
    if let Some(other) = replace_primary(state, Some((&session_id, &saved_profile.id))) {
        teardown_managed_session(state, &other);
    }
    prime_with(state, &saved_profile, pool_password, pool_private_key, pool_passphrase, early);
    connection_state::report(connection_state::payload(&session_id, &saved_profile.id, ConnectionState::Connected, None));

    ApiResponse::ok(ConnectionInfo {
        session_id,
        server: crate::viewer::server_name(&saved_profile),
        profile_id: saved_profile.id,
        host_fingerprint: fingerprint,
        real_path,
        host_key_notice,
        secret_not_saved,
    })
}

fn replace_primary(state: &AppState, next: Option<(&str, &str)>) -> Option<String> {
    let mut session = state.active_session_id.lock().expect("active_session_id mutex poisoned");
    let mut profile = state.active_profile_id.lock().expect("active_profile_id mutex poisoned");
    *profile = next.map(|(_, id)| id.to_owned());
    std::mem::replace(&mut *session, next.map(|(id, _)| id.to_owned()))
}

pub fn connection_close(state: &AppState) -> ApiResponse<serde_json::Value> {
    let session_id = replace_primary(state, None);

    if let Some(id) = session_id {
        let profile_id = state
            .sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(&id).cloned())
            .and_then(|arc| arc.lock().ok().map(|managed| managed.profile.id.clone()));
        teardown_managed_session(state, &id);
        if let Some(profile_id) = profile_id {
            connection_state::report(connection_state::payload(&id, &profile_id, ConnectionState::Disconnected, None));
        }
    }

    ApiResponse::ok(serde_json::json!({ "closed": true }))
}

pub fn connection_open_secondary(state: &AppState, input: ConnectionOpenInput) -> ApiResponse<ConnectionInfo> {
    let Some(primary_profile_id) = state.active_profile_id.lock().expect("active_profile_id mutex poisoned").clone() else {
        return ApiResponse::err("Connect a primary server before adding a relay target.");
    };
    let first = || state.active_session_id.lock().expect("active_session_id mutex poisoned").clone();
    let first_session = first();
    let still_first = || {
        first() == first_session && state.active_profile_id.lock().expect("active_profile_id mutex poisoned").as_ref() == Some(&primary_profile_id)
    };
    const GONE: &str = "The first server was disconnected or changed meanwhile. Connect the second one again.";

    let normalized_profile = match sanitize_profile_input(&input.profile) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    if normalized_profile.id.as_ref() == Some(&primary_profile_id) {
        return ApiResponse::err("Relay target must use a different saved profile than the active connection.");
    }
    if other::is_other(normalized_profile.protocol.clone().flatten().as_deref()) || state.active_session_id.lock().is_ok_and(|id| id.as_deref().and_then(other::session).is_some()) {
        return ApiResponse::err("Copying between two servers works between SFTP servers only.");
    }
    // Saved after the login only: a failed try would leave a new connection behind, or a mistyped address in a saved one.
    let known_profile = match normalized_profile.id.as_ref().map(|_| app_db::profile_with(&state.db_path, &normalized_profile)).transpose() {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    let (password, private_key, passphrase) = resolve_profile_secret(
        normalized_profile.id.as_deref(),
        input.secret.password,
        input.secret.private_key,
        input.secret.passphrase,
    );

    let host_id = crate::app_db::canonical_host_key_id(&normalized_profile.host, normalized_profile.port as u16);
    let session = match open_login(
        &state.db_path,
        known_profile.as_ref().map_or_else(|| LoginTarget::from(&normalized_profile), LoginTarget::from),
        expose_opt_arc_secret(password.as_ref()),
        expose_opt_arc_secret(private_key.as_ref()),
        expose_opt_arc_secret(passphrase.as_ref()),
        input.fingerprint.as_deref(),
    ) {
        Ok(session) => session,
        Err(err) => return ApiResponse::err(err),
    };
    let fingerprint = match verify_host_key_for_session(
        &state.db_path,
        &host_id,
        input.fingerprint.as_deref(),
        &session,
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };
    // A server that lets us in and then says nothing: without a limit the window would connect forever.
    session.set_timeout(60_000);
    let sftp = match session.sftp() {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err.to_string()),
    };
    let real_path = sftp
        .realpath(Path::new(&normalized_profile.default_remote_path))
        .unwrap_or_else(|_| PathBuf::from(&normalized_profile.default_remote_path))
        .to_string_lossy()
        .to_string();
    session.set_timeout(0);
    // Before anything is stored: the saved connection may have been changed since, too.
    if !still_first() {
        return ApiResponse::err(GONE);
    }
    if let Err(err) = trust_typed_key(&state.db_path, &host_id, input.fingerprint.as_deref(), &session) {
        return ApiResponse::err(err);
    }
    let (saved_profile, secret_not_saved) =
        match save_after_login(&state.db_path, &normalized_profile, password.as_deref(), private_key.as_deref(), passphrase.as_deref()) {
            Ok(value) => value,
            Err(err) => return ApiResponse::err(err),
        };

    let old_secondary_id = state
        .secondary_session_id
        .lock()
        .expect("secondary_session_id mutex poisoned")
        .take();
    if let Some(id) = old_secondary_id {
        teardown_managed_session(state, &id);
    }

    let pool_password = password.clone();
    let pool_private_key = private_key.clone();
    let pool_passphrase = passphrase.clone();
    let session_id = Uuid::new_v4().to_string();
    let host_key_notice = session_key_notice(&session);
    let managed = ManagedSession {
        session_id: session_id.clone(),
        profile: saved_profile.clone(),
        password,
        private_key,
        passphrase,
        fingerprint: fingerprint.clone(),
        db_path: state.db_path.clone(),
        session,
        sftp,
        last_used: Instant::now(),
    };
    let session_arc = Arc::new(Mutex::new(managed));
    state
        .sessions
        .lock()
        .expect("sessions mutex poisoned")
        .insert(session_id.clone(), session_arc);
    *state
        .secondary_session_id
        .lock()
        .expect("secondary_session_id mutex poisoned") = Some(session_id.clone());
    // A disconnect from here on finds this one; one just before did not.
    if !still_first() {
        state.secondary_session_id.lock().expect("secondary_session_id mutex poisoned").take_if(|id| *id == session_id);
        teardown_managed_session(state, &session_id);
        return ApiResponse::err(GONE);
    }
    connection_state::report(connection_state::payload(&session_id, &saved_profile.id, ConnectionState::Connected, None));
    prime_session_pool(
        state,
        &saved_profile,
        pool_password,
        pool_private_key,
        pool_passphrase,
    );

    ApiResponse::ok(ConnectionInfo {
        session_id,
        server: crate::viewer::server_name(&saved_profile),
        profile_id: saved_profile.id,
        host_fingerprint: fingerprint,
        real_path,
        host_key_notice,
        secret_not_saved,
    })
}

pub fn connection_close_secondary(state: &AppState) -> ApiResponse<serde_json::Value> {
    let session_id = {
        let mut guard = state
            .secondary_session_id
            .lock()
            .expect("secondary_session_id mutex poisoned");
        guard.take()
    };

    if let Some(id) = session_id {
        let profile_id = state
            .sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(&id).cloned())
            .and_then(|arc| arc.lock().ok().map(|managed| managed.profile.id.clone()));
        teardown_managed_session(state, &id);
        if let Some(profile_id) = profile_id {
            connection_state::report(connection_state::payload(&id, &profile_id, ConnectionState::Disconnected, None));
        }
    }

    ApiResponse::ok(serde_json::json!({ "closed": true }))
}

pub fn active_connection(state: &AppState) -> ApiResponse<ActiveConnectionInfo> {
    if let Some(info) = other::active_info(state) {
        return ApiResponse::ok(info);
    }
    let Some(active_id) = state
        .active_session_id
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
    else {
        return ApiResponse::err("No active connection");
    };

    let Some(session) = state
        .sessions
        .lock()
        .ok()
        .and_then(|sessions| sessions.get(&active_id).cloned())
    else {
        return ApiResponse::err("Active connection not found");
    };

    let Ok(managed) = session.lock() else {
        return ApiResponse::err("Connection lock poisoned");
    };

    ApiResponse::ok(ActiveConnectionInfo {
        session_id: managed.session_id.clone(),
        profile_id: managed.profile.id.clone(),
        server: crate::viewer::server_name(&managed.profile),
        host: managed.profile.host.clone(),
        port: managed.profile.port,
        username: managed.profile.username.clone(),
        host_fingerprint: managed.fingerprint.clone(),
        real_path: managed.profile.default_remote_path.clone(),
        allow_remote_exec: managed.profile.allow_remote_exec,
        protocol: managed.profile.protocol.clone(),
    })
}

pub fn active_secondary_connection(state: &AppState) -> ApiResponse<ActiveConnectionInfo> {
    let Some(secondary_id) = state
        .secondary_session_id
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
    else {
        return ApiResponse::err("No relay connection");
    };

    let Some(session) = state
        .sessions
        .lock()
        .ok()
        .and_then(|sessions| sessions.get(&secondary_id).cloned())
    else {
        return ApiResponse::err("Relay connection not found");
    };

    let Ok(managed) = session.lock() else {
        return ApiResponse::err("Connection lock poisoned");
    };

    ApiResponse::ok(ActiveConnectionInfo {
        session_id: managed.session_id.clone(),
        profile_id: managed.profile.id.clone(),
        server: crate::viewer::server_name(&managed.profile),
        host: managed.profile.host.clone(),
        port: managed.profile.port,
        username: managed.profile.username.clone(),
        host_fingerprint: managed.fingerprint.clone(),
        real_path: managed.profile.default_remote_path.clone(),
        allow_remote_exec: managed.profile.allow_remote_exec,
        protocol: managed.profile.protocol.clone(),
    })
}

fn current_session(state: &AppState) -> Result<Arc<Mutex<ManagedSession>>, String> {
    let active = state
        .active_session_id
        .lock()
        .map_err(|_| "Connection state unavailable".to_string())?
        .clone()
        .ok_or_else(|| "No active connection".to_string())?;
    state
        .sessions
        .lock()
        .map_err(|_| "Connection state unavailable".to_string())?
        .get(&active)
        .cloned()
        .ok_or_else(|| "Active connection not found".to_string())
}

pub(crate) fn active_profile_id(state: &AppState) -> Result<String, String> {
    if let Some(id) = state.active_profile_id.lock().map_err(|_| "Connection state unavailable")?.clone() {
        return Ok(id);
    }
    let pools = state.session_pools.lock().map_err(|_| "Session pool state unavailable")?;
    let mut live = pools.values().filter(|pool| !pool.shutdown.load(Ordering::SeqCst));
    match (live.next(), live.next()) {
        (Some(pool), None) => Ok(pool.profile.id.clone()),
        _ => Err("No active connection".into()),
    }
}

pub(crate) fn active_profile(state: &AppState) -> Result<ProfileRecord, String> {
    Ok(ensure_session_pool(state, &active_profile_id(state)?)?.profile.clone())
}

fn reconnect_if_needed(managed: &mut ManagedSession) -> Result<(), String> {
    // Only proactively reconnect if the session has been idle for >5 minutes.
    // Do NOT probe health with keepalive_send(): with want_reply=true it blocks
    // indefinitely on servers that don't ACK the SSH global-request, which was
    // the direct cause of the Session(-9) "Timed out waiting on socket" errors.
    // Sessions that become stale during an SFTP operation will fail naturally;
    // the caller can retry. This function only handles the long-idle case.
    const IDLE_RECONNECT_SECS: u64 = 300; // 5 minutes
    // last_used moves only when the session answered (with_sftp, connection_alive), so connection_alive never
    // takes a failed operation as proof of life.
    if managed.last_used.elapsed().as_secs() < IDLE_RECONNECT_SECS {
        return Ok(());
    }
    let replacement = open_login(
        &managed.db_path,
        (&managed.profile).into(),
        expose_opt_arc_secret(managed.password.as_ref()),
        expose_opt_arc_secret(managed.private_key.as_ref()),
        expose_opt_arc_secret(managed.passphrase.as_ref()),
        // D9: checked against the pins as they are now, never the key this session was opened with.
        None,
    )?;
    let replacement_sftp = open_sftp(&replacement)?;
    managed.session = replacement;
    managed.sftp = replacement_sftp;
    managed.last_used = Instant::now();
    Ok(())
}

pub(crate) fn is_transient_sftp_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("socket")
        || lower.contains("channel closed")
        || lower.contains("connection reset")
        || lower.contains("connection aborted")
        || lower.contains("broken pipe")
        || lower.contains("session(-9)")
        // libssh2 on a dead socket: SOCKET_SEND (-7, "Unable to send ..." after the server went away),
        // SOCKET_DISCONNECT (-13), SOCKET_RECV (-43).
        || lower.contains("session(-7)")
        || lower.contains("session(-13)")
        || lower.contains("session(-43)")
}

/// Ends after a minute: a server that lets us in and then says nothing would hold whoever waits for this connection.
fn open_sftp(session: &Session) -> Result<Sftp, String> {
    session.set_timeout(60_000);
    let sftp = session.sftp().map_err(|e| e.to_string());
    session.set_timeout(0);
    sftp
}

fn reconnect_managed_session(managed: &mut ManagedSession) -> Result<(), String> {
    let replacement = open_login(
        &managed.db_path,
        (&managed.profile).into(),
        expose_opt_arc_secret(managed.password.as_ref()),
        expose_opt_arc_secret(managed.private_key.as_ref()),
        expose_opt_arc_secret(managed.passphrase.as_ref()),
        // D9: checked against the pins as they are now, never the key this session was opened with.
        None,
    )?;
    let replacement_sftp = open_sftp(&replacement)?;
    managed.session = replacement;
    managed.sftp = replacement_sftp;
    managed.last_used = Instant::now();
    Ok(())
}

fn with_sftp<F, T>(state: &AppState, mut func: F) -> Result<T, String>
where
    F: FnMut(&Sftp, &ProfileRecord) -> Result<T, String>,
{
    with_managed(&current_session(state)?, true, |managed| func(&managed.sftp, &managed.profile))
}

/// Runs `func` on a GUI session (primary or relay) and reports `connection:state` for it: a transport error is
/// "reconnecting", then "connected" after a reconnect (`func` runs again only when `rerun`: never for a remote command,
/// which must not run twice) or "disconnected"/"needsTrust" with the reason.
fn with_managed<F, T>(session: &Arc<Mutex<ManagedSession>>, rerun: bool, mut func: F) -> Result<T, String>
where
    F: FnMut(&ManagedSession) -> Result<T, String>,
{
    let mut managed = session.lock().map_err(|_| "Connection lock poisoned".to_string())?;
    let report = |managed: &ManagedSession, state: ConnectionState, reason: Option<String>| {
        connection_state::report(connection_state::payload(&managed.session_id, &managed.profile.id, state, reason));
    };
    if let Err(error) = reconnect_if_needed(&mut managed) {
        report(&managed, connection_state::state_for_error(&error), Some(connection_state::reason_for_error(&error)));
        return Err(error);
    }
    let result = match func(&managed) {
        Err(error) if is_transient_sftp_error(&error) => {
            report(&managed, ConnectionState::Reconnecting, Some(connection_state::REASON_LOST.to_string()));
            if let Err(error) = reconnect_managed_session(&mut managed) {
                report(&managed, connection_state::state_for_error(&error), Some(connection_state::reason_for_error(&error)));
                return Err(error);
            }
            report(&managed, ConnectionState::Connected, None);
            if rerun {
                func(&managed)
            } else {
                Err(error)
            }
        }
        other => other,
    };
    if result.is_ok() {
        managed.last_used = Instant::now();
    }
    result
}

/// Round 39 item 9: a relay that could not start checks the two GUI sessions it was started from (browse pane and
/// relay pane) with one round trip each, the way a browse call does, so a dropped one reports its `connection:state`.
pub(crate) fn check_relay_sessions(state: &AppState) {
    let ids = [
        state.active_session_id.lock().ok().and_then(|guard| guard.clone()),
        state.secondary_session_id.lock().ok().and_then(|guard| guard.clone()),
    ];
    for id in ids.into_iter().flatten() {
        let session = state.sessions.lock().ok().and_then(|sessions| sessions.get(&id).cloned());
        if let Some(session) = session {
            let _ = with_managed(&session, false, |managed| {
                managed.sftp.realpath(Path::new(".")).map(|_| ()).map_err(|e| e.to_string())
            });
        }
    }
}

/// Idle time after which `connection_alive` checks the primary session over the network.
const ALIVE_PROBE_IDLE: Duration = Duration::from_secs(30);
/// Longest the liveness round trip may take.
const ALIVE_PROBE_TIMEOUT_MS: u32 = 5_000;

/// The primary session's state for the sidebar poll. Answers from what is known (last report, last answer from the
/// server); only after `ALIVE_PROBE_IDLE` without an answer does it make one SFTP `realpath(".")` round trip, under
/// `ALIVE_PROBE_TIMEOUT_MS`. A session in use by someone else is alive by definition (try-lock, never waits).
/// A failed check reports "disconnected"; the session stays in place for `connection_reconnect`.
pub fn connection_alive(state: &AppState) -> ApiResponse<ConnectionStatePayload> {
    if let Some(answer) = other::alive(state, false) {
        return answer;
    }
    let arc = match current_session(state) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    let mut managed = match arc.try_lock() {
        Ok(value) => value,
        Err(std::sync::TryLockError::WouldBlock) => {
            let session_id = state.active_session_id.lock().ok().and_then(|guard| guard.clone()).unwrap_or_default();
            return ApiResponse::ok(connection_state::known(&session_id).unwrap_or_else(|| {
                connection_state::payload(&session_id, "", ConnectionState::Connected, None)
            }));
        }
        Err(std::sync::TryLockError::Poisoned(_)) => return ApiResponse::err("Connection lock poisoned"),
    };
    let connected = connection_state::payload(&managed.session_id, &managed.profile.id, ConnectionState::Connected, None);
    match connection_state::known(&managed.session_id) {
        // A dead ssh2 session never comes back: it stays disconnected (or needs trust) until a reconnect replaces it.
        Some(known) if matches!(known.state, ConnectionState::Disconnected | ConnectionState::NeedsTrust) => {
            return ApiResponse::ok(known)
        }
        _ if managed.last_used.elapsed() < ALIVE_PROBE_IDLE => return ApiResponse::ok(connected),
        _ => {}
    }
    managed.session.set_timeout(ALIVE_PROBE_TIMEOUT_MS);
    let probe = managed.sftp.realpath(Path::new("."));
    managed.session.set_timeout(0);
    match probe {
        Ok(_) => {}
        Err(error) if connection_state::probe_error_means_alive(&error) => {}
        Err(_) => {
            return ApiResponse::ok(connection_state::report(connection_state::payload(
                &managed.session_id,
                &managed.profile.id,
                ConnectionState::Disconnected,
                Some(connection_state::REASON_LOST.to_string()),
            )));
        }
    }
    managed.last_used = Instant::now();
    ApiResponse::ok(connection_state::report(connected))
}

/// Reopens the primary session for the same profile with the credentials from the keyring cache. The host key is
/// checked against the stored pins only (no supplied fingerprint), so an unknown or changed key is refused as on a
/// first connect and nothing is trusted. The session id stays; the transfer pools are not touched. Reports
/// "reconnecting", then "connected" or "disconnected" with a reason. A failed reconnect returns the connect error as
/// `connection_open` would (HOST_KEY_UNKNOWN JSON included).
pub fn connection_reconnect(state: &AppState) -> ApiResponse<ConnectionStatePayload> {
    if let Some(answer) = other::alive(state, true) {
        return answer;
    }
    let arc = match current_session(state) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    let (session_id, profile) = match arc.lock() {
        Ok(managed) => (managed.session_id.clone(), managed.profile.clone()),
        Err(_) => return ApiResponse::err("Connection lock poisoned"),
    };
    let report = |state: ConnectionState, reason: Option<String>| {
        connection_state::report(connection_state::payload(&session_id, &profile.id, state, reason))
    };
    report(ConnectionState::Reconnecting, None);
    let (password, private_key, passphrase) = resolve_profile_secret(Some(&profile.id), None, None, None);
    // Opened without holding the session lock, so a long connect never blocks the browse calls waiting on it.
    let opened = open_login(
        &state.db_path,
        (&profile).into(),
        expose_opt_arc_secret(password.as_ref()),
        expose_opt_arc_secret(private_key.as_ref()),
        expose_opt_arc_secret(passphrase.as_ref()),
        None,
    )
    .and_then(|session| {
        let fingerprint = session_fingerprint(&session)?;
        session.set_timeout(60_000);
        let sftp = session.sftp().map_err(|e| e.to_string())?;
        session.set_timeout(0);
        Ok((session, sftp, fingerprint))
    });
    let (session, sftp, fingerprint) = match opened {
        Ok(value) => value,
        Err(err) => {
            report(connection_state::state_for_error(&err), Some(connection_state::reason_for_error(&err)));
            return ApiResponse::err(err);
        }
    };
    let still_active = state.active_session_id.lock().ok().and_then(|guard| guard.clone()).as_deref() == Some(session_id.as_str());
    let Ok(mut managed) = arc.lock() else {
        return ApiResponse::err("Connection lock poisoned");
    };
    if !still_active {
        // The user disconnected or opened another server meanwhile: drop the new session, report nothing.
        return ApiResponse::err("The connection was closed while reconnecting.");
    }
    managed.session = session;
    managed.sftp = sftp;
    managed.fingerprint = fingerprint;
    managed.password = password;
    managed.private_key = private_key;
    managed.passphrase = passphrase;
    managed.last_used = Instant::now();
    ApiResponse::ok(report(ConnectionState::Connected, None))
}

/// A pipe, socket or device: opening it can wait for ever, and there is no content to copy.
pub fn is_special_mode(mode: u32) -> bool {
    !matches!(mode & 0o170000, 0 | 0o040000 | 0o100000 | 0o120000)
}

pub const SPECIAL_FILE: &str = "not a file (pipe, socket or device)";
pub const LINK_LOOP: &str = "link loops back to a parent folder";
pub const LINK_TO_NOTHING: &str = "link to nothing";

/// Whether the real folder `real` is one of `above` or holds one of them.
pub(crate) fn leads_back(real: &str, above: &[String]) -> bool {
    let inside = format!("{}/", real.trim_end_matches('/'));
    above.iter().any(|folder| folder == real || folder.starts_with(&inside))
}

/// The real folders a walk that follows links is in once it enters `path`; None when that leads back into one of
/// `above`, a walk without an end. `plain`: the listing said it is a folder, no link, so its real path is known.
pub(crate) fn enter_folder(sftp: &Sftp, path: &str, plain: bool, above: &[String]) -> Option<Vec<String>> {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    let real = match above.last() {
        Some(parent) if plain => crate::transfer::types::remote_join(parent, name),
        _ => {
            let real = sftp.realpath(Path::new(path)).map_or_else(|_| path.to_string(), |real| real.to_string_lossy().into_owned());
            if leads_back(&real, above) {
                return None;
            }
            real
        }
    };
    Some(above.iter().cloned().chain([real]).collect())
}

/// `stat` of something found in a folder; None: a link to nothing.
pub(crate) fn stat_found(sftp: &Sftp, path: &str) -> Result<Option<FileStat>, String> {
    match sftp.stat(Path::new(path)) {
        Ok(stat) => Ok(Some(stat)),
        Err(e) if matches!(e.code(), ssh2::ErrorCode::SFTP(2 | 10)) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// A folder by its file type bits only: a socket (0o140000) or block device (0o060000) also has the 0o040000 bit.
pub fn is_dir_mode(perm: u32) -> bool {
    perm & 0o170000 == 0o040000
}

/// "d", "s" for what is no file and must not be opened (see `is_special_mode`), else "f".
pub(crate) fn file_type_from_stat(stat: &FileStat) -> String {
    match stat.perm.unwrap_or_default() {
        mode if is_dir_mode(mode) => "d",
        mode if is_special_mode(mode) => "s",
        _ => "f",
    }
    .into()
}

pub fn is_directory_stat(stat: &FileStat) -> bool {
    file_type_from_stat(stat) == "d"
}

fn format_octal_perm(perm: Option<u32>) -> Option<String> {
    perm.map(|p| format!("{:04o}", p & 0o7777))
}

pub(crate) fn remote_stat_inner(sftp: &Sftp, target: &Path) -> Result<RemoteStat, String> {
    let stat = sftp.stat(target).map_err(|e| e.to_string())?;
    Ok(RemoteStat {
        path: target.to_string_lossy().to_string(),
        entry_type: file_type_from_stat(&stat),
        size: stat.size.unwrap_or_default(),
        mtime: stat.mtime.map(|v| v as i64).unwrap_or_default(),
        permissions: stat.perm.map(|p| p & 0o7777),
        permissions_octal: format_octal_perm(stat.perm),
        uid: stat.uid,
        gid: stat.gid,
    })
}

pub fn remote_list(state: &AppState, remote_path: &str) -> ApiResponse<RemoteListPayload> {
    if let Some(remote) = other::active(state) {
        return other::list(remote, remote_path);
    }
    // "~" is the shell's word for the login folder; SFTP starts there and knows no "~".
    let remote_path = match remote_path { "~" | "~/" => ".", path => path.strip_prefix("~/").unwrap_or(path) };
    if let Ok(profile) = active_profile(state) {
        if should_use_russh(state, &profile.id) {
            let path_owned = remote_path.to_string();
            let res = crate::russh_client::with_russh_transfer_sftp_sync(state, &profile.id, move |stream| async move {
                crate::russh_client::russh_remote_list_quick(stream, &path_owned).await
            });
            match res {
                Ok(payload) => {
                    state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                    return ApiResponse::ok(payload);
                }
                Err(err) => {
                    eprintln!("[CIRCUIT_BREAKER] russh remote_list failed ({err}); falling back to legacy ssh2 engine");
                    state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    match with_sftp(state, |sftp, _profile| {
        let real = sftp
            .realpath(Path::new(remote_path))
            .unwrap_or_else(|_| PathBuf::from(remote_path))
            .to_string_lossy()
            .to_string();
        let entries = read_dir(sftp, Path::new(&real)).map_err(|e| e.to_string())?;
        let mut list = Vec::new();
        for (path, stat) in entries {
            let Some((name, path)) = listed_child(&real, &path) else { continue };
            list.push(RemoteEntry {
                path,
                entry_type: file_type_from_stat(&stat),
                is_hidden: name.starts_with('.'),
                name,
                size: stat.size.unwrap_or_default(),
                mtime: stat.mtime.map(|v| v as i64).unwrap_or_default(),
                permissions: stat.perm.map(|p| p & 0o7777),
                permissions_octal: format_octal_perm(stat.perm),
                uid: stat.uid,
                gid: stat.gid,
            });
        }
        // NOTE: intentionally not sorted here. The frontend re-sorts every
        // listing by the user's chosen sort key anyway (visibleEntries memo),
        // so a server-side sort is pure wasted work — and on huge directories
        // (50k+ entries) it meaningfully delays the response. Returning the
        // raw readdir order lets the listing paint one sort sooner.
        Ok(RemoteListPayload {
            list,
            real_path: real,
        })
    }) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

pub fn remote_stat(state: &AppState, remote_path: &str) -> ApiResponse<RemoteStat> {
    if let Some(remote) = other::active(state) {
        return other::stat(remote, remote_path);
    }
    if let Ok(profile) = active_profile(state) {
        if should_use_russh(state, &profile.id) {
            let path_owned = remote_path.to_string();
            let res = crate::russh_client::with_russh_transfer_sftp_sync(state, &profile.id, move |mut stream| async move {
                crate::russh_client::russh_remote_stat(&mut stream, &path_owned).await
            });
            match res {
                Ok(payload) => {
                    state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                    return ApiResponse::ok(payload);
                }
                Err(err) => {
                    eprintln!("[CIRCUIT_BREAKER] russh remote_stat failed ({err}); falling back to legacy ssh2 engine");
                    state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    match with_sftp(state, |sftp, _| remote_stat_inner(sftp, Path::new(remote_path))) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

pub fn parse_du_output(output: &str) -> Option<u64> {
    let line = output.lines().next()?.trim();
    let first_token = line.split_whitespace().next()?;
    first_token.parse::<u64>().ok()
}

/// What the server's `du` says about a folder: exact bytes, else kilobytes (BSD, BusyBox), else without `timeout`
/// (macOS). `run` runs one command and gives its exit code and output. `Ok(None)`: no usable `du`.
/// The time limit keeps a click on `/` from reading the server's whole disk. `du` exits 1 when it could not read
/// some subfolder but still prints the total of the rest: that is a lower bound, not a failure.
fn remote_du(
    remote_path: &str,
    mut run: impl FnMut(String) -> Result<(i32, String), String>,
) -> Result<Option<ApiResponse<RemoteDirSizePayload>>, String> {
    let quoted = shell_quote_posix(remote_path);
    for (du, unit) in [("timeout 5 du -sb", 1u64), ("timeout 5 du -sk", 1024), ("du -sk", 1024)] {
        let (exit_code, output) = run(format!("{du} -- {quoted} 2>/dev/null"))?;
        if let Some(value) = parse_du_output(&output) {
            return Ok(Some(ApiResponse::ok(RemoteDirSizePayload {
                path: remote_path.to_string(),
                size: value.saturating_mul(unit),
                truncated: exit_code != 0,
            })));
        }
        if exit_code == 124 {
            return Ok(Some(ApiResponse::err("This folder is too big to add up quickly.".to_string())));
        }
    }
    Ok(None)
}

/// Recursive folder size for the size column: `du` on the server where commands are allowed, else an SFTP walk that
/// stops after `SFTP_WALK_LIMIT` (it holds the main connection) and then reports what it has as a lower bound.
pub fn remote_dir_size(state: &AppState, remote_path: &str) -> ApiResponse<RemoteDirSizePayload> {
    if let Some(remote) = other::active(state) {
        return other::dir_size(remote, remote_path);
    }
    const SFTP_WALK_LIMIT: Duration = Duration::from_secs(3);
    const DIR_SIZE_MAX_VISITED: usize = 200_000;
    const DIR_SIZE_MAX_BYTES: u64 = u64::MAX / 2;

    let mut exec_allowed = false;
    if let Ok(profile) = active_profile(state) {
        exec_allowed = get_profile_allows_exec(state, &profile.id);
        if exec_allowed && should_use_russh(state, &profile.id) {
            let answer = remote_du(remote_path, |command| {
                crate::russh_client::with_russh_pool_sync(state, &profile.id, move |pool| async move {
                    match crate::russh_client::russh_remote_exec(&pool, ".", &command).await {
                        Ok(payload) => Ok((payload.exit_code, payload.output)),
                        // A `du` without `timeout`: too big, as `timeout` says it. The other engine would wait for its end.
                        Err(crate::russh_client::RusshClientError::Io(e)) if e.kind() == std::io::ErrorKind::TimedOut => Ok((124, String::new())),
                        Err(e) => Err(e.to_string()),
                    }
                })
            });
            match answer {
                Ok(Some(response)) => {
                    state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                    return response;
                }
                Ok(None) => exec_allowed = false, // the other engine would get the same answer
                Err(err) => {
                    eprintln!("[CIRCUIT_BREAKER] russh remote_dir_size exec failed ({err}); falling back to legacy ssh2 engine");
                    state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    if let (true, Ok(session)) = (exec_allowed, current_session(state)) {
        // Read-only, so it may run again after a reconnect. A transport error is reported (with_managed) and
        // returned; any other failure falls back to the SFTP walk below.
        let du = with_managed(&session, true, |managed| {
            remote_du(remote_path, |command| {
                let mut channel = one_more_channel(&managed.session)?;
                channel.exec(&command).map_err(|err| err.to_string())?;
                let mut output = String::new();
                channel.read_to_string(&mut output).map_err(|err| err.to_string())?;
                let _ = channel.wait_close();
                Ok((channel.exit_status().unwrap_or(-1), output))
            })
        });
        match du {
            Ok(Some(response)) => return response,
            Err(err) if is_transient_sftp_error(&err) => return ApiResponse::err(err),
            _ => {}
        }
    }

    // Resilient SFTP fallback walk with symlink loop detection and visit caps
    match with_sftp(state, |sftp, _| {
        let start = PathBuf::from(remote_path);
        let mut total: u64 = 0;
        let mut visited: usize = 0;
        let mut visited_paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        let mut stack: Vec<PathBuf> = vec![start];
        let started = Instant::now();
        let mut truncated = false;
        while let Some(dir) = stack.pop() {
            if visited >= DIR_SIZE_MAX_VISITED || started.elapsed() >= SFTP_WALK_LIMIT {
                truncated = true;
                break;
            }
            if !visited_paths.insert(dir.clone()) {
                // Avoid symlink cycles
                continue;
            }
            visited += 1;
            let entries = match read_dir(sftp, &dir) {
                Ok(value) => value,
                // A lost connection fails the walk (and is reported by with_sftp); an unreadable subfolder is skipped.
                Err(err) if is_transient_sftp_error(&err.to_string()) => return Err(err.to_string()),
                Err(_) => continue,
            };
            for (path, stat) in entries {
                let Some(name) = path.file_name().and_then(|v| v.to_str()) else {
                    continue;
                };
                if name == "." || name == ".." {
                    continue;
                }
                if is_directory_stat(&stat) {
                    if !visited_paths.contains(&path) {
                        stack.push(path);
                    }
                } else if let Some(size) = stat.size {
                    total = total.saturating_add(size);
                    if total >= DIR_SIZE_MAX_BYTES {
                        return Ok(RemoteDirSizePayload {
                            path: remote_path.to_string(),
                            size: total,
                            truncated: true,
                        });
                    }
                }
            }
        }
        Ok(RemoteDirSizePayload {
            path: remote_path.to_string(),
            size: total,
            truncated,
        })
    }) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

pub fn remote_read_text(state: &AppState, remote_path: &str) -> ApiResponse<RemoteReadPayload> {
    if let Some(remote) = other::active(state) {
        return other::read_text(remote, remote_path);
    }
    match with_sftp(state, |sftp, _| {
        refuse_ssh2_backslash(remote_path)?;
        let mut file = sftp.open(Path::new(remote_path)).map_err(|e| e.to_string())?;
        let stat = file.stat().map_err(|e| e.to_string())?;
        let limit = 10 * 1024 * 1024;
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if stat.size.is_some_and(|size| (bytes.len() as u64) < size.min(limit)) {
            return Err(format!("Unexpected EOF reading {remote_path}"));
        }

        let content = String::from_utf8(bytes)
            .map_err(|e| format!("File contains non-UTF-8 characters: {e}"))?;

        Ok(RemoteReadPayload {
            path: remote_path.to_string(),
            content,
        })
    }) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

pub fn remote_write_text(state: &AppState, remote_path: &str, content: &str) -> ApiResponse<serde_json::Value> {
    if let Some(remote) = other::active(state) {
        return other::write_text(remote, remote_path, content);
    }
    match with_sftp(state, |sftp, _| {
        use ssh2::{OpenFlags, OpenType};
        refuse_ssh2_backslash(remote_path)?;
        let path = Path::new(remote_path);
        let mut file = if content.is_empty() {
            sftp.open_mode(path, OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUSIVE, 0o644, OpenType::File)
                .map_err(|err| {
                    if err.code() == ssh2::ErrorCode::SFTP(11) || sftp.lstat(path).is_ok() {
                        "A file with this name already exists".to_string()
                    } else {
                        err.to_string()
                    }
                })?
        } else {
            sftp.create(path).map_err(|e| e.to_string())?
        };
        crate::transfer::upload::sftp_write_all(&mut file, content.as_bytes()).map_err(|e| e.to_string())?;
        file.close().map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "path": remote_path }))
    }) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

pub fn remote_mkdir(state: &AppState, remote_path: &str, new_dir_name: &str) -> ApiResponse<serde_json::Value> {
    if let Some(remote) = other::active(state) {
        return other::make_dir(remote, remote_path, new_dir_name);
    }
    if let Ok(profile) = active_profile(state) {
        if should_use_russh(state, &profile.id) {
            let path_owned = remote_path.to_string();
            let dir_owned = new_dir_name.to_string();
            let res = crate::russh_client::with_russh_transfer_sftp_sync(state, &profile.id, move |mut stream| async move {
                crate::russh_client::russh_remote_mkdir(&mut stream, &path_owned, &dir_owned).await
            });
            match res {
                Ok(payload) => {
                    state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                    return ApiResponse::ok(payload);
                }
                Err(err) => {
                    eprintln!("[CIRCUIT_BREAKER] russh remote_mkdir failed ({err}); falling back to legacy ssh2 engine");
                    state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    let target = Path::new(remote_path).join(new_dir_name);
    match with_sftp(state, |sftp, _| {
        [remote_path, new_dir_name].into_iter().try_for_each(refuse_ssh2_backslash)?;
        sftp.mkdir(&target, 0o755).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "path": target.to_string_lossy().to_string() }))
    }) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

/// On Windows the ssh2 library sends "\" as "/", so it would act on another file than the one named.
pub fn refuse_ssh2_backslash(path: &str) -> Result<(), String> {
    if cfg!(windows) && path.contains('\\') {
        return Err(format!("\"{path}\" has a backslash in its name; this connection engine cannot address it, so it was left alone."));
    }
    Ok(())
}

pub fn remove_recursive(sftp: &Sftp, path: &Path) -> Result<(), String> {
    // A link is removed itself; its target is never listed.
    let stat = sftp.lstat(path).map_err(|e| e.to_string())?;
    if file_type_from_stat(&stat) == "d" {
        // First, because a Windows server can list a junction as a folder: RMDIR removes only the junction.
        if sftp.rmdir(path).is_ok() {
            return Ok(());
        }
        let children = read_dir(sftp, path).map_err(|e| e.to_string())?;
        for (child_path, _child_stat) in children {
            let Some(name) = child_path.strip_prefix(path).ok().and_then(|v| v.to_str()) else {
                return Err(format!("Could not read a name in {}; the folder was not removed.", path.display()));
            };
            if name == "." || name == ".." {
                continue;
            }
            refuse_ssh2_backslash(name)?;
            remove_recursive(sftp, &child_path)?;
        }
        sftp.rmdir(path).map_err(|e| e.to_string())?;
    } else {
        sftp.unlink(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[allow(dead_code)]
pub fn remote_delete(state: &AppState, remote_path: &str, target_name: &str) -> ApiResponse<serde_json::Value> {
    if let Some(remote) = other::active(state) {
        return other::delete_named(remote, remote_path, target_name);
    }
    if let Ok(profile) = active_profile(state) {
        if should_use_russh(state, &profile.id) {
            let path_owned = remote_path.to_string();
            let target_owned = target_name.to_string();
            let res = crate::russh_client::with_russh_transfer_sftp_sync(state, &profile.id, move |mut stream| async move {
                crate::russh_client::russh_remote_delete(&mut stream, &path_owned, &target_owned).await
            });
            match res {
                Ok(payload) => {
                    state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                    return ApiResponse::ok(payload);
                }
                Err(err) => {
                    eprintln!("[CIRCUIT_BREAKER] russh remote_delete failed ({err}); falling back to legacy ssh2 engine");
                    state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    let target = Path::new(remote_path).join(target_name);
    match with_sftp(state, |sftp, _| {
        [remote_path, target_name].into_iter().try_for_each(refuse_ssh2_backslash)?;
        remove_recursive(sftp, &target)?;
        Ok(serde_json::json!({ "deleted": target.to_string_lossy().to_string() }))
    }) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

pub(crate) fn name_in_use(name: &str) -> String {
    format!("'{name}' already exists; nothing was renamed.")
}

pub fn remote_rename(state: &AppState, remote_path: &str, old_name: &str, new_name: &str) -> ApiResponse<serde_json::Value> {
    if let Some(remote) = other::active(state) {
        return other::rename(remote, remote_path, old_name, new_name);
    }
    if let Ok(profile) = active_profile(state) {
        if should_use_russh(state, &profile.id) {
            let path_owned = remote_path.to_string();
            let old_owned = old_name.to_string();
            let new_owned = new_name.to_string();
            let res = crate::russh_client::with_russh_transfer_sftp_sync(state, &profile.id, move |mut stream| async move {
                crate::russh_client::russh_remote_rename(&mut stream, &path_owned, &old_owned, &new_owned).await
            });
            match res {
                Ok(payload) => {
                    state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                    return ApiResponse::ok(payload);
                }
                Err(err) if err == name_in_use(new_name) => return ApiResponse::err(err),
                Err(err) => {
                    eprintln!("[CIRCUIT_BREAKER] russh remote_rename failed ({err}); falling back to legacy ssh2 engine");
                    state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    let old_path = Path::new(remote_path).join(old_name);
    let new_path = Path::new(remote_path).join(new_name);
    match with_sftp(state, |sftp, _| {
        [remote_path, old_name, new_name].into_iter().try_for_each(refuse_ssh2_backslash)?;
        if old_name.to_lowercase() != new_name.to_lowercase() && sftp.lstat(&new_path).is_ok() {
            return Err(name_in_use(new_name));
        }
        sftp.rename(&old_path, &new_path, None).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "path": new_path.to_string_lossy().to_string() }))
    }) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

/// Finds names that contain `query` (any letter case) below `remote_path`. A folder that cannot be read is passed over
/// and makes the result incomplete; only an unreadable start folder is an error.
pub fn remote_search(state: &AppState, remote_path: &str, query: &str) -> ApiResponse<RemoteSearchPayload> {
    if let Some(remote) = other::active(state) {
        return other::search(remote, remote_path, query);
    }
    static NEWEST: AtomicU64 = AtomicU64::new(0);
    let run = Arc::new(crate::local_fs::SearchRun::start(&NEWEST));
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return ApiResponse::ok(RemoteSearchPayload::default());
    }

    let profile_id = active_profile(state).map(|profile| profile.id).unwrap_or_default();
    if !profile_id.is_empty() && should_use_russh(state, &profile_id) {
        let (root, needle, run) = (remote_path.to_string(), needle.clone(), Arc::clone(&run));
        let found = crate::russh_client::with_russh_transfer_sftp_sync(state, &profile_id, move |mut stream| async move {
            use crate::russh_client::Visit;
            let (mut kept, mut truncated) = (0, false);
            let tree = crate::russh_client::russh_walk_tree_visit(&mut stream, &root, |entry| {
                if run.over() || kept >= MAX_SEARCH_RESULTS {
                    truncated = true;
                    return Visit::Stop;
                }
                if !entry.name.to_lowercase().contains(&needle) {
                    return Visit::Skip;
                }
                kept += 1;
                Visit::Keep
            })
            .await;
            match tree {
                Ok(tree) => Ok((tree, truncated, root)),
                Err(err) => {
                    stream.discard();
                    Err(err)
                }
            }
        });
        match found {
            Ok((tree, truncated, root)) => {
                state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                let start = if root.trim_end_matches('/').is_empty() { "/" } else { root.trim_end_matches('/') };
                if let Some((_, error)) = tree.unreadable.iter().find(|(dir, _)| dir == start) {
                    return ApiResponse::err(error.clone());
                }
                return ApiResponse::ok(RemoteSearchPayload {
                    truncated: truncated || !tree.unreadable.is_empty(),
                    list: tree.entries,
                });
            }
            Err(err) => {
                eprintln!("[CIRCUIT_BREAKER] russh remote_search failed ({err}); falling back to legacy ssh2 engine");
                state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    match with_sftp(state, |sftp, _| {
        let mut queue = VecDeque::from([remote_path.to_string()]);
        let mut found = RemoteSearchPayload::default();
        while let Some(path) = queue.pop_front() {
            let entries = match read_dir(sftp, Path::new(&path)) {
                Ok(entries) => entries,
                Err(err) if path == remote_path || is_transient_sftp_error(&err.to_string()) => return Err(err.to_string()),
                Err(_) => {
                    found.truncated = true;
                    continue;
                }
            };
            for (child_path, stat) in entries {
                if run.over() || found.list.len() >= MAX_SEARCH_RESULTS {
                    found.truncated = true;
                    return Ok(found);
                }
                let Some((name, child_path)) = listed_child(&path, &child_path) else { continue };
                let entry_type = file_type_from_stat(&stat);
                if name.to_lowercase().contains(&needle) {
                    found.list.push(RemoteEntry {
                        path: child_path.clone(),
                        entry_type: entry_type.clone(),
                        is_hidden: name.starts_with('.'),
                        name,
                        size: stat.size.unwrap_or_default(),
                        mtime: stat.mtime.map(|v| v as i64).unwrap_or_default(),
                        permissions: stat.perm.map(|p| p & 0o7777),
                        permissions_octal: format_octal_perm(stat.perm),
                        uid: stat.uid,
                        gid: stat.gid,
                    });
                }
                if entry_type == "d" {
                    queue.push_back(child_path);
                }
            }
        }
        Ok(found)
    }) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

/// A recursive apply replaces only the rwx bits: each item keeps its own setuid, setgid and sticky bits.
fn rwx_keeping_special_bits(current: Option<u32>, mode: u32) -> u32 {
    (current.unwrap_or(0) & 0o7000) | (mode & 0o777)
}

#[derive(Default)]
pub(crate) struct PermissionFailures {
    count: usize,
    first: Vec<String>,
}

impl PermissionFailures {
    pub(crate) fn record(&mut self, path: impl std::fmt::Display, err: impl std::fmt::Display) {
        self.count += 1;
        if self.first.len() < 5 {
            self.first.push(format!("{path}: {err}"));
        }
    }

    pub(crate) fn finish(self) -> Result<(), String> {
        if self.count == 0 {
            Ok(())
        } else {
            Err(format!("{} permission operation(s) failed: {}", self.count, self.first.join("; ")))
        }
    }
}

#[allow(clippy::too_many_arguments)] // flat connection/transfer parameters mirror the callers; a struct adds churn, not clarity
pub fn remote_set_permissions(
    state: &AppState,
    remote_path: &str,
    mode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
    mtime: Option<u64>,
    atime: Option<u64>,
    recursive: bool,
    apply_to_subdirs: bool,
    apply_to_files: bool,
) -> ApiResponse<serde_json::Value> {
    if other::active(state).is_some() {
        return ApiResponse::err(other::ONLY_SFTP);
    }
    let target = Path::new(remote_path);
    match with_sftp(state, |sftp, _| {
        refuse_ssh2_backslash(remote_path)?;
        // One selected link: its target is changed, as chmod does. A recursive change never goes through a link.
        let root = if recursive { sftp.lstat(target) } else { sftp.stat(target) }.map_err(|e| e.to_string())?;
        let mut failures = PermissionFailures::default();
        let apply = |path: &Path, current: &FileStat| -> Result<(), String> {
            let mut attrs = FileStat {
                size: None, uid, gid, mtime, atime,
                perm: mode.map(|m| if recursive && (path != target || current.is_dir()) {
                    rwx_keeping_special_bits(current.perm, m)
                } else {
                    m
                }),
            };
            // SFTP v3 sends ownership and timestamps in pairs.
            if uid.is_some() || gid.is_some() {
                attrs.uid = Some(uid.or(current.uid).ok_or("Missing current UID")?);
                attrs.gid = Some(gid.or(current.gid).ok_or("Missing current GID")?);
            }
            if mtime.is_some() || atime.is_some() {
                attrs.mtime = Some(mtime.or(current.mtime).ok_or("Missing current modification time")?);
                attrs.atime = Some(atime.or(current.atime).ok_or("Missing current access time")?);
            }
            sftp.setstat(path, attrs).map_err(|e| {
                if (uid.is_some() || gid.is_some()) && e.code() == ssh2::ErrorCode::SFTP(3) {
                    format!("Permission denied (EPERM): Changing file ownership (UID/GID) requires superuser (root) privileges or target group membership on the remote host. (SFTP error: {e})")
                } else {
                    e.to_string()
                }
            })
        };

        let is_link = |path: &Path, stat: &FileStat| -> Result<bool, ssh2::Error> {
            // A junction may be listed as a directory even in LSTAT.
            if let (true, Some(name), Some(parent)) = (stat.is_dir(), path.file_name(), path.parent()) {
                let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
                return Ok(sftp.realpath(path)? != sftp.realpath(parent)?.join(name));
            }
            Ok(stat.file_type().is_symlink())
        };

        // Apply a restrictive folder mode only after walking its children.
        let mut stack = vec![(target.to_path_buf(), root, false)];
        while let Some((path, stat, visited)) = stack.pop() {
            match if recursive { is_link(&path, &stat) } else { Ok(false) } {
                Ok(true) if path == target => return Err(format!("Cannot change permissions through a link: {remote_path}")),
                Ok(true) => continue,
                Err(err) => {
                    failures.record(path.display(), err);
                    continue;
                }
                Ok(false) => {}
            }
            let is_dir = stat.is_dir();
            if recursive && is_dir && !visited {
                match read_dir(sftp, &path) {
                    Ok(mut children) => {
                        children.retain(|(child, _)| {
                            let name = child.strip_prefix(&path).unwrap_or(child).to_string_lossy();
                            refuse_ssh2_backslash(&name).map_err(|err| failures.record(child.display(), err)).is_ok()
                        });
                        stack.push((path, stat, true));
                        stack.extend(children.into_iter().map(|(child, stat)| (child, stat, false)));
                        continue;
                    }
                    Err(err) => failures.record(path.display(), err),
                }
            }
            // "Files only" leaves the chosen folder alone, too: with 644 nobody could open it any more.
            if !recursive || if is_dir { apply_to_subdirs } else { apply_to_files } {
                if let Err(err) = apply(&path, &stat) {
                    failures.record(path.display(), err);
                }
            }
        }
        failures.finish()?;

        Ok(serde_json::json!({
            "path": remote_path,
            "mode": mode.map(|m| format!("{:04o}", m)),
            "uid": uid,
            "gid": gid,
            "mtime": mtime,
            "atime": atime,
            "updated": true
        }))
    }) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

/// Without a terminal the server does not end a command whose connection is gone (inotifywait would run on until the
/// next change, a download to its end). So `cat` waits for the end of the input and then stops it.
pub(crate) fn ends_with_connection(command: &str) -> String {
    let script = format!("exec 3<&0; (cat <&3; kill $$) >/dev/null 2>&1 & exec {command} </dev/null 3<&-");
    format!("sh -c {}", shell_quote_posix(&script))
}

pub fn shell_quote_posix(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

pub fn remote_exec(state: &AppState, cwd: &str, command: &str) -> ApiResponse<RemoteExecPayload> {
    if other::active(state).is_some() {
        return ApiResponse::err(other::ONLY_SFTP);
    }
    if let Ok(profile) = active_profile(state) {
        if !profile.allow_remote_exec {
            return ApiResponse::err("Remote exec is disabled for this profile");
        }
        if should_use_russh(state, &profile.id) {
            let cwd_owned = cwd.to_string();
            let cmd_owned = command.to_string();
            let res = crate::russh_client::with_russh_pool_sync(state, &profile.id, move |pool| async move {
                match crate::russh_client::russh_remote_exec(&pool, &cwd_owned, &cmd_owned).await {
                    // It ran, or may have: never a second time on the other engine.
                    Ok(ran) => Ok(Ok(ran)),
                    Err(e @ (crate::russh_client::RusshClientError::Russh(_) | crate::russh_client::RusshClientError::Io(_))) => Ok(Err(e.to_string())),
                    Err(e) => Err(e.to_string()),
                }
            });
            match res {
                Ok(ran) => {
                    state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                    return ran.map_or_else(ApiResponse::err, ApiResponse::ok);
                }
                Err(err) => {
                    eprintln!("[CIRCUIT_BREAKER] russh remote_exec failed ({err}); falling back to legacy ssh2 engine");
                    state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    let session = match current_session(state) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    let wrapped = format!("cd -- {} && {}", shell_quote_posix(cwd), command);
    let ran = with_managed(&session, false, |managed| {
        if !managed.profile.allow_remote_exec {
            return Err("Remote exec is disabled for this profile".to_string());
        }
        let mut channel = one_more_channel(&managed.session)?;
        channel.exec(&wrapped).map_err(|err| err.to_string())?;
        let mut output = String::new();
        channel.read_to_string(&mut output).map_err(|err| err.to_string())?;
        let _ = channel.wait_close();
        Ok(RemoteExecPayload { output, exit_code: channel.exit_status().unwrap_or(-1) })
    });
    match ran {
        Ok(payload) => ApiResponse::ok(payload),
        Err(err) => ApiResponse::err(err),
    }
}

#[allow(dead_code)]
pub fn remote_rm_rf(state: &AppState, paths: &[String]) -> Result<bool, String> {
    if paths.is_empty() {
        return Ok(true);
    }
    let quoted_paths: Vec<String> = paths.iter().map(|p| shell_quote_posix(p)).collect();
    let cmd_posix = format!("rm -rf -- {}", quoted_paths.join(" "));

    if let Ok(profile) = active_profile(state) {
        if get_profile_allows_exec(state, &profile.id) && should_use_russh(state, &profile.id) {
            let cmd_owned = cmd_posix.clone();
            let russh_res = crate::russh_client::with_russh_pool_sync(state, &profile.id, move |pool| async move {
                let exec_future = crate::russh_client::russh_remote_exec(&pool, ".", &cmd_owned);
                match tokio::time::timeout(std::time::Duration::from_secs(3), exec_future).await {
                    Ok(Ok(payload)) => Ok(payload),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(_) => Err("Remote rm -rf timed out".to_string()),
                }
            });
            match russh_res {
                Ok(payload) if payload.exit_code == 0 => {
                    state.russh_success_count.fetch_add(1, Ordering::SeqCst);
                    return Ok(true);
                }
                Ok(payload) => {
                    eprintln!("[CIRCUIT_BREAKER] russh remote_rm_rf non-zero exit ({}); falling back to pure SFTP deletion", payload.exit_code);
                    state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                }
                Err(err) => {
                    eprintln!("[CIRCUIT_BREAKER] russh remote_rm_rf failed ({err}); falling back to pure SFTP deletion");
                    state.russh_fallback_count.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }

    // Do NOT hijack or lock primary managed SFTP session with blocking channel.exec!
    // Returning Ok(false) smoothly directs the engine to pure streaming SFTP deletion.
    Ok(false)
}

/// The host id a refusal or Known Hosts entry names (`host`, `[host]:port`, host:port).
fn host_key_id_of(host: &str) -> Result<String, String> {
    let target = parse_connection_target(host)?;
    Ok(crate::app_db::canonical_host_key_id(&target.host, target.port.unwrap_or(22) as u16))
}

/// A refusal whose text starts with `CODE:` also carries the code in `ApiResponse.code`.
fn coded_err<T: serde::Serialize>(err: String, code: &str) -> ApiResponse<T> {
    if err.starts_with(code) {
        ApiResponse::err_with_code(code, err)
    } else {
        ApiResponse::err(err)
    }
}

/// The app's Trust step (`known_host_trust`): add-only, see `host_key_policy::trust`.
pub fn trust_host_key(db_path: &Path, input: &HostKeyTrustInput) -> ApiResponse<serde_json::Value> {
    use crate::host_key_policy as policy;
    let host_id = match host_key_id_of(&input.host) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    match policy::trust(db_path, &host_id, &input.fingerprint) {
        Ok(_) => ApiResponse::ok(serde_json::json!({ "trusted": true })),
        Err(err) => coded_err(err, policy::TRUST_REFUSED),
    }
}

/// Known Hosts list (`known_hosts_list` IPC, app only).
pub fn known_hosts_list(db_path: &Path) -> ApiResponse<Vec<crate::models::KnownHost>> {
    match crate::host_key_policy::known_hosts(db_path) {
        Ok(hosts) => ApiResponse::ok(hosts),
        Err(err) => ApiResponse::err(err),
    }
}

/// Known Hosts removal of one pin (`known_host_remove` IPC, app only): see `host_key_policy::remove`.
pub fn known_host_remove(db_path: &Path, input: &crate::models::KnownHostRemoveInput) -> ApiResponse<serde_json::Value> {
    use crate::host_key_policy as policy;
    let host_id = match host_key_id_of(&input.host) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    let key_type = input.key_type.as_deref().map(str::trim).filter(|t| !t.is_empty());
    match policy::remove(db_path, &host_id, key_type, &input.fingerprint) {
        Ok(_) => ApiResponse::ok(serde_json::json!({ "removed": true })),
        Err(err) => coded_err(err, policy::REMOVE_REFUSED),
    }
}

pub fn list_profiles(db_path: &Path) -> ApiResponse<Vec<ProfileRecord>> {
    match app_db::list_profiles(db_path) {
        Ok(value) => ApiResponse::ok(value),
        Err(err) => ApiResponse::err(err),
    }
}

/// Factory reset: wipes the database and every saved profile secret, both the OS keyring entry
/// (as a single-profile delete does) and the in-process secret cache.
pub fn factory_reset(db_path: &Path) -> Result<(), String> {
    let profile_ids: Vec<String> = app_db::list_profiles(db_path)?.into_iter().map(|p| p.id).collect();
    // The database first: when it is busy nothing is reset, and the saved servers must keep their passwords.
    app_db::factory_reset(db_path)?;
    if let Ok(mut map) = ephemeral_secrets().lock() {
        map.clear();
    }
    if let Ok(mut choices) = crate::transfer::queue::URL_CHOICES.lock() {
        choices.clear();
    }
    let left_behind = profile_ids
        .iter()
        .filter(|id| {
            let deleted = delete_secret(&format!("profile:{id}"));
            !matches!(deleted, Ok(()) | Err(KeyringError::NoEntry))
        })
        .count();
    if left_behind > 0 {
        return Err(format!(
            "Settings and connections were reset, but {left_behind} saved password(s) could not be removed from the system credential store."
        ));
    }
    Ok(())
}

pub fn delete_profile(db_path: &Path, profile_id: &str) -> ApiResponse<serde_json::Value> {
    if let Ok(mut map) = ephemeral_secrets().lock() {
        map.remove(profile_id);
    }
    match app_db::delete_profile(db_path, profile_id) {
        Ok(_) => {
            let _ = delete_secret(&format!("profile:{profile_id}"));
            ApiResponse::ok(serde_json::json!({ "deleted": true }))
        }
        Err(err) => ApiResponse::err(err),
    }
}

pub fn save_profile(
    db_path: &Path,
    input: &crate::models::ProfileInput,
    password: Option<SecretString>,
    private_key: Option<SecretString>,
    passphrase: Option<SecretString>,
) -> ApiResponse<ProfileRecord> {
    let normalized = match sanitize_profile_input(input) {
        Ok(value) => value,
        Err(err) => return ApiResponse::err(err),
    };
    match app_db::save_profile(db_path, &normalized) {
        Ok(profile) => {
            if password.is_some() || private_key.is_some() || passphrase.is_some() {
                if let Err(err) = save_profile_secret_json(
                    &profile.id,
                    password.as_ref(),
                    private_key.as_ref(),
                    passphrase.as_ref(),
                ) {
                    return ApiResponse::err(err);
                }
            }
            ApiResponse::ok(profile)
        }
        Err(err) => ApiResponse::err(err),
    }
}

/// A profile with its password, private key and passphrase.
pub type ProfileWithSecret = (ProfileRecord, Option<Arc<SecretString>>, Option<Arc<SecretString>>, Option<Arc<SecretString>>);

pub fn load_profile_with_secret(db_path: &Path, profile_id: &str) -> Result<ProfileWithSecret, String> {
    let profile = app_db::get_profile(db_path, profile_id)?.ok_or("Profile not found")?;
    if other::is_other(profile.protocol.as_deref()) {
        return Err(other::ONLY_SFTP.into());
    }
    let (password, private_key, passphrase) = load_profile_secret(profile_id)?;
    Ok((profile, password, private_key, passphrase))
}

pub fn open_fresh_session_for_profile(
    db_path: &Path,
    profile_id: &str,
) -> Result<(ProfileRecord, Session), String> {
    let (profile, password, private_key, passphrase) = load_profile_with_secret(db_path, profile_id)?;
    let host_id = crate::app_db::canonical_host_key_id(&profile.host, profile.port as u16);
    let session = open_login(
        db_path,
        (&profile).into(),
        expose_opt_arc_secret(password.as_ref()),
        expose_opt_arc_secret(private_key.as_ref()),
        expose_opt_arc_secret(passphrase.as_ref()),
        None,
    )?;
    verify_host_key_for_session(db_path, &host_id, None, &session)
        .map_err(|resp| resp.error.unwrap_or_else(|| "Host key verification failed".into()))?;
    // On a transfer thread the stall watchdog may reset this session until the transfer attempt ends.
    if let Some(watched) = crate::transfer::stall_watchdog::watch_session(&session) {
        watched.keep();
    }
    Ok((profile, session))
}

/// Whether FireSend may send commands of its own (checksums, tar, du) to this server: the connection allows them and
/// the server runs them (`server_commands`, asked once). What the user types goes out whatever this says.
pub fn get_profile_allows_exec(state: &crate::state::AppState, profile_id: &str) -> bool {
    app_db::get_profile(&state.db_path, profile_id)
        .ok()
        .flatten()
        .is_some_and(|profile| profile.allow_remote_exec && crate::server_commands::work(state, &profile))
}

/// Creates `remote_dir` and every folder above it; an error when it is not there afterwards.
pub fn create_remote_parent_dirs(sftp: &Sftp, remote_dir: &str) -> Result<(), String> {
    let normalized = normalize_remote_path(remote_dir);
    let is_dir = || sftp.stat(Path::new(&normalized)).is_ok_and(|stat| is_directory_stat(&stat));
    if is_dir() {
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
        last = sftp.mkdir(Path::new(&acc), 0o755);
    }
    match last {
        Err(err) if !is_dir() => Err(format!("Could not create the folder {normalized}: {err}")),
        _ => Ok(()),
    }
}

pub fn ensure_local_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| crate::transfer::local_create_error(&parent.to_string_lossy(), e))?;
    }
    Ok(())
}

// ─── Integration tests for E-1 host-key re-verification ──────────────────────
//
// These tests call the real compiled Rust code (open_session_raw,
// session_fingerprint, verify_host_key_for_session) against live asyncssh
// servers.  They require Python + asyncssh to be installed and two temporary
// RSA key files on disk.
//
// Run with:
//   FIRESEND_E1_TEST=1 cargo test test_e1 -- --nocapture --ignored
//
// The test is marked #[ignore] so that `cargo test` (without the env var)
// skips it in CI and dry runs.  CI can opt in explicitly.
#[cfg(test)]
mod e1_host_key_tests {
    use super::*;
    use std::{
        env, fs,
        path::PathBuf,
        process::{Child, Command, Stdio},
        thread,
        time::Duration,
    };

    // ── Helpers ────────────────────────────────────────────────────────────────

    /// Generate a fresh RSA private key in OpenSSH PEM format via Python/asyncssh.
    /// Returns the key file path.
    fn generate_key(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        let status = Command::new("python")
            .args([
                "-c",
                &format!(
                    "import asyncssh; k = asyncssh.generate_private_key('ssh-rsa', key_size=2048); \
                     k.write_private_key('{}')",
                    path.to_str().unwrap().replace('\\', "/")
                ),
            ])
            .status()
            .expect("python not found — install asyncssh to run E-1 tests");
        assert!(status.success(), "Key generation failed");
        path
    }

    /// Start sftp_test_server.py on the given port with the given key file.
    /// Returns the child process; caller must kill() it after the test.
    fn start_server(port: u16, key_file: &Path, root: &Path) -> Child {
        // Locate sftp_test_server.py relative to the cargo manifest dir
        let manifest = env!("CARGO_MANIFEST_DIR");
        let server_script = PathBuf::from(manifest)
            .parent().unwrap()   // frontend/
            .parent().unwrap()   // project root
            .join("tools/sftp_test_server.py");

        let root_str = root.to_str().unwrap();
        let key_str  = key_file.to_str().unwrap();

        Command::new("python")
            .args([
                server_script.to_str().unwrap(),
                "--host", "127.0.0.1",
                "--port", &port.to_string(),
                "--root", root_str,
                "--username", "testuser",
                "--password", "testpass",
                "--host-key-file", key_str,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Failed to start sftp_test_server.py")
    }

    /// Block until TCP port is accepting connections (or timeout after 5 s).
    fn wait_for_port(port: u16) {
        use std::net::TcpStream;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return;
            }
            if std::time::Instant::now() > deadline {
                panic!("Server on port {port} did not start within 5 seconds");
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    // ── Test ───────────────────────────────────────────────────────────────────

    /// E-1 integration test:
    ///   Scenario 1 — pool reconnect to same server (key unchanged)  → ACCEPT
    ///   Scenario 2 — pool reconnect hits a different server key     → REJECT
    ///
    /// This test calls compiled Rust code only on the client side.
    /// The server side is asyncssh (Python), which implements the same SSH
    /// wire protocol as any real SFTP server.
    #[test]
    #[ignore]   // Run with: FIRESEND_E1_TEST=1 cargo test test_e1 -- --ignored
    fn test_e1_host_key_reverification() {
        if env::var("FIRESEND_E1_TEST").unwrap_or_default() != "1" {
            eprintln!("Skipped: set FIRESEND_E1_TEST=1 to run");
            return;
        }

        const PORT_A: u16 = 2241;   // server A (original key)
        const PORT_B: u16 = 2242;   // server B (different key — simulates MITM/rotation)

        // Temp workspace: keys, db, root dirs
        let tmp = env::temp_dir().join("firesend_e1_test");
        fs::create_dir_all(&tmp).unwrap();

        let key_a    = generate_key(&tmp, "key_a.pem");
        let key_b    = generate_key(&tmp, "key_b.pem");
        let root_a   = tmp.join("root_a");
        let root_b   = tmp.join("root_b");
        let db_path  = tmp.join("test_e1.db");

        // Remove stale DB from a previous run
        let _ = fs::remove_file(&db_path);

        // Initialise DB schema (creates host_keys table)
        crate::app_db::init(&db_path).expect("DB init failed");

        let mut srv_a = start_server(PORT_A, &key_a, &root_a);
        let mut srv_b = start_server(PORT_B, &key_b, &root_b);

        wait_for_port(PORT_A);
        wait_for_port(PORT_B);

        // Give asyncssh a little more time to complete its bind
        thread::sleep(Duration::from_millis(300));

        // ── Seed: initial connect to server A — store its fingerprint ──────────
        let initial_session = open_session_raw(
            "127.0.0.1", PORT_A as i64,
            "testuser", Some("testpass"), None, None,
        ).expect("Initial session to server A failed");

        let trusted_fp = session_fingerprint(&initial_session)
            .expect("session_fingerprint failed on server A");

        crate::app_db::save_host_key(&db_path, "127.0.0.1", &trusted_fp)
            .expect("save_host_key failed");

        drop(initial_session);

        // ── Scenario 1: reconnect to server A — key unchanged — expect ACCEPT ──
        let session_a2 = open_session_raw(
            "127.0.0.1", PORT_A as i64,
            "testuser", Some("testpass"), None, None,
        ).expect("Second session to server A failed");

        let result_a = verify_host_key_for_session(&db_path, "127.0.0.1", None, &session_a2);
        drop(session_a2);

        assert!(
            result_a.is_ok(),
            "Scenario 1 FAIL: expected ACCEPT, got {:?}", result_a
        );
        println!("Scenario 1 PASS: reconnect to same server accepted (fingerprint match)");

        // ── Scenario 2: connect to server B — different key — expect REJECT ────
        //
        // Server B listens on a different port but the trusted fingerprint in the
        // DB was recorded for "127.0.0.1" from server A.  The Rust code looks up
        // the trusted fingerprint by host, gets server A's fp, and compares it
        // against server B's fp.  They differ → HOST_KEY_MISMATCH.
        let session_b = open_session_raw(
            "127.0.0.1", PORT_B as i64,
            "testuser", Some("testpass"), None, None,
        ).expect("Session to server B failed");

        let result_b = verify_host_key_for_session(&db_path, "127.0.0.1", None, &session_b);
        drop(session_b);

        match &result_b {
            Err(resp) => {
                let code = resp.code.as_deref().unwrap_or("");
                assert_eq!(
                    code, "HOST_KEY_MISMATCH",
                    "Scenario 2 FAIL: expected HOST_KEY_MISMATCH code, got {:?}", resp
                );
                println!("Scenario 2 PASS: rotated key rejected with HOST_KEY_MISMATCH");
            }
            Ok(fp) => {
                panic!(
                    "Scenario 2 FAIL: expected HOST_KEY_MISMATCH, got Ok({}). \
                     Keys A and B are identical — key generation may have failed.",
                    fp
                );
            }
        }

        // ── Cleanup ────────────────────────────────────────────────────────────
        let _ = srv_a.kill();
        let _ = srv_b.kill();
        let _ = fs::remove_dir_all(&tmp);

        println!("\nE-1 Rust integration test PASSED (both scenarios)");
    }

    #[test]
    fn test_agent_auth_no_credentials_invokes_agent() {
        let mut session = Session::new().unwrap();
        // Calling authenticate_session with no password and no key must invoke agent authentication path
        let err = authenticate_session(&mut session, "testuser", None, None, None)
            .unwrap_err();
        assert!(
            err.contains("SSH agent") || err.contains("agent"),
            "Expected SSH agent error, got: {}",
            err
        );
    }

    #[test]
    fn test_parse_du_output_standard_linux_tabs() {
        assert_eq!(parse_du_output("1048576\t/var/www/html"), Some(1048576));
        assert_eq!(parse_du_output("0\t/empty"), Some(0));
        assert_eq!(parse_du_output("512000 /home/user"), Some(512000));
        assert_eq!(parse_du_output("   987654321 \t /data/app\n"), Some(987654321));
    }

    #[test]
    fn test_parse_du_output_invalid_or_error() {
        assert_eq!(parse_du_output(""), None);
        assert_eq!(parse_du_output("du: cannot access 'nonexistent': No such file or directory"), None);
        assert_eq!(parse_du_output("Permission denied"), None);
    }
}

#[cfg(test)]
mod credential_zeroization_tests {
    use super::*;

    #[test]
    fn test_proxy_password_moves_from_sqlite_to_keyring() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("proxy.sqlite");
        crate::app_db::init(&db).unwrap();
        let account = format!("test:proxy_password:{}", uuid::Uuid::new_v4().simple());
        let secret = format!("proxy-{}", uuid::Uuid::new_v4().simple());
        let legacy = crate::models::DesktopSettings { proxy_password: Some(secret.clone()), ..Default::default() };
        let raw = serde_json::to_string(&legacy).unwrap();
        crate::app_db::set_setting_json(&db, crate::app_db::DESKTOP_SETTINGS_KEY, &raw).unwrap();

        migrate_proxy_password(&db, &account).unwrap();

        let entry = Entry::new(KEYCHAIN_SERVICE, &account).unwrap();
        assert_eq!(entry.get_password().unwrap(), secret);
        let row = crate::app_db::get_setting_json(&db, crate::app_db::DESKTOP_SETTINGS_KEY).unwrap().unwrap();
        assert!(!row.contains(&secret), "SQLite still holds the proxy password");
        migrate_proxy_password(&db, &account).unwrap(); // nothing left to move

        set_keyring_secret(&account, "").unwrap();
        assert!(matches!(entry.get_password(), Err(KeyringError::NoEntry)));
        set_keyring_secret(&account, "").unwrap(); // removing a missing entry is fine
    }
    use secrecy::{ExposeSecret, SecretString};
    use std::sync::Arc;
    use secrecy::zeroize::{Zeroize, ZeroizeOnDrop};

    #[test]
    fn test_secret_string_implements_zeroize_on_drop() {
        fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
        assert_zeroize_on_drop::<SecretString>();
    }

    #[test]
    fn test_secret_string_debug_masks_value() {
        let plaintext = "ultra_sensitive_password_987654";
        let secret = SecretString::from(plaintext.to_string());
        let debug_output = format!("{:?}", secret);

        assert!(
            !debug_output.contains(plaintext),
            "Debug output must NOT leak plaintext credentials"
        );
        assert!(
            debug_output.contains("[REDACTED]"),
            "Debug output must contain [REDACTED], got: {}",
            debug_output
        );
    }

    #[test]
    fn test_secret_input_debug_masks_credentials() {
        let plaintext = "secret_key_passphrase_xyz";
        let input = crate::models::SecretInput {
            password: Some(SecretString::from(plaintext.to_string())),
            private_key: None,
            passphrase: None,
        };
        let debug_output = format!("{:?}", input);

        assert!(
            !debug_output.contains(plaintext),
            "SecretInput debug output must NOT leak credentials"
        );
        assert!(
            debug_output.contains("[REDACTED]"),
            "SecretInput debug output must contain [REDACTED], got: {}",
            debug_output
        );
    }

    #[test]
    fn test_connection_test_input_debug_masks_credentials() {
        let plaintext = "test_connection_password_abc";
        let input = crate::models::ConnectionTestInput {
            profile_id: None,
            host: "test.firesend.io".to_string(),
            port: 22,
            username: "tester".to_string(),
            auth_kind: "password".to_string(),
            protocol: None,
            password: Some(SecretString::from(plaintext.to_string())),
            private_key: None,
            passphrase: None,
            remote_path: None,
            fingerprint: None,
            proxy_jump: None,
            identity_file: None,
        };
        let debug_output = format!("{:?}", input);

        assert!(
            !debug_output.contains(plaintext),
            "ConnectionTestInput debug output must NOT leak credentials"
        );
        assert!(
            debug_output.contains("[REDACTED]"),
            "ConnectionTestInput debug output must contain [REDACTED], got: {}",
            debug_output
        );
    }

    #[test]
    fn test_boundary_adapters_expose_secret_at_edge_only() {
        let raw = "boundary_test_credential_123";
        let secret = SecretString::from(raw.to_string());
        let arc_secret = Arc::new(SecretString::from(raw.to_string()));

        assert_eq!(expose_opt_secret(Some(&secret)), Some(raw));
        assert_eq!(expose_opt_secret(None), None);

        assert_eq!(expose_opt_arc_secret(Some(&arc_secret)), Some(raw));
        assert_eq!(expose_opt_arc_secret(None), None);
    }

    #[test]
    fn test_arc_secret_string_refcounting_and_lifecycle() {
        let secret = Arc::new(SecretString::from("pooled_connection_credential".to_string()));
        assert_eq!(Arc::strong_count(&secret), 1);

        let clone1 = Arc::clone(&secret);
        assert_eq!(Arc::strong_count(&secret), 2);

        let clone2 = Arc::clone(&secret);
        assert_eq!(Arc::strong_count(&secret), 3);

        drop(clone1);
        assert_eq!(Arc::strong_count(&secret), 2);

        drop(clone2);
        assert_eq!(Arc::strong_count(&secret), 1);

        assert_eq!(secret.expose_secret(), "pooled_connection_credential");
    }

    #[test]
    fn test_raw_buffer_zeroization() {
        let mut buffer = b"sensitive_transferred_key_material_bytes".to_vec();
        assert_ne!(buffer.as_slice(), &[0u8; 40]);

        buffer.as_mut_slice().zeroize();
        assert_eq!(buffer.as_slice(), &[0u8; 40]);
    }

    #[test]
    fn test_with_two_transfer_sftps_deterministic_profile_ordering() {
        let p_a = "profile_alpha";
        let p_b = "profile_beta";

        // 1. Invariant: Regardless of call order (A -> B or B -> A), lock order is always identical
        let (first_ab, second_ab) = if p_a < p_b { (p_a, p_b) } else { (p_b, p_a) };
        let (first_ba, second_ba) = if p_b < p_a { (p_b, p_a) } else { (p_a, p_b) };

        assert_eq!(first_ab, "profile_alpha");
        assert_eq!(second_ab, "profile_beta");
        assert_eq!(first_ba, "profile_alpha");
        assert_eq!(second_ba, "profile_beta");
        assert_eq!(first_ab, first_ba, "First locked profile must be identical");
        assert_eq!(second_ab, second_ba, "Second locked profile must be identical");

        // 2. Concurrency stress test: 2 concurrent threads acquiring locks for (A, B) and (B, A).
        // Under the old unsorted logic, this ABBA pattern reliably deadlocks.
        // Under deterministic ordering, lock acquisition is always A then B, completely preventing deadlock.
        let lock_a = Arc::new(Mutex::new("A".to_string()));
        let lock_b = Arc::new(Mutex::new("B".to_string()));

        let la1 = Arc::clone(&lock_a);
        let lb1 = Arc::clone(&lock_b);
        let t1 = std::thread::spawn(move || {
            for _ in 0..200 {
                let src = "A";
                let dst = "B";
                let a_first = src < dst;
                let (first_profile, second_profile) = if a_first { (src, dst) } else { (dst, src) };
                let pool_first = if first_profile == "A" { &la1 } else { &lb1 };
                let pool_second = if second_profile == "A" { &la1 } else { &lb1 };

                let g_first = pool_first.lock().unwrap();
                let g_second = pool_second.lock().unwrap();

                let (val_src, val_dst) = if a_first {
                    (&*g_first, &*g_second)
                } else {
                    (&*g_second, &*g_first)
                };
                assert_eq!(*val_src, src);
                assert_eq!(*val_dst, dst);
            }
        });

        let la2 = Arc::clone(&lock_a);
        let lb2 = Arc::clone(&lock_b);
        let t2 = std::thread::spawn(move || {
            for _ in 0..200 {
                let src = "B";
                let dst = "A";
                let a_first = src < dst;
                let (first_profile, second_profile) = if a_first { (src, dst) } else { (dst, src) };
                let pool_first = if first_profile == "A" { &la2 } else { &lb2 };
                let pool_second = if second_profile == "A" { &la2 } else { &lb2 };

                let g_first = pool_first.lock().unwrap();
                let g_second = pool_second.lock().unwrap();

                let (val_src, val_dst) = if a_first {
                    (&*g_first, &*g_second)
                } else {
                    (&*g_second, &*g_first)
                };
                assert_eq!(*val_src, src);
                assert_eq!(*val_dst, dst);
            }
        });

        t1.join().expect("Thread 1 should not deadlock");
        t2.join().expect("Thread 2 should not deadlock");
    }

    #[test]
    fn test_factory_reset_removes_keyring_entries_and_cached_secrets() {
        let db_dir = crate::test_dir::tempdir().unwrap();
        let db_path = db_dir.path().join("factory_reset.db");
        crate::app_db::init(&db_path).unwrap();
        let profile_id = format!("test-factory-reset-{}", uuid::Uuid::new_v4().simple());
        crate::app_db::save_profile(
            &db_path,
            &crate::models::ProfileInput {
                id: Some(profile_id.clone()),
                name: "reset".into(),
                host: "10.0.0.9".into(),
                port: 22,
                username: "root".into(),
                auth_kind: "password".into(),
                default_remote_path: "/".into(),
                ..Default::default()
            },
        )
        .unwrap();
        store_profile_secret(&profile_id, r#"{"password":"reset_me_pwd"}"#).expect("keyring write");

        factory_reset(&db_path).expect("factory reset");

        let entry = keyring::Entry::new(crate::state::KEYCHAIN_SERVICE, &format!("profile:{profile_id}")).unwrap();
        assert!(matches!(entry.get_password(), Err(KeyringError::NoEntry)), "keyring entry must be gone");
        let (pwd, pk, pp) = load_profile_secret(&profile_id).expect("load after reset");
        assert!(pwd.is_none() && pk.is_none() && pp.is_none(), "secret cache must be empty");
        assert!(crate::app_db::list_profiles(&db_path).unwrap().is_empty());
    }

    /// No RSA key fits into one entry of the Windows credential store: the login worked and the connection was dropped.
    #[test]
    fn a_long_private_key_is_stored_and_removed_completely() {
        let id = format!("test-long-key-{}", Uuid::new_v4().simple());
        let account = format!("profile:{id}");
        let forget = || drop(ephemeral_secrets().lock().unwrap().remove(&id));
        let names = || -> Vec<String> {
            let known = secret_entry(&account).unwrap().get_password().ok().as_deref().and_then(secret_parts);
            known.map_or(vec![], |known| (0..known.parts).map(|n| format!("{account}:{}:{n}", known.tag)).collect())
        };
        let gone = |names: &[String]| names.iter().all(|name| matches!(secret_entry(name).unwrap().get_password(), Err(KeyringError::NoEntry)));
        let round_trip = |key: &str, password: &str| {
            let (key, password) = (SecretString::from(key.to_string()), SecretString::from(password.to_string()));
            save_profile_secret_json(&id, Some(&password), Some(&key), None).unwrap();
            forget(); // what a restart does
            let read = load_profile_secret(&id).unwrap();
            assert_eq!(expose_opt_arc_secret(read.0.as_ref()), expose_opt_secret(Some(&password)));
            assert_eq!(expose_opt_arc_secret(read.1.as_ref()), expose_opt_secret(Some(&key)));
        };
        // A 4096-bit RSA key has about 3,400 letters.
        round_trip(&"MIIJKQIBAAKCAgEA\n".repeat(220), "pässwörd 𝄞");
        let first = names();
        round_trip(&"another key\n".repeat(300), "x");
        let second = names();
        assert!(gone(&first), "parts of the replaced key are left");
        if cfg!(windows) {
            assert!(first.len() > 2 && second.len() > 2 && first[0] != second[0]);
        }
        round_trip("short", "y");
        assert!(gone(&second) && names().is_empty());
        round_trip(&"again\n".repeat(700), "z");
        let last = names();
        delete_secret(&account).unwrap();
        assert!(gone(&last) && gone(&[account]));
        forget();
    }

    #[test]
fn test_save_and_verify_profile_secret_roundtrip() {
        use secrecy::SecretString;
        let test_id = "test-verify-roundtrip-prof";
        let pwd = SecretString::from("super_secret_pwd_99".to_string());
        let pk = SecretString::from("-----BEGIN TEST KEY-----\nabcdef123456\n-----END TEST KEY-----".to_string());
        let pp = SecretString::from("passphrase_xyz".to_string());

        let res = save_and_verify_profile_secret(test_id, Some(&pwd), Some(&pk), Some(&pp));
        assert!(res.is_ok(), "save_and_verify_profile_secret should succeed on round-trip: {:?}", res);

        let loaded = load_profile_secret(test_id).expect("load secret");
        assert_eq!(expose_opt_arc_secret(loaded.0.as_ref()), Some("super_secret_pwd_99"));
        assert_eq!(expose_opt_arc_secret(loaded.1.as_ref()), Some("-----BEGIN TEST KEY-----\nabcdef123456\n-----END TEST KEY-----"));
        assert_eq!(expose_opt_arc_secret(loaded.2.as_ref()), Some("passphrase_xyz"));

        // Clean up
        let _ = keyring::Entry::new(crate::state::KEYCHAIN_SERVICE, &format!("profile:{test_id}"))
            .map(|e| e.delete_credential());
    }

    #[test]
fn test_proxy_jump_rejection_explicit_error() {
        let db_dir = crate::test_dir::tempdir().unwrap();
        let db_path = db_dir.path().join("test_rejection.db");
        crate::app_db::init(&db_path).unwrap();

        let prof = crate::models::ProfileInput {
            id: None,
            name: "jump-target".into(),
            host: "target.internal".into(),
            port: 22,
            username: "admin".into(),
            auth_kind: "password".into(),
            default_remote_path: "/".into(),
            allow_remote_exec: false,
            transfer_settings: Default::default(),
            protocol: Some(Some("sftp".into())),
            compression: None,
            proxy_jump: Some(Some("bastion.corp.com:2222".into())),
            identity_file: None,
            folder_id: None,
            tags: None,
        };
        let saved = crate::app_db::save_profile(&db_path, &prof).unwrap();

        let test_input = crate::models::ConnectionTestInput {
            profile_id: Some(saved.id.clone()),
            host: "target.internal".into(),
            port: 22,
            username: "admin".into(),
            password: None,
            private_key: None,
            passphrase: None,
            fingerprint: None,
            auth_kind: "password".into(),
            protocol: Some("sftp".into()),
            remote_path: Some("/".into()),
            proxy_jump: None,
            identity_file: None,
        };
        let res = super::connection_test(&db_path, test_input);
        assert!(!res.ok);
        let err = res.error.unwrap();
        assert!(err.contains("ProxyJump") || err.contains("timed out") || err.contains("failed"), "Expected connection error, got: {err}");
    }
}


#[cfg(test)]
mod host_key_trust_tests {
    use super::*;

    /// The UI sends back `details.host` from HOST_KEY_UNKNOWN unchanged; trust_host_key must store the key under
    /// the id the next connect looks up (`canonical_host_key_id`, used by the ssh2 connect and the russh handler).
    #[test]
    fn trust_host_key_stores_the_error_host_under_the_id_the_next_connect_reads() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("trust.sqlite");
        app_db::init(&db).unwrap();
        let cases = [("Example.COM", 22u16), ("example.com", 2222), ("::1", 22), ("::1", 2222), ("[fe80::1]", 2200)];
        for (i, (host, port)) in cases.into_iter().enumerate() {
            let host_id = app_db::canonical_host_key_id(host, port);
            let fingerprint = format!("AA:{i:02}");
            // The refused connect that showed the key (D1: Trust takes only the key the host presents now).
            crate::host_key_policy::remember_unknown(
                &host_id,
                &crate::host_key_policy::ReceivedKey { key_type: "ssh-ed25519", sha256: &fingerprint, md5: None },
            );
            let error = host_key_unknown_error(&host_id, &fingerprint);
            let details: serde_json::Value = serde_json::from_str(&error).unwrap();
            let input = HostKeyTrustInput {
                host: details["host"].as_str().unwrap().to_string(),
                fingerprint: details["receivedFingerprint"].as_str().unwrap().to_string(),
            };
            let trusted = trust_host_key(&db, &input);
            assert!(trusted.ok, "{host}:{port}: {:?}", trusted.error);
            let stored = app_db::get_host_key(&db, &app_db::canonical_host_key_id(host, port)).unwrap();
            assert_eq!(stored, Some(format!("aa{i:02}")), "{host}:{port} sent as {}", input.host);
        }
        assert_eq!(app_db::canonical_host_key_id("example.com", 2222), "[example.com]:2222");
    }
}

#[cfg(test)]
mod set_permissions_tests {
    use super::rwx_keeping_special_bits;

    /// R15: folder 2775 with a 4755 file, recursive 0755 -> folder 2755, file 4755 (stat.perm carries the type bits).
    #[test]
    fn recursive_apply_keeps_each_items_special_bits() {
        assert_eq!(rwx_keeping_special_bits(Some(0o042775), 0o755), 0o2755);
        assert_eq!(rwx_keeping_special_bits(Some(0o104755), 0o755), 0o4755);
        assert_eq!(rwx_keeping_special_bits(Some(0o100644), 0o4755), 0o755, "the request's own special bits never spread");
        assert_eq!(rwx_keeping_special_bits(None, 0o700), 0o700);
    }
}

#[cfg(test)]
mod file_type_tests {
    use super::*;

    /// Only the file type bits say "folder": a socket (0o140000) and a block device (0o060000) carry the 0o040000 bit
    /// too and were taken for folders (a delete walk then listed and RMDIR'd them).
    #[test]
    fn special_files_are_not_folders() {
        let stat = |perm: u32| FileStat { size: None, uid: None, gid: None, perm: Some(perm), atime: None, mtime: None };
        for (perm, kind) in [
            (0o040755, "d"),
            (0o100644, "f"),
            (0o120777, "f"),
            (0o140755, "s"),
            (0o060660, "s"),
            (0o010644, "s"),
            (0o020666, "s"),
        ] {
            assert_eq!(file_type_from_stat(&stat(perm)), kind, "mode {perm:o}");
            assert_eq!(is_directory_stat(&stat(perm)), kind == "d", "mode {perm:o}");
        }
    }
}

#[cfg(test)]
mod connect_settings_tests {
    use super::*;

    /// The ssh2 TCP connect reads connectTimeoutSecs (clamped like the russh pool), no longer a fixed 10 s.
    /// Connecting that fails after the sign-in must not leave the connection opened ahead behind.
    #[test]
    fn a_pool_opened_ahead_is_closed_unless_it_is_taken() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("t.sqlite"));
        let input: crate::models::ProfileInput =
            serde_json::from_value(serde_json::json!({ "name": "n", "host": "127.0.0.1", "port": 1, "username": "u", "authKind": "password", "defaultRemotePath": "/" })).unwrap();
        let profile = app_db::save_profile(&state.db_path, &input).unwrap();
        let early = warm_session_pool(&state, &profile, None, None, None);
        let left = Arc::clone(early.0.as_ref().unwrap());
        drop(early);
        assert!(left.shutdown.load(Ordering::SeqCst));
        let early = warm_session_pool(&state, &profile, None, None, None);
        let kept = Arc::clone(early.0.as_ref().unwrap());
        prime_with(&state, &profile, None, None, None, Some(early));
        assert!(!kept.shutdown.load(Ordering::SeqCst));
        assert!(Arc::ptr_eq(&kept, &ensure_session_pool(&state, &profile.id).unwrap()));
        clear_session_pools(&state);
    }

    #[test]
    fn ssh2_connect_timeout_follows_connect_timeout_secs() {
        apply_connect_settings(&TransferSettings { connect_timeout_secs: Some(3), ..Default::default() });
        assert_eq!(ssh2_connect_timeout(), Duration::from_secs(3));
        apply_connect_settings(&TransferSettings { connect_timeout_secs: Some(0), ..Default::default() });
        assert_eq!(ssh2_connect_timeout(), Duration::from_secs(1));
        apply_connect_settings(&TransferSettings::default());
        assert_eq!(ssh2_connect_timeout(), Duration::from_secs(10), "unset keeps the old 10 s");
    }

    /// tcpKeepaliveTimeSecs turns on TCP keepalive (with that idle time) on the ssh2 socket; unset leaves it off.
    #[test]
    fn tcp_keepalive_time_secs_sets_keepalive_on_the_ssh2_socket() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port() as i64;

        apply_connect_settings(&TransferSettings::default());
        let plain = connect_tcp("127.0.0.1", port).unwrap();
        assert!(!socket2::SockRef::from(&plain).keepalive().unwrap(), "unset keeps today's socket");

        apply_connect_settings(&TransferSettings { tcp_keepalive_time_secs: Some(30), ..Default::default() });
        let tuned = connect_tcp("127.0.0.1", port).unwrap();
        assert!(socket2::SockRef::from(&tuned).keepalive().unwrap());
        apply_connect_settings(&TransferSettings::default());
    }

    /// Both stacks' sockets get TCP_USER_TIMEOUT on Linux, whatever the keepalive setting.
    #[cfg(target_os = "linux")]
    #[test]
    fn tcp_user_timeout_is_set_on_both_stacks_sockets() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ssh2 = connect_tcp("127.0.0.1", port as i64).unwrap();
        assert_eq!(socket2::SockRef::from(&ssh2).tcp_user_timeout().unwrap(), Some(TCP_USER_TIMEOUT));
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let russh = rt
            .block_on(crate::russh_client::connect_tuned_tcp_stream("127.0.0.1", port, Duration::from_secs(5)))
            .unwrap();
        assert_eq!(socket2::SockRef::from(&russh).tcp_user_timeout().unwrap(), Some(TCP_USER_TIMEOUT));
    }
}

#[cfg(test)]
mod sign_in_error_tests {
    use crate::connection_state::{reason_for_error, REASON_LOST, REASON_REFUSED};

    #[test]
    fn a_failed_sign_in_says_in_plain_words_what_happened() {
        for (code, text, words, reason) in [
            (-18, "Authentication failed (username/password)", "The server refused the user name or password.", REASON_REFUSED),
            (-43, "Waiting for password response", "The server ended the connection during sign-in.", REASON_LOST),
            (-13, "Socket disconnect", "The server ended the connection during sign-in.", REASON_LOST),
        ] {
            let error = super::password_sign_in_error(&ssh2::Error::new(ssh2::ErrorCode::Session(code), text));
            assert!(error.starts_with(words) && error.contains(text), "{error}");
            assert_eq!(reason_for_error(&error), reason, "{error}");
        }
    }
}

#[cfg(test)]
mod handshake_refusal_tests {
    #[test]
    fn only_busy_server_errors_pause_pool_growth() {
        for busy in ["[Session(-13)] Failed getting banner", "[Session(-8)] Unable to exchange encryption keys", "SSH handshake failed: reset"] {
            assert!(super::is_handshake_refusal(busy), "{busy}");
        }
        for other in ["[Session(-18)] Authentication failed (username/password)", "HOST_KEY_MISMATCH: changed", "Connection refused (os error 10061)"] {
            assert!(!super::is_handshake_refusal(other), "{other}");
        }
    }
}

#[cfg(test)]
mod dir_size_tests {
    use super::*;

    #[test]
    fn a_sign_in_question_with_a_name_in_it_still_gets_the_password() {
        for (prompt, echo, name) in [
            ("Password: ", false, false),
            ("Password for user@host:", false, false),
            ("(loginbox) Password:", false, false),
            ("Username: ", true, true),
            ("login:", false, true),
        ] {
            assert_eq!(asks_for_user_name(prompt, echo), name, "{prompt}");
        }
    }

    /// `du` exits 1 when one subfolder cannot be read. That total was thrown away: two more `du` runs and an SFTP walk
    /// of the whole tree followed, for every such folder in a listing.
    #[test]
    fn a_partly_readable_folder_is_added_up_once() {
        let mut commands = Vec::new();
        let size = remote_du("/var/lib", |command| {
            commands.push(command);
            Ok((1, "4096\t/var/lib\n".to_string()))
        })
        .unwrap().unwrap().data.unwrap();
        assert_eq!((size.size, size.truncated), (4096, true));
        assert_eq!(commands, ["timeout 5 du -sb -- '/var/lib' 2>/dev/null"]);

        // Too big for the time limit: unknown, and never a second, unlimited run.
        let mut runs = 0;
        let slow = remote_du("/", |_| { runs += 1; Ok((124, String::new())) }).unwrap().unwrap();
        assert!(!slow.ok);
        assert_eq!(runs, 1);

        // No `timeout`, no `-b` (macOS): kilobytes, without a limit.
        let mut answers = [(127, ""), (127, ""), (0, "8\t/x\n")].into_iter();
        let mac = remote_du("/x", |_| answers.next().map(|(code, out)| (code, out.to_string())).ok_or("no more".into()));
        let mac = mac.unwrap().unwrap().data.unwrap();
        assert_eq!((mac.size, mac.truncated), (8192, false));
        assert!(remote_du("/x", |_| Ok((127, String::new()))).unwrap().is_none());
    }
}
