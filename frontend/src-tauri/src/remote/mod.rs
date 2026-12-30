//! Servers that are not SFTP: WebDAV, S3, FTP and FTPS. Nothing in here is used by an SFTP connection, and nothing in
//! here uses the SFTP code. Every call blocks: call it from a transfer's own thread or inside `spawn_blocking`.

pub mod app;
pub mod ftp;
pub mod s3;
pub mod sync;
pub mod tls;
pub mod webdav;
pub(crate) mod xml;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The largest answer that is not a file (a listing, an error text) we take into memory.
pub(crate) const MAX_ANSWER: usize = 64 << 20;
pub(crate) const BLOCK: usize = 256 << 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteError {
    NotFound,
    Exists,
    /// The server refused the sign-in: do not send the same one again.
    SignIn(String),
    /// The JSON of `HOST_KEY_UNKNOWN` or `HOST_KEY_MISMATCH`: the page asks whether to trust the server.
    Certificate(String),
    /// Trying again does not help.
    Refused(String),
    /// The line or the server had a problem: worth another try.
    Temporary(String),
    /// The server cannot go on in the middle of this file: start from the beginning.
    NoResume,
    /// The same, and it says so before it knows which file.
    NoParts,
    /// The caller's reader or writer ended the transfer (pause, cancel, a full disk).
    Stopped(String),
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("Not found on the server"),
            Self::Exists => f.write_str("This name is already in use on the server"),
            Self::NoResume | Self::NoParts => f.write_str("The server cannot continue this file in the middle"),
            Self::SignIn(why) => write!(f, "The server refused the sign-in: {why}"),
            Self::Certificate(why) | Self::Refused(why) | Self::Temporary(why) | Self::Stopped(why) => f.write_str(why),
        }
    }
}

pub type Result<T> = std::result::Result<T, RemoteError>;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entry {
    /// One path part, as the server names it. Hostile: check it before it becomes a local name.
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    /// Where the server says so. `is_dir` then tells what it leads to.
    pub is_link: bool,
    pub size: u64,
    /// The server did not say how big this file is; `size` is 0 then. `stat` never gives such an entry.
    pub no_size: bool,
    /// Seconds since 1970.
    pub modified: Option<i64>,
    /// Changes when the content changes, where the server gives one.
    pub tag: Option<String>,
}

/// What a kind of server can do; the page shows only that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Abilities {
    /// A file under its final name is always complete, so no temporary name is needed.
    pub whole_files_only: bool,
    /// An interrupted upload can go on where it stopped.
    pub resume_upload: bool,
    /// One big file is faster over several connections.
    pub split_download: bool,
    /// Renaming a folder copies every file in it.
    pub folder_rename_copies: bool,
}

/// Why a download has to start again.
pub const CHANGED: &str = "The file changed on the server while it was downloaded";

/// Where a read stops: `Err` ends the transfer and comes back as `RemoteError::Stopped`.
pub type Sink<'a> = &'a mut dyn FnMut(&[u8]) -> std::result::Result<(), String>;

pub trait RemoteStore: Send + Sync {
    fn abilities(&self) -> Abilities;
    /// The entries of a folder, without "." and "..". A folder that cannot be read is an error, never an empty list.
    fn list(&self, dir: &str) -> Result<Vec<Entry>>;
    /// `list` with times to the second, for a sync.
    fn list_exact(&self, dir: &str) -> Result<Vec<Entry>> {
        self.list(dir)
    }
    /// Everything below a folder, where the server gives that without a question per folder.
    fn list_tree(&self, _dir: &str) -> Option<Result<Vec<Entry>>> {
        None
    }
    /// An answer to `read` does not tell where in the file it begins.
    fn hides_the_start(&self) -> bool {
        false
    }
    fn stat(&self, path: &str) -> Result<Entry>;
    /// `stat` for many paths, in their order.
    fn stat_many(&self, paths: &[String]) -> Vec<Result<Entry>> {
        stat_side_by_side(self, paths, 16)
    }
    /// `stat_many` for names that nothing is replaced or deleted for: the answer may come from a listing.
    fn stat_new(&self, paths: &[String]) -> Vec<Result<Entry>> {
        self.stat_many(paths)
    }
    /// What a listing shows under this name: on S3 a file and a folder can share one, and the folder is shown.
    fn shown(&self, path: &str) -> Result<Entry> {
        self.stat(path)
    }
    /// Whether a file or folder has this name.
    fn in_use(&self, path: &str) -> Result<bool> {
        match self.shown(path) {
            Ok(_) => Ok(true),
            Err(RemoteError::NotFound) => Ok(false),
            Err(err) => Err(err),
        }
    }
    /// Bytes from `from` on, `len` of them or all that follow. Success means every one of them arrived. Gives the tag of
    /// the version they are from, where the answer names one.
    fn read(&self, path: &str, from: u64, len: Option<u64>, sink: Sink) -> Result<Option<String>>;
    /// All from `from` on, if it is of the version `tag`; else `Temporary(CHANGED)` before the first byte is handed on.
    fn read_rest(&self, path: &str, from: u64, _tag: &str, sink: Sink) -> Result<()> {
        self.read(path, from, None, sink).map(drop)
    }
    /// A whole file and what it is, without a question before it. Success means it is one version of it.
    fn read_whole(&self, _path: &str, _sink: Sink) -> Option<Result<Entry>> {
        None
    }
    /// Writes a whole file of exactly `size` bytes; the name may exist, then it is replaced. Gives the `tag` the file has
    /// now, where the server says it.
    fn write(&self, path: &str, size: u64, source: &mut dyn Read) -> Result<Option<String>>;
    /// `write` for a name that was free a moment ago: `Exists` when it no longer is, where the server can tell.
    fn write_new(&self, path: &str, size: u64, source: &mut dyn Read) -> Result<Option<String>> {
        self.write(path, size, source)
    }
    fn make_dir(&self, path: &str) -> Result<()>;
    fn delete_file(&self, path: &str) -> Result<()>;
    /// With everything in it.
    fn delete_dir(&self, path: &str) -> Result<()>;
    /// Only when nothing is in it.
    // shortcut: WebDAV has no such command, so a file that arrives between the two questions goes too.
    fn delete_empty_dir(&self, path: &str) -> Result<()> {
        if self.list(path)?.is_empty() { self.delete_dir(path) } else { Err(RemoteError::Refused("The folder is not empty".into())) }
    }
    /// `replace` false: a name in use is `Exists`, and nothing changes.
    fn rename(&self, from: &str, to: &str, replace: bool) -> Result<()>;
    /// After an upload: what has arrived as `place`, and whether `target` is in use if that costs no time.
    fn look_before_rename(&self, place: &str, _target: &str) -> Result<(Entry, Option<bool>)> {
        Ok((self.stat(place)?, None))
    }
    /// `rename` with what `look_before_rename` said about `to`.
    fn rename_seen(&self, from: &str, to: &str, replace: bool, _in_use: Option<bool>) -> Result<()> {
        self.rename(from, to, replace)
    }
}

fn stat_side_by_side<S: RemoteStore + ?Sized>(store: &S, paths: &[String], at_once: usize) -> Vec<Result<Entry>> {
    std::thread::scope(|scope| {
        let parts: Vec<_> = paths
            .chunks(paths.len().div_ceil(at_once).max(1))
            .map(|part| (part.len(), scope.spawn(move || part.iter().map(|path| store.stat(path)).collect::<Vec<_>>())))
            .collect();
        let failed = |n| vec![Err(RemoteError::Temporary("Looking at the files failed".into())); n];
        parts.into_iter().flat_map(|(n, part)| part.join().unwrap_or_else(|_| failed(n))).collect()
    })
}

/// One listing instead of a question per file where many are in one folder. `list` gets the folder and the paths in it that
/// are asked about.
fn stat_by_folder<S: RemoteStore + ?Sized>(store: &S, paths: &[String], list: impl Fn(&str, &HashSet<&str>) -> Result<Vec<Entry>>) -> Vec<Result<Entry>> {
    let clean: Vec<_> = paths.iter().map(|path| clean_path(path).unwrap_or_default()).collect();
    let mut folders = HashMap::<&str, HashSet<&str>>::new();
    for path in clean.iter().filter(|path| !path.is_empty()) {
        folders.entry(parent(path)).or_default().insert(path);
    }
    let mut found = HashMap::new();
    for (folder, files) in folders.into_iter().filter(|(_, files)| files.len() >= 32) {
        let mut unclear = HashSet::new();
        match list(folder, &files) {
            Ok(entries) => {
                let (without, with): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| e.no_size && !e.is_dir);
                unclear.extend(without.into_iter().map(|e| e.path));
                found.extend(with.into_iter().map(|e| (e.path.clone(), Ok(e))));
            }
            Err(RemoteError::NotFound) => {}
            // Each path tells what is wrong with it.
            Err(_) => continue,
        }
        for path in files.into_iter().filter(|path| !unclear.contains(*path)) {
            found.entry(path.to_owned()).or_insert(Err(RemoteError::NotFound));
        }
    }
    let rest: Vec<String> = paths.iter().zip(&clean).filter(|(_, clean)| !found.contains_key(*clean)).map(|(path, _)| path.clone()).collect();
    let mut rest = stat_side_by_side(store, &rest, 16).into_iter();
    clean.iter().map(|path| found.get(path).cloned().unwrap_or_else(|| rest.next().unwrap_or(Err(RemoteError::NotFound)))).collect()
}

/// The kinds of server this module serves, as `ProfileRecord::protocol` stores them. The rest is SFTP.
pub const PROTOCOLS: [&str; 7] = ["webdav", "webdav-http", "s3", "s3-http", "ftp", "ftps", "ftps-implicit"];

/// An open connection of a saved profile.
pub struct Remote {
    /// Address and user: what a connection made for one command shares with a saved one.
    pub server: String,
    pub store: Box<dyn RemoteStore>,
    /// Folders known to exist, so that a folder upload asks for each only once.
    known_dirs: Mutex<HashSet<String>>,
    /// Names nothing had a moment ago. An upload with a temporary name does not ask about them again: its rename finds out.
    free: Mutex<HashSet<String>>,
    /// The names an upload is just looking at and taking.
    placing: Mutex<HashSet<String>>,
    /// The server sends a file from its start only, whatever it says.
    pub whole_only: std::sync::atomic::AtomicBool,
    /// When the server last refused the sign-in.
    refused: Mutex<Option<Instant>>,
}

impl Remote {
    pub fn note_free(&self, path: String) {
        if let Ok(mut free) = self.free.lock() {
            if free.len() >= 100_000 {
                free.clear();
            }
            free.insert(path);
        }
    }

    /// Only once: the next attempt looks again.
    pub fn was_free(&self, path: &str) -> bool {
        self.free.lock().is_ok_and(|mut free| free.remove(path))
    }

    /// Creates `dir` and what is missing above it. True when it is new, so nothing is in it yet.
    pub fn ensure_dir(&self, dir: &str) -> Result<bool> {
        let dir = clean_path(dir)?;
        // Folders on S3 are only part of a file's name.
        if dir == "/" || self.store.abilities().folder_rename_copies || self.known_dirs.lock().is_ok_and(|known| known.contains(&dir)) {
            return Ok(false);
        }
        let new = match self.store.make_dir(&dir) {
            Ok(()) => true,
            Err(RemoteError::Exists) => false,
            // The folder above is missing, or it may not be changed: only then look further up.
            Err(RemoteError::Refused(_) | RemoteError::NotFound) if parent(&dir) != "/" => {
                self.ensure_dir(parent(&dir))?;
                match self.store.make_dir(&dir) {
                    Ok(()) => true,
                    Err(RemoteError::Exists) => false,
                    Err(err) => return Err(err),
                }
            }
            Err(err) => return Err(err),
        };
        if let Ok(mut known) = self.known_dirs.lock() {
            known.insert(dir);
        }
        Ok(new)
    }

    /// `ensure_dir` for folders whose parents are there: several at a time, or each waits for the answer before it.
    pub fn ensure_dirs(&self, dirs: &[String]) -> Vec<Result<bool>> {
        std::thread::scope(|scope| {
            let parts: Vec<_> = dirs
                .chunks(dirs.len().div_ceil(8).max(1))
                .map(|part| (part.len(), scope.spawn(move || part.iter().map(|dir| self.ensure_dir(dir)).collect::<Vec<_>>())))
                .collect();
            let failed = |n| vec![Err(RemoteError::Temporary("Making the folders failed".into())); n];
            parts.into_iter().flat_map(|(n, part)| part.join().unwrap_or_else(|_| failed(n))).collect()
        })
    }

    /// Many files would send a wrong password many times, and servers lock the account then.
    pub fn sign_in_refused(&self) {
        if let Ok(mut refused) = self.refused.lock() {
            *refused = Some(Instant::now());
        }
    }

    /// Waits until no other upload is taking the name `path`: on servers that replace without a word, the second would
    /// go over the first when both looked before. `wanted` ends the wait.
    pub fn alone_at(&self, path: &str, wanted: impl Fn() -> std::result::Result<(), String>) -> std::result::Result<Placing<'_>, String> {
        while !self.placing.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_owned()) {
            wanted()?;
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(Placing(self, path.to_owned()))
    }

    /// After a folder went away or an upload found none.
    pub fn forget_dirs(&self) {
        if let Ok(mut known) = self.known_dirs.lock() {
            known.clear();
        }
    }
}

pub struct Placing<'a>(&'a Remote, String);

impl Drop for Placing<'_> {
    fn drop(&mut self) {
        self.0.placing.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.1);
    }
}

/// Everything a connection depends on: another value means a new connection.
type Settings = (Option<String>, String, i64, String, i64);

fn settings_of(profile: &crate::models::ProfileRecord) -> Settings {
    (profile.protocol.clone(), profile.host.clone(), profile.port, profile.username.clone(), profile.updated_at)
}

type OpenRemotes = HashMap<String, (Settings, Arc<Remote>)>;
static OPEN: LazyLock<Mutex<OpenRemotes>> = LazyLock::new(Mutex::default);

/// The connection of a profile that is not SFTP; `None` for SFTP. While a profile is connected this is the server it is
/// connected to, whatever is saved for it meanwhile: the page still shows that server's files.
pub fn for_profile(state: &crate::state::AppState, profile_id: &str) -> std::result::Result<Option<Arc<Remote>>, String> {
    // The pool of an SFTP connection keeps its server in the same way, and costs no look into the database per file.
    if state.session_pools.lock().is_ok_and(|pools| pools.contains_key(profile_id)) {
        return Ok(None);
    }
    for_saved_profile(&state.db_path, profile_id)
}

fn usable(open: &Arc<Remote>) -> std::result::Result<Option<Arc<Remote>>, String> {
    if open.refused.lock().is_ok_and(|at| at.is_some_and(|at| at.elapsed() < Duration::from_secs(30))) {
        return Err("__PERMANENT__:The server refused the user name or password a moment ago".into());
    }
    Ok(Some(Arc::clone(open)))
}

pub(crate) fn for_saved_profile(db_path: &Path, profile_id: &str) -> std::result::Result<Option<Arc<Remote>>, String> {
    if let Some(open) = app::is_connected(profile_id).then(|| OPEN.lock().ok()?.get(profile_id).map(|(_, open)| Arc::clone(open))).flatten() {
        return usable(&open);
    }
    let Some(profile) = crate::app_db::get_profile(db_path, profile_id)? else { return Ok(None) };
    let Some(protocol) = profile.protocol.clone().filter(|p| PROTOCOLS.contains(&p.as_str())) else { return Ok(None) };
    let settings = settings_of(&profile);
    if let Some((_, open)) = OPEN.lock().map_err(|e| e.to_string())?.get(profile_id).filter(|(with, _)| *with == settings) {
        return usable(open);
    }
    let password = crate::ssh::load_profile_secret(profile_id)?.0;
    let password = password.map(|p| secrecy::SecretString::from(secrecy::ExposeSecret::expose_secret(p.as_ref()).to_owned())).unwrap_or_default();
    let secs = profile.transfer_settings.status_timeout_secs.unwrap_or(120).clamp(10, 900) as u64;
    let remote = Arc::new(open(db_path, &protocol, &profile.host, profile.port as u16, &profile.username, password, Duration::from_secs(secs)).map_err(|e| e.to_string())?);
    OPEN.lock().map_err(|e| e.to_string())?.insert(profile_id.to_owned(), (settings, Arc::clone(&remote)));
    Ok(Some(remote))
}

pub fn default_port(protocol: &str) -> Option<u16> {
    Some(match protocol {
        "webdav" | "s3" => 443,
        "webdav-http" | "s3-http" => 80,
        "ftp" | "ftps" => 21,
        "ftps-implicit" => 990,
        _ => return None,
    })
}

pub fn close(profile_id: &str) {
    if let Ok(mut open) = OPEN.lock() {
        open.remove(profile_id);
    }
}

pub fn open(db_path: &Path, protocol: &str, host: &str, port: u16, user: &str, password: secrecy::SecretString, stall: Duration) -> Result<Remote> {
    let bare = host.trim().trim_start_matches('[').trim_end_matches(']');
    let in_address = if bare.contains(':') { format!("[{bare}]") } else { bare.to_owned() };
    let tls = || tls::Tls::new(db_path, bare, port).map(Some);
    let ftp = |security, tls| ftp::Ftp::new(bare, port, user, password.clone(), security, tls, stall).map(|s| Box::new(s) as Box<dyn RemoteStore>);
    let store: Box<dyn RemoteStore> = match protocol {
        "webdav" => Box::new(webdav::WebDav::new(&format!("https://{in_address}:{port}"), user, password, tls()?, stall)?),
        "webdav-http" => Box::new(webdav::WebDav::new(&format!("http://{in_address}:{port}"), user, password, None, stall)?),
        "s3" => Box::new(s3::S3::new(&format!("https://{in_address}:{port}"), "", user, password, tls()?, stall)?),
        "s3-http" => Box::new(s3::S3::new(&format!("http://{in_address}:{port}"), "", user, password, None, stall)?),
        "ftp" => ftp(ftp::Security::None, None)?,
        "ftps" => ftp(ftp::Security::Explicit, tls()?)?,
        "ftps-implicit" => ftp(ftp::Security::Implicit, tls()?)?,
        _ => return Err(RemoteError::Refused(format!("Unknown kind of server: {protocol}"))),
    };
    Ok(Remote { server: format!("{host}:{port}/{user}"), store, known_dirs: Mutex::default(), free: Mutex::default(), placing: Mutex::default(), whole_only: Default::default(), refused: Mutex::default() })
}

/// "/a/b" from anything a listing or the user gives; "." and ".." never leave this function.
pub fn clean_path(path: &str) -> Result<String> {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(RemoteError::Refused(format!("\"..\" is not allowed in a server path: {path}"))),
            _ if part.contains(['\0', '\r', '\n']) => return Err(RemoteError::Refused("A server path has a line break in it".into())),
            _ => parts.push(part),
        }
    }
    Ok(format!("/{}", parts.join("/")))
}

pub fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

pub fn parent(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => dir,
        _ => "/",
    }
}

/// Never the root: a delete or rename of it is always a mistake.
pub(crate) fn not_root(path: &str) -> Result<String> {
    let path = clean_path(path)?;
    if path == "/" { Err(RemoteError::Refused("The top folder of the server cannot be changed".into())) } else { Ok(path) }
}

/// Everything except letters, digits and "-._~"; the "/" between the parts stays (RFC 3986, and what S3 signs).
pub(crate) fn encode(text: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(byte as char),
            b'/' if keep_slash => out.push('/'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub(crate) fn decode(text: &str) -> String {
    percent_encoding::percent_decode_str(text).decode_utf8_lossy().into_owned()
}

pub(crate) fn http_date(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc2822(text.trim()).ok().map(|t| t.timestamp())
}

/// The HTTP side that WebDAV and S3 share.
pub(crate) mod http {
    use super::*;
    use std::future::Future;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tauri::async_runtime::spawn;

    /// Also inside an async command: applying a sync asks the server from there.
    fn block_on<F: std::future::Future>(work: F) -> F::Output {
        let run = || tauri::async_runtime::block_on(work);
        if tokio::runtime::Handle::try_current().is_ok() { tokio::task::block_in_place(run) } else { run() }
    }

    /// A client and how long the line may stand still. reqwest's own read timeout also counts the time an upload
    /// takes, so it would end every long one; that is why the waiting is done here.
    #[derive(Clone)]
    pub struct Http {
        pub client: reqwest::Client,
        tls: Option<super::tls::Tls>,
        stall: Duration,
    }

    impl Http {
        /// No redirects: a sign-in must not travel to an address the user never typed.
        pub fn new(tls: Option<super::tls::Tls>, stall: Duration) -> Result<Self> {
            let mut client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(20))
                // As many small files as run at once on S3: one closed here is a new TLS handshake for the next.
                .pool_max_idle_per_host(192)
                .tcp_nodelay(true)
                .user_agent(concat!("FireSend/", env!("CARGO_PKG_VERSION")));
            if let Some(tls) = &tls {
                client = client.use_preconfigured_tls(tls.config.clone());
            }
            let client = client
                .build()
                .map_err(|err| RemoteError::Refused(format!("Could not set up HTTPS: {err}")))?;
            Ok(Self { client, tls, stall })
        }

        fn failed(&self, err: reqwest::Error) -> RemoteError {
            if let Some(refusal) = self.tls.as_ref().filter(|_| err.is_connect()).and_then(super::tls::Tls::refusal) {
                return refusal;
            }
            let mut why = err.to_string();
            let mut source = std::error::Error::source(&err);
            while let Some(inner) = source {
                why = inner.to_string();
                source = inner.source();
            }
            RemoteError::Temporary(format!("Connection problem: {why}"))
        }

        async fn within<T>(&self, step: impl Future<Output = reqwest::Result<T>>) -> Result<T> {
            match tokio::time::timeout(self.stall, step).await {
                Ok(done) => done.map_err(|err| self.failed(err)),
                Err(_) => Err(RemoteError::Temporary("The server did not answer in time".into())),
            }
        }

        pub fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
            block_on(self.within(request.send()))
        }

        /// The text of an answer, up to `MAX_ANSWER`.
        pub fn text(&self, mut response: reqwest::Response) -> Result<String> {
            block_on(async {
                let mut all = Vec::new();
                while let Some(part) = self.within(response.chunk()).await? {
                    if all.len() + part.len() > MAX_ANSWER {
                        return Err(RemoteError::Refused("The server's answer is too long".into()));
                    }
                    all.extend_from_slice(&part);
                }
                Ok(String::from_utf8_lossy(&all).into_owned())
            })
        }

        /// Checks that the answer to a read is what was asked for, then hands every byte on.
        /// `version`: the tag it has to have.
        pub fn receive(&self, mut response: reqwest::Response, from: u64, len: Option<u64>, version: Option<&str>, sink: Sink) -> Result<Option<String>> {
            let status = response.status().as_u16();
            if status == 200 && (from > 0 || len.is_some()) {
                return Err(RemoteError::NoResume);
            }
            if status == 206 {
                let range = response.headers().get("content-range").and_then(|v| v.to_str().ok()).unwrap_or("");
                let end = range.strip_prefix(&format!("bytes {from}-")).and_then(|r| r.split('/').next()?.parse::<u64>().ok());
                // As many bytes as the answer has, or it is not the place it says.
                if end.is_none_or(|end| response.content_length().is_some_and(|length| end.checked_sub(from).map(|n| n + 1) != Some(length))) {
                    return Err(RemoteError::NoResume);
                }
            }
            // Without a length a cut line looks like the end of the file.
            let Some(expected) = response.content_length() else {
                return Err(RemoteError::Refused("The server does not say how long the file is, so it cannot be checked".into()));
            };
            // More than was asked for would fill the memory of whoever asked for a small part.
            if len.is_some_and(|len| expected > len) {
                return Err(RemoteError::NoResume);
            }
            // The same version can have a weak tag at first and a strong one later.
            let tag = response.headers().get("etag").and_then(|v| v.to_str().ok()).map(|t| t.trim_start_matches("W/").to_owned());
            if version.is_some_and(|version| tag.as_deref() != Some(version.trim_start_matches("W/"))) {
                return Err(RemoteError::Temporary(super::CHANGED.into()));
            }
            let mut got = 0u64;
            while let Some(part) = block_on(self.within(response.chunk()))? {
                got += part.len() as u64;
                sink(&part).map_err(RemoteError::Stopped)?;
            }
            if got == expected { Ok(tag) } else { Err(RemoteError::Temporary(format!("The connection ended after {got} of {expected} bytes"))) }
        }

        /// Sends `size` bytes of `source` as the body. The reading (and the speed limit in it) stays on this thread.
        pub fn send_body(&self, request: reqwest::RequestBuilder, size: u64, source: &mut dyn Read) -> Result<reqwest::Response> {
            type Block = std::result::Result<bytes::Bytes, std::io::Error>;
            let (tx, mut rx) = tokio::sync::mpsc::channel::<Block>(4);
            // The line stands still when it could take a block and one was there; waiting for `source` is not that.
            let (start, moved) = (Instant::now(), Arc::new(AtomicU64::new(0)));
            let (stall, taken) = (self.stall, Arc::clone(&moved));
            let now = move || start.elapsed().as_millis() as u64;
            let body = reqwest::Body::wrap_stream(futures_util::stream::poll_fn(move |cx| {
                taken.store(now(), Ordering::Relaxed);
                rx.poll_recv(cx)
            }));
            let sending = request.header("content-length", size).body(body).send();
            let (http, watched) = (self.clone(), Arc::clone(&moved));
            let answer = spawn(async move {
                tokio::pin!(sending);
                loop {
                    tokio::select! {
                        done = &mut sending => return done.map_err(|err| http.failed(err)),
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {
                            if now().saturating_sub(watched.load(Ordering::Relaxed)) > stall.as_millis() as u64 {
                                return Err(RemoteError::Temporary("The server took no more data".into()));
                            }
                        }
                    }
                }
            });
            let mut left = size;
            let mut stopped = None;
            while left > 0 {
                let mut block = vec![0; left.min(BLOCK as u64) as usize];
                if let Err(err) = source.read_exact(&mut block) {
                    let why = if err.kind() == std::io::ErrorKind::UnexpectedEof { "The file became shorter while it was sent".into() } else { err.to_string() };
                    // An error in the body cuts the request, so the server never takes a short file for the whole one.
                    let _ = tx.blocking_send(Err(std::io::Error::other(why.clone())));
                    stopped = Some(why);
                    break;
                }
                left -= block.len() as u64;
                moved.store(now(), Ordering::Relaxed);
                if tx.blocking_send(Ok(block.into())).is_err() {
                    break; // the server answered or hung up before the end; its answer says why
                }
            }
            drop(tx);
            let answer = block_on(answer).map_err(|err| RemoteError::Temporary(err.to_string()))?;
            match stopped {
                Some(why) => Err(RemoteError::Stopped(why)),
                None => answer,
            }
        }
    }

}

/// A small web server: `answer` gets the head of a request and its body, and gives the status with more headers and the
/// body of the answer.
#[cfg(test)]
pub(crate) fn test_server(answer: impl Fn(&str, &[u8]) -> (String, Vec<u8>) + Send + Sync + 'static) -> u16 {
    use std::io::{BufRead, BufReader, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        for mut line in server.incoming().flatten() {
            let answer = Arc::clone(&answer);
            std::thread::spawn(move || {
                let mut lines = BufReader::new(line.try_clone().unwrap());
                let (mut head, mut length) = (String::new(), 0);
                loop {
                    let mut one = String::new();
                    if lines.read_line(&mut one).unwrap_or(0) == 0 { return }
                    if let Some(n) = one.to_ascii_lowercase().strip_prefix("content-length:") { length = n.trim().parse().unwrap() }
                    if one == "\r\n" { break }
                    head.push_str(&one);
                }
                let mut body = vec![0; length];
                lines.read_exact(&mut body).unwrap();
                let (status, body) = answer(&head, &body);
                let _ = write!(line, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                if !head.starts_with("HEAD") {
                    let _ = line.write_all(&body);
                }
            });
        }
    });
    port
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_never_climbs_and_never_carries_a_line_break() {
        assert_eq!(clean_path("a//b/./c/").unwrap(), "/a/b/c");
        assert_eq!(clean_path("").unwrap(), "/");
        for bad in ["/a/../b", "..", "/a\r\nDELE b", "/a\0b"] {
            assert!(matches!(clean_path(bad), Err(RemoteError::Refused(_))), "{bad:?}");
        }
        assert!(not_root("//./").is_err() && not_root("/a").is_ok());
        assert_eq!((parent("/a/b"), parent("/a"), parent("/")), ("/a", "/", "/"));
        assert_eq!((join("/", "x"), join("/a/", "x")), ("/x".into(), "/a/x".into()));
    }

    /// A server that has only the folders it was given, and counts the questions.
    #[derive(Default)]
    struct Dirs(Mutex<Vec<String>>, std::sync::atomic::AtomicUsize);
    impl RemoteStore for Arc<Dirs> {
        fn abilities(&self) -> Abilities {
            Abilities { whole_files_only: false, resume_upload: false, split_download: false, folder_rename_copies: false }
        }
        fn make_dir(&self, path: &str) -> Result<()> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut dirs = self.0.lock().unwrap();
            if dirs.iter().any(|d| d == path) {
                return Err(RemoteError::Exists);
            }
            if parent(path) != "/" && !dirs.iter().any(|d| d == parent(path)) {
                return Err(RemoteError::Refused("no folder above".into()));
            }
            dirs.push(path.to_owned());
            Ok(())
        }
        /// Each folder also holds a file and a link to itself.
        fn list(&self, dir: &str) -> Result<Vec<Entry>> {
            let entry = |path: String, is_dir, is_link| Entry { name: path.rsplit('/').next().unwrap().into(), path, is_dir, is_link, ..Entry::default() };
            let mut all: Vec<_> = self.0.lock().unwrap().iter().filter(|d| parent(d) == dir).map(|d| entry(d.clone(), true, false)).collect();
            all.extend([entry(join(dir, "file"), false, false), entry(join(dir, "again"), true, true)]);
            Ok(all)
        }
        fn stat(&self, _: &str) -> Result<Entry> { unreachable!() }
        fn read(&self, _: &str, _: u64, _: Option<u64>, _: Sink) -> Result<Option<String>> { unreachable!() }
        fn write(&self, _: &str, _: u64, _: &mut dyn Read) -> Result<Option<String>> { unreachable!() }
        fn delete_file(&self, _: &str) -> Result<()> { unreachable!() }
        fn delete_dir(&self, _: &str) -> Result<()> { unreachable!() }
        fn rename(&self, _: &str, _: &str, _: bool) -> Result<()> { unreachable!() }
    }

    #[test]
    fn folders_are_made_from_the_top_and_asked_for_once() {
        let server = Arc::new(Dirs::default());
        let remote = Remote { server: String::new(), store: Box::new(Arc::clone(&server)), known_dirs: Mutex::default(), free: Mutex::default(), placing: Mutex::default(), whole_only: Default::default(), refused: Mutex::default() };
        assert!(remote.ensure_dir("/a/b/c").unwrap(), "new");
        assert_eq!(*server.0.lock().unwrap(), ["/a", "/a/b", "/a/b/c"]);
        let asked = server.1.load(std::sync::atomic::Ordering::Relaxed);
        assert!(!remote.ensure_dir("/a/b/c").unwrap() && !remote.ensure_dir("/a/b").unwrap());
        assert_eq!(server.1.load(std::sync::atomic::Ordering::Relaxed), asked);
        let many: Vec<_> = (0..20).map(|n| format!("/a/{n}")).collect();
        assert!(remote.ensure_dirs(&many).iter().all(|made| *made == Ok(true)) && remote.ensure_dirs(&[]).is_empty());
        assert!(many.iter().all(|dir| server.0.lock().unwrap().contains(dir)));
    }

    #[test]
    fn a_walk_gives_each_folder_once_and_never_before_the_one_it_is_in() {
        let server = Arc::new(Dirs::default());
        let remote = Remote { server: String::new(), store: Box::new(Arc::clone(&server)), known_dirs: Mutex::default(), free: Mutex::default(), placing: Mutex::default(), whole_only: Default::default(), refused: Mutex::default() };
        for path in ["/a/b/c", "/a/d/e", "/f/g"] {
            remote.ensure_dir(path).unwrap();
        }
        let seen = Mutex::new(Vec::<String>::new());
        sync::walk_folders(&remote, "/", false, &|| false, &|dir, depth, listed| {
            let mut seen = seen.lock().unwrap();
            assert!(depth == 0 || seen.iter().any(|d| d == parent(dir)), "{dir} came before the folder it is in");
            assert!(listed.unwrap().iter().any(|e| e.is_link));
            seen.push(dir.to_owned());
            true
        });
        let mut seen = seen.into_inner().unwrap();
        seen.sort();
        assert_eq!(seen, ["/", "/a", "/a/b", "/a/b/c", "/a/d", "/a/d/e", "/f", "/f/g"]);
        let stopped = std::sync::atomic::AtomicUsize::new(0);
        sync::walk_folders(&remote, "/", false, &|| false, &|_, _, _| stopped.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 0);
        assert_eq!(stopped.into_inner(), 1);
    }

    /// Saved as FTP while the SFTP connection is still open: its transfers stay with the server they were made for.
    #[test]
    fn an_open_sftp_connection_stays_one() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("bound.sqlite"));
        let input = crate::models::ProfileInput { id: Some("bound".into()), name: "b".into(), host: "127.0.0.1".into(), port: 9, username: "u".into(), auth_kind: "password".into(), default_remote_path: "/".into(), protocol: Some(Some("ftp".into())), ..Default::default() };
        let profile = crate::app_db::save_profile(&state.db_path, &input).unwrap();
        crate::ssh::set_ephemeral_secret("bound", Some(Arc::new("x".to_owned().into())), None, None);
        assert!(for_profile(&state, "bound").unwrap().is_some());
        crate::ssh::prime_session_pool(&state, &profile, None, None, None);
        assert!(for_profile(&state, "bound").unwrap().is_none());
    }

    #[test]
    fn names_survive_the_address() {
        let name = "ä b+c%20#?&=;'(1).txt";
        assert_eq!(decode(&encode(name, false)), name);
        assert_eq!(encode("/a b/c+d", true), "/a%20b/c%2Bd");
        assert_eq!(http_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784111777));
    }
}
