//! Stall watchdog for `statusTimeoutSecs` ("Data / Transfer Timeout").
//!
//! Every download/upload attempt registers here for its lifetime (`watch`). The progress the engines already report
//! (`emit_transfer`) keeps the time bytes last moved. Only the byte-moving phase is armed:
//! - from the start of an engine's I/O (`io_phase`: after its connection is checked out, so connect and auth, which
//!   have their own timeouts, are not counted) or from a progress event with bytes left;
//! - until all bytes are in (the size reached), a state other than "running", an error, or the end of the I/O phase.
//!
//! Queued, connecting, paused, hashing, finalizing and retry waits are therefore never counted. Exception: the single-file
//! upload engines (russh and ssh2 `sftp_single`) open a fresh phase after the last byte for their network steps (close,
//! fsync, rename, stat, setstat), so a server that stops answering there is reset and retried from the kept temp; their
//! remote SHA-256 exec is not watched but bounded (`upload.rs` `verify_upload_digest`).
//!
//! When an armed transfer moves no bytes for the setting, it is marked stalled and the connection it uses is reset:
//! - ssh2 sessions it holds (pooled or fresh, registered by the transfer thread) get their TCP socket shut down, so
//!   the blocked libssh2 call fails;
//! - a russh engine future raced with `race_russh` is dropped, which closes that transfer's own SFTP channel.
//!
//! The engine then fails with an ordinary (transient) error and `retry_or_fail` runs, which shows the stall text.

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once, Weak};
use std::time::{Duration, Instant};

use crate::models::TransferListItem;
use crate::state::AppState;

/// Default and range of `statusTimeoutSecs`, as `transfer_settings_set` clamps it.
pub(crate) const DEFAULT_TIMEOUT_SECS: i64 = 120;
pub(crate) const MIN_TIMEOUT_SECS: i64 = 10;
pub(crate) const MAX_TIMEOUT_SECS: i64 = 900;
const CHECK_INTERVAL: Duration = Duration::from_millis(500);
/// Added to the setting for the engines' own no-data give-up, so the watchdog (a few checks earlier) acts first.
const ENGINE_GIVE_UP_MARGIN: Duration = Duration::from_secs(2);

enum Breaker {
    Socket(socket2::Socket),
    Russh(Arc<tokio::sync::Notify>),
}

impl Breaker {
    fn fire(self) {
        match self {
            Breaker::Socket(socket) => {
                let _ = socket.shutdown(std::net::Shutdown::Both);
            }
            Breaker::Russh(notify) => notify.notify_one(),
        }
    }
}

/// What the watchdog knows about one transfer attempt.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Progress {
    armed: bool,
    /// Set by an I/O phase whose total is unknown (the engine reports its bytes so far as the size).
    size_unknown: bool,
    last_done: u64,
    last_moved: Instant,
    stalled_secs: Option<u64>,
    /// The engine waits on its data source, not on a connection the watchdog can reset (`source_wait`).
    source_wait: bool,
}

impl Progress {
    fn new(now: Instant) -> Self {
        Self { armed: false, size_unknown: false, last_done: 0, last_moved: now, stalled_secs: None, source_wait: false }
    }

    /// Bytes still to come: below the size, or bytes moving with no size (0) or an unknown one.
    fn bytes_left(&self, done: u64, size: u64) -> bool {
        self.size_unknown || done < size || (size == 0 && done > 0)
    }

    /// One emitted event. A progress with bytes left arms; a "running" state with bytes left keeps the clock as it
    /// is (the I/O phase goes on: open, first read); anything else disarms. Moved bytes refresh the clock and clear
    /// an earlier stall mark (the transfer recovered on its own).
    fn observe(&mut self, event: &str, status: &str, done: u64, size: u64, now: Instant) {
        let is_progress = event == "transfer:progress";
        let io_goes_on = is_progress || (event == "transfer:state" && status == "running");
        if !io_goes_on || !self.bytes_left(done, size) {
            self.armed = false;
            return;
        }
        if !is_progress {
            return;
        }
        if !self.armed || done != self.last_done {
            self.last_moved = now;
            self.stalled_secs = None;
        }
        self.armed = true;
        self.last_done = done;
    }

    /// An engine starts I/O on a connection it holds: the clock runs from now.
    fn start_phase(&mut self, size_known: bool, now: Instant) {
        self.armed = true;
        self.size_unknown = !size_known;
        self.last_moved = now;
    }

    fn end_phase(&mut self) {
        self.armed = false;
        self.size_unknown = false;
    }

    fn should_trip(&self, has_breaker: bool, held: bool, now: Instant, timeout: Duration) -> bool {
        self.armed
            && self.stalled_secs.is_none()
            && has_breaker
            && !held
            && !self.source_wait
            && now.saturating_duration_since(self.last_moved) >= timeout
    }
}

struct Watch {
    token: u64,
    state: Weak<AppState>,
    profile_id: String,
    progress: Progress,
    breakers: Vec<(u64, Breaker)>,
}

static WATCHES: LazyLock<Mutex<HashMap<String, Watch>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
static START: Once = Once::new();

thread_local! {
    static BOUND: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Per-profile timeouts below the 10 s minimum, for the live tests only.
#[cfg(test)]
pub(crate) static TEST_TIMEOUTS: LazyLock<Mutex<HashMap<String, Duration>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn next_token() -> u64 {
    NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
}

fn watches() -> std::sync::MutexGuard<'static, HashMap<String, Watch>> {
    WATCHES.lock().unwrap_or_else(|e| e.into_inner())
}

/// `statusTimeoutSecs` for a profile, read fresh (profile value, else the app default), clamped like the setter.
pub(crate) fn clamp_timeout_secs(value: Option<i64>) -> u64 {
    value.unwrap_or(DEFAULT_TIMEOUT_SECS).clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS) as u64
}

fn test_timeout(_profile_id: &str) -> Option<Duration> {
    #[cfg(test)]
    if let Some(timeout) = TEST_TIMEOUTS.lock().unwrap_or_else(|e| e.into_inner()).get(_profile_id) {
        return Some(*timeout);
    }
    None
}

pub(crate) fn timeout_for(state: &AppState, profile_id: &str) -> Duration {
    test_timeout(profile_id).unwrap_or_else(|| {
        let settings = super::transfer_settings_for_profile(state, profile_id);
        Duration::from_secs(clamp_timeout_secs(settings.status_timeout_secs))
    })
}

/// The no-data give-up of the russh download, russh upload and ssh2 pipelined download engines: the setting, read
/// fresh when the attempt's engine starts, plus a margin. The watchdog acts first (its reset keeps the temp and retries
/// with the stall text); this catches what it cannot reset, e.g. a Windows socket whose peer never answers.
/// shortcut: a setting changed during an attempt reaches this give-up at the next attempt (the watchdog applies it
/// within a check); read it per wait if that ever matters.
pub(crate) fn engine_give_up(state: &AppState, profile_id: &str) -> Duration {
    timeout_for(state, profile_id) + ENGINE_GIVE_UP_MARGIN
}

/// The stalled transfer's error. `will_retry` is false when `retry_or_fail` gives up.
pub(crate) fn stall_error(secs: u64, will_retry: bool) -> String {
    if will_retry {
        format!("No data for {secs} s; the connection was reset and the transfer will retry")
    } else {
        format!("No data for {secs} s; the connection was reset")
    }
}

/// Registration of one transfer attempt; binds the current thread to it. Dropped when the attempt's thread ends.
pub(crate) struct TransferWatch {
    id: String,
    token: u64,
}

pub(crate) fn watch(state: &Arc<AppState>, transfer_id: &str, profile_id: &str) -> TransferWatch {
    START.call_once(|| {
        let _ = std::thread::Builder::new().name("stall-watchdog".into()).spawn(|| loop {
            std::thread::sleep(CHECK_INTERVAL);
            tick(Instant::now());
        });
    });
    let token = next_token();
    watches().insert(
        transfer_id.to_string(),
        Watch {
            token,
            state: Arc::downgrade(state),
            profile_id: profile_id.to_string(),
            progress: Progress::new(Instant::now()),
            breakers: Vec::new(),
        },
    );
    BOUND.with(|b| *b.borrow_mut() = Some(transfer_id.to_string()));
    TransferWatch { id: transfer_id.to_string(), token }
}

impl Drop for TransferWatch {
    fn drop(&mut self) {
        let mut map = watches();
        if map.get(&self.id).is_some_and(|w| w.token == self.token) {
            map.remove(&self.id);
        }
        drop(map);
        BOUND.with(|b| *b.borrow_mut() = None);
    }
}

/// Binds a worker thread of a transfer (range-parallel workers), so the sessions it opens are registered too.
pub(crate) struct ThreadBinding;

pub(crate) fn bind_thread(transfer_id: &str) -> ThreadBinding {
    BOUND.with(|b| *b.borrow_mut() = Some(transfer_id.to_string()));
    ThreadBinding
}

impl Drop for ThreadBinding {
    fn drop(&mut self) {
        BOUND.with(|b| *b.borrow_mut() = None);
    }
}

/// Called by `emit_transfer` for every event.
pub(crate) fn observe(event: &str, item: &TransferListItem) {
    let mut map = watches();
    if let Some(w) = map.get_mut(&item.id) {
        w.progress.observe(event, &item.status, item.done, item.size, Instant::now());
    }
}

/// An engine's I/O phase (open, stat, reads or writes) on a connection it already holds; disarms when dropped.
pub(crate) struct IoPhase {
    id: String,
    token: u64,
}

/// Starts an I/O phase: a stall from now on counts, before the first byte too. `size_known: false` for an engine
/// that reports its bytes so far as the size (no total known), so that does not read as "all bytes in"; such a phase
/// must be dropped before its hashing or finalizing.
pub(crate) fn io_phase(transfer_id: &str, size_known: bool) -> IoPhase {
    let mut map = watches();
    let token = map.get_mut(transfer_id).map_or(0, |w| {
        w.progress.start_phase(size_known, Instant::now());
        w.token
    });
    IoPhase { id: transfer_id.to_string(), token }
}

impl Drop for IoPhase {
    fn drop(&mut self) {
        if let Some(w) = watches().get_mut(&self.id).filter(|w| w.token == self.token) {
            w.progress.end_phase();
        }
    }
}

/// The engine waits on its data source (the HTTP source of a remote URL upload), which has its own limits: the clock
/// is held meanwhile, so a dead source ends with its own reason rather than as a reset connection, and it restarts when
/// the wait ends.
pub(crate) struct SourceWait {
    id: String,
    token: u64,
}

pub(crate) fn source_wait(transfer_id: &str) -> SourceWait {
    let mut map = watches();
    let token = map.get_mut(transfer_id).map_or(0, |w| {
        w.progress.source_wait = true;
        w.token
    });
    SourceWait { id: transfer_id.to_string(), token }
}

impl Drop for SourceWait {
    fn drop(&mut self) {
        if let Some(w) = watches().get_mut(&self.id).filter(|w| w.token == self.token) {
            w.progress.source_wait = false;
            w.progress.last_moved = Instant::now();
        }
    }
}

/// While it lives, every blocking libssh2 call on `session` gives up after `engine_give_up` (the setting plus the
/// margin, so the watchdog acts first). On Windows the watchdog's socket shutdown does not wake a blocked libssh2 call
/// unless the peer answers the FIN, so on a dead network only this ends the call. Dropping it restores the pool's
/// "no timeout"; declare it before the SFTP handles of the session, so they close while it still applies.
pub(crate) struct SessionGiveUp<'a>(&'a ssh2::Session);

pub(crate) fn session_give_up<'a>(state: &AppState, profile_id: &str, session: &'a ssh2::Session) -> SessionGiveUp<'a> {
    session.set_timeout(engine_give_up(state, profile_id).as_millis().min(u128::from(u32::MAX)) as u32);
    SessionGiveUp(session)
}

impl Drop for SessionGiveUp<'_> {
    fn drop(&mut self) {
        self.0.set_timeout(0);
    }
}

/// This thread's transfer waits for the speed limit, not for its server: the clock restarts. False once it was paused or
/// cancelled.
pub(crate) fn throttled() -> bool {
    let Some(id) = BOUND.with(|b| b.borrow().clone()) else { return true };
    let state = match watches().get_mut(&id) {
        Some(w) => {
            w.progress.last_moved = Instant::now();
            w.state.upgrade()
        }
        None => return true,
    };
    let flags = state.and_then(|state| super::lifecycle::should_pause_or_cancel(&state, &id));
    !flags.is_some_and(|(paused, cancelled)| paused || cancelled)
}

/// Seconds of the stall the watchdog acted on, consumed by `retry_or_fail`.
pub(crate) fn take_stall(transfer_id: &str) -> Option<u64> {
    watches().get_mut(transfer_id).and_then(|w| w.progress.stalled_secs.take())
}

pub(crate) fn is_stalled(transfer_id: &str) -> bool {
    watches().get(transfer_id).is_some_and(|w| w.progress.stalled_secs.is_some())
}

fn register(transfer_id: &str, breaker: Breaker) -> Option<u64> {
    let mut map = watches();
    let w = map.get_mut(transfer_id)?;
    let token = next_token();
    w.breakers.push((token, breaker));
    Some(token)
}

/// Returns true if the breaker was already fired (the watchdog reset it).
fn unregister(transfer_id: &str, token: u64) -> bool {
    let mut map = watches();
    match map.get_mut(transfer_id) {
        Some(w) => match w.breakers.iter().position(|(t, _)| *t == token) {
            Some(index) => {
                w.breakers.remove(index);
                false
            }
            None => true,
        },
        None => false,
    }
}

fn bound_transfer() -> Option<String> {
    BOUND.with(|b| b.borrow().clone())
}

#[cfg(windows)]
fn duplicate_socket(session: &ssh2::Session) -> Option<socket2::Socket> {
    use std::os::windows::io::{AsRawSocket, BorrowedSocket};
    // SAFETY: `session` is borrowed for this call, so its socket is open; the duplicate is a separate owned handle.
    let borrowed = unsafe { BorrowedSocket::borrow_raw(session.as_raw_socket()) };
    borrowed.try_clone_to_owned().ok().map(socket2::Socket::from)
}

#[cfg(unix)]
fn duplicate_socket(session: &ssh2::Session) -> Option<socket2::Socket> {
    use std::os::fd::{AsRawFd, BorrowedFd};
    // SAFETY: `session` is borrowed for this call, so its socket is open; the duplicate is a separate owned fd.
    let borrowed = unsafe { BorrowedFd::borrow_raw(session.as_raw_fd()) };
    borrowed.try_clone_to_owned().ok().map(socket2::Socket::from)
}

/// An ssh2 session registered with the transfer bound to this thread, for as long as the guard lives.
pub(crate) struct SessionWatch {
    id: String,
    token: u64,
}

/// Registers `session` with the transfer bound to the current thread (none: not a transfer thread, nothing to do).
pub(crate) fn watch_session(session: &ssh2::Session) -> Option<SessionWatch> {
    let id = bound_transfer()?;
    let token = register(&id, Breaker::Socket(duplicate_socket(session)?))?;
    Some(SessionWatch { id, token })
}

impl SessionWatch {
    /// Ends the registration; true if the watchdog reset this session (it must not go back to a pool).
    pub(crate) fn release(mut self) -> bool {
        let fired = unregister(&self.id, self.token);
        self.id.clear();
        fired
    }

    /// Keeps the registration until the transfer attempt ends (a fresh session the engine owns).
    pub(crate) fn keep(mut self) {
        self.id.clear();
    }
}

impl Drop for SessionWatch {
    fn drop(&mut self) {
        if !self.id.is_empty() {
            unregister(&self.id, self.token);
        }
    }
}

/// How long a paused or cancelled transfer may take to close its file and tidy up.
const STOP_WAIT: Duration = Duration::from_secs(15);

/// Ends when the transfer was paused or cancelled `STOP_WAIT` ago: its server does not answer, and nothing else would
/// end it, because the watchdog leaves stopped transfers alone.
async fn stopped_long_ago(transfer_id: &str) {
    let state = watches().get(transfer_id).map(|w| w.state.clone());
    let mut since = None;
    loop {
        tokio::time::sleep(CHECK_INTERVAL).await;
        let Some(state) = state.as_ref().and_then(Weak::upgrade) else { continue };
        if super::lifecycle::still_wanted(&state, transfer_id).is_ok() {
            since = None;
        } else if since.get_or_insert_with(Instant::now).elapsed() >= STOP_WAIT {
            return;
        }
    }
}

/// Runs a russh engine future; if the watchdog trips meanwhile, the future (and with it the transfer's SFTP
/// channel) is dropped and the stall error returned. A future that finishes first wins.
pub(crate) async fn race_russh<T, F>(transfer_id: &str, fut: F) -> Result<T, String>
where
    F: Future<Output = Result<T, String>>,
{
    let notify = Arc::new(tokio::sync::Notify::new());
    let Some(token) = register(transfer_id, Breaker::Russh(Arc::clone(&notify))) else {
        return fut.await;
    };
    let result = tokio::select! {
        biased;
        res = fut => res,
        _ = notify.notified() => {
            let secs = watches().get(transfer_id).and_then(|w| w.progress.stalled_secs).unwrap_or(0);
            Err(stall_error(secs, true))
        }
        () = stopped_long_ago(transfer_id) => Err("The transfer was stopped".into()),
    };
    unregister(transfer_id, token);
    result
}

fn tick(now: Instant) {
    let candidates: Vec<(String, u64, Weak<AppState>, String)> = watches()
        .iter()
        .filter(|(_, w)| w.progress.armed && w.progress.stalled_secs.is_none() && !w.breakers.is_empty())
        .filter(|(_, w)| {
            let floor = test_timeout(&w.profile_id).unwrap_or(Duration::from_secs(MIN_TIMEOUT_SECS as u64));
            now.saturating_duration_since(w.progress.last_moved) >= floor
        })
        .map(|(id, w)| (id.clone(), w.token, w.state.clone(), w.profile_id.clone()))
        .collect();
    for (id, token, state, profile_id) in candidates {
        let Some(state) = state.upgrade() else { continue };
        // Paused, cancelled or no longer running: never reset.
        let held = super::should_pause_or_cancel(&state, &id).is_none_or(|(paused, cancelled)| paused || cancelled);
        let timeout = timeout_for(&state, &profile_id);
        let mut map = watches();
        let Some(w) = map.get_mut(&id) else { continue };
        if w.token != token || !w.progress.should_trip(!w.breakers.is_empty(), held, Instant::now(), timeout) {
            continue;
        }
        w.progress.stalled_secs = Some(timeout.as_secs().max(1));
        let breakers: Vec<Breaker> = w.breakers.drain(..).map(|(_, b)| b).collect();
        eprintln!(
            "[STALL_WATCHDOG] {id}: no data for {} s; resetting {} connection handle(s)",
            timeout.as_secs(),
            breakers.len()
        );
        // Fired under the lock: a session being released concurrently sees the reset and is not pooled again.
        for breaker in breakers {
            breaker.fire();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    const PROGRESS: &str = "transfer:progress";
    const STATE: &str = "transfer:state";

    #[test]
    fn only_byte_moving_progress_arms_and_only_moved_bytes_refresh_the_clock() {
        let t0 = Instant::now();
        let mut p = Progress::new(t0);
        p.observe(STATE, "connecting", 0, 100, at(t0, 0));
        assert!(!p.armed, "a state change (queued, connecting) does not arm");
        p.observe(STATE, "running", 0, 100, at(t0, 50));
        assert!(!p.armed, "nor does the running state by itself");
        p.observe(PROGRESS, "running", 10, 100, at(t0, 100));
        assert!(p.armed);
        assert_eq!(p.last_moved, at(t0, 100));
        p.observe(PROGRESS, "running", 10, 100, at(t0, 900));
        assert_eq!(p.last_moved, at(t0, 100), "a repeated progress with the same bytes is not movement");
        p.observe(PROGRESS, "running", 20, 100, at(t0, 1000));
        assert_eq!(p.last_moved, at(t0, 1000));
        p.observe(STATE, "running", 20, 100, at(t0, 1050));
        assert!(p.armed, "a running state with bytes left keeps the clock");
        assert_eq!(p.last_moved, at(t0, 1000));
        p.observe(PROGRESS, "running", 100, 100, at(t0, 1100));
        assert!(!p.armed, "all bytes in: hashing and finalizing are not counted");
        p.observe(STATE, "running", 100, 100, at(t0, 1150));
        assert!(!p.armed, "a running state after the last byte does not re-arm");
        p.observe(PROGRESS, "running", 0, 0, at(t0, 1200));
        assert!(!p.armed, "an empty file: nothing left");
        p.observe(PROGRESS, "running", 20, 0, at(t0, 1300));
        assert!(p.armed, "bytes moving with no size are watched");
        p.observe(PROGRESS, "running", 20, 100, at(t0, 5000));
        p.observe(PROGRESS, "running", 30, 100, at(t0, 5050));
        assert_eq!(p.last_moved, at(t0, 5050));
        p.observe("transfer:error", "running", 30, 100, at(t0, 5100));
        assert!(!p.armed, "an error disarms");
        p.observe(PROGRESS, "running", 30, 100, at(t0, 6000));
        assert_eq!(p.last_moved, at(t0, 6000), "re-arming starts a fresh window");
        p.observe(STATE, "retry_wait", 30, 100, at(t0, 6100));
        assert!(!p.armed, "a retry_wait (or paused) state disarms");
    }

    /// Before the first byte: the I/O phase arms from its start, so a stalled open, stat or first read counts, while
    /// the connect before it does not; the running state does not end it; the end of the phase disarms.
    #[test]
    fn an_io_phase_watches_the_time_before_the_first_byte() {
        let t0 = Instant::now();
        let timeout = Duration::from_secs(10);
        let mut p = Progress::new(t0);
        assert!(!p.should_trip(true, false, at(t0, 60_000), timeout), "connecting (no phase yet) is not counted");
        p.start_phase(true, at(t0, 60_000));
        p.observe(STATE, "running", 0, 100, at(t0, 61_000));
        assert!(!p.should_trip(true, false, at(t0, 69_999), timeout));
        assert!(p.should_trip(true, false, at(t0, 70_000), timeout), "no first byte for the timeout");
        p.observe(PROGRESS, "running", 100, 100, at(t0, 70_100));
        assert!(!p.should_trip(true, false, at(t0, 600_000), timeout), "all bytes in, even inside the phase");
        p.start_phase(true, at(t0, 700_000));
        p.end_phase();
        assert!(!p.should_trip(true, false, at(t0, 800_000), timeout), "the phase ended (hashing, finalizing)");
    }

    /// An engine that reports its bytes so far as the size (no total known) stays watched inside its phase.
    #[test]
    fn a_phase_of_unknown_size_is_not_all_in_when_done_equals_size() {
        let t0 = Instant::now();
        let timeout = Duration::from_secs(10);
        let mut p = Progress::new(t0);
        p.start_phase(false, t0);
        p.observe(PROGRESS, "running", 4096, 4096, at(t0, 1_000));
        assert!(p.armed);
        assert_eq!(p.last_moved, at(t0, 1_000));
        assert!(p.should_trip(true, false, at(t0, 11_000), timeout));
        p.end_phase();
        p.observe(PROGRESS, "running", 8192, 8192, at(t0, 12_000));
        assert!(!p.armed, "outside the phase the same event reads as all bytes in");
    }

    #[test]
    fn trips_only_when_armed_idle_for_the_timeout_not_held_and_resettable() {
        let t0 = Instant::now();
        let timeout = Duration::from_secs(10);
        let mut p = Progress::new(t0);
        p.observe(PROGRESS, "running", 5, 100, t0);
        assert!(!p.should_trip(true, false, at(t0, 9_999), timeout), "under the timeout");
        assert!(p.should_trip(true, false, at(t0, 10_000), timeout));
        assert!(!p.should_trip(true, true, at(t0, 60_000), timeout), "paused or cancelled");
        assert!(!p.should_trip(false, false, at(t0, 60_000), timeout), "nothing to reset");
        p.stalled_secs = Some(10);
        assert!(!p.should_trip(true, false, at(t0, 60_000), timeout), "already tripped");
        p.observe(PROGRESS, "running", 6, 100, at(t0, 61_000));
        assert_eq!(p.stalled_secs, None, "moving again clears the mark");
        p.observe(PROGRESS, "running", 100, 100, at(t0, 62_000));
        assert!(!p.should_trip(true, false, at(t0, 600_000), timeout), "hashing after the last byte");
    }

    /// The engines' own give-up follows the setting (same default and clamp) plus the margin.
    #[test]
    fn engine_give_up_follows_the_setting() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("g.sqlite"));
        let profile = format!("p-give-up-{}", uuid::Uuid::new_v4().simple());
        assert_eq!(engine_give_up(&state, &profile), Duration::from_secs(122), "default 120 s");
        for (value, expected) in [(45, 47), (5, 12), (5000, 902)] {
            state.default_transfer_settings.lock().unwrap().status_timeout_secs = Some(value);
            assert_eq!(engine_give_up(&state, &profile), Duration::from_secs(expected), "{value} s");
        }
        TEST_TIMEOUTS.lock().unwrap().insert(profile.clone(), Duration::from_secs(2));
        assert_eq!(engine_give_up(&state, &profile), Duration::from_secs(4));
        TEST_TIMEOUTS.lock().unwrap().remove(&profile);
    }

    #[test]
    fn timeout_keeps_the_setters_default_and_clamp() {
        assert_eq!(clamp_timeout_secs(None), 120);
        assert_eq!(clamp_timeout_secs(Some(5)), 10);
        assert_eq!(clamp_timeout_secs(Some(45)), 45);
        assert_eq!(clamp_timeout_secs(Some(5000)), 900);
    }

    #[test]
    fn stall_error_says_what_happened() {
        assert_eq!(stall_error(30, true), "No data for 30 s; the connection was reset and the transfer will retry");
        assert_eq!(stall_error(30, false), "No data for 30 s; the connection was reset");
    }

    /// The tick on a real registration: a socket breaker is shut down after the timeout, never while paused, and a
    /// moving transfer keeps it.
    #[test]
    fn tick_resets_the_registered_socket_of_an_idle_transfer_only() {
        use std::io::Read;
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("w.sqlite"));
        let profile = format!("p-tick-{}", uuid::Uuid::new_v4().simple());
        TEST_TIMEOUTS.lock().unwrap().insert(profile.clone(), Duration::from_millis(300));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        let id = uuid::Uuid::new_v4().to_string();
        let flags = Arc::new(Mutex::new(crate::state::RuntimeTransfer { profile_id: profile.clone(), paused: true, cancelled: false, small: false }));
        state.active_transfers.lock().unwrap().insert(id.clone(), Arc::clone(&flags));
        let _watch = watch(&state, &id, &profile);
        register(&id, Breaker::Socket(socket2::Socket::from(client.try_clone().unwrap()))).unwrap();
        let mut item = crate::transfer::queue_item(
            id.clone(), profile.clone(), "a".into(), "down", None, "/a".into(),
            None, None, None, None, None, None, 100, 0, "running",
        );
        item.done = 10;
        observe("transfer:progress", &item);

        std::thread::sleep(Duration::from_millis(400));
        tick(Instant::now());
        assert!(!is_stalled(&id), "paused: never reset");

        flags.lock().unwrap().paused = false;
        item.done = 20;
        observe("transfer:progress", &item);
        tick(Instant::now());
        assert!(!is_stalled(&id), "bytes just moved");

        std::thread::sleep(Duration::from_millis(400));
        tick(Instant::now());
        assert!(is_stalled(&id), "idle past the timeout");
        let mut buf = [0u8; 1];
        assert_eq!(peer.read(&mut buf).unwrap(), 0, "the peer sees the connection closed");
        assert_eq!(take_stall(&id), Some(1), "300 ms rounds up to 1 s in the message");
        assert!(!is_stalled(&id), "consumed by retry_or_fail");
        TEST_TIMEOUTS.lock().unwrap().remove(&profile);
    }

    /// Live, against tools/sftp_test_server.py (asyncssh), through the real queue (`maybe_start_next`): a stall
    /// mid-file is reset and retried, while a slow but moving transfer, a paused one and a slow hash are not reset.
    /// The 10 s minimum would make these slow, so each test sets its profile's timeout in `TEST_TIMEOUTS`.
    pub(crate) mod live {
        use super::*;
        use crate::app_db;
        use crate::models::TransferCommandRequest;
        use crate::transfer::mcp_guard::tests::live::{Engine, LIVE};
        use crate::transfer::{maybe_start_next, MockTransferObserver, TransferEvent, TransferObserver};
        use std::io::{BufRead, BufReader};
        use std::path::{Path, PathBuf};
        use std::process::{Child, Command, Stdio};

        pub(crate) const SIZE: usize = 4 * 1024 * 1024;

        pub(crate) struct Server(Child, pub(crate) u16);

        impl Drop for Server {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        pub(crate) fn start_server(root: &Path, extra: &[&str]) -> Server {
            let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/sftp_test_server.py");
            let mut child = Command::new("python")
                .arg(&script)
                .args(["--host", "127.0.0.1", "--port", "0", "--username", "user", "--password", "pass"])
                .args(extra)
                .arg("--root")
                .arg(root)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("start sftp_test_server.py");
            let mut reader = BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).expect("server startup line");
            let port = line
                .split("127.0.0.1:")
                .nth(1)
                .and_then(|rest| rest.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok())
                .unwrap_or_else(|| panic!("no port in: {line}"));
            std::thread::spawn(move || {
                let mut sink = String::new();
                while reader.read_line(&mut sink).map(|n| n > 0).unwrap_or(false) {
                    sink.clear();
                }
            });
            Server(child, port)
        }

        pub(crate) fn content() -> Vec<u8> {
            let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
            (0..SIZE)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x >> 24) as u8
                })
                .collect()
        }

        pub(crate) struct Live {
            pub(crate) state: Arc<AppState>,
            pub(crate) server_root: PathBuf,
            pub(crate) local: PathBuf,
            pub(crate) profile_id: String,
            pub(crate) observer: MockTransferObserver,
            _server: Server,
            _base: crate::test_dir::TestDir,
        }

        impl Drop for Live {
            fn drop(&mut self) {
                TEST_TIMEOUTS.lock().unwrap().remove(&self.profile_id);
                drop(crate::test_dir::ForgetProfiles(self.state.db_path.clone()));
            }
        }

        /// A fixture started with `extra`, a trusted password profile (`exec`: remote exec and SHA-256 checks on)
        /// with quick retries, a primed pool, and a watchdog timeout of `timeout` for the profile.
        pub(crate) fn live(extra: &[&str], exec: bool, timeout: Duration) -> Live {
            let base = crate::test_dir::tempdir().unwrap();
            let server_root = base.path().join("server");
            let local = base.path().join("local");
            std::fs::create_dir_all(&server_root).unwrap();
            std::fs::create_dir_all(&local).unwrap();
            let server = start_server(&server_root, extra);
            let state = crate::mcp::create_headless_app_state(base.path().join("t.sqlite"));
            let profile_id = add_profile(&state, server.1, exec, timeout);
            Live { state, server_root, local, profile_id, observer: MockTransferObserver::new(), _server: server, _base: base }
        }

        /// A trusted password profile for the fixture (or proxy) at `port` on `state`, with quick retries, a primed
        /// pool and a watchdog timeout of `timeout`.
        pub(crate) fn add_profile(state: &Arc<AppState>, port: u16, exec: bool, timeout: Duration) -> String {
            let profile_id = format!("p-stall-{}", uuid::Uuid::new_v4().simple());
            TEST_TIMEOUTS.lock().unwrap().insert(profile_id.clone(), timeout);

            let refused = crate::ssh::open_session_raw_verified("127.0.0.1", port as i64, "probe", None, None, None, None)
                .err()
                .expect("an untrusted host must be refused");
            let details: serde_json::Value = serde_json::from_str(&refused).expect("HOST_KEY_UNKNOWN json");
            let trust = crate::models::HostKeyTrustInput {
                host: details["host"].as_str().unwrap().to_string(),
                fingerprint: details["receivedFingerprint"].as_str().unwrap().to_string(),
            };
            assert!(crate::ssh::trust_host_key(&state.db_path, &trust).ok);
            let profile = crate::models::ProfileInput {
                id: Some(profile_id.clone()),
                name: profile_id.clone(),
                host: "127.0.0.1".into(),
                port: port as i64,
                username: "user".into(),
                auth_kind: "password".into(),
                default_remote_path: "/".into(),
                allow_remote_exec: exec,
                transfer_settings: crate::models::TransferSettings {
                    retry_cap: Some(3),
                    retry_backoff_ms: Some(100),
                    max_retry_delay_secs: Some(1),
                    integrity_verify_sha256: Some(exec),
                    ..Default::default()
                },
                protocol: Some(Some("sftp".to_string())),
                ..Default::default()
            };
            app_db::save_profile(&state.db_path, &profile).unwrap();
            let record = app_db::list_profiles(&state.db_path).unwrap().into_iter().find(|p| p.id == profile_id).unwrap();
            let password = Arc::new(secrecy::SecretString::from("pass".to_string()));
            crate::ssh::prime_session_pool(state, &record, Some(password), None, None);
            profile_id
        }

        impl Live {
            pub(crate) fn observer(&self) -> Arc<dyn TransferObserver> {
                Arc::new(self.observer.clone())
            }

            pub(crate) fn server_port(&self) -> u16 {
                self._server.1
            }

            /// Queues f.bin ("down": the server's /f.bin to local/f.bin; "up": the other way) and starts the queue.
            pub(crate) fn start(&self, direction: &str) -> String {
                self.start_item(crate::transfer::queue_item(
                    uuid::Uuid::new_v4().to_string(),
                    self.profile_id.clone(),
                    "f.bin".into(),
                    direction,
                    Some(self.local.join("f.bin").to_string_lossy().into_owned()),
                    "/f.bin".into(),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    SIZE as u64,
                    0,
                    "queued",
                ))
            }

            pub(crate) fn start_item(&self, item: crate::models::TransferListItem) -> String {
                app_db::upsert_transfer(&self.state.db_path, &self.profile_id, &item, None, None).unwrap();
                maybe_start_next(self.observer(), Arc::clone(&self.state));
                item.id
            }

            /// A queued item of another kind (remote copy, zip download, remote URL upload).
            pub(crate) fn other(&self, direction: &str, name: &str, local: Option<PathBuf>, remote: String, source: Option<String>, size: u64) -> crate::models::TransferListItem {
                crate::transfer::queue_item(
                    uuid::Uuid::new_v4().to_string(),
                    self.profile_id.clone(),
                    name.into(),
                    direction,
                    local.map(|p| p.to_string_lossy().into_owned()),
                    remote,
                    source,
                    None,
                    None,
                    None,
                    None,
                    None,
                    size,
                    0,
                    "queued",
                )
            }

            /// Waits until the transfer completed, failed, paused or was cancelled, and its thread is gone.
            pub(crate) fn settle(&self, id: &str) -> crate::models::TransferListItem {
                let deadline = Instant::now() + Duration::from_secs(60);
                loop {
                    let row = app_db::get_transfer(&self.state.db_path, id).unwrap().unwrap();
                    let ended = matches!(row.status.as_str(), "completed" | "skipped" | "permanently_failed" | "paused" | "cancelled");
                    if ended && self.state.active_transfer_count.load(Ordering::SeqCst) == 0 {
                        return row;
                    }
                    assert!(Instant::now() < deadline, "transfer did not settle: {} {:?}", row.status, row.error);
                    std::thread::sleep(Duration::from_millis(50));
                }
            }

            pub(crate) fn events(&self, id: &str) -> Vec<(bool, crate::models::TransferListItem)> {
                self.observer
                    .events()
                    .into_iter()
                    .filter_map(|event| match event {
                        TransferEvent::Error(i) => Some((true, i)),
                        TransferEvent::StateChanged(i) | TransferEvent::Progress(i) | TransferEvent::Completed(i) => {
                            Some((false, i))
                        }
                        TransferEvent::ListChanged(_) => None,
                    })
                    .filter(|(_, i)| i.id == id)
                    .collect()
            }

            /// The errors the transfer reported (retry_or_fail and failures).
            pub(crate) fn errors(&self, id: &str) -> Vec<String> {
                self.events(id).into_iter().filter(|(error, _)| *error).filter_map(|(_, i)| i.error).collect()
            }

            /// The engines (transport modes) that ran.
            pub(crate) fn engines(&self, id: &str) -> Vec<String> {
                let mut seen: Vec<String> = Vec::new();
                for mode in self.events(id).into_iter().filter_map(|(_, i)| i.transport_mode) {
                    if !seen.contains(&mode) {
                        seen.push(mode);
                    }
                }
                seen
            }

            /// Where the attempt after the first error started (its "running" state).
            pub(crate) fn resumed_from(&self, id: &str) -> Option<u64> {
                self.events(id)
                    .into_iter()
                    .skip_while(|(error, _)| !*error)
                    .find(|(_, i)| i.status == "running")
                    .map(|(_, i)| i.done)
            }

            pub(crate) fn wait_moving(&self, id: &str) {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !self.events(id).iter().any(|(_, i)| i.status == "running" && i.done > 0) {
                    assert!(Instant::now() < deadline, "no bytes moved");
                    std::thread::sleep(Duration::from_millis(20));
                }
            }

            pub(crate) fn put(&self, direction: &str, data: &[u8]) -> PathBuf {
                let (source, dest) = if direction == "down" {
                    (self.server_root.join("f.bin"), self.local.join("f.bin"))
                } else {
                    (self.local.join("f.bin"), self.server_root.join("f.bin"))
                };
                std::fs::write(source, data).unwrap();
                dest
            }
        }

        fn stall_is_reset_and_resumed(direction: &str, engine: &str) {
            let l = live(&["--stall-after-bytes", "1048576", "--stall-secs", "30"], false, Duration::from_secs(2));
            let data = content();
            let dest = l.put(direction, &data);
            let started = Instant::now();
            let id = l.start(direction);
            let row = l.settle(&id);
            assert_eq!(row.status, "completed", "{:?}; errors {:?}", row.error, l.errors(&id));
            assert!(started.elapsed() < Duration::from_secs(12), "reset by the watchdog, not a 15 s engine timeout or the 30 s stall");
            assert_eq!(row.attempts, 1, "one reset, one retry");
            assert_eq!(l.errors(&id), vec![stall_error(2, true)]);
            assert!(l.resumed_from(&id).unwrap_or(0) > 0, "the retry resumed from the kept temp: {:?}", l.resumed_from(&id));
            assert_eq!(l.engines(&id), vec![engine.to_string()]);
            assert_eq!(l.state.russh_fallback_count.load(Ordering::SeqCst), 0, "no russh -> ssh2 fallback");
            assert!(std::fs::read(dest).unwrap() == data, "byte-identical");
        }

        /// Reset once, retried, completed byte-identical, the stall text as the one error, within the time a 2 s
        /// watchdog needs (not the engine's give-up, not the fixture's 30 s stall).
        pub(crate) fn assert_reset_once_and_completed(l: &Live, id: &str, started: Instant) -> crate::models::TransferListItem {
            let row = l.settle(id);
            assert_eq!(row.status, "completed", "{:?}; errors {:?}", row.error, l.errors(id));
            assert!(started.elapsed() < Duration::from_secs(12), "reset by the watchdog: {:?}", started.elapsed());
            assert_eq!(row.attempts, 1, "one reset, one retry");
            assert_eq!(l.errors(id), vec![stall_error(2, true)]);
            assert_eq!(l.state.russh_fallback_count.load(Ordering::SeqCst), 0, "no russh -> ssh2 fallback");
            row
        }

        /// A stall before the first byte (on the OPEN, the first READ or the first WRITE) is reset and retried.
        fn stall_before_the_first_byte_is_reset(direction: &str, stall_on: &str, engine: &str) {
            let l = live(&["--stall-on", stall_on, "--stall-secs", "30"], false, Duration::from_secs(2));
            let data = content();
            let dest = l.put(direction, &data);
            let started = Instant::now();
            let id = l.start(direction);
            assert_reset_once_and_completed(&l, &id, started);
            // (A stall on the ssh2 OPEN fails before the engine names itself: the first attempt shows "single".)
            assert_eq!(l.engines(&id).last(), Some(&engine.to_string()), "{:?}", l.engines(&id));
            assert!(std::fs::read(dest).unwrap() == data, "byte-identical");
        }

        fn slow_but_moving_is_not_reset() {
            // Four 1.2 s pauses: each gap is under the 2.5 s timeout, together they are well over it.
            let l = live(
                &["--stall-after-bytes", "524288", "--stall-secs", "1.2", "--stall-times", "4"],
                false,
                Duration::from_millis(2500),
            );
            let data = content();
            let dest = l.put("down", &data);
            let started = Instant::now();
            let id = l.start("down");
            let row = l.settle(&id);
            assert_eq!(row.status, "completed", "{:?}", row.error);
            assert!(started.elapsed() >= Duration::from_secs(4), "the pauses really happened");
            assert_eq!(row.attempts, 0);
            assert!(l.errors(&id).is_empty(), "{:?}", l.errors(&id));
            assert!(std::fs::read(dest).unwrap() == data);
        }

        fn paused_is_not_reset() {
            let l = live(&["--stall-after-bytes", "1048576", "--stall-secs", "5"], false, Duration::from_secs(2));
            let data = content();
            let dest = l.put("down", &data);
            let id = l.start("down");
            l.wait_moving(&id);
            std::thread::sleep(Duration::from_secs(1)); // inside the 5 s stall, under the timeout
            let request = TransferCommandRequest { transfer_id: id.clone() };
            crate::transfer::pause(l.observer().as_ref(), &l.state, &request);
            let row = l.settle(&id);
            assert_eq!(row.status, "paused", "{:?}", row.error);
            assert_eq!(row.attempts, 0, "not reset while paused");
            assert!(l.errors(&id).is_empty(), "{:?}", l.errors(&id));

            crate::transfer::resume(l.observer(), Arc::clone(&l.state), &request);
            let row = l.settle(&id);
            assert_eq!(row.status, "completed", "{:?}", row.error);
            assert_eq!(row.attempts, 0);
            assert!(l.errors(&id).is_empty(), "{:?}", l.errors(&id));
            assert!(std::fs::read(dest).unwrap() == data);
        }

        fn slow_hash_is_not_counted() {
            let l = live(&["--hash-delay-secs", "5"], true, Duration::from_secs(2));
            let data = content();
            let dest = l.put("down", &data);
            let started = Instant::now();
            let id = l.start("down");
            let row = l.settle(&id);
            assert_eq!(row.status, "completed", "{:?}; errors {:?}", row.error, l.errors(&id));
            assert!(started.elapsed() >= Duration::from_secs(5), "the remote hash really took 5 s");
            assert_eq!(row.attempts, 0);
            assert_eq!(row.error, None, "verified, no warning");
            assert!(l.errors(&id).is_empty(), "{:?}", l.errors(&id));
            assert!(std::fs::read(dest).unwrap() == data);
        }

        /// The pin comes first in the tuple: tuple fields drop in order, so the env var is restored before `LIVE` is
        /// released. With the lock first, the next test could take `LIVE` and pin its engine, and then this test's
        /// restore removed or replaced that pin (seen under `cargo test` on Linux: an ssh2 test ran on russh).
        pub(crate) fn pinned(engine: &str) -> (Engine, std::sync::MutexGuard<'static, ()>) {
            let lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            (Engine::pin(engine), lock)
        }

        #[test]
        fn russh_pipelined_download_stall_is_reset_and_resumed() {
            let _pin = pinned("russh");
            stall_is_reset_and_resumed("down", "russh_sftp_pipelined");
        }

        #[test]
        fn ssh2_pipelined_download_stall_is_reset_and_resumed() {
            let _pin = pinned("ssh2");
            stall_is_reset_and_resumed("down", "sftp_pipelined");
        }

        #[test]
        fn russh_upload_stall_is_reset_and_resumed() {
            let _pin = pinned("russh");
            stall_is_reset_and_resumed("up", "russh_sftp_single");
        }

        #[test]
        fn ssh2_upload_stall_is_reset_and_resumed() {
            let _pin = pinned("ssh2");
            stall_is_reset_and_resumed("up", "sftp_single");
        }

        #[test]
        fn russh_download_stalled_on_open_is_reset() {
            let _pin = pinned("russh");
            stall_before_the_first_byte_is_reset("down", "open", "russh_sftp_pipelined");
        }

        #[test]
        fn russh_download_stalled_before_the_first_byte_is_reset() {
            let _pin = pinned("russh");
            stall_before_the_first_byte_is_reset("down", "read", "russh_sftp_pipelined");
        }

        #[test]
        fn ssh2_download_stalled_on_open_is_reset() {
            let _pin = pinned("ssh2");
            stall_before_the_first_byte_is_reset("down", "open", "sftp_pipelined");
        }

        #[test]
        fn ssh2_download_stalled_before_the_first_byte_is_reset() {
            let _pin = pinned("ssh2");
            stall_before_the_first_byte_is_reset("down", "read", "sftp_pipelined");
        }

        #[test]
        fn russh_upload_stalled_before_the_first_byte_is_reset() {
            let _pin = pinned("russh");
            stall_before_the_first_byte_is_reset("up", "write", "russh_sftp_single");
        }

        #[test]
        fn ssh2_upload_stalled_before_the_first_byte_is_reset() {
            let _pin = pinned("ssh2");
            stall_before_the_first_byte_is_reset("up", "write", "sftp_single");
        }

        /// Round 32: the server stops answering after the last byte, on the CLOSE or the RENAME of the upload temp. The
        /// watchdog resets it and the retry resumes from the kept temp with every byte in (nothing is sent again), so
        /// the file lands complete under its final name and no temp is left.
        fn upload_stalled_after_the_last_byte_is_reset(stall_on: &str, engine: &str) {
            let l = live(&["--stall-on", stall_on, "--stall-secs", "30"], false, Duration::from_secs(2));
            let data = content();
            let dest = l.put("up", &data);
            let started = Instant::now();
            let id = l.start("up");
            assert_reset_once_and_completed(&l, &id, started);
            assert_eq!(l.engines(&id).last(), Some(&engine.to_string()), "{:?}", l.engines(&id));
            assert_eq!(l.resumed_from(&id), Some(SIZE as u64), "the retry found every byte in the kept temp");
            assert!(std::fs::read(dest).unwrap() == data, "byte-identical");
            let names: Vec<String> =
                std::fs::read_dir(&l.server_root).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            assert_eq!(names, vec!["f.bin".to_string()], "no temp left on the server");
        }

        #[test]
        fn russh_upload_stalled_on_close_is_reset() {
            let _pin = pinned("russh");
            upload_stalled_after_the_last_byte_is_reset("close", "russh_sftp_single");
        }

        #[test]
        fn ssh2_upload_stalled_on_close_is_reset() {
            let _pin = pinned("ssh2");
            upload_stalled_after_the_last_byte_is_reset("close", "sftp_single");
        }

        #[test]
        fn russh_upload_stalled_on_rename_is_reset() {
            let _pin = pinned("russh");
            upload_stalled_after_the_last_byte_is_reset("rename", "russh_sftp_single");
        }

        #[test]
        fn ssh2_upload_stalled_on_rename_is_reset() {
            let _pin = pinned("ssh2");
            upload_stalled_after_the_last_byte_is_reset("rename", "sftp_single");
        }

        /// Round 32: an upload's remote SHA-256 that never answers is bounded (2 s setting + 2 s margin + 1 s for
        /// 4 MiB at the floor rate = 5 s) and ends as "SHA-256 unverified" with the file kept, not as a hang. The
        /// fixture would answer only after 30 s.
        fn upload_hash_without_an_answer_is_bounded() {
            let l = live(&["--hash-delay-secs", "30"], true, Duration::from_secs(2));
            let data = content();
            let dest = l.put("up", &data);
            let started = Instant::now();
            let id = l.start("up");
            let row = l.settle(&id);
            assert_eq!(row.status, "completed", "{:?}; errors {:?}", row.error, l.errors(&id));
            assert!(started.elapsed() < Duration::from_secs(15), "bounded, not the 30 s hash: {:?}", started.elapsed());
            let warning = row.error.unwrap_or_default();
            assert!(
                warning.starts_with("SHA-256 unverified (size matched): Remote SHA-256 got no answer within 5 s"),
                "{warning}"
            );
            assert_eq!(row.attempts, 0);
            assert!(std::fs::read(dest).unwrap() == data, "byte-identical");
        }

        #[test]
        fn russh_upload_hash_without_an_answer_is_bounded() {
            let _pin = pinned("russh");
            upload_hash_without_an_answer_is_bounded();
        }

        #[test]
        fn ssh2_upload_hash_without_an_answer_is_bounded() {
            let _pin = pinned("ssh2");
            upload_hash_without_an_answer_is_bounded();
        }

        /// Round 32 (lab :2203, Dropbear): a server whose channel window (24 KiB) is smaller than one SFTP write packet
        /// (libssh2: 30 KiB). The upload completes on the first attempt, byte-identical, with no reset.
        fn upload_through_a_small_channel_window_completes(engine: &str) {
            let l = live(&["--channel-window", "24576"], false, Duration::from_secs(2));
            let data = content();
            let dest = l.put("up", &data);
            let id = l.start("up");
            let row = l.settle(&id);
            assert_eq!(row.status, "completed", "{:?}; errors {:?}", row.error, l.errors(&id));
            assert_eq!(row.attempts, 0, "no reset, no retry: {:?}", l.errors(&id));
            assert!(l.errors(&id).is_empty(), "{:?}", l.errors(&id));
            assert_eq!(l.engines(&id), vec![engine.to_string()]);
            assert!(std::fs::read(dest).unwrap() == data, "byte-identical");
        }

        #[test]
        fn ssh2_upload_through_a_small_channel_window_completes() {
            let _pin = pinned("ssh2");
            upload_through_a_small_channel_window_completes("sftp_single");
        }

        #[test]
        fn russh_upload_through_a_small_channel_window_completes() {
            let _pin = pinned("russh");
            upload_through_a_small_channel_window_completes("russh_sftp_single");
        }

        /// Remote copy (ssh2 sessions on either engine): reset mid-file, resumed from the kept remote temp.
        #[test]
        fn remote_copy_stall_is_reset_and_resumed() {
            let _pin = pinned("russh");
            // Reads and writes both count: after 5 MiB of 8, at least 1 MiB is in the remote temp.
            let l = live(&["--stall-after-bytes", "5242880", "--stall-secs", "30"], false, Duration::from_secs(2));
            let data = content();
            l.put("down", &data); // the server's /f.bin
            let started = Instant::now();
            let id = l.start_item(l.other("remote_copy", "copy.bin", None, "/copy.bin".into(), Some("/f.bin".into()), SIZE as u64));
            assert_reset_once_and_completed(&l, &id, started);
            let trail: Vec<(String, u64)> = l.events(&id).into_iter().map(|(_, i)| (i.status, i.done)).collect();
            assert!(l.resumed_from(&id).unwrap_or(0) > 0, "resumed from the remote temp: {trail:?}");
            assert!(std::fs::read(l.server_root.join("copy.bin")).unwrap() == data, "byte-identical");
        }

        /// Zip download: reset mid-file and rebuilt from the start (an archive does not resume).
        #[test]
        fn zip_download_stall_is_reset_and_retried() {
            let _pin = pinned("russh");
            let l = live(&["--stall-after-bytes", "1048576", "--stall-secs", "30"], false, Duration::from_secs(2));
            let data = content();
            l.put("down", &data);
            let manifest = crate::transfer::download::encode_archive_manifest(&[crate::transfer::types::ArchiveSourceEntry {
                remote_path: "/f.bin".into(),
                archive_path: "f.bin".into(),
                size: SIZE as u64,
                is_dir: false,
                mtime: None,
            }], None)
            .unwrap();
            let zip_path = l.local.join("a.zip");
            let started = Instant::now();
            let id = l.start_item(l.other("down_zip", "a.zip", Some(zip_path.clone()), manifest, None, SIZE as u64));
            assert_reset_once_and_completed(&l, &id, started);
            let mut archive = zip2::ZipArchive::new(std::fs::File::open(zip_path).unwrap()).unwrap();
            let mut unpacked = Vec::new();
            std::io::Read::read_to_end(&mut archive.by_name("f.bin").unwrap(), &mut unpacked).unwrap();
            assert!(unpacked == data, "byte-identical inside the archive");
        }

        /// Remote URL upload of unknown size (no Content-Length): the SFTP write stalls, is reset, and the retry
        /// streams the URL again.
        #[test]
        fn remote_url_upload_of_unknown_size_stall_is_reset_and_retried() {
            let _pin = pinned("russh");
            let l = live(&["--stall-after-bytes", "1048576", "--stall-secs", "30"], false, Duration::from_secs(2));
            let data = Arc::new(content());
            let http = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/f.bin", http.local_addr().unwrap());
            let served = Arc::clone(&data);
            std::thread::spawn(move || {
                for mut conn in http.incoming().take(4).flatten() {
                    let mut request = Vec::new();
                    let mut byte = [0u8; 1];
                    while !request.ends_with(b"\r\n\r\n") && std::io::Read::read(&mut conn, &mut byte).unwrap_or(0) == 1 {
                        request.push(byte[0]);
                    }
                    let _ = std::io::Write::write_all(&mut conn, b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
                    let _ = std::io::Write::write_all(&mut conn, &served);
                }
            });
            let started = Instant::now();
            let id = l.start_item(l.other("remote_url", "u.bin", None, "/u.bin".into(), Some(url), 0));
            assert_reset_once_and_completed(&l, &id, started);
            assert!(std::fs::read(l.server_root.join("u.bin")).unwrap() == *data, "byte-identical");
        }

        #[test]
        fn russh_slow_but_moving_download_is_not_reset() {
            let _pin = pinned("russh");
            slow_but_moving_is_not_reset();
        }

        #[test]
        fn ssh2_slow_but_moving_download_is_not_reset() {
            let _pin = pinned("ssh2");
            slow_but_moving_is_not_reset();
        }

        #[test]
        fn russh_paused_download_is_not_reset() {
            let _pin = pinned("russh");
            paused_is_not_reset();
        }

        #[test]
        fn ssh2_paused_download_is_not_reset() {
            let _pin = pinned("ssh2");
            paused_is_not_reset();
        }

        #[test]
        fn russh_slow_hash_is_not_counted() {
            let _pin = pinned("russh");
            slow_hash_is_not_counted();
        }

        #[test]
        fn ssh2_slow_hash_is_not_counted() {
            let _pin = pinned("ssh2");
            slow_hash_is_not_counted();
        }
    }
}
