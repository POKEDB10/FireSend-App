//! FTP and FTPS (RFC 959, 3659, 4217), passive mode only. One control connection does one thing at a time, so the
//! store keeps several; it learns from the first refused login how many the server allows.

use super::{clean_path, join, not_root, tls, Abilities, Entry, RemoteError, RemoteStore, Result, Sink, BLOCK};
use crate::sftp_pipeline::{name_from_bytes, name_to_bytes};
use rustls::pki_types::ServerName;
use secrecy::ExposeSecret;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    /// Everything, the password too, can be read on the way.
    None,
    /// AUTH TLS on the normal port; a server that refuses it gets no password.
    Explicit,
    /// TLS from the first byte (port 990).
    Implicit,
}

pub struct Ftp {
    host: String,
    port: u16,
    user: String,
    password: secrecy::SecretString,
    security: Security,
    tls: Option<tls::Tls>,
    stall: Duration,
    pool: Arc<Mutex<Pool>>,
    freed: Condvar,
    /// How often commands sent ahead went wrong (`slower`).
    one_by_one: AtomicU8,
    /// It says nothing when a data connection is closed early, so its control connection is lost each time.
    silent: AtomicBool,
}

const NEEDS_TLS13: &str = "The server accepts no TLS version that FireSend offered";

/// How long more than one connection stays open unused. Many servers allow a few per address, and other programs need
/// some, too: after an upload with all of them, nobody else came in for half a minute.
const SPARE: Duration = Duration::from_secs(5);

/// Closes the spare connections, until one or none is left.
fn tidy(pool: std::sync::Weak<Mutex<Pool>>) {
    loop {
        std::thread::sleep(SPARE / 5);
        let Some(pool) = pool.upgrade() else { return };
        let mut pool = pool.lock().expect("no panic while held");
        // The one used last is at the end.
        let spare = pool.idle.len().saturating_sub(1);
        let old = pool.idle[..spare].iter().take_while(|(_, since)| since.elapsed() >= SPARE).count();
        let closed: Vec<_> = pool.idle.drain(..old).collect();
        pool.open -= closed.len();
        pool.tidying = pool.idle.len() > 1;
        let goes_on = pool.tidying;
        drop(pool);
        drop(closed);
        if !goes_on {
            return;
        }
    }
}

#[derive(Default)]
struct Pool {
    idle: Vec<(Control, Instant)>,
    open: usize,
    /// A thread is closing the spare ones.
    tidying: bool,
    /// How many connections the server allows, and when it refused one more. Asked again after a minute: it may have
    /// been a hiccup.
    limit: Option<(usize, Instant)>,
}

enum Line {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Line {
    fn tcp(&self) -> &TcpStream {
        match self {
            Self::Plain(s) => s,
            Self::Tls(s) => &s.sock,
        }
    }
}

impl Read for Line {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Line {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

struct Control {
    line: Line,
    peer: IpAddr,
    tls: Option<Arc<rustls::ClientConfig>>,
    unread: Vec<u8>,
    dir: String,
    has_mlst: bool,
    no_epsv: bool,
}

struct Reply {
    code: u16,
    lines: Vec<Vec<u8>>,
}

impl Reply {
    fn text(&self) -> String {
        let last = self.lines.last().map(|l| name_from_bytes(l.clone())).unwrap_or_default();
        last.chars().filter(|c| !c.is_control()).take(300).collect::<String>().trim().to_owned()
    }
    fn refusal(&self) -> RemoteError {
        match self.code {
            // 4xx: the same command may work later. 452 is a full disk: that one does not pass by itself.
            452 | 552 => RemoteError::Refused(format!("The server's disk is full: {}", self.text())),
            400..=499 => RemoteError::Temporary(format!("The server answered: {} {}", self.code, self.text())),
            // vsftpd's last words before it closes the connection: nothing was refused.
            500 if self.text().starts_with("OOPS") => RemoteError::Temporary(format!("The server answered: {} {}", self.code, self.text())),
            _ => RemoteError::Refused(format!("The server answered: {} {}", self.code, self.text())),
        }
    }
}

fn line_problem(err: std::io::Error) -> RemoteError {
    RemoteError::Temporary(match err.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => "The server did not answer in time".into(),
        ErrorKind::UnexpectedEof => "The server closed the connection".into(),
        _ => format!("Connection problem: {err}"),
    })
}

fn dial(addr: SocketAddr, stall: Duration) -> Result<TcpStream> {
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(20)).map_err(line_problem)?;
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(Some(stall));
    let _ = tcp.set_write_timeout(Some(stall));
    // A router forgets a control connection that is silent during a long transfer.
    let _ = socket2::SockRef::from(&tcp).set_tcp_keepalive(&socket2::TcpKeepalive::new().with_time(Duration::from_secs(45)));
    Ok(tcp)
}

impl Control {
    fn read_line(&mut self) -> Result<Vec<u8>> {
        loop {
            if let Some(at) = self.unread.iter().position(|b| *b == b'\n') {
                let mut line: Vec<u8> = self.unread.drain(..=at).collect();
                while line.last().is_some_and(|b| matches!(b, b'\r' | b'\n')) {
                    line.pop();
                }
                return Ok(line);
            }
            if self.unread.len() > 64 << 10 {
                return Err(RemoteError::Temporary("The server's answer is too long".into()));
            }
            let mut buf = [0u8; 4096];
            match self.line.read(&mut buf).map_err(line_problem)? {
                0 => return Err(RemoteError::Temporary("The server closed the connection".into())),
                n => self.unread.extend_from_slice(&buf[..n]),
            }
        }
    }

    /// One answer; "211-…" goes on until "211 …".
    fn reply(&mut self) -> Result<Reply> {
        let first = self.read_line()?;
        let code = std::str::from_utf8(first.get(..3).unwrap_or(b"")).ok().and_then(|c| c.parse::<u16>().ok());
        let Some(code) = code.filter(|c| (100..600).contains(c)) else {
            return Err(RemoteError::Temporary("This server does not answer like an FTP server".into()));
        };
        let end = format!("{code} ").into_bytes();
        let more = first.get(3) == Some(&b'-');
        let mut lines = vec![first.get(4..).unwrap_or(b"").to_vec()];
        if more {
            loop {
                let line = self.read_line()?;
                if line.starts_with(&end) || line == end[..3] {
                    lines.push(line.get(4..).unwrap_or(b"").to_vec());
                    break;
                }
                if lines.len() > 1000 {
                    return Err(RemoteError::Temporary("The server's answer is too long".into()));
                }
                lines.push(line);
            }
        }
        Ok(Reply { code, lines })
    }

    /// Several commands go out together; then as many replies must be read.
    fn say<S: AsRef<str>>(&mut self, commands: &[S]) -> Result<()> {
        let mut bytes = Vec::new();
        for command in commands {
            let command = name_to_bytes(command.as_ref());
            // `clean_path` keeps these out of paths; a user name or password could still carry them.
            if command.iter().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
                return Err(RemoteError::Refused("A line break is not allowed here".into()));
            }
            bytes.extend_from_slice(&command);
            bytes.extend_from_slice(b"\r\n");
        }
        self.line.write_all(&bytes).and_then(|()| self.line.flush()).map_err(line_problem)
    }

    fn ask(&mut self, command: &str) -> Result<Reply> {
        self.say(&[command])?;
        self.reply()
    }

    /// Any 2xx answer, or the refusal.
    fn must(&mut self, command: &str) -> Result<Reply> {
        let reply = self.ask(command)?;
        if (200..300).contains(&reply.code) { Ok(reply) } else { Err(reply.refusal()) }
    }

    /// Asks even when the connection is in that folder: it may be gone by now, and a server lists such a folder as empty.
    fn enter_again(&mut self, dir: &str) -> Result<()> {
        self.dir.clear();
        self.enter(dir)
    }

    fn enter(&mut self, dir: &str) -> Result<()> {
        if self.dir == dir {
            return Ok(());
        }
        let reply = self.ask(&format!("CWD {dir}"))?;
        if !(200..300).contains(&reply.code) {
            return Err(if reply.code == 550 { RemoteError::NotFound } else { reply.refusal() });
        }
        self.dir = dir.to_owned();
        Ok(())
    }

    /// The address for the next data connection. The server's own idea of its address is ignored: behind a router it is
    /// wrong, and a hostile server could point us at another machine.
    fn passive(&mut self) -> Result<SocketAddr> {
        if !self.no_epsv {
            let reply = self.ask("EPSV")?;
            if reply.code == 229 {
                let text = reply.text();
                let port = text.rsplit_once('(').and_then(|(_, r)| r.trim_matches(|c: char| !c.is_ascii_digit()).parse().ok());
                return port.map(|p| SocketAddr::new(self.peer, p)).ok_or_else(|| reply.refusal());
            }
            self.no_epsv = true;
        }
        let reply = self.must("PASV")?;
        let port = passive_port(&reply.text()).ok_or_else(|| reply.refusal())?;
        Ok(SocketAddr::new(self.peer, port))
    }
}

/// "Entering Passive Mode (h1,h2,h3,h4,p1,p2)", with or without the brackets.
fn passive_port(text: &str) -> Option<u16> {
    let numbers: Vec<u16> = text.split(|c: char| !c.is_ascii_digit() && c != ',').filter(|p| p.matches(',').count() == 5).flat_map(|p| p.split(',')).map(|n| n.parse().unwrap_or(999)).collect();
    (numbers.len() == 6 && numbers.iter().all(|n| *n < 256)).then(|| numbers[4] * 256 + numbers[5])
}

impl Ftp {
    pub fn new(host: &str, port: u16, user: &str, password: secrecy::SecretString, security: Security, tls: Option<tls::Tls>, stall: Duration) -> Result<Self> {
        if security != Security::None && tls.is_none() {
            return Err(RemoteError::Refused("TLS is not set up".into()));
        }
        let user = if user.is_empty() { "anonymous" } else { user };
        Ok(Self { host: host.to_owned(), port, user: user.to_owned(), password, security, tls, stall, pool: Arc::default(), freed: Condvar::new(), one_by_one: Default::default(), silent: Default::default() })
    }

    /// `config` belongs to one control connection: its data connections must resume exactly that TLS session
    /// (vsftpd and ProFTPD demand it), never the one of a neighbour.
    fn wrap(&self, config: &Option<Arc<rustls::ClientConfig>>, tcp: TcpStream) -> Result<Line> {
        let config = config.clone().ok_or_else(|| RemoteError::Refused("TLS is not set up".into()))?;
        let name = ServerName::try_from(self.host.clone()).map_err(|_| RemoteError::Refused(format!("Not a server name: {}", self.host)))?;
        let mut session = rustls::ClientConnection::new(config, name).map_err(|err| RemoteError::Refused(format!("TLS: {err}")))?;
        let mut tcp = tcp;
        while session.is_handshaking() {
            session.complete_io(&mut tcp).map_err(|err| match err.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) {
                Some(rustls::Error::AlertReceived(rustls::AlertDescription::ProtocolVersion)) => RemoteError::Refused(NEEDS_TLS13.into()),
                Some(why) => self.tls.as_ref().and_then(tls::Tls::refusal).unwrap_or_else(|| RemoteError::Refused(format!("The secure connection failed: {why}"))),
                None => line_problem(err),
            })?;
        }
        Ok(Line::Tls(Box::new(rustls::StreamOwned::new(session, tcp))))
    }

    /// Data connections must resume the control connection's TLS session. A TLS 1.3 ticket does that once and ProFTPD
    /// sends no new ones, so it refused the fourth transfer; a TLS 1.2 session can be resumed any number of times.
    fn login(&self) -> Result<Control> {
        match self.login_with(self.tls.as_ref().map(|tls| &tls.config12)) {
            Err(RemoteError::Refused(why)) if why == NEEDS_TLS13 => self.login_with(self.tls.as_ref().map(|tls| &tls.config)),
            done => done,
        }
    }

    fn login_with(&self, config: Option<&rustls::ClientConfig>) -> Result<Control> {
        let addrs: Vec<SocketAddr> = (self.host.as_str(), self.port).to_socket_addrs().map_err(|err| RemoteError::Temporary(format!("Server not found: {err}")))?.collect();
        let mut tcp = Err(RemoteError::Temporary("Server not found".into()));
        for addr in &addrs {
            tcp = dial(*addr, self.stall);
            if tcp.is_ok() {
                break;
            }
        }
        let tcp = tcp?;
        let peer = tcp.peer_addr().map_err(line_problem)?.ip();
        let tls = config.map(|config| {
            let mut config = config.clone();
            config.resumption = rustls::client::Resumption::in_memory_sessions(8);
            Arc::new(config)
        });
        let line = if self.security == Security::Implicit { self.wrap(&tls, tcp)? } else { Line::Plain(tcp) };
        let mut c = Control { line, peer, tls, unread: Vec::new(), dir: String::new(), has_mlst: false, no_epsv: false };
        let hello = c.reply()?;
        if hello.code != 220 {
            return Err(hello.refusal());
        }
        if self.security == Security::Explicit {
            let answer = c.ask("AUTH TLS")?;
            if answer.code != 234 {
                return Err(RemoteError::Refused(format!("The server does not offer a secure connection: {}", answer.text())));
            }
            // Anything already here was sent before the encryption by someone on the way.
            if !c.unread.is_empty() {
                return Err(RemoteError::Refused("The server sent data before the secure connection was ready".into()));
            }
            c.line = match c.line {
                Line::Plain(tcp) => self.wrap(&c.tls, tcp)?,
                tls => tls,
            };
        }
        let mut answer = c.ask(&format!("USER {}", self.user))?;
        if answer.code == 331 {
            answer = c.ask(&format!("PASS {}", self.password.expose_secret()))?;
        }
        if !(200..300).contains(&answer.code) {
            // Some servers repeat what they were sent, and this text goes into the log.
            let password = self.password.expose_secret();
            let hidden = |text: String| if password.is_empty() { text } else { text.replace(password, "***") };
            return Err(match answer.refusal() {
                _ if answer.code == 530 => RemoteError::SignIn(hidden(answer.text())),
                RemoteError::Refused(why) => RemoteError::Refused(hidden(why)),
                RemoteError::Temporary(why) => RemoteError::Temporary(hidden(why)),
                other => other,
            });
        }
        if self.security != Security::None {
            c.must("PBSZ 0")?;
            c.must("PROT P")?;
        }
        let features = c.ask("FEAT")?;
        if features.code == 211 {
            let has = |name: &str| features.lines.iter().any(|l| String::from_utf8_lossy(l).trim().to_ascii_uppercase().starts_with(name));
            c.has_mlst = has("MLST");
            if has("UTF8") {
                c.ask("OPTS UTF8 ON")?;
            }
        }
        c.must("TYPE I")?;
        Ok(c)
    }

    fn take(&self) -> Result<Control> {
        let mut pool = self.pool.lock().expect("no panic while held");
        let until = Instant::now() + self.stall;
        loop {
            if let Some((mut control, since)) = pool.idle.pop() {
                if since.elapsed() < Duration::from_secs(20) {
                    return Ok(control);
                }
                drop(pool);
                // The server may have closed it meanwhile.
                if control.must("NOOP").is_ok() {
                    return Ok(control);
                }
                drop(control);
                pool = self.pool.lock().expect("no panic while held");
                pool.open -= 1;
                continue;
            }
            if pool.limit.is_none_or(|(limit, since)| pool.open < limit || since.elapsed() > Duration::from_secs(60)) {
                pool.open += 1;
                drop(pool);
                let made = self.login();
                pool = self.pool.lock().expect("no panic while held");
                let err = match made {
                    Ok(control) => return Ok(control),
                    Err(err) => err,
                };
                pool.open -= 1;
                // The same sign-in works on another connection: the server means "too many", not "wrong password".
                if pool.open == 0 || !matches!(err, RemoteError::SignIn(_) | RemoteError::Temporary(_)) {
                    return Err(err);
                }
                pool.limit = Some((pool.open, Instant::now()));
                continue; // a connection may have come back during the login, and nobody will say so again
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(RemoteError::Temporary("The server allows no more connections".into()));
            }
            pool = self.freed.wait_timeout(pool, left).expect("no panic while held").0;
        }
    }

    /// Runs `step` on a connection of its own. After a problem with the line the connection is closed, never used again.
    fn on<T>(&self, step: impl FnOnce(&mut Control) -> Result<T>) -> Result<T> {
        let mut control = self.take()?;
        let result = step(&mut control);
        let mut pool = self.pool.lock().expect("no panic while held");
        if matches!(result, Ok(_) | Err(RemoteError::NotFound | RemoteError::Exists | RemoteError::Refused(_) | RemoteError::NoResume | RemoteError::NoParts)) {
            pool.idle.push((control, Instant::now()));
        } else {
            pool.open -= 1;
        }
        if pool.idle.len() > 1 && !pool.tidying {
            pool.tidying = true;
            let weak = Arc::downgrade(&self.pool);
            std::thread::spawn(move || tidy(weak));
        }
        // The page asks every half minute whether the server is there, so this also happens while nothing else does.
        let before = pool.idle.len();
        pool.idle.retain(|(_, since)| since.elapsed() < Duration::from_secs(30));
        pool.open -= before - pool.idle.len();
        drop(pool);
        self.freed.notify_one();
        result
    }

    /// Opens the data connection, then says `command`. Any other command after REST makes some servers forget it, so it
    /// comes last.
    fn data(&self, c: &mut Control, from: u64, command: &str) -> Result<Line> {
        let addr = c.passive()?;
        // The server takes the connection when it has read the command: both can be on their way at once.
        if from == 0 && self.may_batch() {
            c.say(&[command])?;
            let tcp = match dial(addr, self.stall) {
                Ok(tcp) => tcp,
                Err(err) => {
                    // A server that refuses the command ("no such file") may close its door before we get there.
                    let _ = c.line.tcp().set_read_timeout(Some(Duration::from_secs(5)));
                    let reply = c.reply().map_err(|_| self.slower(err.clone()))?;
                    let _ = c.line.tcp().set_read_timeout(Some(self.stall));
                    return Err(match reply.code {
                        550 => RemoteError::NotFound,
                        500..=599 => reply.refusal(),
                        _ => self.slower(err),
                    });
                }
            };
            let reply = c.reply().map_err(|err| self.slower(err))?;
            if reply.code == 425 {
                return Err(self.slower(reply.refusal()));
            }
            return self.data_line(c, tcp, &reply);
        }
        let tcp = dial(addr, self.stall)?;
        if from > 0 && c.ask(&format!("REST {from}"))?.code != 350 {
            return Err(RemoteError::NoParts);
        }
        let reply = c.ask(command)?;
        // Some say only now that they cannot begin there.
        if from > 0 && (500..600).contains(&reply.code) {
            return Err(RemoteError::NoResume);
        }
        self.data_line(c, tcp, &reply)
    }

    fn data_line(&self, c: &Control, tcp: TcpStream, reply: &Reply) -> Result<Line> {
        if !(100..200).contains(&reply.code) {
            return Err(if reply.code == 550 { RemoteError::NotFound } else { reply.refusal() });
        }
        // The control connection waits for "226", so a problem here leaves it unusable: `Temporary` closes it.
        if self.security == Security::None { Ok(Line::Plain(tcp)) } else { self.wrap(&c.tls, tcp).map_err(|err| RemoteError::Temporary(err.to_string())) }
    }

    /// Whether this server is sent several commands before its first answer.
    fn may_batch(&self) -> bool {
        self.one_by_one.load(Ordering::Relaxed) < 2
    }

    /// Something sent ahead went wrong: the line, or a server that needs one command after the other. After the second
    /// time it gets them that way. `Temporary` ends this control connection, whose answers no longer fit.
    fn slower(&self, err: RemoteError) -> RemoteError {
        self.one_by_one.fetch_add(1, Ordering::Relaxed);
        RemoteError::Temporary(err.to_string())
    }

    /// After a data connection was closed early the server says so in one answer or two. "NOOP" shows where they end, and
    /// this connection can be used again: a new sign-in for each piece of a file would take longer than the piece.
    fn settled(&self, c: &mut Control) -> Result<()> {
        if self.silent.load(Ordering::Relaxed) {
            return Err(RemoteError::Temporary("The server does not say when it has stopped".into()));
        }
        let _ = c.line.tcp().set_read_timeout(Some(Duration::from_secs(5).min(self.stall)));
        let told = (|| {
            c.reply()?;
            c.say(&["NOOP"])?;
            for _ in 0..3 {
                if c.reply()?.code == 200 {
                    return Ok(());
                }
            }
            Err(RemoteError::Temporary("The server's answers do not fit".into()))
        })();
        let _ = c.line.tcp().set_read_timeout(Some(self.stall));
        self.silent.fetch_or(told.is_err(), Ordering::Relaxed);
        told
    }

    fn done(c: &mut Control) -> Result<()> {
        let reply = c.reply()?;
        if (200..300).contains(&reply.code) { Ok(()) } else { Err(reply.refusal()) }
    }

    fn is_dir(c: &mut Control, path: &str) -> Result<bool> {
        match c.enter_again(path) {
            Ok(()) => Ok(true),
            Err(RemoteError::Temporary(why)) => Err(RemoteError::Temporary(why)),
            Err(_) => Ok(false),
        }
    }

    /// What an MLST answer says.
    fn told(reply: &Reply, path: &str) -> Option<(Kind, Entry)> {
        let line = reply.lines.iter().map(|l| name_from_bytes(l.clone())).find(|l| l.contains('=') && l.contains(';'))?;
        let (_, kind, entry) = facts(&line)?;
        Some((kind, Entry { name: path.rsplit('/').next().unwrap_or("").to_owned(), path: path.to_owned(), ..entry }))
    }

    /// `look` for many paths with the same questions, a batch of them at a time: one after the other, each would wait for
    /// a round trip or three. What a batch does not settle is looked at by itself.
    fn look_many(c: &mut Control, paths: &[String]) -> Result<Vec<Result<Entry>>> {
        let mut found: Vec<Option<Result<Entry>>> = vec![None; paths.len()];
        let mut next = 0;
        while next < paths.len() {
            // Both sides must be able to put down what they say: while the server cannot, it stops reading.
            let mut bytes = 0;
            let batch: Vec<usize> = (next..paths.len()).take(100).take_while(|&n| { bytes += paths[n].len() + 16; n == next || bytes < 16_000 }).collect();
            next += batch.len();
            if c.has_mlst {
                c.say(&batch.iter().map(|&n| format!("MLST {}", paths[n])).collect::<Vec<_>>())?;
                for &n in &batch {
                    let reply = c.reply()?;
                    found[n] = match Self::told(&reply, &paths[n]).filter(|_| reply.code == 250) {
                        Some((Kind::Dir | Kind::Itself, entry)) => Some(Ok(Entry { is_dir: true, ..entry })),
                        Some((Kind::File, entry)) if !entry.no_size => Some(Ok(Entry { is_dir: false, ..entry })),
                        _ => (reply.code == 550).then_some(Err(RemoteError::NotFound)),
                    };
                }
                continue;
            }
            c.dir.clear();
            c.say(&batch.iter().map(|&n| format!("CWD {}", paths[n])).collect::<Vec<_>>())?;
            for &n in &batch {
                if (200..300).contains(&c.reply()?.code) {
                    let name = paths[n].rsplit('/').next().unwrap_or("").to_owned();
                    found[n] = Some(Ok(Entry { name, path: paths[n].clone(), is_dir: true, ..Entry::default() }));
                }
            }
            let files: Vec<usize> = batch.into_iter().filter(|&n| found[n].is_none()).collect();
            c.say(&files.iter().flat_map(|&n| [format!("SIZE {}", paths[n]), format!("MDTM {}", paths[n])]).collect::<Vec<_>>())?;
            for &n in &files {
                let (size, time) = (c.reply()?, c.reply()?);
                found[n] = match size.text().trim().parse().ok().filter(|_| size.code == 213) {
                    Some(size) => {
                        let name = paths[n].rsplit('/').next().unwrap_or("").to_owned();
                        let modified = (time.code == 213).then(|| stamp(&time.text())).flatten();
                        Some(Ok(Entry { name, path: paths[n].clone(), size, modified, ..Entry::default() }))
                    }
                    // A file with a time is there, whatever is said about its size; "not now" is no answer.
                    None => (size.code == 550 && time.code >= 500).then_some(Err(RemoteError::NotFound)),
                };
            }
        }
        paths.iter().zip(found).map(|(path, entry)| match entry.unwrap_or_else(|| Self::look(c, path)) {
            Err(RemoteError::Temporary(why)) => Err(RemoteError::Temporary(why)),
            entry => Ok(entry),
        }).collect()
    }

    fn look_together(&self, paths: &[String]) -> Result<Vec<Result<Entry>>> {
        if !self.may_batch() {
            return Err(RemoteError::NoResume);
        }
        self.on(|c| Self::look_many(c, paths).map_err(|err| self.slower(err)))
    }

    fn look(c: &mut Control, path: &str) -> Result<Entry> {
        let name = path.rsplit('/').next().unwrap_or("").to_owned();
        let dir = Entry { name: name.clone(), path: path.to_owned(), is_dir: true, ..Entry::default() };
        if path == "/" {
            return Ok(dir);
        }
        if c.has_mlst {
            let reply = c.ask(&format!("MLST {path}"))?;
            if reply.code == 250 {
                if let Some((kind, mut entry)) = Self::told(&reply, path) {
                    entry.is_link = kind == Kind::Link;
                    entry.is_dir = match kind {
                        Kind::Dir | Kind::Itself => true,
                        Kind::File => false,
                        Kind::Link => Self::is_dir(c, path)?,
                    };
                    if entry.is_dir || !entry.no_size {
                        return Ok(entry);
                    }
                }
            } else if reply.code == 550 {
                return Err(RemoteError::NotFound);
            }
        }
        if Self::is_dir(c, path)? {
            return Ok(dir);
        }
        let reply = c.ask(&format!("SIZE {path}"))?;
        let time = c.ask(&format!("MDTM {path}"))?;
        let Some(size) = reply.text().trim().parse().ok().filter(|_| reply.code == 213) else {
            return Err(match (reply.code, time.code) {
                (_, 213) => RemoteError::Refused("The server does not say how big this file is".into()),
                (550, 400..=499) => time.refusal(),
                (550, _) => RemoteError::NotFound,
                _ => reply.refusal(),
            });
        };
        Ok(Entry { size, is_dir: false, modified: (time.code == 213).then(|| stamp(&time.text())).flatten(), ..dir })
    }

    fn read_dir(&self, c: &mut Control, dir: &str) -> Result<Vec<Entry>> {
        c.enter_again(dir)?;
        let has_mlst = c.has_mlst;
        let mut line = self.data(c, 0, if has_mlst { "MLSD" } else { "LIST -a" })?;
        let mut all = Vec::new();
        read_all(&mut line, &mut |part| {
            all.extend_from_slice(part);
            if all.len() > super::MAX_ANSWER { Err("The folder's listing is too long".into()) } else { Ok(()) }
        }).map_err(|err| if let RemoteError::Stopped(why) = err { RemoteError::Temporary(why) } else { err })?;
        drop(line);
        Self::done(c)?;
        let now = chrono::Utc::now();
        let mut entries = Vec::new();
        for raw in all.split(|b| *b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).filter(|l| !l.is_empty()) {
            let text = name_from_bytes(raw.to_vec());
            let parsed = if has_mlst { facts(&text) } else { listed(&text, now) };
            let Some((name, kind, mut entry)) = parsed else {
                if !has_mlst && text.to_ascii_lowercase().starts_with("total ") {
                    continue;
                }
                // A line left out would look like a file that was deleted.
                return Err(RemoteError::Refused(format!("The server lists this folder in a form FireSend cannot read: {}", text.chars().take(120).collect::<String>())));
            };
            if kind == Kind::Itself || name == "." || name == ".." || name.contains('/') || name.is_empty() {
                continue;
            }
            entry.path = join(dir, &name);
            entry.name = name;
            entry.is_dir = kind == Kind::Dir;
            entry.is_link = kind == Kind::Link;
            entries.push((kind, entry));
        }
        // A link is a folder when the server lets us in.
        for (kind, entry) in &mut entries {
            if *kind == Kind::Link {
                entry.is_dir = Self::is_dir(c, &entry.path)?;
            }
        }
        Ok(entries.into_iter().map(|(_, entry)| entry).collect())
    }

    fn remove_tree(&self, c: &mut Control, dir: &str, depth: usize) -> Result<()> {
        if depth > 100 {
            return Err(RemoteError::Refused("The folders are nested too deeply".into()));
        }
        for entry in self.read_dir(c, dir)? {
            // DELE first: it removes a link to a folder without touching what is in that folder.
            let reply = c.ask(&format!("DELE {}", entry.path))?;
            if (200..300).contains(&reply.code) {
                continue;
            }
            if !entry.is_dir || entry.is_link {
                return Err(reply.refusal());
            }
            self.remove_tree(c, &entry.path, depth + 1)?;
        }
        // Not from inside the folder that goes.
        c.enter("/")?;
        c.must(&format!("RMD {dir}")).map(drop)
    }
}

/// Every byte until the other side ends the connection.
fn read_all(line: &mut Line, sink: Sink) -> Result<()> {
    let mut buf = vec![0u8; BLOCK];
    loop {
        match line.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => sink(&buf[..n]).map_err(RemoteError::Stopped)?,
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            // Many servers close without TLS's goodbye; "226" on the control connection tells whether it was the end.
            Err(err) if err.kind() == ErrorKind::UnexpectedEof => return Ok(()),
            Err(err) => return Err(line_problem(err)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dir,
    File,
    Link,
    /// The listed folder itself or the one above.
    Itself,
}

/// "20260102030405.123" in UTC.
fn stamp(text: &str) -> Option<i64> {
    chrono::NaiveDateTime::parse_from_str(text.trim().get(..14)?, "%Y%m%d%H%M%S").ok().map(|t| t.and_utc().timestamp())
}

/// A line of MLSD or MLST: "type=file;size=5;modify=20260102030405; name"
fn facts(line: &str) -> Option<(String, Kind, Entry)> {
    let (facts, name) = line.trim_start().split_once(' ')?;
    let mut entry = Entry { no_size: true, ..Entry::default() };
    let mut kind = None;
    for fact in facts.split(';').filter(|f| !f.is_empty()) {
        let (key, value) = fact.split_once('=')?;
        match key.to_ascii_lowercase().as_str() {
            "type" => {
                let value = value.to_ascii_lowercase();
                kind = Some(match value.as_str() {
                    "dir" => Kind::Dir,
                    "cdir" | "pdir" => Kind::Itself,
                    _ if value.contains("link") => Kind::Link,
                    _ => Kind::File,
                });
            }
            "size" => (entry.size, entry.no_size) = (value.parse().ok()?, false),
            "modify" => entry.modified = stamp(value),
            _ => {}
        }
    }
    Some((name.to_owned(), kind?, entry))
}

/// A line of LIST: what "ls -l" prints, or the form of Windows servers. Times are the server's local time without a
/// zone, so they are off by up to a day; servers with MLSD give the right ones.
fn listed(line: &str, now: chrono::DateTime<chrono::Utc>) -> Option<(String, Kind, Entry)> {
    use chrono::{Datelike, NaiveDate, NaiveDateTime};
    let mut rest = line;
    let mut next = || {
        rest = rest.trim_start_matches(' ');
        let (word, after) = rest.split_once(' ')?;
        rest = after;
        Some(word)
    };
    let first = next()?;
    if first.len() == 8 && first.as_bytes()[2] == b'-' || first.len() == 10 && first.as_bytes()[2] == b'-' {
        let time = next()?;
        let size = next()?;
        let name = rest.trim_start_matches(' ');
        let text = format!("{first} {time}");
        let modified = ["%m-%d-%y %I:%M%p", "%m-%d-%Y %I:%M%p", "%m-%d-%y %H:%M", "%m-%d-%Y %H:%M"].iter().find_map(|f| NaiveDateTime::parse_from_str(&text, f).ok()).map(|t| t.and_utc().timestamp());
        let is_dir = size == "<DIR>";
        let entry = Entry { size: if is_dir { 0 } else { size.parse().ok()? }, modified, ..Entry::default() };
        return Some((name.to_owned(), if is_dir { Kind::Dir } else { Kind::File }, entry));
    }
    let kind = match first.as_bytes()[0] {
        b'd' => Kind::Dir,
        b'l' => Kind::Link,
        b'-' | b'p' | b's' | b'c' | b'b' => Kind::File,
        _ => return None,
    };
    if first.len() < 10 {
        return None;
    }
    // links, owner, group, size, month; some servers leave out the group.
    let mut words: Vec<&str> = Vec::new();
    let month = loop {
        let word = next()?;
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        if let Some(at) = MONTHS.iter().position(|m| *m == word).filter(|_| words.last().is_some_and(|w| w.parse::<u64>().is_ok())) {
            break at as u32 + 1;
        }
        words.push(word);
        if words.len() > 6 {
            return None;
        }
    };
    let size = words.last()?.parse().ok()?;
    let day: u32 = next()?.parse().ok()?;
    let when = next()?;
    let modified = match when.split_once(':') {
        Some((h, m)) => {
            // No year: the last such day that is not in the future.
            let on = |year| NaiveDate::from_ymd_opt(year, month, day).and_then(|d| d.and_hms_opt(h.parse().ok()?, m.parse().ok()?, 0)).map(|t| t.and_utc().timestamp());
            on(now.year()).filter(|t| *t <= now.timestamp() + 86_400).or_else(|| on(now.year() - 1))
        }
        None => NaiveDate::from_ymd_opt(when.parse().ok()?, month, day).and_then(|d| d.and_hms_opt(0, 0, 0)).map(|t| t.and_utc().timestamp()),
    };
    let name = if kind == Kind::Link { rest.split_once(" -> ").map_or(rest, |(n, _)| n) } else { rest };
    Some((name.to_owned(), kind, Entry { size: if kind == Kind::File { size } else { 0 }, modified, ..Entry::default() }))
}

impl RemoteStore for Ftp {
    fn hides_the_start(&self) -> bool {
        true
    }

    fn abilities(&self) -> Abilities {
        Abilities { whole_files_only: false, resume_upload: false, split_download: !self.silent.load(Ordering::Relaxed), folder_rename_copies: false }
    }

    fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let dir = clean_path(dir)?;
        self.on(|c| self.read_dir(c, &dir))
    }

    /// LIST gives minutes, later only the day, in a time zone nobody names. MDTM is exact; many go out at once.
    fn list_exact(&self, dir: &str) -> Result<Vec<Entry>> {
        let dir = clean_path(dir)?;
        self.on(|c| {
            let mut entries = self.read_dir(c, &dir)?;
            if c.has_mlst {
                return Ok(entries);
            }
            let mut files: Vec<&mut Entry> = entries.iter_mut().filter(|e| !e.is_dir && !e.is_link).collect();
            let batch = self.may_batch();
            let failed = |err| if batch { self.slower(err) } else { err };
            for some in files.chunks_mut(if batch { 50 } else { 1 }) {
                c.say(&some.iter().map(|e| format!("MDTM {}", e.path)).collect::<Vec<_>>())?;
                for entry in some {
                    let time = c.reply().map_err(failed)?;
                    if let Some(exact) = (time.code == 213).then(|| stamp(&time.text())).flatten() {
                        entry.modified = Some(exact);
                    }
                }
            }
            Ok(entries)
        })
    }

    fn stat(&self, path: &str) -> Result<Entry> {
        let path = clean_path(path)?;
        self.on(|c| Self::look(c, &path))
    }

    fn stat_many(&self, paths: &[String]) -> Vec<Result<Entry>> {
        let clean: Result<Vec<String>> = paths.iter().map(|path| clean_path(path)).collect();
        let together = clean.and_then(|clean| if clean.len() > 1 { self.look_together(&clean) } else { Err(RemoteError::NoResume) });
        match together {
            Ok(found) => found,
            Err(err @ (RemoteError::SignIn(_) | RemoteError::Certificate(_))) => vec![Err(err); paths.len()],
            // One path, a bad one, or a server that does not take several questions at once.
            Err(_) => super::stat_side_by_side(self, paths, 4),
        }
    }

    fn read(&self, path: &str, from: u64, len: Option<u64>, sink: Sink) -> Result<Option<String>> {
        let path = clean_path(path)?;
        if len == Some(0) {
            return Ok(None);
        }
        self.on(|c| {
            let mut line = match self.data(c, from, &format!("RETR {path}")) {
                // Not every server says 550 for a file that is not there.
                Err(refused @ RemoteError::Refused(_)) => return Err(match Self::look(c, &path) {
                    Err(err @ (RemoteError::NotFound | RemoteError::Temporary(_))) => err,
                    _ => refused,
                }),
                line => line?,
            };
            let mut left = len.unwrap_or(u64::MAX);
            // The last block waits for the server's word that this was the whole file. Without it the block is not
            // handed on, so the next try has something to ask for and gets that word.
            let mut held = Vec::new();
            let ended = read_all(&mut line, &mut |part| {
                let part = &part[..left.min(part.len() as u64) as usize];
                left -= part.len() as u64;
                if !held.is_empty() {
                    sink(&held)?;
                }
                held.clear();
                if left == 0 {
                    sink(part)?;
                    return Err(String::new());
                }
                held.extend_from_slice(part);
                Ok(())
            });
            drop(line);
            match ended {
                Err(RemoteError::Stopped(why)) if why.is_empty() => self.settled(c).map_err(|_| RemoteError::Stopped(why)),
                Err(err) => Err(err),
                Ok(()) => {
                    Self::done(c)?;
                    if held.is_empty() { Ok(()) } else { sink(&held).map_err(RemoteError::Stopped) }
                }
            }
        })
        // All that was asked for is here; only the connection had to go.
        .or_else(|err| if err == RemoteError::Stopped(String::new()) { Ok(()) } else { Err(err) })
        .map(|()| None)
    }

    fn write(&self, path: &str, size: u64, source: &mut dyn Read) -> Result<Option<String>> {
        let path = not_root(path)?;
        self.on(|c| {
            let mut line = self.data(c, 0, &format!("STOR {path}"))?;
            let mut buf = vec![0u8; BLOCK];
            let mut left = size;
            while left > 0 {
                let block = &mut buf[..left.min(BLOCK as u64) as usize];
                source.read_exact(block).map_err(|err| RemoteError::Stopped(if err.kind() == ErrorKind::UnexpectedEof { "The file became shorter while it was sent".into() } else { err.to_string() }))?;
                line.write_all(block).map_err(line_problem)?;
                left -= block.len() as u64;
            }
            line.flush().map_err(line_problem)?;
            match &mut line {
                Line::Plain(tcp) => tcp.shutdown(std::net::Shutdown::Write).map_err(line_problem)?,
                Line::Tls(tls) => {
                    tls.conn.send_close_notify();
                    tls.flush().map_err(line_problem)?;
                    tls.sock.shutdown(std::net::Shutdown::Write).map_err(line_problem)?;
                    // The server's session tickets are still in the line: the next data connection needs one.
                    let _ = read_all(&mut line, &mut |_| Ok(()));
                }
            }
            drop(line);
            Self::done(c).map(|()| None)
        })
    }

    fn make_dir(&self, path: &str) -> Result<()> {
        let path = not_root(path)?;
        self.on(|c| match c.must(&format!("MKD {path}")) {
            Err(refused @ RemoteError::Refused(_)) => match Self::look(c, &path) {
                Ok(_) => Err(RemoteError::Exists),
                // Its answer may still come: nobody may use this connection again.
                Err(err @ RemoteError::Temporary(_)) => Err(err),
                Err(_) => Err(refused),
            },
            other => other.map(drop),
        })
    }

    fn delete_file(&self, path: &str) -> Result<()> {
        let path = not_root(path)?;
        self.on(|c| c.must(&format!("DELE {path}")).map(drop))
    }

    fn delete_dir(&self, path: &str) -> Result<()> {
        let path = not_root(path)?;
        self.on(|c| {
            // As in `remove_tree`: a link goes alone. One that may not be removed must not cost what it leads to.
            let reply = c.ask(&format!("DELE {path}"))?;
            if (200..300).contains(&reply.code) {
                return Ok(());
            }
            if self.read_dir(c, super::parent(&path))?.iter().any(|entry| entry.path == path && entry.is_link) {
                return Err(reply.refusal());
            }
            self.remove_tree(c, &path, 0)
        })
    }

    fn delete_empty_dir(&self, path: &str) -> Result<()> {
        let path = not_root(path)?;
        self.on(|c| {
            c.enter("/")?;
            c.must(&format!("RMD {path}")).map(drop)
        })
    }

    fn look_before_rename(&self, place: &str, target: &str) -> Result<(Entry, Option<bool>)> {
        let paths = [clean_path(place)?, clean_path(target)?];
        let Ok(found) = self.look_together(&paths) else { return Ok((self.stat(place)?, None)) };
        let mut found = found.into_iter();
        let (Some(arrived), Some(there)) = (found.next(), found.next()) else { return Ok((self.stat(place)?, None)) };
        let in_use = match there {
            Ok(_) => Some(true),
            Err(RemoteError::NotFound) => Some(false),
            Err(_) => None,
        };
        Ok((arrived?, in_use))
    }

    fn rename(&self, from: &str, to: &str, replace: bool) -> Result<()> {
        self.rename_seen(from, to, replace, None)
    }

    fn rename_seen(&self, from: &str, to: &str, replace: bool, in_use: Option<bool>) -> Result<()> {
        let (from, to) = (not_root(from)?, not_root(to)?);
        if from == to {
            return Ok(());
        }
        // Where the old file waits while the new one takes its name, for as long as that is not settled.
        let mut waiting = None;
        // The outer error: no answer came.
        let step = |c: &mut Control, a: &str, b: &str| -> Result<Result<()>> {
            let ready = c.ask(&format!("RNFR {a}"))?;
            if ready.code != 350 {
                return Ok(Err(ready.refusal()));
            }
            let done = c.ask(&format!("RNTO {b}"))?;
            Ok(if (200..300).contains(&done.code) { Ok(()) } else { Err(done.refusal()) })
        };
        let result = self.on(|c| {
            // Servers differ on a name in use: some replace it without a word.
            let in_use = match in_use.map_or_else(|| Self::look(c, &to).map(|_| true), Ok) {
                Ok(in_use) => in_use,
                Err(RemoteError::NotFound) => false,
                Err(err) => return Err(err),
            };
            if in_use && !replace {
                return Err(RemoteError::Exists);
            }
            let go = |c: &mut Control| {
                if self.may_batch() {
                    // Refused, the first leaves the second nothing to do.
                    c.say(&[format!("RNFR {from}"), format!("RNTO {to}")])?;
                    let (ready, renamed) = (c.reply().map_err(|err| self.slower(err))?, c.reply().map_err(|err| self.slower(err))?);
                    match (ready.code, renamed.code) {
                        (350, 200..=299) => return Ok(()),
                        // "Bad sequence of commands": it wants them one after the other.
                        (350, 503) => self.one_by_one.store(2, Ordering::Relaxed),
                        (350, _) => return Err(renamed.refusal()),
                        (550, _) => return Err(RemoteError::NotFound),
                        _ => return Err(ready.refusal()),
                    }
                }
                let ready = c.ask(&format!("RNFR {from}"))?;
                if ready.code != 350 {
                    return Err(if ready.code == 550 { RemoteError::NotFound } else { ready.refusal() });
                }
                c.must(&format!("RNTO {to}")).map(drop)
            };
            match go(c) {
                Err(RemoteError::Refused(_)) if in_use => {
                    // Windows servers replace nothing: the old file steps aside and comes back when the new one fails.
                    if Self::look(c, &to)?.is_dir {
                        return Err(RemoteError::Refused("There is a folder with this name on the server".into()));
                    }
                    let aside = &*waiting.insert(format!("{to}.firesend-old-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]));
                    let mut done = step(c, &to, aside)?;
                    if done.is_ok() {
                        done = step(c, &from, &to)?;
                        if done.is_ok() {
                            if c.ask(&format!("DELE {aside}"))?.code >= 400 {
                                eprintln!("[FTP] the server keeps the replaced file as {aside}");
                            }
                        } else {
                            step(c, aside, &to)??;
                        }
                    }
                    waiting = None;
                    done
                }
                other => other,
            }
        });
        let (Err(err), Some(aside)) = (&result, waiting) else { return result };
        // The line broke in between. A late answer may still come over that one, so another looks at how far it got.
        self.on(|c| {
            let mut there = |path: &str| match Self::look(c, path) {
                Ok(_) => Ok(true),
                Err(RemoteError::NotFound) => Ok(false),
                Err(err) => Err(err),
            };
            if !there(&to)? {
                step(c, &aside, &to)??;
                return Err(err.clone());
            }
            if there(&from)? {
                return Err(err.clone());
            }
            c.ask(&format!("DELE {aside}")).map(drop)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> chrono::DateTime<chrono::Utc> {
        "2026-03-01T12:00:00Z".parse().unwrap()
    }

    #[test]
    fn unix_and_windows_listings_are_read() {
        let get = |line: &str| listed(line, now()).map(|(name, kind, e)| (name, kind, e.size, e.modified));
        let at = |text: &str| Some(text.parse::<chrono::DateTime<chrono::Utc>>().unwrap().timestamp());
        assert_eq!(get("-rw-r--r--   1 me  staff   1234 Feb 28 09:05 a  b.txt"), Some(("a  b.txt".into(), Kind::File, 1234, at("2026-02-28T09:05:00Z"))));
        assert_eq!(get("-rw-r--r-- 1 me staff 5 Dec 31 23:59 last year"), Some(("last year".into(), Kind::File, 5, at("2025-12-31T23:59:00Z"))));
        assert_eq!(get("drwxr-xr-x 2 0 0 4096 Jan  2  2020 May"), Some(("May".into(), Kind::Dir, 0, at("2020-01-02T00:00:00Z"))));
        assert_eq!(get("lrwxrwxrwx 1 me me 7 Jan 2 2020 link -> /a/b"), Some(("link".into(), Kind::Link, 0, at("2020-01-02T00:00:00Z"))));
        assert_eq!(get("01-02-26  03:04PM       <DIR>          My Dir"), Some(("My Dir".into(), Kind::Dir, 0, at("2026-01-02T15:04:00Z"))));
        assert_eq!(get("01-02-2026  03:04AM  77 x.bin"), Some(("x.bin".into(), Kind::File, 77, at("2026-01-02T03:04:00Z"))));
        assert_eq!(get("something else entirely"), None);
        assert_eq!(get("total 12"), None);
    }

    #[test]
    fn mlsd_facts_are_read() {
        let (name, kind, entry) = facts("Type=file;Size=5;Modify=19941106084937.123;UNIX.mode=0644; a b;c=d.txt").unwrap();
        assert_eq!((name.as_str(), kind, entry.size, entry.modified), ("a b;c=d.txt", Kind::File, 5, Some(784111777)));
        assert!(!entry.no_size && facts("type=file; x").unwrap().2.no_size, "no size is not an empty file");
        assert_eq!(facts("type=cdir;modify=19941106084937; .").unwrap().1, Kind::Itself);
        assert_eq!(facts("type=OS.unix=slink:/x; l").unwrap().1, Kind::Link);
        assert!(facts("size=5; no type").is_none() && facts("garbage").is_none());
    }

    /// The server takes one connection. The other one comes back while a second login is still on its way.
    #[test]
    fn connections_that_nothing_needs_are_closed() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ftp = Ftp::new("127.0.0.1", server.local_addr().unwrap().port(), "me", "x".to_owned().into(), Security::None, None, Duration::from_secs(8)).unwrap();
        std::thread::spawn(move || {
            for mut line in server.incoming().flatten() {
                std::thread::spawn(move || {
                    line.write_all(b"220 hello\r\n").unwrap();
                    for said in std::io::BufRead::lines(std::io::BufReader::new(line.try_clone().unwrap())).map_while(|l| l.ok()) {
                        line.write_all(if said.starts_with("USER") { b"230 in\r\n" } else { b"200 ok\r\n" }).unwrap();
                    }
                });
            }
        });
        let open = || ftp.pool.lock().unwrap().open;
        ftp.on(|_| ftp.on(|_| ftp.on(|_| Ok(())))).unwrap();
        assert_eq!(open(), 3);
        // Without anybody asking for anything, all but one go after a few seconds.
        let deadline = Instant::now() + SPARE * 3;
        while open() > 1 {
            assert!(Instant::now() < deadline, "{} connections are still open", open());
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!ftp.pool.lock().unwrap().tidying);
        ftp.pool.lock().unwrap().idle[0].1 -= Duration::from_secs(31);
        ftp.on(|_| Ok(())).unwrap();
        assert_eq!((open(), ftp.pool.lock().unwrap().idle.len()), (1, 1));
    }

    /// A server that sends without end until the data connection is closed; then it says so, or (`silent`) nothing.
    fn endless(silent: bool) -> (Ftp, Arc<AtomicU8>) {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ftp = Ftp::new("127.0.0.1", server.local_addr().unwrap().port(), "me", "x".to_owned().into(), Security::None, None, Duration::from_secs(8)).unwrap();
        let logins = Arc::new(AtomicU8::new(0));
        let count = Arc::clone(&logins);
        std::thread::spawn(move || {
            for mut line in server.incoming().flatten() {
                let count = Arc::clone(&count);
                std::thread::spawn(move || {
                    line.write_all(b"220 hello\r\n").unwrap();
                    let data = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                    let mut from = 0u64;
                    for said in std::io::BufRead::lines(std::io::BufReader::new(line.try_clone().unwrap())).map_while(|l| l.ok()) {
                        let answer = match said.split_once(' ').unwrap_or((&said, "")) {
                            ("USER", _) => { count.fetch_add(1, Ordering::Relaxed); "230 in".into() }
                            ("EPSV", _) => format!("229 here (|||{}|)", data.local_addr().unwrap().port()),
                            ("REST", at) => { from = at.parse().unwrap(); "350 ok".into() }
                            ("RETR", _) => {
                                line.write_all(b"150 it comes\r\n").unwrap();
                                let (mut out, _) = data.accept().unwrap();
                                let mut block = u8::try_from(std::mem::take(&mut from) / 65_536).unwrap();
                                while out.write_all(&[block; 65_536]).is_ok() { block = block.wrapping_add(1); }
                                if silent { continue }
                                // Some say it twice.
                                "426 you closed it\r\n226 stopped".into()
                            }
                            _ => "200 ok".into(),
                        };
                        let _ = line.write_all(format!("{answer}\r\n").as_bytes());
                    }
                });
            }
        });
        (ftp, logins)
    }

    #[test]
    fn a_connection_goes_on_after_a_piece_of_a_file() {
        for silent in [false, true] {
            let (ftp, logins) = endless(silent);
            for piece in 0..4u8 {
                let mut got = Vec::new();
                ftp.read("/big", u64::from(piece) * 2 * 65_536, Some(65_536 + 7), &mut |part| { got.extend_from_slice(part); Ok(()) }).unwrap();
                assert_eq!((got.len(), got[0], got[65_536]), (65_543, piece * 2, piece * 2 + 1));
                ftp.on(|c| c.must("NOOP").map(drop)).unwrap();
            }
            assert_eq!(logins.load(Ordering::Relaxed), if silent { 5 } else { 1 });
            assert_eq!(ftp.abilities().split_download, !silent);
        }
    }

    /// A server that says what `answer` gives for a command, and nothing where that is empty.
    fn scripted(answer: impl Fn(&str) -> String + Send + Sync + 'static) -> Ftp {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ftp = Ftp::new("127.0.0.1", server.local_addr().unwrap().port(), "me", "x".to_owned().into(), Security::None, None, Duration::from_millis(700)).unwrap();
        let answer = Arc::new(answer);
        std::thread::spawn(move || {
            for mut line in server.incoming().flatten() {
                let answer = Arc::clone(&answer);
                std::thread::spawn(move || {
                    line.write_all(b"220 hello\r\n").unwrap();
                    for said in std::io::BufRead::lines(std::io::BufReader::new(line.try_clone().unwrap())).map_while(|l| l.ok()) {
                        let answer = answer(&said);
                        if !answer.is_empty() {
                            let _ = line.write_all(format!("{answer}\r\n").as_bytes());
                        }
                    }
                });
            }
        });
        ftp
    }

    /// A server that renames nothing onto a name in use. `late`: what it does with the new file's rename it never
    /// answers: `Some(true)` does it, `Some(false)` does not.
    fn windows(late: Option<bool>) -> (Ftp, Arc<Mutex<std::collections::BTreeMap<String, &'static str>>>) {
        let files = Arc::new(Mutex::new(std::collections::BTreeMap::from([("/up".to_owned(), "new"), ("/report".to_owned(), "old"), ("/report.firesend-old".to_owned(), "mine")])));
        let (there, from, late) = (Arc::clone(&files), Mutex::new(String::new()), Mutex::new(late));
        let ftp = scripted(move |said| {
            let mut files = there.lock().unwrap();
            let (word, path) = said.split_once(' ').unwrap_or((said, ""));
            let has = files.contains_key(path);
            match word {
                "CWD" => "550 no",
                "SIZE" => if has { "213 5" } else { "550 no" },
                "MDTM" => if has { "213 20260102030405" } else { "550 no" },
                "DELE" => if files.remove(path).is_some() { "250 gone" } else { "550 no" },
                "RNFR" => { *from.lock().unwrap() = path.to_owned(); if has { "350 and now" } else { "550 no" } }
                "RNTO" if has => "553 in use",
                "RNTO" => {
                    let from = from.lock().unwrap().clone();
                    let late = if from == "/up" { late.lock().unwrap().take() } else { None };
                    if late != Some(false) {
                        let content = files.remove(&from).unwrap();
                        files.insert(path.to_owned(), content);
                    }
                    if late.is_some() { "" } else { "250 done" }
                }
                _ => "200 ok",
            }.to_owned()
        });
        (ftp, files)
    }

    #[test]
    fn replacing_a_file_never_touches_one_that_looks_like_our_own() {
        let (ftp, files) = windows(None);
        ftp.rename("/up", "/report", true).unwrap();
        assert_eq!(*files.lock().unwrap(), [("/report".to_owned(), "new"), ("/report.firesend-old".to_owned(), "mine")].into());
    }

    #[test]
    fn after_a_rename_without_an_answer_the_server_has_the_new_or_the_old_file() {
        let (ftp, files) = windows(Some(true));
        assert_eq!(ftp.rename("/up", "/report", true), Ok(()));
        assert_eq!(*files.lock().unwrap(), [("/report".to_owned(), "new"), ("/report.firesend-old".to_owned(), "mine")].into());
        let (ftp, files) = windows(Some(false));
        assert!(matches!(ftp.rename("/up", "/report", true), Err(RemoteError::Temporary(_))));
        assert_eq!(*files.lock().unwrap(), [("/up".to_owned(), "new"), ("/report".to_owned(), "old"), ("/report.firesend-old".to_owned(), "mine")].into());
    }

    #[test]
    fn a_server_that_refuses_two_commands_at_once_gets_the_rename_again_and_keeps_the_target() {
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&log);
        let ftp = scripted(move |one| {
            seen.lock().unwrap().push(one.to_owned());
            let renames = seen.lock().unwrap().iter().filter(|s| s.starts_with("RNTO")).count();
            match one.split(' ').next().unwrap() {
                "CWD" => "550 no",
                "SIZE" => "213 5",
                "RNFR" => "350 and now",
                "RNTO" if renames == 1 => "503 Bad sequence of commands",
                _ => "200 ok",
            }.to_owned()
        });
        assert_eq!(ftp.rename("/a", "/b", true), Ok(()));
        assert!(!log.lock().unwrap().iter().any(|s| s.contains("firesend-old")) && !ftp.may_batch());
    }

    #[test]
    fn a_file_with_a_time_but_no_size_is_there() {
        let ftp = scripted(|said| match said.split(' ').next().unwrap() {
            "CWD" | "SIZE" => "550 no",
            "MDTM" => "213 20260102030405",
            "RNFR" => "350 and now",
            _ => "200 ok",
        }.to_owned());
        assert!(matches!(ftp.stat("/a"), Err(RemoteError::Refused(_))));
        assert!(ftp.stat_many(&["/a".into(), "/b".into()]).iter().all(|e| matches!(e, Err(RemoteError::Refused(_)))));
        assert!(matches!(ftp.rename("/a", "/b", false), Err(RemoteError::Refused(_))));
    }

    #[test]
    fn not_now_is_no_answer_to_whether_a_file_is_there() {
        let ftp = scripted(|said| match said.split(' ').next().unwrap() {
            "CWD" | "SIZE" => "550 no",
            "MDTM" => "450 not now",
            "RNFR" => "350 and now",
            _ => "200 ok",
        }.to_owned());
        assert!(matches!(ftp.stat("/a"), Err(RemoteError::Temporary(_))));
        assert!(ftp.stat_many(&["/a".into(), "/b".into()]).iter().all(|e| matches!(e, Err(RemoteError::Temporary(_)))));
        assert!(matches!(ftp.rename("/a", "/b", false), Err(RemoteError::Temporary(_))));
    }

    /// "/report" is a folder the server renames, but puts nothing in its place.
    #[test]
    fn a_file_never_takes_the_place_of_a_folder() {
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&log);
        let ftp = scripted(move |said| {
            seen.lock().unwrap().push(said.to_owned());
            match said {
                "CWD /report" | "CWD /" => "250 in",
                "RNTO /report" => "553 in use",
                _ if said.starts_with("RNFR") => "350 and now",
                _ if said.starts_with("RNTO") => "250 done",
                _ if said.starts_with("CWD") => "550 no",
                _ => "200 ok",
            }.to_owned()
        });
        assert!(matches!(ftp.rename_seen("/up", "/report", true, Some(true)), Err(RemoteError::Refused(why)) if why.contains("folder")));
        assert!(!log.lock().unwrap().iter().any(|s| s == "RNFR /report"), "it stays where it is");
    }

    #[test]
    fn a_download_is_whole_only_when_the_server_says_so() {
        let tries = std::sync::atomic::AtomicUsize::new(0);
        let data = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ftp = scripted(move |said| match said.split(' ').next().unwrap() {
            "EPSV" => format!("229 here (|||{}|)", data.local_addr().unwrap().port()),
            "RETR" => {
                data.accept().unwrap().0.write_all(&[7; 100]).unwrap();
                format!("150 it comes\r\n{}", if tries.fetch_add(1, Ordering::Relaxed) == 0 { "426 broken off" } else { "226 all of it" })
            }
            _ => "200 ok".into(),
        });
        let mut got = Vec::new();
        assert!(matches!(ftp.read("/a", 0, None, &mut |part| { got.extend_from_slice(part); Ok(()) }), Err(RemoteError::Temporary(_))));
        assert!(got.len() < 100, "a file that has its full length is not asked for again");
        got.clear();
        ftp.read("/a", 0, None, &mut |part| { got.extend_from_slice(part); Ok(()) }).unwrap();
        assert_eq!(got, [7; 100]);
    }

    /// The server reads a command and throws away what came with it.
    #[test]
    fn exact_times_are_asked_for_one_by_one_where_that_is_needed() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ftp = Ftp::new("127.0.0.1", server.local_addr().unwrap().port(), "me", "x".to_owned().into(), Security::None, None, Duration::from_millis(700)).unwrap();
        std::thread::spawn(move || {
            for mut line in server.incoming().flatten() {
                std::thread::spawn(move || {
                    let data = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                    let mut part = [0; 4096];
                    line.write_all(b"220 hello\r\n").unwrap();
                    while let Ok(n @ 1..) = line.read(&mut part) {
                        let said = String::from_utf8_lossy(&part[..n]).lines().next().unwrap_or("").to_owned();
                        let answer = match said.split(' ').next().unwrap_or("") {
                            "EPSV" => format!("229 here (|||{}|)", data.local_addr().unwrap().port()),
                            "LIST" => {
                                line.write_all(b"150 it comes\r\n").unwrap();
                                let list: String = (0..3).map(|n| format!("-rw-r--r-- 1 me me 5 Jan 2 2020 f{n}\r\n")).collect();
                                data.accept().unwrap().0.write_all(list.as_bytes()).unwrap();
                                "226 done".into()
                            }
                            "MDTM" => "213 20260102030405".into(),
                            _ => "200 ok".into(),
                        };
                        let _ = line.write_all(format!("{answer}\r\n").as_bytes());
                    }
                });
            }
        });
        for _ in 0..2 {
            assert!(ftp.list_exact("/d").is_err());
        }
        let found = ftp.list_exact("/d").unwrap();
        assert!(found.len() == 3 && found.iter().all(|e| e.modified == Some(1_767_323_045)), "{found:?}");
    }

    #[test]
    fn a_connection_that_came_back_during_a_refused_login_is_used() {
        use std::sync::mpsc::channel;
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ftp = Ftp::new("127.0.0.1", server.local_addr().unwrap().port(), "me", "x".to_owned().into(), Security::None, None, Duration::from_secs(8)).unwrap();
        let ((second_came, second), (refuse, refused), (working, works)) = (channel(), channel(), channel());
        std::thread::spawn(move || {
            let (mut first, _) = server.accept().unwrap();
            std::thread::spawn(move || {
                first.write_all(b"220 hello\r\n").unwrap();
                let mut lines = std::io::BufRead::lines(std::io::BufReader::new(first.try_clone().unwrap()));
                while let Some(Ok(line)) = lines.next() {
                    first.write_all(if line.starts_with("USER") { b"230 in\r\n" } else { b"200 ok\r\n" }).unwrap();
                }
            });
            let (mut other, _) = server.accept().unwrap();
            second_came.send(()).unwrap();
            refused.recv().unwrap();
            other.write_all(b"421 too many\r\n").unwrap();
        });
        let ftp = &ftp;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                ftp.on(|_| {
                    working.send(()).unwrap();
                    second.recv().unwrap();
                    Ok(())
                }).unwrap();
                refuse.send(()).unwrap();
            });
            works.recv().unwrap();
            let started = Instant::now();
            assert!(ftp.on(|c| c.must("NOOP").map(drop)).is_ok());
            assert!(started.elapsed() < Duration::from_secs(4), "waited {:?}", started.elapsed());
        });
    }

    /// The server answers what has come after a pause of 0.2 s: asked one by one, 99 paths would take 20 s and more.
    #[test]
    fn many_paths_are_asked_about_together() {
        for mlst in [false, true] {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let ftp = Ftp::new("127.0.0.1", server.local_addr().unwrap().port(), "me", "x".to_owned().into(), Security::None, None, Duration::from_secs(8)).unwrap();
            std::thread::spawn(move || {
                let (mut line, _) = server.accept().unwrap();
                line.write_all(b"220 hello\r\n").unwrap();
                line.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
                let (mut said, mut part) = (Vec::new(), [0; 4096]);
                loop {
                    match line.read(&mut part) {
                        Ok(0) => return,
                        Ok(n) => said.extend_from_slice(&part[..n]),
                        Err(_) => {
                            let answers: String = String::from_utf8(std::mem::take(&mut said)).unwrap().lines().map(|said| {
                                let (word, path) = said.split_once(' ').unwrap_or((said, ""));
                                match (word, path) {
                                    ("USER", _) => "230 in\r\n".to_owned(),
                                    ("FEAT", _) if mlst => "211-Features\r\n MLST type*;size*;modify*;\r\n211 end\r\n".to_owned(),
                                    ("MLST" | "CWD" | "SIZE" | "MDTM", path) if path.ends_with("gone") => "550 no\r\n".to_owned(),
                                    ("MLST", path) => format!("250-look\r\n type={};size=7;modify=20260102030405; {path}\r\n250 end\r\n", if path.ends_with("dir") { "dir" } else { "file" }),
                                    ("CWD", path) if path.ends_with("file") => "550 no\r\n".to_owned(),
                                    ("SIZE", _) => "213 7\r\n".to_owned(),
                                    ("MDTM", _) => "213 20260102030405\r\n".to_owned(),
                                    _ => "200 ok\r\n".to_owned(),
                                }
                            }).collect();
                            line.write_all(answers.as_bytes()).unwrap();
                        }
                    }
                }
            });
            let paths: Vec<String> = (0..33).flat_map(|n| [format!("/b/{n}dir"), format!("/b/{n}file"), format!("/b/{n}gone")]).collect();
            let started = Instant::now();
            let found = ftp.stat_many(&paths);
            assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
            assert_eq!(found.len(), paths.len());
            for (path, entry) in paths.iter().zip(&found) {
                match entry {
                    Ok(entry) if path.ends_with("dir") => assert!(entry.is_dir && entry.path == *path),
                    Ok(entry) => assert!(!entry.is_dir && entry.size == 7 && entry.modified == Some(1_767_323_045) && path.ends_with("file"), "{path}: {entry:?}"),
                    Err(err) => assert!(path.ends_with("gone") && *err == RemoteError::NotFound, "{path}: {err:?}"),
                }
            }
        }
    }

    /// It says no and closes the port for the data at once: that is "not found", not a bad line.
    #[test]
    fn a_missing_file_stays_missing_when_the_data_port_is_closed_already() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ftp = Ftp::new("127.0.0.1", server.local_addr().unwrap().port(), "me", "x".to_owned().into(), Security::None, None, Duration::from_secs(8)).unwrap();
        std::thread::spawn(move || {
            let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let (mut line, _) = server.accept().unwrap();
            line.write_all(b"220 hello\r\n").unwrap();
            for said in std::io::BufRead::lines(std::io::BufReader::new(line.try_clone().unwrap())).map_while(|l| l.ok()) {
                let answer = match said.split(' ').next().unwrap_or("") {
                    "USER" => "230 in".to_owned(),
                    "EPSV" => format!("229 Entering (|||{closed}|)"),
                    "RETR" => "550 no such file".to_owned(),
                    _ => "200 ok".to_owned(),
                };
                line.write_all(format!("{answer}\r\n").as_bytes()).unwrap();
            }
        });
        for _ in 0..3 {
            assert_eq!(ftp.read("/gone", 0, None, &mut |_| Ok(())), Err(RemoteError::NotFound));
        }
        assert!(ftp.may_batch());
    }

    /// It reads a command and throws away what came with it.
    #[test]
    fn a_server_that_wants_one_command_after_the_other_gets_it_that_way() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ftp = Ftp::new("127.0.0.1", server.local_addr().unwrap().port(), "me", "x".to_owned().into(), Security::None, None, Duration::from_millis(700)).unwrap();
        std::thread::spawn(move || {
            for mut line in server.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut part = [0; 4096];
                    line.write_all(b"220 hello\r\n").unwrap();
                    while let Ok(n @ 1..) = line.read(&mut part) {
                        let said = String::from_utf8_lossy(&part[..n]).lines().next().unwrap_or("").to_owned();
                        let answer = match said.split(' ').next().unwrap_or("") {
                            "USER" => "230 in",
                            "RNFR" => "350 and now",
                            "RNTO" => "250 done",
                            "CWD" | "SIZE" | "MDTM" => "550 no",
                            _ => "200 ok",
                        };
                        line.write_all(format!("{answer}\r\n").as_bytes()).unwrap();
                    }
                });
            }
        });
        for _ in 0..2 {
            assert!(matches!(ftp.rename("/a", "/b", true), Err(RemoteError::Temporary(_))));
        }
        assert_eq!(ftp.rename("/a", "/b", true), Ok(()));
        assert_eq!(ftp.stat_many(&["/a".into(), "/b".into()]), [Err(RemoteError::NotFound), Err(RemoteError::NotFound)]);
    }

    #[test]
    fn the_last_words_of_a_server_process_are_no_refusal() {
        let says = |text: &str| Reply { code: 500, lines: vec![text.as_bytes().to_vec()] }.refusal();
        assert!(matches!(says("OOPS: priv_sock_get_int"), RemoteError::Temporary(_)));
        assert!(matches!(says("Unknown command"), RemoteError::Refused(_)));
    }

    /// "No", and then no answer to the question why: the late answer would have gone to the next one who asks.
    #[test]
    fn a_connection_with_an_open_answer_is_never_used_again() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ftp = Ftp::new("127.0.0.1", server.local_addr().unwrap().port(), "me", "x".to_owned().into(), Security::None, None, Duration::from_millis(700)).unwrap();
        std::thread::spawn(move || {
            for mut line in server.incoming().flatten() {
                std::thread::spawn(move || {
                    let data = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                    line.write_all(b"220 hello\r\n").unwrap();
                    for said in std::io::BufRead::lines(std::io::BufReader::new(line.try_clone().unwrap())).map_while(|l| l.ok()) {
                        let answer = match said.split(' ').next().unwrap_or("") {
                            "USER" => "230 in".to_owned(),
                            "EPSV" => format!("229 Entering (|||{}|)", data.local_addr().unwrap().port()),
                            "RETR" | "MKD" => "553 no".to_owned(),
                            "CWD" => continue,
                            _ => "200 ok".to_owned(),
                        };
                        let _ = line.write_all(format!("{answer}\r\n").as_bytes());
                    }
                });
            }
        });
        assert!(matches!(ftp.read("/a", 0, None, &mut |_| Ok(())), Err(RemoteError::Temporary(_))));
        assert!(matches!(ftp.make_dir("/a"), Err(RemoteError::Temporary(_))));
        let pool = ftp.pool.lock().unwrap();
        assert_eq!((pool.open, pool.idle.len()), (0, 0));
    }

    #[test]
    fn the_passive_answer_gives_only_a_port() {
        assert_eq!(passive_port("Entering Passive Mode (10,0,0,1,4,210)."), Some(1234));
        assert_eq!(passive_port("Entering Passive Mode 10,0,0,1,4,210"), Some(1234));
        assert_eq!(passive_port("Entering Passive Mode (10,0,0,1,4,300)"), None);
        assert_eq!(passive_port("nothing"), None);
    }
}
