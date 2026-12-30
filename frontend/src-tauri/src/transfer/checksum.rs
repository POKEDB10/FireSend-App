use std::fs;
use std::io::Read;
use std::time::{Duration, Instant};
use sha2::{Digest, Sha256};
use crate::state::AppState;
use crate::ssh::{self, shell_quote_posix};

pub(crate) fn integrity_verify_enabled(settings: &crate::models::TransferSettings) -> bool {
    settings.integrity_verify_sha256.unwrap_or(false)
}

pub(crate) fn hash_hex(hasher: Sha256) -> String {
    hex::encode(hasher.finalize())
}

pub(crate) fn hash_local_file_sha256(path: &str) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 128 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hash_hex(hasher))
}

pub(crate) fn compute_remote_sha256_via_exec(state: &AppState, profile_id: &str, remote_path: &str) -> Result<String, String> {
    remote_sha256_via_exec(state, profile_id, remote_path, None, None)
}

/// SHA-256 of the first `len` bytes of a remote file (`head -c`), for the upload resume check.
pub(crate) fn compute_remote_prefix_sha256_via_exec(
    state: &AppState,
    profile_id: &str,
    remote_path: &str,
    len: u64,
) -> Result<String, String> {
    remote_sha256_via_exec(state, profile_id, remote_path, Some(len), None)
}

/// SHA-256 of the first `len` bytes of a local file, read from the handle the upload already holds.
pub(crate) fn hash_local_prefix_sha256(file: &mut fs::File, len: u64) -> Result<String, String> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let copied = std::io::copy(&mut Read::by_ref(file).take(len), &mut hasher).map_err(|e| e.to_string())?;
    if copied != len {
        return Err(format!("local file is shorter than the resume offset ({copied} of {len} bytes)"));
    }
    Ok(hash_hex(hasher))
}

/// `wait`: the longest the exec (channel open, command, output) may go without an answer; None waits as long as it takes.
fn remote_sha256_via_exec(
    state: &AppState,
    profile_id: &str,
    remote_path: &str,
    prefix_len: Option<u64>,
    wait: Option<Duration>,
) -> Result<String, String> {
    if !crate::ssh::get_profile_allows_exec(state, profile_id) {
        return Err("Remote exec disabled for this profile".into());
    }
    let quoted_path = shell_quote_posix(remote_path);
    // Whole file: the tool reads the path. Prefix: `head -c` feeds the first bytes to the tool on stdin.
    let (feed, file_arg) = match prefix_len {
        None => (String::new(), format!(" -- {quoted_path}")),
        Some(len) => (format!("head -c {len} -- {quoted_path} | "), String::new()),
    };
    let command = format!(
        "if command -v sha256sum >/dev/null 2>&1; then {feed}sha256sum{file_arg} | awk '{{print $1}}'; \
         elif command -v shasum >/dev/null 2>&1; then {feed}shasum -a 256{file_arg} | awk '{{print $1}}'; \
         elif command -v openssl >/dev/null 2>&1; then {feed}openssl dgst -sha256{file_arg} | awk '{{print $NF}}'; \
         else echo 'No SHA-256 utility found (sha256sum/shasum/openssl).' >&2; exit 127; fi"
    );

    let (stdout, stderr) = hash_exec(state, profile_id, &command, wait)?;
    if let Some(digest) = single_digest(&stdout) {
        Ok(digest)
    } else if !stderr.trim().is_empty() {
        // awk ends the pipe with 0 even when the hash tool failed ("No such file", "Permission denied").
        Err(stderr.trim().to_string())
    } else {
        Err("Remote SHA-256 output was not a valid digest".into())
    }
}

/// The digest alone on its line; sha256sum puts a backslash before it when the file's name has one (or a line break).
fn single_digest(output: &str) -> Option<String> {
    let first = output.split_whitespace().next()?;
    let digest = first.strip_prefix('\\').unwrap_or(first).to_ascii_lowercase();
    (digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())).then_some(digest)
}

/// Compares every file of an unpacked folder on the server with the local one, in one command. Outcomes as
/// `verify_download_integrity`: a different digest is a permanent error, "could not check" is a warning.
pub(crate) fn verify_remote_tree(
    state: &AppState,
    profile_id: &str,
    local_root: &std::path::Path,
    remote_root: &str,
    wait: Duration,
) -> Result<Option<String>, String> {
    let command = format!(
        "cd -- {} || exit 1; if command -v sha256sum >/dev/null 2>&1; then find . -type f -exec sha256sum {{}} +; \
         elif command -v shasum >/dev/null 2>&1; then find . -type f -exec shasum -a 256 {{}} +; \
         else echo 'No SHA-256 utility found (sha256sum/shasum).' >&2; exit 127; fi",
        shell_quote_posix(remote_root)
    );
    let remote = match hash_exec(state, profile_id, &command, Some(wait)) {
        Ok((stdout, _)) => parse_digest_list(&stdout),
        Err(err) => return Ok(Some(unverified(&err))),
    };
    let mut unchecked = 0_u64;
    for entry in walkdir::WalkDir::new(local_root) {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry.path().strip_prefix(local_root).map_err(|e| e.to_string())?.to_string_lossy();
        let relative = crate::ssh::normalize_remote_path(&relative);
        let Some(remote_digest) = remote.get(&relative) else {
            unchecked += 1;
            continue;
        };
        let local_digest = hash_local_file_sha256(&entry.path().to_string_lossy())?;
        if *remote_digest != local_digest {
            return Err(format!(
                "__PERMANENT__:SHA-256 integrity mismatch after upload of {relative} (local={local_digest}, remote={remote_digest})."
            ));
        }
    }
    Ok((unchecked > 0).then(|| unverified(&format!("the server gave no checksum for {unchecked} files"))))
}

/// SHA-256 of many files (absolute paths) in one command. A file the server cannot read is absent from the answer.
pub(crate) fn remote_sha256_list(
    state: &AppState,
    profile_id: &str,
    paths: &[&str],
    wait: Option<Duration>,
) -> Result<std::collections::HashMap<String, String>, String> {
    Ok(parse_digest_list(&hash_exec(state, profile_id, &sha256_list_command(paths), wait)?.0))
}

/// Files up to this size share a command: a big one would hold up the answers for the others.
const SHARED_MAX_SIZE: u64 = 4 * 1024 * 1024;
const SHARED_MAX_FILES: usize = 64;
/// Bytes of paths in one command: some servers take no request over about 32 KiB.
const SHARED_MAX_PATHS: usize = 16 * 1024;
/// Commands at a time per connection profile; files that finish while all of them run go into the next one.
const SHARED_COMMANDS: usize = 2;
/// A command that hangs must not hold up all small files: after this each of them asks for itself.
const SHARED_WAIT: Duration = Duration::from_secs(120);

enum Shared {
    Digest(Result<String, String>),
    /// A command ended while this file still waited: its thread runs the next one.
    YourTurn,
}

#[derive(Default)]
struct SharedHashes {
    running: usize,
    waiting: std::collections::VecDeque<(String, flume::Sender<Shared>)>,
}

static SHARED_HASHES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, SharedHashes>>> =
    std::sync::LazyLock::new(Default::default);

/// SHA-256 of one small remote file. Files asked for at the same time share a command: a command per file was a
/// quarter of the time of 10,000 small downloads.
fn shared_remote_sha256(state: &AppState, profile_id: &str, remote_path: &str) -> Result<String, String> {
    if !crate::ssh::get_profile_allows_exec(state, profile_id) {
        return Err("Remote exec disabled for this profile".into());
    }
    // Two copies of the state (tests) may use the same profile id with another database.
    let key = format!("{}|{profile_id}", state.db_path.display());
    shared_answer(&key, remote_path, |paths| {
        remote_sha256_list(state, profile_id, paths, Some(SHARED_WAIT)).map_err(ask_alone)
    })
}

/// No answer to the shared command says nothing about one file, so it must not end that file's check.
fn ask_alone(err: String) -> String {
    err.replacen(HASH_NO_ANSWER, "The shared SHA-256 command took more than", 1)
}

type DigestList = std::collections::HashMap<String, String>;

fn shared_answer(key: &str, path: &str, hash: impl Fn(&[&str]) -> Result<DigestList, String>) -> Result<String, String> {
    let waits = {
        let mut all = SHARED_HASHES.lock().unwrap_or_else(|e| e.into_inner());
        let group = all.entry(key.to_string()).or_default();
        if group.running < SHARED_COMMANDS {
            group.running += 1;
            None
        } else {
            let (tx, rx) = flume::bounded(1);
            group.waiting.push_back((path.to_string(), tx));
            Some(rx)
        }
    };
    if let Some(rx) = waits {
        if let Shared::Digest(answer) = rx.recv().map_err(|e| e.to_string())? {
            return answer;
        }
    }

    // This thread runs the next command, for its own file and those that wait.
    let mut others = Vec::new();
    {
        let mut all = SHARED_HASHES.lock().unwrap_or_else(|e| e.into_inner());
        let waiting = &mut all.entry(key.to_string()).or_default().waiting;
        let mut bytes = path.len();
        while others.len() + 1 < SHARED_MAX_FILES && waiting.front().is_some_and(|(next, _)| bytes + next.len() <= SHARED_MAX_PATHS) {
            let Some(next) = waiting.pop_front() else { break };
            bytes += next.0.len();
            others.push(next);
        }
    }
    let paths: Vec<&str> = std::iter::once(path).chain(others.iter().map(|(path, _)| path.as_str())).collect();
    let list = hash(&paths);
    let digest_of = |path: &str| match &list {
        Ok(list) => list.get(path).cloned().ok_or_else(|| "not in the server's answer".to_string()),
        Err(err) => Err(err.clone()),
    };
    for (path, tx) in &others {
        let _ = tx.send(Shared::Digest(digest_of(path)));
    }
    let mut all = SHARED_HASHES.lock().unwrap_or_else(|e| e.into_inner());
    let group = all.entry(key.to_string()).or_default();
    if group.waiting.pop_front().is_none_or(|(_, tx)| tx.send(Shared::YourTurn).is_err()) {
        group.running -= 1;
        if group.running == 0 && group.waiting.is_empty() {
            all.remove(key);
        }
    }
    digest_of(path)
}

fn sha256_list_command(paths: &[&str]) -> String {
    let files = paths.iter().map(|path| shell_quote_posix(path)).collect::<Vec<_>>().join(" ");
    // `:` at the end: one unreadable file makes the tool fail after it printed the others.
    format!(
        "set -- {files}; if command -v sha256sum >/dev/null 2>&1; then sha256sum -- \"$@\"; \
         elif command -v shasum >/dev/null 2>&1; then shasum -a 256 -- \"$@\"; \
         elif command -v openssl >/dev/null 2>&1; then openssl dgst -sha256 -r \"$@\"; \
         else echo 'No SHA-256 utility found (sha256sum/shasum/openssl).' >&2; exit 127; fi; :"
    )
}

/// `<digest>  ./<path>` lines of sha256sum/shasum. A name with a backslash or a line break comes escaped, its line
/// starting with a backslash.
pub(crate) fn parse_digest_list(output: &str) -> std::collections::HashMap<String, String> {
    output
        .lines()
        .filter_map(|line| {
            let (escaped, line) = line.strip_prefix('\\').map_or((false, line), |rest| (true, rest));
            let (digest, name) = line.split_at_checked(64)?;
            let name = name.strip_prefix("  ").or_else(|| name.strip_prefix(" *"))?;
            let name = name.strip_prefix("./").unwrap_or(name);
            let name = if escaped { unescape_name(name) } else { name.to_string() };
            digest.bytes().all(|b| b.is_ascii_hexdigit()).then(|| (name, digest.to_ascii_lowercase()))
        })
        .collect()
}

fn unescape_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars();
    while let Some(ch) = chars.next() {
        match (ch, if ch == '\\' { chars.next() } else { None }) {
            ('\\', Some('n')) => out.push('\n'),
            ('\\', Some('r')) => out.push('\r'),
            ('\\', Some(other)) => out.push(other),
            _ => out.push(ch),
        }
    }
    out
}

/// stdout and stderr of a hash command that ended with 0.
fn hash_exec(state: &AppState, profile_id: &str, command: &str, wait: Option<Duration>) -> Result<(String, String), String> {
    let started = Instant::now();
    let answer = if crate::ssh::should_use_russh(state, profile_id) {
        exec_on_pool(state, profile_id, command, wait)?
    } else {
        None
    };
    let (stdout, stderr, exit_code) = match answer {
        Some(answer) => answer,
        None => exec_on_own_session(state, profile_id, command, wait).map_err(|err| match wait {
            Some(wait) if started.elapsed() >= wait => no_answer(wait, &err),
            _ => err,
        })?,
    };
    if exit_code == 0 {
        Ok((stdout, stderr))
    } else if stderr.trim().is_empty() {
        Err(format!("Remote SHA-256 command failed with exit code {exit_code}"))
    } else {
        Err(stderr.trim().to_string())
    }
}

/// stdout, stderr and exit code of a remote command.
type ExecAnswer = (String, String, i32);

fn no_answer(wait: Duration, err: &str) -> String {
    format!("{HASH_NO_ANSWER} {} s ({err})", wait.as_secs())
}

/// Runs `command` on the transfer pool's open connection: a login per file made 10,000 small files take minutes.
/// `None`: the pool has no channel for it, use a session of its own.
fn exec_on_pool(state: &AppState, profile_id: &str, command: &str, wait: Option<Duration>) -> Result<Option<ExecAnswer>, String> {
    use crate::russh_client::{russh_pool_exec, RusshClientError};
    let pool = ssh::ensure_session_pool(state, profile_id)?;
    let command = command.to_string();
    let (tx, rx) = flume::bounded(1);
    // A task of its own: the download engine calls this from inside its `block_on`, where another one panics.
    tauri::async_runtime::spawn(async move {
        let _ = tx.send(russh_pool_exec(&pool, command, wait).await);
    });
    match rx.recv().map_err(|e| e.to_string())? {
        Ok(out) => Ok(Some((out.stdout, out.stderr, out.exit_code))),
        Err(RusshClientError::ChannelOpenFailed(_) | RusshClientError::ConnectionFailed(_)) => Ok(None),
        Err(RusshClientError::Io(err)) if err.kind() == std::io::ErrorKind::TimedOut => {
            Err(no_answer(wait.unwrap_or_default(), "timed out"))
        }
        Err(err) => Err(err.to_string()),
    }
}

fn exec_on_own_session(state: &AppState, profile_id: &str, command: &str, wait: Option<Duration>) -> Result<ExecAnswer, String> {
    let (_, session) = ssh::open_fresh_session_for_profile(&state.db_path, profile_id)?;
    if let Some(wait) = wait {
        session.set_timeout(wait.as_millis().min(u128::from(u32::MAX)) as u32);
    }
    let mut channel = session.channel_session().map_err(|e| e.to_string())?;
    channel.exec(command).map_err(|e| e.to_string())?;
    let (mut stdout, mut stderr) = (String::new(), String::new());
    channel.read_to_string(&mut stdout).map_err(|e| e.to_string())?;
    channel.stderr().read_to_string(&mut stderr).map_err(|e| e.to_string())?;
    let _ = channel.wait_close();
    Ok((stdout, stderr, channel.exit_status().unwrap_or(-1)))
}

/// From this size on the server hashes a file while it is still being downloaded.
const EARLY_MIN_SIZE: u64 = 64 * 1024 * 1024;

/// The server's SHA-256 of a file that is being downloaded. Dropped before the answer, it ends the command.
pub(crate) struct EarlyDigest {
    answer: flume::Receiver<Option<String>>,
    _running: flume::Sender<()>,
}

/// Starts the server's part of the check together with a big download: afterwards it was a third of the time of 1 GiB
/// on a fast connection.
pub(crate) fn start_early_digest(
    state: &AppState,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    remote_path: &str,
    size: u64,
) -> Option<EarlyDigest> {
    if size < EARLY_MIN_SIZE || !integrity_verify_enabled(transfer_settings) || !ssh::get_profile_allows_exec(state, profile_id) {
        return None;
    }
    let pool = ssh::ensure_session_pool(state, profile_id).ok()?;
    let command = ssh::ends_with_connection(&format!("sha256sum -- {}", shell_quote_posix(remote_path)));
    let (tx, answer) = flume::bounded(1);
    let (running, dropped) = flume::bounded::<()>(0);
    tauri::async_runtime::spawn(async move {
        let stop = async move {
            let _ = dropped.recv_async().await;
        };
        let out = crate::russh_client::russh_pool_exec_until(&pool, command, stop).await;
        let _ = tx.send(out.ok().filter(|out| out.exit_code == 0).and_then(|out| single_digest(&out.stdout)));
    });
    Some(EarlyDigest { answer, _running: running })
}

/// Only an early answer that matches counts: the file may have changed since, or the server has another tool.
fn matches_early(early: Option<EarlyDigest>, local_digest: &str, wait: Duration) -> bool {
    early.is_some_and(|early| early.answer.recv_timeout(wait).ok().flatten().is_some_and(|digest| digest == local_digest))
}

pub(crate) fn local_file_matches(path: &str, expected_size: u64) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.len() == expected_size)
        .unwrap_or(false)
}

/// Verify SHA-256 integrity after a completed, size-checked download.
///
/// Ok(None): verified or not requested. Ok(Some(warning)): could not verify (no hash tool,
/// hash kept failing, or remote exec disabled); keep the file and surface
/// the warning. Err(__PERMANENT__): digests differ.
pub(crate) fn verify_download_integrity(
    state: &AppState,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    remote_path: &str,
    local_digest: &str,
    size: u64,
) -> Result<Option<String>, String> {
    verify_download_with(None, state, profile_id, transfer_settings, remote_path, local_digest, size)
}

/// `verify_download_integrity` with the answer that was asked for at the start of the download.
pub(crate) fn verify_download_with(
    early: Option<EarlyDigest>,
    state: &AppState,
    profile_id: &str,
    transfer_settings: &crate::models::TransferSettings,
    remote_path: &str,
    local_digest: &str,
    size: u64,
) -> Result<Option<String>, String> {
    let wait = super::upload::hash_wait(state, profile_id, size);
    if !integrity_verify_enabled(transfer_settings) || matches_early(early, local_digest, wait) {
        return Ok(None);
    }
    if size > SHARED_MAX_SIZE {
        return verify_remote_digest_within(state, profile_id, remote_path, local_digest, "download", wait);
    }
    // Another try asks for this file alone: its answer says what is wrong with it.
    let mut shared = true;
    classify_remote_digest(local_digest, "download", HASH_ATTEMPTS, || {
        if std::mem::take(&mut shared) {
            shared_remote_sha256(state, profile_id, remote_path)
        } else {
            remote_sha256_via_exec(state, profile_id, remote_path, None, Some(wait))
        }
    })
}

/// Compare `local_digest` with the remote file's SHA-256. Same outcomes as `verify_download_integrity`; `direction` only
/// labels the mismatch message. The exec gives up after `wait` without an answer; that ends as "SHA-256 unverified"
/// at once (no second attempt), like a missing hash tool.
pub(crate) fn verify_remote_digest_within(
    state: &AppState,
    profile_id: &str,
    remote_path: &str,
    local_digest: &str,
    direction: &str,
    wait: Duration,
) -> Result<Option<String>, String> {
    classify_remote_digest(local_digest, direction, HASH_ATTEMPTS, || {
        remote_sha256_via_exec(state, profile_id, remote_path, None, Some(wait))
    })
}

const HASH_ATTEMPTS: u32 = 3;
const HASH_NO_ANSWER: &str = "Remote SHA-256 got no answer within";

fn classify_remote_digest(
    local_digest: &str,
    direction: &str,
    attempts: u32,
    mut remote_digest: impl FnMut() -> Result<String, String>,
) -> Result<Option<String>, String> {
    let mut last_err = String::new();
    for attempt in 1..=attempts {
        match remote_digest() {
            Ok(remote) if remote == local_digest => return Ok(None),
            Ok(remote) => {
                return Err(format!(
                    "__PERMANENT__:SHA-256 integrity mismatch after {direction} \
                     (local={local_digest}, remote={remote})."
                ))
            }
            Err(err) if err.contains("Remote exec disabled") => return Ok(Some(unverified("this connection runs no commands"))),
            // Printed by our own remote command (exit 127): retrying cannot help.
            Err(err) if err.contains("No SHA-256 utility found") => return Ok(Some(unverified(&err))),
            // A server that did not answer for the whole bound: another attempt would only wait as long again.
            Err(err) if err.starts_with(HASH_NO_ANSWER) => return Ok(Some(unverified(&err))),
            Err(err) => {
                last_err = err;
                if attempt < attempts {
                    std::thread::sleep(std::time::Duration::from_millis(250 * u64::from(attempt)));
                }
            }
        }
    }
    Ok(Some(unverified(&last_err)))
}

fn unverified(reason: &str) -> String {
    format!("SHA-256 unverified (size matched): {reason}")
}

#[cfg(test)]
mod digest_outcome_tests {
    use super::classify_remote_digest;

    const SOON: std::time::Duration = std::time::Duration::from_millis(50);

    #[test]
    fn the_digest_of_a_file_with_a_backslash_in_its_name_is_read() {
        let digest = "ab".repeat(32);
        assert_eq!(super::single_digest(&format!("\\{digest}\n")), Some(digest.clone()));
        assert_eq!(super::single_digest(&format!("{digest}\n")), Some(digest));
        assert_eq!(super::single_digest("\\nonsense\n"), None);
    }

    /// The file may have changed on the server since: then the server is asked again before anything is called damaged.
    #[test]
    fn an_early_digest_counts_only_when_it_matches() {
        let early = |answer: Option<&str>| {
            let ((tx, answer_rx), (running, _)) = (flume::bounded(1), flume::bounded(0));
            tx.send(answer.map(str::to_string)).unwrap();
            Some(super::EarlyDigest { answer: answer_rx, _running: running })
        };
        assert!(super::matches_early(early(Some("aa")), "aa", SOON));
        assert!(!super::matches_early(early(Some("bb")), "aa", SOON));
        assert!(!super::matches_early(early(None), "aa", SOON));
        assert!(!super::matches_early(None, "aa", SOON));
        // A command that never ends must not keep the transfer.
        let ((_open, answer), (_running, _)) = (flume::bounded(1), flume::bounded(0));
        assert!(!super::matches_early(Some(super::EarlyDigest { answer, _running }), "aa", SOON));
    }

    #[test]
    fn a_shared_command_without_an_answer_lets_the_file_ask_for_itself() {
        let mut answers = vec![Ok("d".to_string()), Err(super::ask_alone(super::no_answer(super::SHARED_WAIT, "timed out")))];
        assert_eq!(super::classify_remote_digest("d", "download", 3, || answers.pop().unwrap()), Ok(None));
    }

    /// Round 66: every small file started a command of its own on the server.
    #[test]
    fn files_that_finish_together_share_a_command() {
        let (commands, start) = (std::sync::atomic::AtomicUsize::new(0), std::sync::Barrier::new(40));
        let hash = |paths: &[&str]| {
            commands.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(100));
            Ok(paths.iter().filter(|path| **path != "f7").map(|path| (path.to_string(), format!("digest of {path}"))).collect())
        };
        std::thread::scope(|scope| {
            for n in 0..40 {
                let (hash, start) = (&hash, &start);
                scope.spawn(move || {
                    start.wait();
                    let answer = super::shared_answer("test-shared", &format!("f{n}"), hash);
                    assert_eq!(answer.ok(), (n != 7).then(|| format!("digest of f{n}")), "f{n}");
                });
            }
        });
        let commands = commands.into_inner();
        assert!(commands <= 2 * super::SHARED_COMMANDS, "{commands} commands for 40 files");
        assert!(!super::SHARED_HASHES.lock().unwrap().contains_key("test-shared"), "nothing is left behind");
    }

    #[test]
    fn mismatch_is_permanent_failure() {
        let err = classify_remote_digest("aa", "upload", 3, || Ok("bb".into())).unwrap_err();
        assert!(err.starts_with("__PERMANENT__:") && err.contains("mismatch after upload"), "{err}");
    }

    #[test]
    fn missing_tool_warns_without_retry() {
        let mut calls = 0;
        let warning = classify_remote_digest("aa", "download", 3, || {
            calls += 1;
            Err("No SHA-256 utility found (sha256sum/shasum/openssl).".into())
        });
        assert_eq!(calls, 1);
        assert!(warning.unwrap().unwrap().contains("unverified"));
    }

    #[test]
    fn hash_error_retries_then_verifies_or_warns() {
        let mut calls = 0;
        let verified = classify_remote_digest("aa", "download", 3, || {
            calls += 1;
            if calls == 1 { Err("I/O error".into()) } else { Ok("aa".into()) }
        });
        assert_eq!((verified, calls), (Ok(None), 2));

        let mut calls = 0;
        let warned = classify_remote_digest("aa", "download", 3, || {
            calls += 1;
            Err("I/O error".into())
        });
        assert_eq!(calls, 3);
        assert!(warned.unwrap().unwrap().contains("I/O error"));
    }

    #[test]
    fn no_answer_within_the_bound_warns_without_retry() {
        let mut calls = 0;
        let warning = classify_remote_digest("aa", "upload", 3, || {
            calls += 1;
            Err(format!("{} 12 s (Timed out waiting on socket)", super::HASH_NO_ANSWER))
        });
        assert_eq!(calls, 1);
        let text = warning.unwrap().unwrap();
        assert!(text.starts_with("SHA-256 unverified (size matched): Remote SHA-256 got no answer within 12 s"), "{text}");
    }

    #[test]
    fn a_digest_list_is_read_with_its_escaped_names() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let list = super::parse_digest_list(&format!("{a}  ./sub/x y.bin\n\\{b}  ./odd\\\\na\\nme\nnoise\n{a} *./star\n"));
        assert_eq!(list.len(), 3, "{list:?}");
        assert_eq!(list["sub/x y.bin"], a);
        assert_eq!(list["odd\\na\nme"], b.to_lowercase());
        assert_eq!(list["star"], a);
    }

    #[cfg(unix)]
    #[test]
    fn one_command_hashes_many_files_with_odd_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let names = ["plain", "it's $HOME", "back\\slash", "line\nbreak", "-dash"].map(path);
        for name in &names {
            std::fs::write(name, name).unwrap();
        }
        let missing = path("missing");
        let mut paths: Vec<&str> = names.iter().map(String::as_str).collect();
        paths.insert(2, &missing);
        let out = std::process::Command::new("sh").arg("-c").arg(super::sha256_list_command(&paths)).output().unwrap();
        assert!(out.status.success(), "a missing file does not fail the others");
        let list = super::parse_digest_list(&String::from_utf8(out.stdout).unwrap());
        assert_eq!(list.len(), names.len(), "{list:?}");
        for name in &names {
            assert_eq!(list[name], super::hash_local_file_sha256(name).unwrap(), "{name}");
        }
    }

    #[test]
    fn exec_disabled_warns_without_retry() {
        let mut calls = 0;
        let warning = classify_remote_digest("aa", "download", 3, || {
            calls += 1;
            Err("Remote exec disabled for this profile".into())
        });
        assert_eq!((warning, calls), (Ok(Some("SHA-256 unverified (size matched): this connection runs no commands".into())), 1));
    }
}
