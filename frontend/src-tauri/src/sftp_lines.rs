//! Small files share SFTP channels. A small file is mostly waiting for answers, so many have to be under way at a time,
//! but a server allows few channels and connections. Each transfer gets a line, which reads and writes like a channel of
//! its own; up to `LINES` lines run over one channel, and the numbers of their requests are exchanged on the way.
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::{mpsc, watch};

use crate::russh_client::{next_req_id, russh_pool_open_sftp, russh_pool_return_sftp, RusshClientError, RusshSftpStream};
use crate::state::{AppState, SessionPool};

/// Files up to this size come and go over a line.
pub const SMALL_FILE: u64 = 256 * 1024;
const LINES: usize = 32;
/// And so many more for others who cannot get a channel.
const GUESTS: usize = 8;
/// With fewer transfers each has a channel of its own.
const SEVERAL: usize = 4;
/// After this a channel takes no more small files and goes back to the pool: where a server serves only one, others wait for it.
const AGE: Duration = Duration::from_secs(2);
/// A channel without lines goes back after this.
const IDLE: Duration = Duration::from_millis(100);
/// How long a channel whose lines are all gone waits for the server.
const LATE: Duration = Duration::from_secs(5);
/// How long somebody waits for a channel of their own before they take a line.
const PATIENCE: Duration = Duration::from_secs(1);

/// In the order they happen. The queue has no limit: a transfer never sends more than the server has yet to answer.
enum Event {
    /// `true`: somebody waits for it, its requests go first.
    Opened(usize, mpsc::UnboundedSender<Vec<u8>>, bool),
    Sent(usize, Vec<u8>),
    /// `true`: its files are closed and its questions answered.
    Gone(usize, bool),
}

#[derive(PartialEq, Clone, Copy)]
enum Takes {
    SmallFiles,
    /// Only somebody who cannot get a channel.
    Few,
    Nothing,
}

/// The transfer's end of a line.
pub struct Line {
    number: usize,
    events: mpsc::UnboundedSender<Event>,
    answers: mpsc::UnboundedReceiver<Vec<u8>>,
    answer: Vec<u8>,
    read: usize,
    clean: bool,
    _open: Arc<()>,
}

impl Line {
    /// Its files are closed and its questions answered. Without this its channel is closed after the other lines.
    pub fn leaves_clean(&mut self) {
        self.clean = true;
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        let _ = self.events.send(Event::Gone(self.number, self.clean));
    }
}

impl AsyncRead for Line {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this.read == this.answer.len() {
            match this.answers.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(answer)) => (this.answer, this.read) = (answer, 0),
            }
        }
        let n = buf.remaining().min(this.answer.len() - this.read);
        buf.put_slice(&this.answer[this.read..this.read + n]);
        this.read += n;
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Line {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, bytes: &[u8]) -> Poll<std::io::Result<usize>> {
        let sent = self.answers.is_closed() || self.events.send(Event::Sent(self.number, bytes.to_vec())).is_err();
        Poll::Ready(if sent { Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "The connection was closed")) } else { Ok(bytes.len()) })
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// A channel that takes lines, kept in the pool.
pub struct SharedChannel {
    events: mpsc::UnboundedSender<Event>,
    takes: Arc<Mutex<Takes>>,
    /// One more owner for each open line.
    open: Arc<()>,
    ready: watch::Receiver<Option<bool>>,
}

impl SharedChannel {
    fn line(&self, small_file: bool) -> Option<Line> {
        let takes = self.takes.lock().ok()?;
        let most = if small_file { LINES } else { LINES + GUESTS };
        if *takes == Takes::Nothing || small_file && *takes == Takes::Few || Arc::strong_count(&self.open) > most {
            return None;
        }
        let (tell, answers) = mpsc::unbounded_channel();
        let number = next_req_id() as usize;
        // Under the lock: the channel ends only when no line is on its way.
        self.events.send(Event::Opened(number, tell, !small_file)).ok()?;
        Some(Line { number, events: self.events.clone(), answers, answer: Vec::new(), read: 0, clean: false, _open: Arc::clone(&self.open) })
    }
}

/// The channel for a file of `size` bytes: a line while several transfers run, else one of its own.
pub async fn open_for(state: &AppState, pool: &Arc<SessionPool>, transfer_id: &str, size: u64) -> Result<RusshSftpStream, RusshClientError> {
    let small = (1..=SMALL_FILE).contains(&size);
    if small && crate::transfer::that_many_at_once(state, SEVERAL) {
        if let Some(line) = open(pool).await {
            return Ok(RusshSftpStream::on_line(line));
        }
    }
    if !small || crate::transfer::that_many_at_once(state, SEVERAL) {
        // With a channel of its own, or bigger than when it was queued, it counts as a whole transfer from now on.
        if let Some(worker) = state.active_transfers.lock().ok().and_then(|workers| workers.get(transfer_id).cloned()) {
            if let Ok(mut worker) = worker.lock() {
                worker.small = false;
            }
        }
    }
    // Also where no channel opened for the lines: the error is that of a channel of its own.
    russh_pool_open_sftp(pool).await
}

/// A line for a small file, on a channel with room or a new one.
async fn open(pool: &Arc<SessionPool>) -> Option<Line> {
    let (line, mut ready) = {
        let mut state = pool.state.lock().ok()?;
        if pool.shutdown.load(Ordering::SeqCst) || pool.russh_shutdown.load(Ordering::SeqCst) {
            return None;
        }
        let shared = &mut state.russh_shared;
        shared.retain(|channel| channel.takes.lock().is_ok_and(|takes| *takes != Takes::Nothing));
        let there = shared.iter().find_map(|channel| Some((channel.line(true)?, channel.ready.clone())));
        match there {
            Some(there) => there,
            None => {
                let channel = start(pool);
                let line = channel.line(true)?;
                let ready = channel.ready.clone();
                shared.push(channel);
                (line, ready)
            }
        }
    };
    let ready = ready.wait_for(Option::is_some).await.is_ok_and(|ready| *ready == Some(true));
    ready.then_some(line)
}

/// For whoever waits for a channel while small files have them all (a listing on a server that serves one): a line on one
/// of those, after a while. Never ends when there is none.
pub async fn join(pool: &Arc<SessionPool>) -> RusshSftpStream {
    loop {
        tokio::time::sleep(PATIENCE).await;
        let line = pool.state.lock().ok().filter(|_| !pool.shutdown.load(Ordering::SeqCst) && !pool.russh_shutdown.load(Ordering::SeqCst)).and_then(|state| {
            state.russh_shared.iter().filter(|channel| *channel.ready.borrow() == Some(true)).find_map(|channel| channel.line(false))
        });
        if let Some(line) = line {
            return RusshSftpStream::on_line(line);
        }
    }
}

fn start(pool: &Arc<SessionPool>) -> SharedChannel {
    let (events, mut happens) = mpsc::unbounded_channel();
    let (tell, ready) = watch::channel(None);
    let takes = Arc::new(Mutex::new(Takes::SmallFiles));
    let (pool, taking) = (Arc::clone(pool), Arc::clone(&takes));
    tauri::async_runtime::spawn(async move {
        let channel = russh_pool_open_sftp(&pool).await;
        let pool = {
            let weak = Arc::downgrade(&pool);
            drop(pool);
            weak
        };
        let clean = match channel {
            Ok(mut channel) => {
                let _ = tell.send(Some(true));
                let clean = serve(&mut channel, &mut happens, &taking).await;
                Some((channel, clean))
            }
            Err(_) => None,
        };
        if let Ok(mut takes) = taking.lock() {
            *takes = Takes::Nothing;
        }
        // The lines that are left learn it from this: their answers end.
        drop(happens);
        match clean {
            Some((channel, clean)) => match pool.upgrade().filter(|_| clean) {
                Some(pool) => russh_pool_return_sftp(&pool, channel),
                None => crate::state::drop_russh_sftp_channels(vec![channel]),
            },
            None => drop(tell.send(Some(false))),
        }
    });
    SharedChannel { events, takes, open: Arc::new(()), ready }
}

/// A packet on its way to the server, with its number there and that of the transfer.
struct Packet {
    line: usize,
    urgent: bool,
    number: u32,
    own: [u8; 4],
    bytes: Vec<u8>,
}

/// The beginning of a line's next packet, and where its answers go.
struct Open {
    answers: mpsc::UnboundedSender<Vec<u8>>,
    urgent: bool,
    begun: Vec<u8>,
}

/// Puts the whole packets a line has sent so far in the queue; `half_sent`: its first one has to stay the first.
fn packets(line: usize, open: &mut Open, waiting: &mut VecDeque<Packet>, half_sent: bool) -> Result<(), ()> {
    let mut sent = std::mem::take(&mut open.begun);
    let mut done = 0;
    while let Some(head) = sent.get(done..done + 4) {
        let length = 4 + u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if length < 9 {
            return Err(());
        }
        let Some(packet) = sent.get(done..done + length) else { break };
        // Each with memory of its own size: cut off one by one, 2,000 questions sent together kept 400 MB.
        let mut bytes = if packet.len() == sent.len() { std::mem::take(&mut sent) } else { packet.to_vec() };
        done += length;
        let own = [bytes[5], bytes[6], bytes[7], bytes[8]];
        let number = next_req_id();
        bytes[5..9].copy_from_slice(&number.to_be_bytes());
        let at = if open.urgent { waiting.iter().rposition(|packet| packet.urgent).map_or(usize::from(half_sent), |n| n + 1) } else { waiting.len() };
        waiting.insert(at, Packet { line, urgent: open.urgent, number, own, bytes });
    }
    sent.drain(..done.min(sent.len()));
    open.begun = sent;
    Ok(())
}

/// Carries the packets until no line is left and no new one comes. `true`: the channel can be used again. Nothing here
/// waits for one line or for the server alone, so a server that takes no more input stops nobody from leaving.
async fn serve<S: AsyncRead + AsyncWrite + Unpin>(channel: &mut S, happens: &mut mpsc::UnboundedReceiver<Event>, takes: &Mutex<Takes>) -> bool {
    let started = Instant::now();
    let (mut from_server, mut to_server) = tokio::io::split(channel);
    let mut lines: HashMap<usize, Open> = HashMap::new();
    let mut waiting: VecDeque<Packet> = VecDeque::new();
    // The number on the channel -> the line and its own number.
    let mut asked: HashMap<u32, (usize, [u8; 4])> = HashMap::new();
    let mut answer = Vec::new();
    let (mut sent, mut unflushed, mut clean, mut small_files, mut more) = (0, false, true, true, true);
    loop {
        let quiet = lines.is_empty() && waiting.is_empty() && asked.is_empty();
        if !small_files {
            let Ok(mut takes) = takes.lock() else { return false };
            // A channel that is closed after this takes nobody: they would wait for a server that does not answer.
            *takes = if clean { Takes::Few } else { Takes::Nothing };
            if quiet && happens.is_empty() {
                *takes = Takes::Nothing;
                return clean;
            }
        }
        let next = waiting.front().map_or(&[][..], |packet| &packet.bytes[sent..]);
        let rest = if lines.is_empty() { IDLE } else { AGE.saturating_sub(started.elapsed()) };
        tokio::select! {
            biased;
            event = happens.recv(), if more => match event {
                Some(Event::Opened(line, answers, urgent)) => { lines.insert(line, Open { answers, urgent, begun: Vec::new() }); }
                Some(Event::Sent(line, bytes)) => if let Some(open) = lines.get_mut(&line) {
                    open.begun.extend_from_slice(&bytes);
                    if packets(line, open, &mut waiting, sent > 0).is_err() {
                        return false;
                    }
                },
                Some(Event::Gone(line, is_clean)) => {
                    lines.remove(&line);
                    if !is_clean {
                        (clean, small_files) = (false, false);
                        // The transfer may start again elsewhere: what it had not sent must never reach the server, or
                        // an old request empties the new file. A block that is half sent holds the same bytes.
                        let half_sent = sent > 0 && waiting[0].line == line;
                        if half_sent && waiting[0].bytes[4] != crate::sftp_pipeline::SSH_FXP_WRITE {
                            return false;
                        }
                        let first = if half_sent { waiting.pop_front() } else { None };
                        waiting.retain(|packet| packet.line != line);
                        if let Some(first) = first {
                            waiting.push_front(first);
                        }
                    }
                }
                None => (more, small_files) = (false, false),
            },
            read = crate::sftp_pipeline::read_sftp_frame_zero_copy(&mut from_server, &mut answer) => {
                let number = answer.get(5..9).and_then(|number| number.try_into().ok()).map(u32::from_be_bytes);
                let Some((line, own)) = read.ok().and(number).and_then(|number| asked.remove(&number)) else { return false };
                let mut answer = std::mem::take(&mut answer);
                answer[5..9].copy_from_slice(&own);
                // A line that is gone needs no answer.
                if let Some(open) = lines.get(&line) {
                    let _ = open.answers.send(answer);
                }
            }
            written = async { if next.is_empty() { to_server.flush().await.map(|()| None) } else { to_server.write(next).await.map(Some) } },
                if unflushed || !next.is_empty() => match written {
                Ok(None) => unflushed = false,
                Ok(Some(n)) if n > 0 => {
                    (sent, unflushed) = (sent + n, true);
                    if sent == waiting[0].bytes.len() {
                        sent = 0;
                        if let Some(packet) = waiting.pop_front() {
                            asked.insert(packet.number, (packet.line, packet.own));
                        }
                    }
                }
                _ => return false,
            },
            () = tokio::time::sleep(rest), if small_files => small_files = false,
            () = tokio::time::sleep(LATE), if lines.is_empty() && !quiet => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, DuplexStream};

    const OPEN: u8 = 3;
    const WRITE: u8 = crate::sftp_pipeline::SSH_FXP_WRITE;

    fn packet(kind: u8, id: u32, rest: &[u8]) -> Vec<u8> {
        let mut packet = ((5 + rest.len()) as u32).to_be_bytes().to_vec();
        packet.push(kind);
        packet.extend_from_slice(&id.to_be_bytes());
        packet.extend_from_slice(rest);
        packet
    }

    struct Fixture {
        shared: SharedChannel,
        server: DuplexStream,
        serving: tokio::task::JoinHandle<bool>,
    }

    /// `window`: how many bytes the server takes before it reads.
    fn shared(window: usize) -> Fixture {
        let (mut channel, server) = tokio::io::duplex(window);
        let (events, mut happens) = mpsc::unbounded_channel();
        let takes = Arc::new(Mutex::new(Takes::SmallFiles));
        let taking = Arc::clone(&takes);
        let serving = tokio::spawn(async move { serve(&mut channel, &mut happens, &taking).await });
        Fixture { shared: SharedChannel { events, takes, open: Arc::new(()), ready: watch::channel(Some(true)).1 }, server, serving }
    }

    async fn next(from: &mut (impl AsyncRead + Unpin)) -> (u8, u32, Vec<u8>) {
        let mut length = [0; 4];
        from.read_exact(&mut length).await.unwrap();
        let mut bytes = vec![0; u32::from_be_bytes(length) as usize];
        from.read_exact(&mut bytes).await.unwrap();
        (bytes[0], u32::from_be_bytes(bytes[1..5].try_into().unwrap()), bytes[5..].to_vec())
    }

    /// Two transfers use the same numbers at the same time and the server answers in the other order.
    #[tokio::test]
    async fn each_line_gets_its_own_answers() {
        let mut f = shared(64 * 1024);
        let mut lines = [f.shared.line(true).unwrap(), f.shared.line(true).unwrap()];
        for (n, line) in lines.iter_mut().enumerate() {
            // Two packets, the second one cut in the middle.
            let bytes = [packet(17, 1, &[n as u8]), packet(17, 2, &[n as u8 + 10])].concat();
            line.write_all(&bytes[..15]).await.unwrap();
            tokio::task::yield_now().await;
            line.write_all(&bytes[15..]).await.unwrap();
        }
        let mut asked = Vec::new();
        for _ in 0..4 {
            asked.push(next(&mut f.server).await);
        }
        let numbers: std::collections::HashSet<u32> = asked.iter().map(|asked| asked.1).collect();
        assert_eq!(numbers.len(), 4, "every question has a number of its own");
        for (_, number, content) in asked.iter().rev() {
            f.server.write_all(&packet(105, *number, content)).await.unwrap();
        }
        for (n, line) in lines.iter_mut().enumerate() {
            let mut answers = [next(line).await, next(line).await].map(|(_, number, content)| (number, content[0]));
            answers.sort();
            assert_eq!(answers, [(1, n as u8), (2, n as u8 + 10)]);
            line.leaves_clean();
        }
        drop(lines);
        assert!(f.serving.await.unwrap(), "the channel can be used again");
        assert!(f.shared.line(true).is_none() && f.shared.line(false).is_none(), "nothing gets lost on a channel that has ended");
    }

    /// A transfer that was cancelled may leave its file open: the others go on, then the channel is closed.
    #[tokio::test]
    async fn a_line_that_breaks_off_does_not_stop_the_others() {
        let mut f = shared(64 * 1024);
        let (mut goes_on, mut breaks_off) = (f.shared.line(true).unwrap(), f.shared.line(true).unwrap());
        breaks_off.write_all(&packet(5, 7, b"x")).await.unwrap();
        let left = next(&mut f.server).await;
        drop(breaks_off);
        goes_on.write_all(&packet(5, 7, b"y")).await.unwrap();
        let other = next(&mut f.server).await;
        for (_, number, content) in [left, other] {
            f.server.write_all(&packet(101, number, &content)).await.unwrap();
        }
        assert_eq!(next(&mut goes_on).await, (101, 7, b"y".to_vec()));
        assert!(f.shared.line(true).is_none(), "takes no more files");
        drop(goes_on);
        assert!(!f.serving.await.unwrap(), "closed, not used again");
    }

    /// Review of round 86: the server takes nothing more, an upload gives up and starts again over another channel. Its
    /// old request to open and empty the file must not go out once the server takes input again.
    #[tokio::test]
    async fn what_a_line_that_is_gone_had_not_sent_never_reaches_the_server() {
        let mut f = shared(16);
        let (mut fills, mut gives_up) = (f.shared.line(true).unwrap(), f.shared.line(true).unwrap());
        fills.write_all(&packet(WRITE, 1, &[0; 100])).await.unwrap();
        gives_up.write_all(&packet(OPEN, 1, b"temp")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(gives_up);
        tokio::time::sleep(Duration::from_millis(50)).await;
        fills.write_all(&packet(4, 2, b"close")).await.unwrap();
        assert_eq!((next(&mut f.server).await.0, next(&mut f.server).await.0), (WRITE, 4), "nothing of the line that is gone");
    }

    #[tokio::test]
    async fn an_open_that_is_half_sent_when_its_line_goes_ends_the_channel() {
        let mut f = shared(6);
        let mut gives_up = f.shared.line(true).unwrap();
        gives_up.write_all(&packet(OPEN, 1, b"temp")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(gives_up);
        assert!(!tokio::time::timeout(Duration::from_secs(1), f.serving).await.expect("at once").unwrap());
        let mut rest = Vec::new();
        f.server.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest.len(), 6);
    }

    #[tokio::test]
    async fn every_line_ends_with_the_connection() {
        let mut f = shared(64 * 1024);
        let mut line = f.shared.line(true).unwrap();
        line.write_all(&packet(4, 1, b"close")).await.unwrap();
        next(&mut f.server).await;
        drop(f.server);
        let read = tokio::time::timeout(Duration::from_secs(1), line.read(&mut [0; 10])).await.expect("waits for ever");
        assert_eq!(read.unwrap(), 0);
        assert!(line.write_all(b"x").await.is_err());
        assert!(!f.serving.await.unwrap());
    }

    /// The server never answers, or takes no more input: once the transfers have given up nobody waits for it for ever.
    #[tokio::test]
    async fn a_silent_server_does_not_hold_the_channel() {
        for window in [64 * 1024, 16] {
            let f = shared(window);
            let mut line = f.shared.line(true).unwrap();
            line.write_all(&packet(WRITE, 7, &[0; 100])).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(line);
            assert!(!tokio::time::timeout(LATE * 2, f.serving).await.expect("waits for ever").unwrap(), "{window}");
        }
    }

    /// Somebody opens a folder while small files fill the only channel: their question goes before the blocks that wait.
    #[tokio::test]
    async fn whoever_waits_for_a_channel_goes_first() {
        let mut f = shared(16);
        let mut upload = f.shared.line(true).unwrap();
        for id in 0..5 {
            upload.write_all(&packet(WRITE, id, &[0; 100])).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        *f.shared.takes.lock().unwrap() = Takes::Few;
        let mut listing = f.shared.line(false).unwrap();
        listing.write_all(&[packet(11, 1, b"/a"), packet(12, 2, b"/a")].concat()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let kinds = [next(&mut f.server).await.0, next(&mut f.server).await.0, next(&mut f.server).await.0, next(&mut f.server).await.0];
        assert_eq!(kinds, [WRITE, 11, 12, WRITE]);
    }
}
