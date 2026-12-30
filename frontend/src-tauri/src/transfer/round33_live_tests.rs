//! Round 33 live tests against `tools/sftp_test_server.py` (port 0), with the stall watchdog's harness:
//! remote URL source limits (item 1), start-time checks of relay and remote URL items (item 2), the ssh2 single-file
//! engines on a dead network (item 3) and ssh2 writes through a small channel window (item 4).

use super::stall_watchdog::tests::live::{
    add_profile, assert_reset_once_and_completed, content, live, pinned, start_server, Live, Server, SIZE,
};
use crate::app_db;
use crate::mcp::security::{set_profile_policy, McpAccessMode, McpLocalRoots, ProfileMcpPolicy};
use crate::models::{RemoteRelayRequest, RemoteUrlUploadRequest, TransferListItem};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MIB: usize = 1024 * 1024;

// ── Helpers ──────────────────────────────────────────────────────────────────

/// CPU time (user + kernel) this process has used.
fn process_cpu() -> Duration {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default, Clone, Copy)]
        struct FileTime {
            low: u32,
            high: u32,
        }
        extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn GetProcessTimes(p: *mut std::ffi::c_void, c: *mut FileTime, e: *mut FileTime, k: *mut FileTime, u: *mut FileTime) -> i32;
        }
        let mut t = [FileTime::default(); 4];
        let [c, e, k, u] = &mut t;
        // SAFETY: the pseudo handle of this process and four valid out pointers.
        assert!(unsafe { GetProcessTimes(GetCurrentProcess(), c, e, k, u) } != 0);
        let ticks = |f: &FileTime| ((f.high as u64) << 32) | f.low as u64;
        Duration::from_nanos((ticks(&t[2]) + ticks(&t[3])) * 100)
    }
    #[cfg(unix)]
    {
        // SAFETY: getrusage fills the zeroed struct.
        let mut r: libc::rusage = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) }, 0);
        let tv = |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
        tv(r.ru_utime) + tv(r.ru_stime)
    }
}

/// CPU the process used over `window` while it only waits: well under a core, i.e. no busy loop. Strict under
/// nextest (one test per process); under `cargo test` other tests share the process, so it is only printed.
fn assert_idle_for(window: Duration, what: &str) {
    let before = process_cpu();
    std::thread::sleep(window);
    let used = process_cpu() - before;
    eprintln!("[R33] CPU while {what}: {used:?} in {window:?}");
    if std::env::var_os("NEXTEST").is_some() {
        assert!(used < window / 4, "busy while {what}: {used:?} of CPU in {window:?}");
    }
}

#[derive(Clone, Copy)]
pub(super) enum Source {
    Full,
    /// Sends this many bytes, then nothing more, and keeps the connection open.
    HangAfter(usize),
    /// Sends this many bytes, then one byte every 300 ms.
    Trickle(usize),
    /// Takes the request and never answers it.
    NoAnswer,
    /// "404 Not Found" with a page.
    NotFound,
    /// The body for curl, 404 for everyone else.
    OnlyCurl,
    /// 401 without the sign-in "me" / "p@ss w".
    SignIn,
}

/// A local HTTP source of `body` (Content-Length set; HEAD gets the headers only). `Receiver`: one message each
/// time a GET stops sending at full speed (hangs or starts trickling).
pub(super) fn http_source(body: Arc<Vec<u8>>, mode: Source) -> (String, Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/u.bin", listener.local_addr().unwrap());
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            let (body, tx) = (Arc::clone(&body), tx.clone());
            std::thread::spawn(move || {
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") && conn.read(&mut byte).unwrap_or(0) == 1 {
                    request.push(byte[0]);
                }
                if matches!(mode, Source::NoAnswer) {
                    std::thread::sleep(Duration::from_secs(120));
                    return;
                }
                let browser = !String::from_utf8_lossy(&request).to_lowercase().contains("user-agent: curl/");
                if matches!(mode, Source::NotFound) || (matches!(mode, Source::OnlyCurl) && browser) {
                    let _ = conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot here!");
                    return;
                }
                if matches!(mode, Source::SignIn) && !String::from_utf8_lossy(&request).contains("Basic bWU6cEBzcyB3\r\n") {
                    let _ = conn.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    return;
                }
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                if conn.write_all(head.as_bytes()).is_err() || request.starts_with(b"HEAD") {
                    return;
                }
                match mode {
                    Source::Full | Source::NoAnswer | Source::NotFound | Source::OnlyCurl | Source::SignIn => {
                        let _ = conn.write_all(&body);
                    }
                    Source::HangAfter(n) => {
                        let _ = conn.write_all(&body[..n]);
                        let _ = tx.send(());
                        std::thread::sleep(Duration::from_secs(120));
                    }
                    Source::Trickle(n) => {
                        let _ = conn.write_all(&body[..n]);
                        let _ = tx.send(());
                        for b in &body[n..] {
                            std::thread::sleep(Duration::from_millis(300));
                            if conn.write_all(std::slice::from_ref(b)).is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
    (url, rx)
}

/// A TCP proxy in front of a fixture. After `arm(n)`, the first connection that then carries `n` more bytes in the
/// watched direction goes dead: towards the client it stops forwarding and reading and never closes, like a network
/// that drops every packet; towards the server it is closed (as the server's own keepalive would end it, so the server
/// lets go of the files that connection held open). Connections after that pass again.
struct BlackHole {
    port: u16,
    armed: Arc<AtomicU64>,
    holes: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl BlackHole {
    /// `downstream`: watch the bytes the server sends (downloads); else the bytes the client sends (uploads).
    fn new(upstream_port: u16, downstream: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (armed, holes, stop) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (a, h, s) = (Arc::clone(&armed), Arc::clone(&holes), Arc::clone(&stop));
        listener.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                let Ok((client, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                };
                client.set_nonblocking(false).unwrap();
                let server = TcpStream::connect(("127.0.0.1", upstream_port)).unwrap();
                let dead = Arc::new(AtomicBool::new(false));
                for (from, to, watched) in [
                    (client.try_clone().unwrap(), server.try_clone().unwrap(), !downstream),
                    (server.try_clone().unwrap(), client.try_clone().unwrap(), downstream),
                ] {
                    let (a, h, s, dead) = (Arc::clone(&a), Arc::clone(&h), Arc::clone(&s), Arc::clone(&dead));
                    let upstream = server.try_clone().unwrap();
                    std::thread::spawn(move || pump(from, to, &upstream, watched, &a, &h, &s, &dead));
                }
            }
        });
        BlackHole { port, armed, holes, stop }
    }

    fn arm(&self, after_bytes: u64) {
        self.armed.store(after_bytes, Ordering::SeqCst);
    }

    fn holes(&self) -> u64 {
        self.holes.load(Ordering::SeqCst)
    }
}

impl Drop for BlackHole {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

#[allow(clippy::too_many_arguments)]
fn pump(
    mut from: TcpStream,
    mut to: TcpStream,
    upstream: &TcpStream,
    watched: bool,
    armed: &AtomicU64,
    holes: &AtomicU64,
    stop: &AtomicBool,
    dead: &AtomicBool,
) {
    from.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let mut buf = vec![0u8; 64 * 1024];
    let mut counted = 0u64;
    while !stop.load(Ordering::SeqCst) {
        if dead.load(Ordering::SeqCst) {
            // Neither read nor close: the peer's packets go nowhere and no FIN or RST ever comes back.
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let n = match from.read(&mut buf) {
            Ok(n) if n > 0 => n,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            // The server side was closed on purpose: the client must hear nothing of it.
            _ if dead.load(Ordering::SeqCst) => continue,
            _ => break,
        };
        let limit = armed.load(Ordering::SeqCst);
        if watched && limit > 0 {
            counted += n as u64;
            if counted >= limit && armed.compare_exchange(limit, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                dead.store(true, Ordering::SeqCst);
                holes.fetch_add(1, Ordering::SeqCst);
                let _ = upstream.shutdown(Shutdown::Both);
                continue;
            }
        }
        if dead.load(Ordering::SeqCst) || to.write_all(&buf[..n]).is_err() {
            continue;
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

/// A second fixture with its own trusted profile on `l`'s state (relay destination).
pub(super) struct Second {
    _server: Server,
    pub(super) root: PathBuf,
    pub(super) profile_id: String,
}

pub(super) fn second(l: &Live, extra: &[&str]) -> Second {
    let root = l.server_root.parent().unwrap().join(format!("server-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&root).unwrap();
    let server = start_server(&root, extra);
    let profile_id = add_profile(&l.state, server.1, false, Duration::from_secs(2));
    Second { _server: server, root, profile_id }
}

/// Logs in one pooled ssh2 session of `profile_id` now (the pool primes it in the background).
fn warm_ssh2(l: &Live, profile_id: &str) {
    crate::ssh::with_transfer_sftp(&l.state, profile_id, |_| Ok(())).unwrap();
}

pub(super) fn relay(l: &Live, dest_profile: &str, remote_dest_dir: &str, roots: Option<&McpLocalRoots>) -> TransferListItem {
    let request = RemoteRelayRequest {
        remote_paths: vec!["/f.bin".into()],
        remote_dest_dir: remote_dest_dir.into(),
        dest_profile_id: dest_profile.into(),
    };
    let response = super::queue::enqueue_remote_relay_for_profiles(l.observer(), Arc::clone(&l.state), &l.profile_id, request, roots);
    assert!(response.ok, "{:?}", response.error);
    let id = response.data.unwrap().remove(0).id;
    l.settle(&id)
}

/// Queues a remote URL upload of `url` to `remote_path` on `profile_id` (not through the enqueue, so the stored
/// source is whatever the test says) and starts the queue.
pub(super) fn start_url(l: &Live, profile_id: &str, remote_path: &str, url: &str) -> String {
    let mut item = l.other("remote_url", "u.bin", None, remote_path.into(), Some(url.into()), 0);
    item.profile_id = profile_id.into();
    app_db::upsert_transfer(&l.state.db_path, profile_id, &item, None, None).unwrap();
    super::maybe_start_next(l.observer(), Arc::clone(&l.state));
    item.id
}

fn data_of(len: usize) -> Vec<u8> {
    content().into_iter().cycle().take(len).collect()
}

/// Every error the transfer reported starts with `prefix`, and there was at least one.
fn assert_errors_start_with(l: &Live, id: &str, prefix: &str) {
    let errors = l.errors(id);
    assert!(!errors.is_empty() && errors.iter().all(|e| e.starts_with(prefix)), "want all errors to start with {prefix:?}: {errors:?}");
}

// ── Item 1: remote URL source limits ─────────────────────────────────────────

/// A source that stops sending after 1 MiB (connection kept open) fails each attempt within the data timeout with a
/// clear reason, the process stays idle while it waits, and an existing file at the destination is never touched.
#[test]
fn url_client_stream_from_a_dead_source_fails_with_a_clear_error_and_an_idle_cpu() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(2));
    std::fs::write(l.server_root.join("u.bin"), b"the user's file").unwrap();
    let (url, hanging) = http_source(Arc::new(content()), Source::HangAfter(MIB));
    let started = Instant::now();
    let id = start_url(&l, &l.profile_id, "/u.bin", &url);
    hanging.recv_timeout(Duration::from_secs(20)).expect("the source sent its first MiB");
    std::thread::sleep(Duration::from_millis(300));
    assert_idle_for(Duration::from_millis(1200), "waiting on a dead URL source");
    let row = l.settle(&id);
    assert_eq!(row.status, "permanently_failed", "{:?}", l.errors(&id));
    assert_errors_start_with(&l, &id, "The source URL sent no data for 2 s");
    assert!(started.elapsed() < Duration::from_secs(40), "each attempt bounded: {:?}", started.elapsed());
    assert_eq!(std::fs::read(l.server_root.join("u.bin")).unwrap(), b"the user's file", "the existing file is kept");
}

/// A source that trickles (a byte every 300 ms, so each read gets something) fails below the 1 KiB/s floor.
#[test]
fn url_client_stream_from_a_trickling_source_fails_with_a_clear_error() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(2));
    let (url, _trickling) = http_source(Arc::new(content()), Source::Trickle(64 * 1024));
    let started = Instant::now();
    let id = start_url(&l, &l.profile_id, "/u.bin", &url);
    let row = l.settle(&id);
    assert_eq!(row.status, "permanently_failed", "{:?}", l.errors(&id));
    assert_errors_start_with(&l, &id, "The source URL sent only ");
    assert!(l.errors(&id).iter().all(|e| e.contains("in the last 2 s (minimum 1 KiB/s)")), "{:?}", l.errors(&id));
    assert!(started.elapsed() < Duration::from_secs(50), "{:?}", started.elapsed());
}

/// A source that takes the request and never answers fails within the data timeout.
#[test]
fn url_client_stream_from_a_source_without_an_answer_fails_with_a_clear_error() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(2));
    let (url, _) = http_source(Arc::new(content()), Source::NoAnswer);
    let started = Instant::now();
    let id = start_url(&l, &l.profile_id, "/u.bin", &url);
    let row = l.settle(&id);
    assert_eq!(row.status, "permanently_failed", "{:?}", l.errors(&id));
    assert_errors_start_with(&l, &id, "The source URL did not answer within 2 s");
    assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
}

/// The fetch on the server (curl) whose source goes dead after 64 KiB is ended after the data timeout, without a
/// busy wait, and the client stream then completes the upload.
#[test]
fn url_server_side_fetch_from_a_dead_source_is_bounded_and_the_client_stream_completes() {
    let _pin = pinned("russh");
    let l = live(&["--fake-url-tool", "hang"], true, Duration::from_secs(2));
    let data = Arc::new(content());
    let (url, _) = http_source(Arc::clone(&data), Source::Full);
    let started = Instant::now();
    let id = start_url(&l, &l.profile_id, "/u.bin", &url);
    std::thread::sleep(Duration::from_millis(800)); // the fake curl wrote its 64 KiB and hangs
    assert_idle_for(Duration::from_millis(1000), "polling a server-side fetch that hangs");
    let row = l.settle(&id);
    assert_eq!(row.status, "completed", "{:?}; errors {:?}", row.error, l.errors(&id));
    assert_eq!(row.attempts, 0, "{:?}", l.errors(&id));
    assert!(started.elapsed() >= Duration::from_secs(2), "the server-side fetch ran first: {:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    assert!(std::fs::read(l.server_root.join("u.bin")).unwrap() == *data, "byte-identical");
}

// ── Item 2: checks when a relay or remote URL item starts ────────────────────

/// A stored source URL that does not pass `validate_and_sanitize_remote_url` ends at once, for good.
#[test]
fn url_item_whose_stored_source_is_invalid_fails_permanently_at_start() {
    let _pin = pinned("russh");
    let l = live(&[], false, Duration::from_secs(2));
    let id = start_url(&l, &l.profile_id, "/u.bin", "ftp://example.com/u.bin");
    let row = l.settle(&id);
    assert_eq!(row.status, "permanently_failed");
    assert_eq!(row.attempts, 0, "not retried: {:?}", l.errors(&id));
    assert!(row.error.as_deref().unwrap_or_default().starts_with("Invalid source URL: "), "{:?}", row.error);
}

/// Items an AI assistant queued (MCP roots stored) are checked against the remote roots when they start: a
/// destination outside the root now ends for good with the reason and nothing is written. A new nested folder inside
/// the root is fine, and a GUI relay is not checked.
#[test]
fn mcp_relay_and_url_items_outside_the_remote_root_fail_permanently_at_start() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, Duration::from_secs(2));
    let data = content();
    l.put("down", &data); // A's /f.bin
    let b = second(&l, &[]);
    std::fs::create_dir_all(b.root.join("in")).unwrap();
    let policy = ProfileMcpPolicy {
        access_mode: McpAccessMode::ReadWriteNoDelete,
        allowed_remote_root: Some("/in".into()),
        allowed_local_root: None,
    };
    set_profile_policy(&l.state.db_path, &b.profile_id, &policy).unwrap();
    let roots = McpLocalRoots { profile_root: None, app_root: Some(l.local.to_string_lossy().into_owned()) };

    let row = relay(&l, &b.profile_id, "/out", Some(&roots));
    assert_eq!(row.status, "permanently_failed", "{:?}", row.error);
    assert_eq!(row.attempts, 0);
    assert!(row.error.as_deref().unwrap_or_default().contains("violates remote chroot jail"), "{:?}", row.error);
    assert!(!b.root.join("out/f.bin").exists(), "nothing written outside the root");

    let row = relay(&l, &b.profile_id, "/in/new/deeper", Some(&roots));
    assert_eq!(row.status, "completed", "nested new folders inside the root: {:?}", row.error);
    assert!(std::fs::read(b.root.join("in/new/deeper/f.bin")).unwrap() == data);

    let row = relay(&l, &b.profile_id, "/gui", None);
    assert_eq!(row.status, "completed", "a GUI relay is not checked: {:?}", row.error);

    let (url, _) = http_source(Arc::new(data.clone()), Source::Full);
    let request = RemoteUrlUploadRequest {
        url,
        remote_dir: "/out".into(),
        filename: Some("u.bin".into()),
        http_auth_username: None,
        http_auth_password: None,
        custom_headers: None,
        prefer_server_exec: None,
    };
    let response = super::queue::enqueue_remote_url_for_profile(l.observer(), Arc::clone(&l.state), &b.profile_id, request, Some(&roots));
    assert!(response.ok, "{:?}", response.error);
    let row = l.settle(&response.data.unwrap().id);
    assert_eq!(row.status, "permanently_failed", "{:?}", row.error);
    assert_eq!(row.attempts, 0);
    assert!(row.error.as_deref().unwrap_or_default().contains("violates remote chroot jail"), "{:?}", row.error);
    assert!(!b.root.join("out/u.bin").exists());
}

/// The host-key pins of both servers are read again when a relay or URL upload starts, not only at connect: a pin
/// removed after the pools logged in, or a pin that no longer matches the pooled session's key, ends the item for good.
#[test]
fn relay_and_url_items_recheck_the_host_key_pins_at_start() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, Duration::from_secs(2));
    let data = content();
    l.put("down", &data);
    let b = second(&l, &[]);
    warm_ssh2(&l, &l.profile_id);
    warm_ssh2(&l, &b.profile_id);
    let host_id = |port: u16| app_db::canonical_host_key_id("127.0.0.1", port);
    let a_id = host_id(app_db::list_profiles(&l.state.db_path).unwrap().into_iter().find(|p| p.id == l.profile_id).unwrap().port as u16);
    let b_id = host_id(b._server.1);

    // The source's pin is removed (Known Hosts) after its pool logged in.
    let a_pin = crate::host_key_policy::load_pins(&l.state.db_path, &a_id).unwrap().remove(0);
    crate::host_key_policy::remove(&l.state.db_path, &a_id, a_pin.key_type.as_deref(), &a_pin.fingerprint).unwrap();
    let row = relay(&l, &b.profile_id, "/one", None);
    assert_eq!(row.status, "permanently_failed", "{:?}", row.error);
    assert_eq!(row.attempts, 0);
    assert!(row.error.as_deref().unwrap_or_default().contains("no trusted host key"), "{:?}", row.error);
    assert!(!b.root.join("one/f.bin").exists());
    let a_key = crate::host_key_policy::ReceivedKey { key_type: a_pin.key_type.as_deref().unwrap(), sha256: &a_pin.fingerprint, md5: None };
    crate::host_key_policy::add_new(&l.state.db_path, &a_id, &a_key, crate::host_key_policy::SOURCE_KNOWN_HOSTS).unwrap();

    // The destination's pin is replaced by another key: the pooled session's key no longer matches.
    let b_pin = crate::host_key_policy::load_pins(&l.state.db_path, &b_id).unwrap().remove(0);
    crate::host_key_policy::remove(&l.state.db_path, &b_id, b_pin.key_type.as_deref(), &b_pin.fingerprint).unwrap();
    let other = "ab".repeat(32);
    let b_key = crate::host_key_policy::ReceivedKey { key_type: b_pin.key_type.as_deref().unwrap(), sha256: &other, md5: None };
    crate::host_key_policy::add_new(&l.state.db_path, &b_id, &b_key, crate::host_key_policy::SOURCE_KNOWN_HOSTS).unwrap();
    let row = relay(&l, &b.profile_id, "/two", None);
    assert_eq!(row.status, "permanently_failed", "{:?}", row.error);
    assert_eq!(row.attempts, 0);
    assert!(row.error.as_deref().unwrap_or_default().contains("HOST_KEY_MISMATCH"), "{:?}", row.error);
    assert!(!b.root.join("two/f.bin").exists());

    // The same for a remote URL upload to the destination.
    let (url, _) = http_source(Arc::new(data), Source::Full);
    let id = start_url(&l, &b.profile_id, "/u.bin", &url);
    let row = l.settle(&id);
    assert_eq!(row.status, "permanently_failed", "{:?}", row.error);
    assert_eq!(row.attempts, 0);
    assert!(row.error.as_deref().unwrap_or_default().contains("HOST_KEY_MISMATCH"), "{:?}", row.error);
    assert!(!b.root.join("u.bin").exists());
}

// ── Item 3: ssh2 single-file engines on a dead network ───────────────────────

/// The network goes dead mid-file (no FIN, no RST). The ssh2 engine must give up by itself (on Windows the
/// watchdog's socket shutdown does not wake a blocked libssh2 call), and the retry completes byte-identical.
fn dead_network_is_reset_and_retried(direction: &str, extra: &[&str], engine: &str) {
    let mut l = live(extra, false, Duration::from_secs(2));
    let hole = BlackHole::new(l.server_port(), direction == "down");
    l.profile_id = add_profile(&l.state, hole.port, false, Duration::from_secs(2));
    let data = content();
    let dest = l.put(direction, &data);
    hole.arm(MIB as u64);
    let started = Instant::now();
    let id = l.start(direction);
    assert_reset_once_and_completed(&l, &id, started);
    assert_eq!(hole.holes(), 1, "the transfer's connection went dead once");
    assert!(l.engines(&id).contains(&engine.to_string()), "{:?}", l.engines(&id));
    assert!(std::fs::read(dest).unwrap() == data, "byte-identical");
}

#[test]
fn ssh2_single_upload_on_a_dead_network_is_reset_and_retried() {
    let _pin = pinned("ssh2");
    dead_network_is_reset_and_retried("up", &[], "sftp_single");
}

/// The pipelined download meets SSH_FX_OP_UNSUPPORTED once and falls back to the legacy single-stream download,
/// whose connection then goes dead.
#[test]
fn ssh2_legacy_download_on_a_dead_network_is_reset_and_retried() {
    let _pin = pinned("ssh2");
    dead_network_is_reset_and_retried(
        "down",
        &["--fail-read-unsupported-after-bytes", "1", "--fail-read-unsupported-times", "1"],
        "sftp_single",
    );
}

// ── Item 4: ssh2 writes through a small channel window (Dropbear: 24 KiB) ────

const WINDOW: &[&str] = &["--channel-window", "24576"];

fn assert_clean(l: &Live, row: &TransferListItem) {
    assert_eq!(row.status, "completed", "{:?}; errors {:?}", row.error, l.errors(&row.id));
    assert_eq!(row.attempts, 0, "no retry: {:?}", l.errors(&row.id));
    assert!(l.errors(&row.id).is_empty(), "{:?}", l.errors(&row.id));
}

#[test]
fn remote_copy_through_a_small_channel_window_completes_single_and_parallel() {
    let _pin = pinned("ssh2");
    let l = live(WINDOW, false, Duration::from_secs(2));
    for (len, name, engine) in [(SIZE, "c4.bin", "sftp_single"), (17 * MIB, "c17.bin", "sftp_range_parallel")] {
        let data = data_of(len);
        std::fs::write(l.server_root.join("src.bin"), &data).unwrap();
        let id = l.start_item(l.other("remote_copy", name, None, format!("/{name}"), Some("/src.bin".into()), len as u64));
        let row = l.settle(&id);
        assert_clean(&l, &row);
        assert_eq!(l.engines(&id).last(), Some(&engine.to_string()), "{:?}", l.engines(&id));
        assert!(std::fs::read(l.server_root.join(name)).unwrap() == data, "{name} byte-identical");
    }
}

#[test]
fn ssh2_relay_into_a_small_channel_window_completes_single_and_parallel() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, Duration::from_secs(2));
    let b = second(&l, WINDOW);
    for (len, dir, engine) in [(SIZE, "/r4", "relay_single"), (17 * MIB, "/r17", "relay_range_parallel")] {
        let data = data_of(len);
        l.put("down", &data);
        let row = relay(&l, &b.profile_id, dir, None);
        assert_clean(&l, &row);
        assert_eq!(l.engines(&row.id).last(), Some(&engine.to_string()), "{:?}", l.engines(&row.id));
        assert!(std::fs::read(b.root.join(&dir[1..]).join("f.bin")).unwrap() == data, "{dir} byte-identical");
    }
}

/// The editor's save (`sftp_write_file`, a fresh session) and the text write on the primary session
/// (`remote_write_text`) through a 24 KiB window.
#[test]
fn text_writes_through_a_small_channel_window_complete() {
    let _pin = pinned("ssh2");
    let l = live(WINDOW, false, Duration::from_secs(2));
    let text: String = (0..100 * 1024).map(|i| (b'a' + (i % 26) as u8) as char).collect();

    let saved = crate::ssh::sftp_write_file(&l.state.db_path, &l.profile_id, "/w.txt", &text);
    assert!(saved.ok, "{:?}", saved.error);
    assert_eq!(std::fs::read_to_string(l.server_root.join("w.txt")).unwrap(), text);

    let port = app_db::list_profiles(&l.state.db_path).unwrap().into_iter().find(|p| p.id == l.profile_id).unwrap().port;
    let open: crate::models::ConnectionOpenInput = serde_json::from_value(serde_json::json!({
        "profile": {"id": format!("p-r33-{}", uuid::Uuid::new_v4().simple()), "name": "r33", "host": "127.0.0.1", "port": port,
                    "username": "user", "authKind": "password", "defaultRemotePath": "/", "protocol": "sftp"},
        "secret": {"password": "pass"},
        "fingerprint": null,
    }))
    .unwrap();
    let opened = crate::ssh::connection_open(&l.state, open);
    assert!(opened.ok, "{:?}", opened.error);
    let written = crate::ssh::remote_write_text(&l.state, "/t.txt", &text);
    assert!(written.ok, "{:?}", written.error);
    assert_eq!(std::fs::read_to_string(l.server_root.join("t.txt")).unwrap(), text);
}

/// After a break the next folder action must not wait for a new login, and what is dead is not kept.
#[test]
fn one_idle_login_stays_ready_as_long_as_the_server_answers() {
    let _pin = pinned("ssh2");
    let l = live(&[], false, Duration::from_secs(30));
    let pool = crate::ssh::ensure_session_pool(&l.state, &l.profile_id).unwrap();
    let old = || std::time::Instant::now().checked_sub(Duration::from_secs(280)).unwrap();
    let logins = || pool.state.lock().unwrap().total;
    // The login made ahead for this pool.
    let ready = (0..200).any(|_| pool.state.lock().unwrap().idle.len() == 1 || { std::thread::sleep(Duration::from_millis(50)); false });
    assert!(ready);
    let (mut first, mut second) = (crate::ssh::checkout_pooled_session(&pool).unwrap(), crate::ssh::checkout_pooled_session(&pool).unwrap());
    (first.created_at, second.created_at) = (old(), old());
    crate::ssh::return_pooled_session(&pool, first).unwrap();
    crate::ssh::return_pooled_session(&pool, second).unwrap();
    assert_eq!(logins(), 2);
    crate::ssh::maintain_session_pool(&pool);
    assert_eq!(logins(), 1, "one is enough");
    let mut kept = crate::ssh::checkout_pooled_session(&pool).unwrap();
    assert!(kept.created_at.elapsed() < Duration::from_secs(60), "it was asked and may be used for another while");
    assert_eq!(logins(), 1, "no new login");
    kept.created_at = old();
    crate::ssh::return_pooled_session(&pool, kept).unwrap();
    drop(l);
    crate::ssh::maintain_session_pool(&pool);
    assert_eq!(logins(), 0, "the server is gone");
}
