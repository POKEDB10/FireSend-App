//! One big file over several connections ("lanes"). A connection carries what its TCP window allows, about 25 MiB/s at
//! 100 ms; several together carry a multiple. Each lane asks for the next pieces of one shared plan. The pieces reach the
//! disk and the checksum in order, so the part file is always a whole beginning of the file, as with one connection.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::Write;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use crate::sftp_pipeline::{
    decode_string, encode_bytes, fsync_download, read_sftp_frame_zero_copy, write_sftp_packet_unflushed, PipelinedDownloadOptions,
    PipelinedDownloadResult, SSH_FXP_DATA, SSH_FXP_READ, SSH_FXP_STATUS, SSH_FX_EOF, SSH_FX_OK,
    SSH_FX_OP_UNSUPPORTED,
};

/// Below this the logins cost more than they bring.
pub(crate) const MIN_SIZE: u64 = 64 << 20;
/// So many start together; more come one group after the other while that makes the file faster (`Growth`).
pub(crate) const START: usize = crate::russh_client::SPREAD_OVER;
pub(crate) const MAX_LANES: usize = 16;
const GROUP: usize = 5;
/// How long new connections get to come up to speed, and how long the speed is measured then.
const SETTLE: Duration = Duration::from_secs(3);
const MEASURE: Duration = Duration::from_secs(2);
/// Pieces asked for and not yet on disk, over all lanes (64 MiB).
const ROOM: usize = 1024;
/// A lane that gives nothing for so long, while the others got on by so much, is left behind. On a slow line all are slow.
const LANE_SILENCE: Duration = Duration::from_secs(15);
const OTHERS_MOVED: u64 = 4 << 20;
const LOOK_AGAIN: Duration = Duration::from_millis(5);

/// Servers that refused a write while several connections sent one file. For this run they get one connection.
static ONE_AT_A_TIME: std::sync::LazyLock<Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Mutex::default);

pub(crate) fn only_one_at_a_time(profile_id: &str) {
    if let Ok(mut profiles) = ONE_AT_A_TIME.lock() {
        profiles.insert(profile_id.to_string());
    }
}

/// How many connections a file with `left` bytes to go gets. A speed limit is kept by one just as well, and many files
/// at the same time share the server already.
pub(crate) fn count_for(state: &crate::state::AppState, profile_id: &str, settings: &crate::models::TransferSettings, limit_kbps: Option<u64>, left: u64) -> usize {
    let alone = state.active_transfer_count.load(Ordering::SeqCst) <= 2;
    if left < MIN_SIZE || limit_kbps.is_some() || !alone || ONE_AT_A_TIME.lock().is_ok_and(|profiles| profiles.contains(profile_id)) {
        return 1;
    }
    match settings.large_file_streams.map_or(START, |n| n.max(1) as usize) {
        START => MAX_LANES, // the usual setting
        chosen => chosen.min(MAX_LANES),
    }
}

/// A long line that loses packets gives each connection little, so the first ones do not fill it. Whether further ones
/// help is measured: each group must make the file at least a tenth faster, and enough must be left to gain by.
struct Growth {
    over: bool,
    since: Instant,
    left_then: Option<u64>,
    speed_before: f64,
}

#[derive(Debug, PartialEq)]
enum Grow {
    NotYet,
    Now,
    NoMore,
}

impl Growth {
    fn new(now: Instant) -> Self {
        Growth { over: false, since: now, left_then: None, speed_before: 0.0 }
    }

    fn look(&mut self, left: u64, now: Instant) -> Grow {
        let took = now.duration_since(self.since);
        if took < if self.left_then.is_some() { MEASURE } else { SETTLE } {
            return Grow::NotYet;
        }
        self.since = now;
        let Some(left_then) = self.left_then.take() else {
            self.left_then = Some(left);
            return Grow::NotYet;
        };
        let speed = left_then.saturating_sub(left) as f64 / took.as_secs_f64();
        if speed == 0.0 {
            return Grow::NotYet; // still signing in, or the line is down
        }
        if speed < self.speed_before * 1.1 || (left as f64) < speed * 10.0 {
            return Grow::NoMore;
        }
        self.speed_before = speed;
        Grow::Now
    }

    /// The lanes that start now, taken from `later`.
    fn next<L>(&mut self, later: &mut Vec<L>, left: u64) -> Vec<L> {
        if self.over || later.is_empty() {
            return Vec::new();
        }
        match self.look(left, Instant::now()) {
            Grow::NotYet => {}
            Grow::Now => return later.drain(..GROUP.min(later.len())).collect(),
            Grow::NoMore => self.over = true, // the rest stand in for lanes that end
        }
        Vec::new()
    }
}

/// An SFTP channel with the file open on it.
pub(crate) struct Lane<S> {
    pub stream: S,
    pub handle: Vec<u8>,
}

/// `None`: no such lane (a refused login, another file by now); the others do the work.
pub(crate) type ComingLane<S> = Pin<Box<dyn Future<Output = Option<Lane<S>>> + Send>>;

type Piece = (u64, u32);
type Interrupted = Arc<dyn Fn() -> bool + Send + Sync>;

struct Received {
    offset: u64,
    frame: Vec<u8>,
    /// The last part of its piece: its room is free once it is written.
    whole: bool,
}

struct Work {
    /// The next offset nobody asked for, and pieces of lanes that ended. Those still hold their room.
    plan: Mutex<(u64, Vec<Piece>)>,
    end: u64,
    room: tokio::sync::Semaphore,
    piece: AtomicU32,
    left: AtomicU64,
    active: AtomicUsize,
    window: usize,
    disk_failed: AtomicBool,
    spare: Mutex<Vec<Vec<u8>>>,
    stall: Duration,
    interrupted: Interrupted,
    progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
}

impl Work {
    fn over(&self) -> bool {
        self.left.load(Ordering::Acquire) == 0 || self.disk_failed.load(Ordering::Acquire)
    }

    /// The room is taken together with the offset, so the pieces that hold it all are always the first missing ones.
    fn next(&self) -> Option<Piece> {
        let mut plan = self.plan.lock().ok()?;
        if let Some(piece) = plan.1.pop() {
            return Some(piece);
        }
        if plan.0 >= self.end {
            return None;
        }
        self.room.try_acquire().ok()?.forget();
        let len = (self.end - plan.0).min(u64::from(self.piece.load(Ordering::Relaxed))) as u32;
        let offset = plan.0;
        plan.0 += u64::from(len);
        Some((offset, len))
    }

    fn give_back(&self, pieces: impl IntoIterator<Item = Piece>) {
        if let Ok(mut plan) = self.plan.lock() {
            plan.1.extend(pieces);
        }
    }
}

/// How much a lane has under way: what it brings within about three round trips. A line that loses packets leaves each
/// connection its own speed; with the same share for all, the slowest held the first missing piece and all waited for it.
struct Depth {
    fastest: Duration,
    answers: u32,
    now: usize,
    least: usize,
}

/// When a question went out, and how many answers had come by then.
type Asked = (Instant, u32);

impl Depth {
    fn new(start: usize, least: usize) -> Self {
        Depth { fastest: Duration::MAX, answers: 0, now: start, least }
    }

    fn asked(&self) -> Asked {
        (Instant::now(), self.answers)
    }

    /// The answer to a question came after `took`; `before` answers had come when it was asked.
    fn answered(&mut self, took: Duration, before: u32, most: usize) {
        self.answers = self.answers.wrapping_add(1);
        self.fastest = self.fastest.min(took);
        let wanted = self.fastest * 3 + Duration::from_millis(100);
        let speed = f64::from(self.answers.wrapping_sub(before)) / took.as_secs_f64().max(0.001);
        self.now = ((speed * wanted.as_secs_f64()) as usize).clamp(self.least, most.max(self.least));
    }
}

/// The next connection, or `None` when it is not needed any more: the work is over, or it stands in for a lane that
/// ended and by now the others ended too. Then the line is down, and the transfer tries again as a whole.
async fn come<S>(coming: ComingLane<S>, stands_in: bool, active: &AtomicUsize, over: impl Fn() -> bool) -> Option<Lane<S>> {
    let not_needed = async {
        while !over() && !(stands_in && active.load(Ordering::SeqCst) == 0) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        lane = coming => lane,
        () = not_needed => None,
    }
}

/// How long a lane may be silent since `left` was `left_then`.
fn patience(stall: Duration, left_then: u64, left: &AtomicU64) -> Duration {
    if left_then.saturating_sub(left.load(Ordering::Acquire)) >= OTHERS_MOVED { LANE_SILENCE.min(stall) } else { stall }
}

/// The next answer; `None` when the others ended the work. `left` goes down while other lanes get on.
async fn answer<S: AsyncRead + Unpin>(
    stream: &mut S,
    frame: &mut Vec<u8>,
    stall: Duration,
    left: &AtomicU64,
    ended: &AtomicBool,
    interrupted: &Interrupted,
) -> Result<Option<(u8, u32)>, String> {
    let (since, left_then) = (Instant::now(), left.load(Ordering::Acquire));
    let reply = read_sftp_frame_zero_copy(stream, frame);
    tokio::pin!(reply);
    loop {
        match tokio::time::timeout(Duration::from_millis(50), &mut reply).await {
            Ok(reply) => return reply.map(Some).map_err(|e| format!("SFTP channel read error: {e}")),
            Err(_) if interrupted() => return Err("__INTERRUPTED__".into()),
            Err(_) if ended.load(Ordering::Acquire) => return Ok(None),
            Err(_) => {
                let limit = patience(stall, left_then, left);
                if since.elapsed() >= limit {
                    return Err(format!("SFTP connection stalled for more than {}s without progress", limit.as_secs()));
                }
            }
        }
    }
}

/// Asks and reads until the file is there or this lane fails; what it still waited for goes back to the others.
async fn run_lane<S: AsyncRead + AsyncWrite + Unpin>(lane: &mut Lane<S>, work: &Work, out: &flume::Sender<Received>) -> Result<(), String> {
    let mut waiting: HashMap<u32, (Piece, Asked)> = HashMap::new();
    work.active.fetch_add(1, Ordering::SeqCst);
    let ended = lane_loop(lane, work, out, &mut waiting).await;
    work.active.fetch_sub(1, Ordering::SeqCst);
    work.give_back(waiting.into_values().map(|(piece, _)| piece));
    ended
}

async fn lane_loop<S: AsyncRead + AsyncWrite + Unpin>(
    lane: &mut Lane<S>,
    work: &Work,
    out: &flume::Sender<Received>,
    waiting: &mut HashMap<u32, (Piece, Asked)>,
) -> Result<(), String> {
    let mut depth = Depth::new(32, 4);
    let mut id = 100u32;
    let mut questions = Vec::new();
    let mut frame = Vec::new();
    while !work.over() {
        if (work.interrupted)() {
            return Err("__INTERRUPTED__".into());
        }
        // In groups, so neighbouring pieces come from one lane and questions share packets.
        let most = (work.window / work.active.load(Ordering::Relaxed).max(1)).max(32);
        let group = (depth.now / 2).min(16);
        if waiting.len() + group <= depth.now {
            questions.clear();
            for _ in 0..group {
                let Some((offset, len)) = work.next() else { break };
                id = id.wrapping_add(1);
                waiting.insert(id, ((offset, len), depth.asked()));
                let mut question = vec![SSH_FXP_READ];
                question.extend_from_slice(&id.to_be_bytes());
                encode_bytes(&lane.handle, &mut question);
                question.extend_from_slice(&offset.to_be_bytes());
                question.extend_from_slice(&len.to_be_bytes());
                write_sftp_packet_unflushed(&mut questions, &question)?;
            }
            if !questions.is_empty() {
                lane.stream.write_all(&questions).await.map_err(|e| format!("Failed to write SFTP packet batch: {e}"))?;
                lane.stream.flush().await.map_err(|e| format!("Stream flush error: {e}"))?;
                if waiting.len() + group <= depth.now {
                    continue;
                }
            }
        }
        if waiting.is_empty() {
            tokio::time::sleep(LOOK_AGAIN).await; // the disk is behind, or the last pieces are with other lanes
            continue;
        }

        frame.clear();
        let Some((kind, answered)) = answer(&mut lane.stream, &mut frame, work.stall, &work.left, &work.disk_failed, &work.interrupted).await? else { return Ok(()) };
        let Some(&((offset, wanted), (asked, before))) = waiting.get(&answered) else { continue };
        let word = |at: usize| frame.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()));
        match kind {
            SSH_FXP_DATA => {
                let len = word(9).filter(|&len| len > 0 && len <= wanted && frame.len() >= 13 + len as usize);
                let len = len.ok_or_else(|| format!("SFTP answer does not fit the {wanted} bytes asked for"))?;
                waiting.remove(&answered);
                depth.answered(asked.elapsed(), before, most);
                if len < wanted {
                    if len >= 32 * 1024 {
                        work.piece.fetch_min(len, Ordering::Relaxed);
                    }
                    work.give_back([(offset + u64::from(len), wanted - len)]);
                }
                frame.truncate(13 + len as usize);
                let next = work.spare.lock().ok().and_then(|mut spare| spare.pop()).unwrap_or_default();
                let received = Received { offset, frame: std::mem::replace(&mut frame, next), whole: len == wanted };
                if out.send(received).is_err() {
                    return Ok(()); // the disk side ended and says why
                }
                let left = work.left.fetch_sub(u64::from(len), Ordering::AcqRel) - u64::from(len);
                (work.progress)(work.end - left, work.end);
            }
            SSH_FXP_STATUS => {
                let mut at = 9;
                let why = decode_string(&frame[4..], &mut at).unwrap_or_else(|_| "Read failure".into());
                return Err(match word(9) {
                    Some(SSH_FX_OP_UNSUPPORTED) => format!("__FALLBACK__: SSH_FX_OP_UNSUPPORTED: {why}"),
                    Some(SSH_FX_EOF) => "__PERMANENT__:SFTP Pipelined Download incomplete: the file on the server is shorter than its size said".into(),
                    code => format!("SFTP Pipelined Read failed (code {}): {why}", code.unwrap_or(0)),
                });
            }
            other => return Err(format!("Unexpected SFTP reply {other} to a read")),
        }
    }
    Ok(())
}

/// Writes what the lanes bring in the order of the file, and hashes it. Gives the bytes on disk and the digest.
fn write_in_order(from: &flume::Receiver<Received>, work: &Work, file: std::fs::File, start: u64, options: &PipelinedDownloadOptions) -> Result<(u64, Option<String>), String> {
    let mut disk = std::io::BufWriter::with_capacity(4 << 20, file);
    let mut hasher = (options.compute_hash && start == 0).then(Sha256::new);
    let mut early: BTreeMap<u64, Received> = BTreeMap::new();
    let mut at = start;
    let mut unflushed = false;
    let write_out = |disk: &mut std::io::BufWriter<std::fs::File>| {
        disk.flush().and_then(|()| if options.fsync_before_close { fsync_download(disk.get_ref()) } else { Ok(()) })
    };
    loop {
        let received = match from.recv_timeout(Duration::from_secs(1)) {
            Ok(received) => received,
            Err(flume::RecvTimeoutError::Timeout) => {
                // Nothing for a while: a killed process goes on from what is on disk.
                if std::mem::take(&mut unflushed) {
                    write_out(&mut disk).map_err(|e| format!("Disk flush error: {e}"))?;
                }
                continue;
            }
            Err(flume::RecvTimeoutError::Disconnected) => break,
        };
        early.insert(received.offset, received);
        while let Some(received) = early.remove(&at) {
            let data = &received.frame[13..];
            disk.write_all(data).map_err(|e| format!("Disk write error: {e}"))?;
            unflushed = true;
            if let Some(hasher) = hasher.as_mut() {
                hasher.update(data);
            }
            at += data.len() as u64;
            let Received { mut frame, whole, .. } = received;
            if whole {
                work.room.add_permits(1);
            }
            frame.clear();
            if let Ok(mut spare) = work.spare.lock() {
                spare.push(frame);
            }
        }
    }
    write_out(&mut disk).map_err(|e| format!("Disk flush error: {e}"))?;
    Ok((at - start, hasher.map(|h| format!("{:x}", h.finalize()))))
}

/// Downloads `start..end` into `file`, which stands at `start`. Returns the lanes that can be used again.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn download<S>(
    first: Lane<S>,
    more: Vec<ComingLane<S>>,
    start: u64,
    end: u64,
    file: std::fs::File,
    options: PipelinedDownloadOptions,
    interrupted: Interrupted,
    progress: Arc<dyn Fn(u64, u64) + Send + Sync>,
) -> (Vec<Lane<S>>, Result<PipelinedDownloadResult, String>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let work = Arc::new(Work {
        plan: Mutex::new((start, Vec::new())),
        end,
        room: tokio::sync::Semaphore::new(ROOM),
        piece: AtomicU32::new(options.chunk_size as u32),
        left: AtomicU64::new(end - start),
        active: AtomicUsize::new(0),
        window: options.max_window,
        disk_failed: AtomicBool::new(false),
        spare: Mutex::default(),
        stall: options.stall_timeout,
        interrupted,
        progress,
    });
    // Unbounded: the room bounds it.
    let (out, received) = flume::unbounded();
    let disk = tokio::task::spawn_blocking({
        let work = Arc::clone(&work);
        move || {
            let done = write_in_order(&received, &work, file, start, &options);
            if done.is_err() {
                work.disk_failed.store(true, Ordering::Release);
            }
            done
        }
    });

    // Dropped with this future (a stall reset), and then every lane ends.
    let mut lanes = tokio::task::JoinSet::new();
    let mut now: Vec<ComingLane<S>> = vec![Box::pin(async move { Some(first) })];
    let mut later = more;
    now.extend(later.drain(..later.len().min(START - 1)));
    let mut growth = Growth::new(Instant::now());

    let (mut usable, mut error, mut stands_in) = (Vec::new(), None, false);
    loop {
        for coming in now.drain(..) {
            let (work, out) = (Arc::clone(&work), out.clone());
            lanes.spawn(async move {
                let mut lane = come(coming, stands_in, &work.active, || work.over()).await?;
                let ended = run_lane(&mut lane, &work, &out).await;
                Some((lane, ended))
            });
        }
        stands_in = false;
        let Ok(ended) = tokio::time::timeout(Duration::from_millis(50), lanes.join_next()).await else {
            now = growth.next(&mut later, work.left.load(Ordering::Acquire));
            continue;
        };
        let Some(ended) = ended else { break };
        match ended {
            Ok(Some((lane, Ok(())))) => usable.push(lane),
            Ok(Some((_, Err(why)))) => {
                if why == "__INTERRUPTED__" {
                    lanes.abort_all();
                } else if !work.over() {
                    (now, stands_in) = (Vec::from_iter(later.pop()), true);
                }
                // One lane less is no failure while another goes on.
                error = Some(why);
            }
            Ok(None) => {}
            Err(why) if why.is_cancelled() => {}
            Err(why) => error = Some(format!("Lane failed: {why}")),
        }
    }
    drop(out); // the disk side ends
    let written = disk.await.map_err(|e| format!("Disk join error: {e}")).and_then(|done| done);
    let result = match (written, error) {
        (Err(why), _) => Err(why),
        (Ok(_), Some(why)) if work.left.load(Ordering::Acquire) > 0 => Err(why),
        (Ok((total_bytes_committed, sha256_hex)), _) => Ok(PipelinedDownloadResult { total_bytes_committed, sha256_hex }),
    };
    (usable, result)
}

/// Writes a lane keeps unanswered: more than OpenSSH takes before it answers (2 MiB) only waits in our own memory.
const WRITES: usize = 16;

/// What an upload still has to send, and what the server confirmed.
struct Sending {
    /// The next offset nobody sent, and pieces of lanes that ended.
    plan: Mutex<(u64, Vec<Piece>)>,
    /// Everything before the first is confirmed; the pieces are confirmed beyond a gap.
    confirmed: Mutex<(u64, BTreeMap<u64, u64>)>,
    end: u64,
    piece: u32,
    file: std::fs::File,
    left: AtomicU64,
    active: AtomicUsize,
    /// The server refused a write: no other lane goes on.
    refused: AtomicBool,
    stall: Duration,
    interrupted: Interrupted,
}

impl Sending {
    fn over(&self) -> bool {
        self.left.load(Ordering::Acquire) == 0 || self.refused.load(Ordering::Acquire)
    }

    fn next(&self) -> Option<Piece> {
        let mut plan = self.plan.lock().ok()?;
        plan.1.pop().or_else(|| {
            let len = (self.end - plan.0).min(u64::from(self.piece)) as u32;
            let offset = plan.0;
            plan.0 += u64::from(len);
            (len > 0).then_some((offset, len))
        })
    }

    fn confirm(&self, (offset, len): Piece) {
        if let Ok(mut confirmed) = self.confirmed.lock() {
            let (upto, beyond) = &mut *confirmed;
            beyond.insert(offset, u64::from(len));
            while let Some(len) = beyond.remove(upto) {
                *upto += len;
            }
        }
        self.left.fetch_sub(u64::from(len), Ordering::AcqRel);
    }

    /// How much of the beginning of the file is on the server for certain: an upload goes on from here.
    fn confirmed(&self) -> u64 {
        self.confirmed.lock().map_or(0, |confirmed| confirmed.0)
    }
}

/// A server that reads nothing more would hold a write for ever. After an error here the packet may be cut in the
/// middle: the lane cannot be used again (`LINE_ENDED`).
async fn write<S: AsyncWrite + Unpin>(stream: &mut S, batch: &[u8], work: &Sending) -> Result<(), String> {
    let ended = super::upload::LINE_ENDED;
    let (since, left_then) = (Instant::now(), work.left.load(Ordering::Acquire));
    let written = async {
        stream.write_all(batch).await?;
        stream.flush().await
    };
    tokio::pin!(written);
    loop {
        match tokio::time::timeout(Duration::from_millis(50), &mut written).await {
            Ok(done) => return done.map_err(|e| format!("{ended}: {e}")),
            Err(_) if work.over() => return Err(format!("{ended}: the other connections ended")),
            Err(_) if (work.interrupted)() && since.elapsed() >= Duration::from_secs(1) => return Err(format!("{ended}: stopped")),
            Err(_) => {
                let limit = patience(work.stall, left_then, &work.left);
                if since.elapsed() >= limit {
                    return Err(format!("{ended}: stalled for more than {}s without progress", limit.as_secs()));
                }
            }
        }
    }
}

async fn send_lane<S: AsyncRead + AsyncWrite + Unpin>(lane: &mut Lane<S>, work: &Sending) -> Result<(), String> {
    let mut waiting: HashMap<u32, (Piece, Asked)> = HashMap::new();
    work.active.fetch_add(1, Ordering::SeqCst);
    let ended = send_loop(lane, work, &mut waiting).await;
    work.active.fetch_sub(1, Ordering::SeqCst);
    if let Ok(mut plan) = work.plan.lock() {
        plan.1.extend(waiting.into_values().map(|(piece, _)| piece));
    }
    ended
}

async fn send_loop<S: AsyncRead + AsyncWrite + Unpin>(lane: &mut Lane<S>, work: &Sending, waiting: &mut HashMap<u32, (Piece, Asked)>) -> Result<(), String> {
    let mut depth = Depth::new(WRITES, 2);
    let mut id = 100u32;
    let mut batch = Vec::new();
    let mut frame = Vec::new();
    while !work.over() {
        if (work.interrupted)() {
            return Err("__INTERRUPTED__".into());
        }
        if waiting.len() + 2 <= depth.now {
            batch.clear();
            for _ in 0..2 {
                let Some((offset, len)) = work.next() else { break };
                id = id.wrapping_add(1);
                waiting.insert(id, ((offset, len), depth.asked()));
                let (_, read) = super::upload::append_sftp_write_frame_zero_copy(&mut batch, id, &lane.handle, &work.file, offset, len as usize, work.end)?;
                if read != len as usize {
                    return Err(super::upload::SOURCE_SHORTER.into());
                }
            }
            if !batch.is_empty() {
                write(&mut lane.stream, &batch, work).await?;
                if waiting.len() + 2 <= depth.now {
                    continue;
                }
            }
        }
        if waiting.is_empty() {
            tokio::time::sleep(LOOK_AGAIN).await; // the last pieces are with other lanes
            continue;
        }
        frame.clear();
        let answer = answer(&mut lane.stream, &mut frame, work.stall, &work.left, &work.refused, &work.interrupted).await;
        let Some((kind, answered)) = answer.map_err(|e| if e.contains("read error") { format!("{}: {e}", super::upload::LINE_ENDED) } else { e })? else { return Ok(()) };
        if kind != SSH_FXP_STATUS {
            return Err(format!("Unexpected SFTP packet type {kind} (expected SSH_FXP_STATUS)"));
        }
        let code = frame.get(9..13).map_or(1, |b| u32::from_be_bytes(b.try_into().unwrap()));
        if code != SSH_FX_OK {
            work.refused.store(true, Ordering::Release);
            let why = decode_string(&frame[4..], &mut 9).unwrap_or_else(|_| format!("SFTP error code {code}"));
            return Err(format!("SFTP write failed (req {answered}, code {code}): {why}"));
        }
        if let Some((piece, (asked, before))) = waiting.remove(&answered) {
            depth.answered(asked.elapsed(), before, WRITES);
            work.confirm(piece);
        }
    }
    Ok(())
}

pub(crate) struct Sent<S> {
    /// The lanes that still work, with the file open on each.
    pub usable: Vec<Lane<S>>,
    /// The bytes from the beginning that the server confirmed without a gap.
    pub confirmed: u64,
    pub refused: bool,
    pub result: Result<(), String>,
}

/// Sends `start..end` of `file` in pieces of `piece` bytes. `progress` gets the confirmed beginning and all that has
/// arrived, a few times a second.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn upload<S>(
    first: Lane<S>,
    more: Vec<ComingLane<S>>,
    start: u64,
    end: u64,
    file: std::fs::File,
    piece: u32,
    stall: Duration,
    interrupted: Interrupted,
    mut progress: impl FnMut(u64, u64),
) -> Sent<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let work = Arc::new(Sending {
        plan: Mutex::new((start, Vec::new())),
        confirmed: Mutex::new((start, BTreeMap::new())),
        end,
        piece,
        file,
        left: AtomicU64::new(end - start),
        active: AtomicUsize::new(0),
        refused: AtomicBool::new(false),
        stall,
        interrupted,
    });
    let mut lanes = tokio::task::JoinSet::new();
    let mut now: Vec<ComingLane<S>> = vec![Box::pin(async move { Some(first) })];
    let mut later = more;
    now.extend(later.drain(..later.len().min(START - 1)));
    let mut growth = Growth::new(Instant::now());
    let (mut usable, mut error, mut stands_in) = (Vec::new(), None, false);
    loop {
        for coming in now.drain(..) {
            let work = Arc::clone(&work);
            lanes.spawn(async move {
                let mut lane = come(coming, stands_in, &work.active, || work.over()).await?;
                let ended = send_lane(&mut lane, &work).await;
                Some((lane, ended))
            });
        }
        stands_in = false;
        match tokio::time::timeout(Duration::from_millis(50), lanes.join_next()).await {
            Err(_) => now = growth.next(&mut later, work.left.load(Ordering::Acquire)),
            Ok(None) => break,
            Ok(Some(Ok(Some((lane, Ok(())))))) => usable.push(lane),
            Ok(Some(Ok(Some((lane, Err(why)))))) => {
                // Stopped by the user, or a refused write: the channel itself is fine, but answers may be on their way.
                if why == "__INTERRUPTED__" || work.refused.load(Ordering::Acquire) && !why.starts_with(super::upload::LINE_ENDED) {
                    usable.push(lane);
                } else if !work.over() {
                    (now, stands_in) = (Vec::from_iter(later.pop()), true);
                }
                // The refusal says more than what followed from it.
                if error.is_none() || why.starts_with("SFTP write failed") {
                    error = Some(why);
                }
            }
            Ok(Some(Ok(None))) => {}
            Ok(Some(Err(why))) => error = Some(format!("Lane failed: {why}")),
        }
        progress(work.confirmed(), end - work.left.load(Ordering::Acquire));
    }
    let confirmed = work.confirmed();
    let result = if confirmed == end { Ok(()) } else { Err(error.unwrap_or_else(|| "The upload ended early".into())) };
    Sent { usable, confirmed, refused: work.refused.load(Ordering::Acquire), result }
}

/// Where no server checksum proves the file: reads parts of it back and compares them. A server that puts pieces in the
/// wrong place, or empties the file when one more connection opens it, is wrong in the first pieces or all over.
/// `resumed`: where this upload went on. What lies right before it is read back as a whole: it was sent last when the
/// line or the server went down.
pub(crate) async fn spot_check<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, path: &str, file: &mut std::fs::File, end: u64, piece: u32, resumed: u64) -> Result<(), String> {
    const BEFORE: u64 = 16 << 20;
    let pieces = end.div_ceil(u64::from(piece));
    let mut places: Vec<u64> = (0..16).chain((1..=16).map(|n| pieces * n / 17)).filter(|n| *n < pieces).map(|n| n * u64::from(piece)).collect();
    places.push(end.saturating_sub(PART));
    places.extend((resumed.saturating_sub(BEFORE)..resumed).step_by(PART as usize));
    places.sort_unstable();
    places.dedup();
    let parts = places.into_iter().map(|place| (place, PART.min(end - place) as u32));
    let wrong = compare_parts(stream, path, file, parts, |_| true).await?;
    wrong.map_or(Ok(()), |place| Err(format!("{DIFFERS} at byte {place}")))
}

pub(crate) const DIFFERS: &str = "The file on the server differs";

/// What one read asks for: every server answers this much at once.
pub(crate) const PART: u64 = 32 << 10;

/// Reads `parts` (place, length) of a server file back and compares them with `file`: the place of a difference, if any.
/// `compared` hears of every answer's bytes and ends the work with `false`. After an error answers are still on their
/// way: the channel must not be used again.
pub(crate) async fn compare_parts<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    path: &str,
    file: &mut std::fs::File,
    mut parts: impl Iterator<Item = (u64, u32)>,
    mut compared: impl FnMut(u64) -> bool,
) -> Result<Option<u64>, String> {
    use std::io::{Read, Seek, SeekFrom};
    /// Reads under way: 4 MiB, a full line up to 80 ms away at 50 MB/s.
    const WINDOW: usize = 128;
    const NO_ANSWER: Duration = Duration::from_secs(60);
    let handle = crate::sftp_pipeline::sftp_open_remote_file_async(stream, 1, path, crate::sftp_pipeline::SSH_FXF_READ).await?;
    let (mut asked, mut next_id, mut rests) = (HashMap::new(), 100u32, Vec::new());
    let (mut frame, mut wrong, mut refused, mut go_on) = (Vec::new(), None, None, true);
    loop {
        if go_on && wrong.is_none() && refused.is_none() && asked.len() <= WINDOW / 2 {
            let mut questions = Vec::new();
            while asked.len() < WINDOW {
                let Some((place, len)) = rests.pop().or_else(|| parts.next()) else { break };
                let mut question = vec![SSH_FXP_READ];
                question.extend_from_slice(&next_id.to_be_bytes());
                encode_bytes(&handle, &mut question);
                question.extend_from_slice(&place.to_be_bytes());
                question.extend_from_slice(&len.to_be_bytes());
                write_sftp_packet_unflushed(&mut questions, &question)?;
                asked.insert(next_id, (place, len));
                next_id = next_id.wrapping_add(1).max(100);
            }
            stream.write_all(&questions).await.map_err(|e| e.to_string())?;
            stream.flush().await.map_err(|e| e.to_string())?;
        }
        // Every answer is read, also after a difference: the channel is used again.
        if asked.is_empty() {
            break;
        }
        frame.clear();
        let answer = tokio::time::timeout(NO_ANSWER, read_sftp_frame_zero_copy(stream, &mut frame)).await;
        let (kind, id) = answer.map_err(|_| "The server does not answer".to_string())??;
        let (place, len) = asked.remove(&id).ok_or("Unexpected answer")?;
        // A file that may not be read is not a damaged one; the end before its size is.
        if kind != SSH_FXP_DATA && (kind != SSH_FXP_STATUS || frame.get(9..13) != Some(&SSH_FX_EOF.to_be_bytes())) {
            let code = frame.get(9..13).map_or(0, |code| u32::from_be_bytes([code[0], code[1], code[2], code[3]]));
            refused = Some(format!("the server refused to read it (code {code})"));
            continue;
        }
        let there = frame.get(13..).filter(|part| kind == SSH_FXP_DATA && !part.is_empty() && part.len() <= len as usize).unwrap_or_default();
        let mut here = vec![0; there.len()];
        file.seek(SeekFrom::Start(place)).and_then(|_| file.read_exact(&mut here)).map_err(|e| e.to_string())?;
        if there.is_empty() || there != here {
            let place = place + there.iter().zip(&here).position(|(a, b)| a != b).unwrap_or(0) as u64;
            wrong = Some(wrong.map_or(place, |other: u64| other.min(place)));
        } else if there.len() < len as usize {
            rests.push((place + there.len() as u64, len - there.len() as u32));
        }
        go_on &= compared(there.len() as u64);
    }
    let closed = crate::sftp_pipeline::sftp_close_remote_handle_async(stream, 2, &handle).await;
    // A difference counts, whatever the server says to the close.
    if wrong.is_none() {
        closed?;
    }
    match refused {
        Some(refused) if wrong.is_none() => Err(refused),
        _ if go_on => Ok(wrong),
        _ => Err("Stopped".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sftp_pipeline::{encode_string, write_sftp_packet_async, SSH_FX_FAILURE};
    use std::io::{Seek, SeekFrom};

    #[test]
    fn further_connections_come_only_while_they_make_the_file_faster() {
        // Bytes a second with each group -> how many groups came.
        let groups = |speeds: &[u64], mut left: u64| {
            let start = Instant::now();
            let (mut growth, mut come) = (Growth::new(start), 0);
            for tenth in 1.. {
                left = left.saturating_sub(speeds[come.min(speeds.len() - 1)] / 10);
                match growth.look(left, start + Duration::from_millis(100 * tenth)) {
                    Grow::NotYet => {}
                    Grow::Now => come += 1,
                    Grow::NoMore => return come,
                }
                if left == 0 {
                    return come;
                }
            }
            unreachable!()
        };
        const MB: u64 = 1_000_000;
        assert_eq!(groups(&[6 * MB, 11 * MB, 16 * MB, 16 * MB], 5000 * MB), 3, "a long line with loss: the third brings nothing");
        assert_eq!(groups(&[12 * MB], 5000 * MB), 1, "a full line: one try");
        assert_eq!(groups(&[100 * MB], 1000 * MB), 0, "soon done anyway");
        assert_eq!(growth_after_silence(), Grow::Now, "a slow sign-in is no answer");
    }

    #[test]
    fn a_slow_connection_has_little_under_way_and_a_fast_one_much() {
        // `speed` answers a second, one after the other, after a round trip of 180 ms.
        // Gives the least and the most seconds of work under way once it has settled.
        let settles_at = |speed: f64| {
            let (mut depth, mut line) = (Depth::new(32, 4), std::collections::VecDeque::new());
            let (mut now, mut least, mut most) = (0.0f64, usize::MAX, 0);
            for round in 0..6000 {
                while line.len() < depth.now {
                    line.push_back((now, depth.answers));
                }
                let (asked, before) = line.pop_front().unwrap();
                now = (now + 1.0 / speed).max(asked + 0.18);
                depth.answered(Duration::from_secs_f64(now - asked), before, 1024);
                if round > 3000 {
                    (least, most) = (least.min(depth.now), most.max(depth.now));
                }
            }
            (least as f64 / speed, most as f64 / speed)
        };
        for speed in [16.0, 100.0, 400.0] {
            let (least, most) = settles_at(speed);
            assert!(least >= 0.18 && most < 1.3, "{speed} answers a second: {least} to {most} s under way");
        }
    }

    fn growth_after_silence() -> Grow {
        let start = Instant::now();
        let mut growth = Growth::new(start);
        let looks = [(3, 900), (5, 900), (8, 900), (10, 890)];
        looks.map(|(s, left)| growth.look(left, start + Duration::from_secs(s))).into_iter().last().unwrap()
    }

    const SIZE: usize = 40 << 20;

    fn content() -> Arc<Vec<u8>> {
        Arc::new((0..SIZE as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect())
    }

    /// A lane to a server that holds `data`, gives at most `most` bytes per answer, and after `answers` of them does `then`.
    fn lane(data: &Arc<Vec<u8>>, most: usize, answers: usize, then: &'static str) -> Lane<tokio::io::DuplexStream> {
        let (client, mut server) = tokio::io::duplex(1 << 20);
        let data = Arc::clone(data);
        tokio::spawn(async move {
            let mut frame = Vec::new();
            let mut given = 0;
            while read_sftp_frame_zero_copy(&mut server, &mut frame).await.is_ok() {
                let tail = &frame[frame.len() - 12..];
                let offset = u64::from_be_bytes(tail[..8].try_into().unwrap()) as usize;
                let len = u32::from_be_bytes(tail[8..].try_into().unwrap()) as usize;
                let mut answer = vec![SSH_FXP_DATA];
                answer.extend_from_slice(&frame[5..9]);
                frame.clear();
                given += 1;
                if given > answers {
                    match then {
                        "closes" => return,
                        "is silent" => std::future::pending::<()>().await,
                        _ => {
                            answer[0] = SSH_FXP_STATUS;
                            answer.extend_from_slice(&SSH_FX_FAILURE.to_be_bytes());
                            encode_string("no", &mut answer);
                        }
                    }
                } else {
                    encode_bytes(&data[offset..(offset + len.min(most)).min(data.len())], &mut answer);
                }
                if write_sftp_packet_async(&mut server, &answer).await.is_err() || server.flush().await.is_err() {
                    return;
                }
            }
        });
        Lane { stream: client, handle: b"h".to_vec() }
    }

    fn soon(lane: Lane<tokio::io::DuplexStream>) -> ComingLane<tokio::io::DuplexStream> {
        Box::pin(async move { Some(lane) })
    }

    async fn run(first: Lane<tokio::io::DuplexStream>, more: Vec<ComingLane<tokio::io::DuplexStream>>, start: usize, data: &[u8], stop: bool) -> (usize, Result<PipelinedDownloadResult, String>, Vec<u8>) {
        let dir = crate::test_dir::tempdir().unwrap();
        let path = dir.path().join("part");
        std::fs::write(&path, &data[..start]).unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(start as u64)).unwrap();
        let options = PipelinedDownloadOptions { stall_timeout: Duration::from_secs(2), fsync_before_close: false, ..Default::default() };
        let seen = Arc::new(AtomicU64::new(0));
        let progress = { let seen = Arc::clone(&seen); Arc::new(move |done, _| { seen.fetch_max(done, Ordering::SeqCst); }) };
        let interrupted = { let seen = Arc::clone(&seen); Arc::new(move || stop && seen.load(Ordering::SeqCst) > 4 << 20) };
        let (usable, result) = download(first, more, start as u64, data.len() as u64, file, options, interrupted, progress).await;
        (usable.len(), result, std::fs::read(&path).unwrap())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pieces_of_several_lanes_make_the_file_and_its_checksum() {
        let data = content();
        // The second gives less than asked for, the third never comes.
        let more = vec![soon(lane(&data, 40_000, usize::MAX, "")), Box::pin(async { None }) as ComingLane<_>, soon(lane(&data, 1 << 20, usize::MAX, ""))];
        let (usable, result, file) = run(lane(&data, 1 << 20, usize::MAX, ""), more, 0, &data, false).await;
        let result = result.unwrap();
        assert!(file == *data);
        assert_eq!((usable, result.total_bytes_committed, result.sha256_hex), (3, SIZE as u64, Some(format!("{:x}", Sha256::digest(&*data)))));

        let (_, result, file) = run(lane(&data, 1 << 20, usize::MAX, ""), vec![soon(lane(&data, 1 << 20, usize::MAX, ""))], 10_000_001, &data, false).await;
        let result = result.unwrap();
        assert!(file == *data, "going on from a part file");
        assert_eq!((result.total_bytes_committed, result.sha256_hex), ((SIZE - 10_000_001) as u64, None));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lane_that_ends_leaves_its_pieces_to_the_others() {
        let data = content();
        for then in ["closes", "is silent", "refuses"] {
            // Also the first one: any lane that lives finishes the file.
            let (usable, result, file) = run(lane(&data, 1 << 20, 50, then), vec![soon(lane(&data, 1 << 20, usize::MAX, ""))], 0, &data, false).await;
            assert_eq!(result.unwrap().sha256_hex, Some(format!("{:x}", Sha256::digest(&*data))), "{then}");
            assert!(file == *data && usable == 1, "{then}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_is_on_disk_after_a_failure_is_a_whole_beginning() {
        let data = content();
        // A line that ends shows first in a read or in the next question, whichever comes first.
        for (then, stop, wanted) in [("closes", false, ["read error", "Failed to write"]), ("refuses", false, ["code 4"; 2]), ("is silent", false, ["stalled"; 2]), ("", true, ["__INTERRUPTED__"; 2])] {
            let answers = if stop { usize::MAX } else { 40 };
            let (_, result, file) = run(lane(&data, 1 << 20, answers, then), vec![soon(lane(&data, 1 << 20, answers, then))], 0, &data, stop).await;
            let error = result.err().unwrap();
            assert!(wanted.iter().any(|w| error.contains(w)), "{then}: {error}");
            assert!(!file.is_empty() && file.len() < SIZE && file[..] == data[..file.len()], "{then}: {} bytes", file.len());
        }
    }

    /// A lane to a server that writes into `disk`; after `answers` writes it does `then`.
    fn sink(disk: &Arc<Mutex<Vec<u8>>>, answers: usize, then: &'static str) -> Lane<tokio::io::DuplexStream> {
        sink_after(disk, answers, then, Arc::new(AtomicUsize::new(1)))
    }

    /// The same, but no write is answered before `asked` is more than 0 (at most a second).
    fn sink_after(disk: &Arc<Mutex<Vec<u8>>>, answers: usize, then: &'static str, asked: Arc<AtomicUsize>) -> Lane<tokio::io::DuplexStream> {
        let start = Instant::now();
        let (client, mut server) = tokio::io::duplex(1 << 20);
        let disk = Arc::clone(disk);
        tokio::spawn(async move {
            let mut frame = Vec::new();
            let mut given = 0;
            while read_sftp_frame_zero_copy(&mut server, &mut frame).await.is_ok() {
                // id 5..9, handle "h" 9..14, offset 14..22, length 22..26
                let offset = u64::from_be_bytes(frame[14..22].try_into().unwrap()) as usize;
                given += 1;
                while asked.load(Ordering::SeqCst) == 0 && start.elapsed() < Duration::from_secs(1) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let mut code = SSH_FX_OK;
                if given > answers {
                    match then {
                        "closes" => return,
                        "is silent" => std::future::pending::<()>().await,
                        _ => code = SSH_FX_FAILURE,
                    }
                } else {
                    let data = &frame[26..];
                    disk.lock().unwrap()[offset..offset + data.len()].copy_from_slice(data);
                }
                let mut answer = vec![SSH_FXP_STATUS];
                answer.extend_from_slice(&frame[5..9]);
                answer.extend_from_slice(&code.to_be_bytes());
                encode_string("no", &mut answer);
                frame.clear();
                if write_sftp_packet_async(&mut server, &answer).await.is_err() || server.flush().await.is_err() {
                    return;
                }
            }
        });
        Lane { stream: client, handle: b"h".to_vec() }
    }

    async fn send(lanes: [(usize, &'static str); 2], start: usize, data: &[u8], stop: bool) -> (Sent<tokio::io::DuplexStream>, Vec<u8>, u64) {
        let dir = crate::test_dir::tempdir().unwrap();
        let path = dir.path().join("source");
        std::fs::write(&path, data).unwrap();
        let disk = Arc::new(Mutex::new(vec![0; data.len()]));
        let [first, second] = lanes.map(|(answers, then)| sink(&disk, answers, then));
        let seen = Arc::new(AtomicU64::new(0));
        // Stops at the 60th look: a lane sends at most two of the 210 pieces between two looks, so it is never done by then.
        let looks = AtomicU64::new(0);
        let interrupted = Arc::new(move || stop && looks.fetch_add(1, Ordering::SeqCst) >= 60);
        let file = std::fs::File::open(&path).unwrap();
        let sent = upload(first, vec![soon(second)], start as u64, data.len() as u64, file, 200_000, Duration::from_secs(2), interrupted, |done, arrived| { assert!(arrived >= done); seen.store(done, Ordering::SeqCst); }).await;
        let disk = disk.lock().unwrap().clone();
        (sent, disk, seen.load(Ordering::SeqCst))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_upload_over_lanes_arrives_whole_also_when_one_ends() {
        let data = content();
        let whole = (usize::MAX, "");
        for (lanes, usable) in [([whole, whole], 2), ([(40, "closes"), whole], 1), ([whole, (40, "is silent")], 1)] {
            for start in [0, 5_000_001] {
                let (sent, disk, seen) = send(lanes, start, &data, false).await;
                assert_eq!((sent.result, sent.confirmed, seen, sent.usable.len()), (Ok(()), SIZE as u64, SIZE as u64, usable), "{lanes:?}");
                assert!(disk[start..] == data[start..] && disk[..start].iter().all(|b| *b == 0), "{lanes:?}");
            }
        }
    }

    /// The speed was taken from the beginning without a gap: one slow connection made it 0, then very high.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_arrived_behind_a_gap_counts_as_arrived() {
        let data = content();
        let dir = crate::test_dir::tempdir().unwrap();
        let path = dir.path().join("source");
        std::fs::write(&path, &*data).unwrap();
        let disk = Arc::new(Mutex::new(vec![0; SIZE]));
        let lanes = (sink(&disk, 0, "is silent"), sink(&disk, usize::MAX, ""));
        let (mut most, file) = ((0, 0), std::fs::File::open(&path).unwrap());
        let sent = upload(lanes.0, vec![soon(lanes.1)], 0, SIZE as u64, file, 200_000, Duration::from_secs(2), Arc::new(|| false), |done, arrived| {
            if done < 5_000_000 { most = most.max((arrived, done)); }
        }).await;
        assert_eq!(sent.result, Ok(()));
        assert!(most.0 > 30_000_000, "{most:?}");
    }

    /// A long upload got slower and slower: a connection that ended was missing for the rest of the file.
    #[tokio::test(flavor = "multi_thread")]
    async fn another_connection_takes_the_place_of_one_that_ended() {
        let data = content();
        let dir = crate::test_dir::tempdir().unwrap();
        let path = dir.path().join("source");
        std::fs::write(&path, &*data).unwrap();
        let disk = Arc::new(Mutex::new(vec![0; SIZE]));
        let asked = Arc::new(AtomicUsize::new(0));
        let spare = |n: usize| -> ComingLane<_> {
            let (asked, lane) = (Arc::clone(&asked), sink(&disk, usize::MAX, ""));
            Box::pin(async move { asked.fetch_add(n, Ordering::SeqCst); Some(lane) })
        };
        // The others answer only when the new one has been asked for: a fast PC had sent everything by then, and nobody
        // was needed any more.
        let other = || sink_after(&disk, usize::MAX, "", Arc::clone(&asked));
        let mut more: Vec<_> = (0..START - 2).map(|_| soon(other())).collect();
        more.push(soon(sink(&disk, 3, "closes")));
        more.extend([spare(1), spare(1)]);
        let file = std::fs::File::open(&path).unwrap();
        let sent = upload(other(), more, 0, SIZE as u64, file, 200_000, Duration::from_secs(2), Arc::new(|| false), |_, _| {}).await;
        assert_eq!((sent.result, asked.load(Ordering::SeqCst)), (Ok(()), 1));
        assert!(*disk.lock().unwrap() == *data);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nobody_waits_for_a_new_connection_when_all_the_others_ended() {
        let active = AtomicUsize::new(0);
        let never: ComingLane<tokio::io::DuplexStream> = Box::pin(std::future::pending());
        let come = tokio::time::timeout(Duration::from_secs(5), come(never, true, &active, || false)).await;
        assert!(come.unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_upload_confirms_only_what_is_there_without_a_gap() {
        let data = content();
        let cases = [([(30, "closes"), (60, "closes")], super::super::upload::LINE_ENDED), ([(30, "is silent"), (60, "is silent")], "stalled"), ([(60, "refuses"), (usize::MAX, "")], "SFTP write failed")];
        for (lanes, wanted) in cases {
            let (sent, disk, _) = send(lanes, 0, &data, false).await;
            let error = sent.result.err().unwrap();
            assert!(error.starts_with(wanted) || wanted == "stalled" && error.contains(wanted), "{lanes:?}: {error}");
            assert_eq!(sent.refused, wanted == "SFTP write failed");
            let confirmed = sent.confirmed as usize;
            assert!(confirmed > 0 && confirmed < SIZE && disk[..confirmed] == data[..confirmed], "{lanes:?}: {confirmed}");
        }
        let (sent, disk, _) = send([(usize::MAX, ""); 2], 0, &data, true).await;
        assert_eq!(sent.result, Err("__INTERRUPTED__".to_string()));
        assert!(sent.confirmed < SIZE as u64);
        assert!(disk[..sent.confirmed as usize] == data[..sent.confirmed as usize]);
    }
}
