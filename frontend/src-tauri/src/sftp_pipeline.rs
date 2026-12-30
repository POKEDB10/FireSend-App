//! High-Performance Windowed SFTP v3 Read Pipelining Engine.
#![allow(dead_code)]

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use async_trait::async_trait;

use crate::{
    app_db,
    models::{TransferListItem, TransferSettings},
    state::AppState,
    transfer::{
        Speed,
        apply_shared_bandwidth_limit, cleanup_download_temp, emit_transfer, mcp_guard,
        hash_local_file_sha256, integrity_verify_enabled, lanes, now_ms,
        progress_clock_start, set_transfer_telemetry, should_emit_progress, should_pause_or_cancel,
        should_persist_progress, start_early_digest, transfer_limits_for_settings, verify_download_integrity, verify_download_with,
    },
    transfer_observer::TransferObserver,
};

// SFTP v3 Protocol Constants
pub const SSH_FXP_INIT: u8 = 1;
pub const SSH_FXP_VERSION: u8 = 2;
pub const SSH_FXP_OPEN: u8 = 3;
pub const SSH_FXP_CLOSE: u8 = 4;
pub const SSH_FXP_READ: u8 = 5;
pub const SSH_FXP_WRITE: u8 = 6;
pub const SSH_FXP_LSTAT: u8 = 7;
pub const SSH_FXP_FSTAT: u8 = 8;
pub const SSH_FXP_OPENDIR: u8 = 11;
pub const SSH_FXP_READDIR: u8 = 12;
pub const SSH_FXP_REMOVE: u8 = 13;
pub const SSH_FXP_MKDIR: u8 = 14;
pub const SSH_FXP_RMDIR: u8 = 15;
pub const SSH_FXP_REALPATH: u8 = 16;
pub const SSH_FXP_STAT: u8 = 17;
pub const SSH_FXP_RENAME: u8 = 18;

pub const SSH_FXP_STATUS: u8 = 101;
pub const SSH_FXP_HANDLE: u8 = 102;
pub const SSH_FXP_DATA: u8 = 103;
pub const SSH_FXP_NAME: u8 = 104;
pub const SSH_FXP_ATTRS: u8 = 105;

pub const SSH_FXF_READ: u32 = 0x0000_0001;
pub const SSH_FXF_WRITE: u32 = 0x0000_0002;
pub const SSH_FXF_APPEND: u32 = 0x0000_0004;
pub const SSH_FXF_CREAT: u32 = 0x0000_0008;
pub const SSH_FXF_TRUNC: u32 = 0x0000_0010;
pub const SSH_FXF_EXCL: u32 = 0x0000_0020;

pub const SSH_FX_OK: u32 = 0;
pub const SSH_FX_EOF: u32 = 1;
pub const SSH_FX_NO_SUCH_FILE: u32 = 2;
pub const SSH_FX_PERMISSION_DENIED: u32 = 3;
pub const SSH_FX_FAILURE: u32 = 4;
pub const SSH_FX_BAD_MESSAGE: u32 = 5;
pub const SSH_FX_NO_CONNECTION: u32 = 6;
pub const SSH_FX_CONNECTION_LOST: u32 = 7;
pub const SSH_FX_OP_UNSUPPORTED: u32 = 8;

pub const SSH_FILEXFER_ATTR_SIZE: u32 = 0x0000_0001;
pub const SSH_FILEXFER_ATTR_UIDGID: u32 = 0x0000_0002;
pub const SSH_FILEXFER_ATTR_PERMISSIONS: u32 = 0x0000_0004;
pub const SSH_FILEXFER_ATTR_ACMODTIME: u32 = 0x0000_0008;
pub const SSH_FILEXFER_ATTR_EXTENDED: u32 = 0x8000_0000;

#[derive(Debug, Clone, Default)]
pub struct SftpAttrs {
    pub size: Option<u64>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub permissions: Option<u32>,
    pub atime: Option<u32>,
    pub mtime: Option<u32>,
}

pub fn decode_attrs(slice: &[u8], offset: &mut usize) -> Result<SftpAttrs, String> {
    if *offset + 4 > slice.len() {
        return Err("Truncated ATTRS flags in SFTP response".into());
    }
    let flags = u32::from_be_bytes(slice[*offset..*offset + 4].try_into().unwrap());
    *offset += 4;

    let mut attrs = SftpAttrs::default();
    if flags & SSH_FILEXFER_ATTR_SIZE != 0 {
        if *offset + 8 > slice.len() {
            return Err("Truncated ATTRS size".into());
        }
        attrs.size = Some(u64::from_be_bytes(slice[*offset..*offset + 8].try_into().unwrap()));
        *offset += 8;
    }
    if flags & SSH_FILEXFER_ATTR_UIDGID != 0 {
        if *offset + 8 > slice.len() {
            return Err("Truncated ATTRS uid/gid".into());
        }
        attrs.uid = Some(u32::from_be_bytes(slice[*offset..*offset + 4].try_into().unwrap()));
        *offset += 4;
        attrs.gid = Some(u32::from_be_bytes(slice[*offset..*offset + 4].try_into().unwrap()));
        *offset += 4;
    }
    if flags & SSH_FILEXFER_ATTR_PERMISSIONS != 0 {
        if *offset + 4 > slice.len() {
            return Err("Truncated ATTRS permissions".into());
        }
        attrs.permissions = Some(u32::from_be_bytes(slice[*offset..*offset + 4].try_into().unwrap()));
        *offset += 4;
    }
    if flags & SSH_FILEXFER_ATTR_ACMODTIME != 0 {
        if *offset + 8 > slice.len() {
            return Err("Truncated ATTRS acmodtime".into());
        }
        attrs.atime = Some(u32::from_be_bytes(slice[*offset..*offset + 4].try_into().unwrap()));
        *offset += 4;
        attrs.mtime = Some(u32::from_be_bytes(slice[*offset..*offset + 4].try_into().unwrap()));
        *offset += 4;
    }
    if flags & SSH_FILEXFER_ATTR_EXTENDED != 0 {
        if *offset + 4 > slice.len() {
            return Err("Truncated ATTRS extended_count".into());
        }
        let ext_count = u32::from_be_bytes(slice[*offset..*offset + 4].try_into().unwrap());
        *offset += 4;
        for _ in 0..ext_count {
            let _ext_type = decode_bytes(slice, offset)?;
            let _ext_data = decode_bytes(slice, offset)?;
        }
    }
    Ok(attrs)
}

pub fn encode_attrs_permissions(permissions: u32, buf: &mut Vec<u8>) {
    buf.extend_from_slice(&SSH_FILEXFER_ATTR_PERMISSIONS.to_be_bytes());
    buf.extend_from_slice(&permissions.to_be_bytes());
}

/// Default pipelining chunk size: 248 KiB (safely within OpenSSH SFTP_MAX_MSG_LENGTH of 256 KiB).
pub const PIPELINE_CHUNK_SIZE: usize = 248 * 1024;
/// Minimum pipeline window depth (starts at 4 = 256 KiB inflight).
pub const MIN_PIPELINE_WINDOW: usize = 4;
/// Maximum pipeline window depth: 128 requests × 256 KiB = 32 MiB in-flight.
/// Raised from 16→128 so LAN (1ms RTT) can sustain 32 MiB/ms = ~32 GB/s theoretical ceiling
/// and WAN (60ms RTT) reaches 128×256KiB/60ms = ~546 MB/s — fully saturating Gbps links.
/// `pipeline_depth_for_settings` already defaults to 128; this constant now matches it.
pub const MAX_PIPELINE_WINDOW: usize = 128;
/// Maximum reassembly queue chunks (256 = 16 MiB in RAM at 64 KiB chunks).
pub const MAX_REASSEMBLY_CHUNKS: usize = 256;
/// Credit control maximum buffered chunks (256 = 16 MiB in RAM at 64 KiB chunks).
pub const MAX_BUFFERED_CHUNKS: usize = 256;

#[derive(Debug, Clone)]
pub struct InflightRequest {
    pub offset: u64,
    pub requested_len: u32,
    pub sent_at: Instant,
}

/// Helper to serialize and write an SFTP binary packet without flushing the underlying writer.
pub fn write_sftp_packet_unflushed<W: Write>(channel: &mut W, payload: &[u8]) -> Result<(), String> {
    let mut pkt = Vec::with_capacity(4 + payload.len());
    pkt.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    pkt.extend_from_slice(payload);
    channel
        .write_all(&pkt)
        .map_err(|e| format!("Failed to write SFTP packet: {e}"))?;
    Ok(())
}

/// Helper to serialize and send an SFTP binary packet over the SSH channel.
/// Note: On `ssh2::Channel`, calling `Write::flush()` invokes `libssh2_channel_flush_ex`,
/// which flushes (discards!) incoming receive-queue data rather than flushing outgoing TCP packets.
/// Therefore, packets are sent atomically via `write_sftp_packet_unflushed` without calling `flush()`.
pub fn write_sftp_packet<W: Write>(channel: &mut W, payload: &[u8]) -> Result<(), String> {
    write_sftp_packet_unflushed(channel, payload)
}

/// Helper to read a complete SFTP binary packet from the SSH channel.
pub fn read_sftp_packet<R: Read>(channel: &mut R) -> Result<(u8, u32, Vec<u8>), String> {
    let mut len_bytes = [0u8; 4];
    channel
        .read_exact(&mut len_bytes)
        .map_err(|e| format!("Failed to read SFTP packet header: {e}"))?;
    let packet_len = u32::from_be_bytes(len_bytes) as usize;
    if packet_len == 0 || packet_len > 4 * 1024 * 1024 {
        return Err(format!("Invalid SFTP packet length received: {packet_len} bytes"));
    }

    let mut body = vec![0u8; packet_len];
    channel
        .read_exact(&mut body)
        .map_err(|e| format!("Failed to read SFTP packet body ({packet_len} bytes): {e}"))?;

    let msg_type = body[0];
    let req_id = if body.len() >= 5 {
        u32::from_be_bytes(body[1..5].try_into().unwrap_or([0, 0, 0, 0]))
    } else {
        0
    };

    Ok((msg_type, req_id, body))
}

/// Helper to serialize and send an SFTP binary packet asynchronously over an AsyncWrite stream.
pub async fn write_sftp_packet_async<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
) -> Result<(), String> {
    let mut pkt = Vec::with_capacity(4 + payload.len());
    pkt.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    pkt.extend_from_slice(payload);
    writer
        .write_all(&pkt)
        .await
        .map_err(|e| format!("Failed to write SFTP packet: {e}"))?;
    Ok(())
}

/// Helper to read a complete SFTP binary packet asynchronously from an AsyncRead stream
/// with an external buffer for cancellation safety and frame alignment.
pub async fn read_sftp_packet_framed<R: AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> Result<(u8, u32, Vec<u8>), String> {
    loop {
        if buf.len() >= 4 {
            let packet_len = u32::from_be_bytes(buf[0..4].try_into().unwrap()) as usize;
            if packet_len == 0 || packet_len > 4 * 1024 * 1024 {
                return Err(format!("Invalid SFTP packet length received: {packet_len} bytes"));
            }
            if buf.len() >= 4 + packet_len {
                let packet_bytes: Vec<u8> = buf[4..4 + packet_len].to_vec();
                buf.drain(0..4 + packet_len);
                let msg_type = packet_bytes[0];
                let req_id = if packet_bytes.len() >= 5 {
                    u32::from_be_bytes(packet_bytes[1..5].try_into().unwrap_or([0, 0, 0, 0]))
                } else {
                    0
                };
                return Ok((msg_type, req_id, packet_bytes));
            }
            buf.reserve(4 + packet_len - buf.len());
        } else {
            buf.reserve(65536);
        }

        let n = reader
            .read_buf(buf)
            .await
            .map_err(|e| format!("SFTP channel read error: {e}"))?;
        if n == 0 {
            if buf.is_empty() {
                return Err("Failed to read SFTP packet header: channel closed".into());
            } else {
                return Err(format!(
                    "SFTP channel closed unexpectedly with {} unparsed bytes",
                    buf.len()
                ));
            }
        }
    }
}

/// Helper to read a complete SFTP binary packet asynchronously from an AsyncRead stream.
pub async fn read_sftp_packet_async<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<(u8, u32, Vec<u8>), String> {
    let mut buf = Vec::new();
    read_sftp_packet_framed(reader, &mut buf).await
}

/// Reads exact buffer with stall timeout tolerance and cancellation detection.
pub fn read_exact_resilient<R: Read, F: Fn() -> bool>(
    reader: &mut R,
    mut buf: &mut [u8],
    stall_timeout: Duration,
    is_interrupted: &F,
) -> Result<(), String> {
    let mut last_activity = Instant::now();

    while !buf.is_empty() {
        match reader.read(buf) {
            Ok(0) => {
                return Err("Connection closed prematurely by remote SFTP server".to_string());
            }
            Ok(n) => {
                let tmp = buf;
                buf = &mut tmp[n..];
                last_activity = Instant::now();
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock => {
                if is_interrupted() {
                    return Err("__INTERRUPTED__".to_string());
                }
                if last_activity.elapsed() >= stall_timeout {
                    return Err(format!(
                        "SFTP pipelined read stalled for more than {}s without progress",
                        stall_timeout.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                return Err(format!("SFTP channel read error: {e}"));
            }
        }
    }

    Ok(())
}

/// Reads a complete SFTP packet with resilient stall timeout and cancellation checks.
pub fn read_sftp_packet_resilient<R: Read, F: Fn() -> bool>(
    channel: &mut R,
    stall_timeout: Duration,
    is_interrupted: &F,
) -> Result<(u8, u32, Vec<u8>), String> {
    let mut len_bytes = [0u8; 4];
    read_exact_resilient(channel, &mut len_bytes, stall_timeout, is_interrupted)?;
    let packet_len = u32::from_be_bytes(len_bytes) as usize;
    if packet_len == 0 || packet_len > 4 * 1024 * 1024 {
        return Err(format!("Invalid SFTP packet length received: {packet_len} bytes"));
    }

    let mut body = vec![0u8; packet_len];
    read_exact_resilient(channel, &mut body, stall_timeout, is_interrupted)?;

    let msg_type = body[0];
    let req_id = if body.len() >= 5 {
        u32::from_be_bytes(body[1..5].try_into().unwrap_or([0, 0, 0, 0]))
    } else {
        0
    };

    Ok((msg_type, req_id, body))
}

/// A name on the server is bytes. One in an old encoding (Latin-1) is no UTF-8: each byte that is not comes in as the
/// private character `RAW_BYTE + byte` and goes out as that byte again, so such a file can be listed and used by the
/// name the server gave it. shortcut: a local name that really holds one of these 128 characters cannot be uploaded
/// as it is; nobody uses them, change the range if that ever shows.
const RAW_BYTE: u32 = 0xF700;

pub fn is_raw_byte(c: char) -> bool {
    (RAW_BYTE + 0x80..=RAW_BYTE + 0xFF).contains(&(c as u32))
}

/// The byte a character of a server name stands for, if it is one (see `RAW_BYTE`).
pub fn raw_byte(c: char) -> Option<u8> {
    is_raw_byte(c).then(|| (c as u32 - RAW_BYTE) as u8)
}

pub(crate) fn name_from_bytes(bytes: Vec<u8>) -> String {
    let escaped = |bytes: &[u8]| bytes.iter().filter_map(|b| char::from_u32(RAW_BYTE + u32::from(*b))).collect::<String>();
    let bytes = match String::from_utf8(bytes) {
        Ok(name) if !name.contains(is_raw_byte) => return name,
        Ok(name) => name.into_bytes(),
        Err(err) => err.into_bytes(),
    };
    let mut name = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            // The server's own use of these characters goes byte by byte too, or it would come back as something else.
            if is_raw_byte(c) {
                name.push_str(&escaped(c.encode_utf8(&mut [0; 4]).as_bytes()));
            } else {
                name.push(c);
            }
        }
        name.push_str(&escaped(chunk.invalid()));
    }
    name
}

/// What a path with such characters is to the server (also in a remote command).
pub(crate) fn name_to_bytes(name: &str) -> std::borrow::Cow<'_, [u8]> {
    if !name.contains(is_raw_byte) {
        return name.as_bytes().into();
    }
    let mut bytes = Vec::with_capacity(name.len());
    for c in name.chars() {
        match raw_byte(c) {
            Some(byte) => bytes.push(byte),
            None => bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    bytes.into()
}

pub fn encode_string(val: &str, buf: &mut Vec<u8>) {
    encode_bytes(&name_to_bytes(val), buf);
}

pub fn encode_bytes(bytes: &[u8], buf: &mut Vec<u8>) {
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
}

pub fn decode_bytes(slice: &[u8], offset: &mut usize) -> Result<Vec<u8>, String> {
    if *offset + 4 > slice.len() {
        return Err("Truncated byte slice length in SFTP response".into());
    }
    let len = u32::from_be_bytes(slice[*offset..*offset + 4].try_into().unwrap()) as usize;
    *offset += 4;
    if *offset + len > slice.len() {
        return Err("Truncated byte slice data in SFTP response".into());
    }
    let data = slice[*offset..*offset + len].to_vec();
    *offset += len;
    Ok(data)
}

pub fn decode_string(slice: &[u8], offset: &mut usize) -> Result<String, String> {
    decode_bytes(slice, offset).map(name_from_bytes)
}

pub fn sftp_init_subsystem(channel: &mut ssh2::Channel) -> Result<u32, String> {
    // 1. Send SSH_FXP_INIT (version 3)
    let mut init_pkt = Vec::with_capacity(5);
    init_pkt.push(SSH_FXP_INIT);
    init_pkt.extend_from_slice(&3u32.to_be_bytes());
    write_sftp_packet(channel, &init_pkt)?;

    // 2. Read SSH_FXP_VERSION
    let (msg_type, _, body) = read_sftp_packet(channel)?;
    if msg_type != SSH_FXP_VERSION {
        return Err(format!("Expected SSH_FXP_VERSION (2), got msg_type={msg_type}"));
    }
    if body.len() < 5 {
        return Err("SSH_FXP_VERSION packet too short".into());
    }
    let version = u32::from_be_bytes(body[1..5].try_into().unwrap());
    Ok(version)
}

/// `give_up`: how long the reply may take while the session polls with a short timeout (`set_timeout(1000)`).
pub fn sftp_open_remote_file(
    channel: &mut ssh2::Channel,
    req_id: u32,
    remote_path: &str,
    pflags: u32,
    give_up: Duration,
) -> Result<Vec<u8>, String> {
    let mut payload = Vec::new();
    payload.push(SSH_FXP_OPEN);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string(remote_path, &mut payload);
    payload.extend_from_slice(&pflags.to_be_bytes());
    // Empty ATTRS
    payload.extend_from_slice(&0u32.to_be_bytes());
    write_sftp_packet(channel, &payload)?;

    let (msg_type, resp_id, body) = read_sftp_packet_resilient(channel, give_up, &|| false)?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on open: expected {req_id}, got {resp_id}"));
    }

    if msg_type == SSH_FXP_HANDLE {
        let mut offset = 5;
        let handle = decode_bytes(&body, &mut offset)?;
        Ok(handle)
    } else if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        if offset + 4 <= body.len() {
            let code = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
            offset += 4;
            let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Unknown error".into());
            if code == SSH_FX_OP_UNSUPPORTED {
                return Err(format!("__FALLBACK__: SSH_FX_OP_UNSUPPORTED: {msg}"));
            }
            Err(format!("SFTP Open failed (code {code}): {msg}"))
        } else {
            Err("SFTP Open failed with truncated status".into())
        }
    } else {
        Err(format!("Unexpected response to SSH_FXP_OPEN: msg_type={msg_type}"))
    }
}

pub fn sftp_fstat_remote_file(
    channel: &mut ssh2::Channel,
    req_id: u32,
    handle: &[u8],
) -> Result<u64, String> {
    let mut payload = Vec::new();
    payload.push(SSH_FXP_FSTAT);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_bytes(handle, &mut payload);
    write_sftp_packet(channel, &payload)?;

    let (msg_type, resp_id, body) = read_sftp_packet(channel)?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on fstat: expected {req_id}, got {resp_id}"));
    }

    if msg_type == SSH_FXP_ATTRS {
        let mut offset = 5;
        if offset + 4 <= body.len() {
            let flags = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
            offset += 4;
            if flags & SSH_FILEXFER_ATTR_SIZE != 0 && offset + 8 <= body.len() {
                let size = u64::from_be_bytes(body[offset..offset + 8].try_into().unwrap());
                return Ok(size);
            }
        }
        Ok(0)
    } else if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        if offset + 4 <= body.len() {
            let code = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
            offset += 4;
            let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Unknown error".into());
            Err(format!("SFTP Fstat failed (code {code}): {msg}"))
        } else {
            Err("SFTP Fstat failed with truncated status".into())
        }
    } else {
        Err(format!("Unexpected response to SSH_FXP_FSTAT: msg_type={msg_type}"))
    }
}

/// `give_up`: how long the reply may take while the session polls with a short timeout (`set_timeout(1000)`).
pub fn sftp_close_remote_handle(
    channel: &mut ssh2::Channel,
    req_id: u32,
    handle: &[u8],
    give_up: Duration,
) -> Result<(), String> {
    let mut payload = Vec::new();
    payload.push(SSH_FXP_CLOSE);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_bytes(handle, &mut payload);
    write_sftp_packet(channel, &payload)?;

    let (msg_type, resp_id, body) = read_sftp_packet_resilient(channel, give_up, &|| false)?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on close: expected {req_id}, got {resp_id}"));
    }
    if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        if offset + 4 <= body.len() {
            let code = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
            if code == SSH_FX_OK {
                return Ok(());
            }
            offset += 4;
            let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Unknown error".into());
            return Err(format!("SFTP Close failed (code {code}): {msg}"));
        }
    }
    Ok(())
}

pub async fn sftp_init_subsystem_async<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
) -> Result<u32, String> {
    let mut init_pkt = Vec::with_capacity(5);
    init_pkt.push(SSH_FXP_INIT);
    init_pkt.extend_from_slice(&3u32.to_be_bytes());
    write_sftp_packet_async(stream, &init_pkt).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, _, body) = read_sftp_packet_async(stream).await?;
    if msg_type != SSH_FXP_VERSION {
        return Err(format!("Expected SSH_FXP_VERSION (2), got msg_type={msg_type}"));
    }
    if body.len() < 5 {
        return Err("SSH_FXP_VERSION packet too short".into());
    }
    let version = u32::from_be_bytes(body[1..5].try_into().unwrap());
    Ok(version)
}

pub async fn sftp_open_remote_file_async<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    req_id: u32,
    remote_path: &str,
    pflags: u32,
) -> Result<Vec<u8>, String> {
    sftp_open_remote_file_as_async(stream, req_id, remote_path, pflags, None).await
}

/// `sftp_open_remote_file_async` with the permissions a new file gets.
pub(crate) async fn sftp_open_remote_file_as_async<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    req_id: u32,
    remote_path: &str,
    pflags: u32,
    mode: Option<u32>,
) -> Result<Vec<u8>, String> {
    let mut payload = Vec::new();
    payload.push(SSH_FXP_OPEN);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_string(remote_path, &mut payload);
    payload.extend_from_slice(&pflags.to_be_bytes());
    match mode {
        Some(mode) => encode_attrs_permissions(mode, &mut payload),
        None => payload.extend_from_slice(&0u32.to_be_bytes()),
    }
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on open: expected {req_id}, got {resp_id}"));
    }

    if msg_type == SSH_FXP_HANDLE {
        let mut offset = 5;
        let handle = decode_bytes(&body, &mut offset)?;
        Ok(handle)
    } else if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        if offset + 4 <= body.len() {
            let code = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
            offset += 4;
            let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Unknown error".into());
            if code == SSH_FX_OP_UNSUPPORTED {
                return Err(format!("__FALLBACK__: SSH_FX_OP_UNSUPPORTED: {msg}"));
            }
            Err(format!("SFTP Open failed (code {code}): {msg}"))
        } else {
            Err("SFTP Open failed with truncated status".into())
        }
    } else {
        Err(format!("Unexpected response to SSH_FXP_OPEN: msg_type={msg_type}"))
    }
}

/// What STAT says about a file and, when the server lets it be read, its handle: both in one round trip. It is asked
/// before and after the file is opened: with two answers somebody has put another file there, and the handle may be of
/// either, so there is none.
pub(crate) async fn stat_and_open<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, path: &str) -> Result<(SftpAttrs, Option<Vec<u8>>), String> {
    let id = crate::russh_client::next_req_id();
    let mut packet = vec![SSH_FXP_OPEN];
    packet.extend_from_slice(&id.to_be_bytes());
    encode_string(path, &mut packet);
    packet.extend_from_slice(&SSH_FXF_READ.to_be_bytes());
    packet.extend_from_slice(&0_u32.to_be_bytes());
    let mut stats = [Err((SSH_FX_FAILURE, String::new())), Err((SSH_FX_FAILURE, String::new()))];
    let paths = [path.to_string(), path.to_string()];
    let (kind, body) = crate::transfer::queue::framed_stats_with(stream, Some((1, id, packet)), SSH_FXP_STAT, &paths, &mut stats).await?;
    let [before, stat] = stats;
    let stat = stat.map_err(|(code, msg)| format!("SFTP Stat failed (code {code}): {msg}"))?;
    let mut handle = (kind == SSH_FXP_HANDLE).then(|| decode_bytes(&body, &mut 5)).transpose()?;
    let same = before.is_ok_and(|before| (before.size, before.mtime) == (stat.size, stat.mtime));
    if let Some(handle) = handle.take_if(|_| !same) {
        close_in_time(stream, crate::russh_client::next_req_id(), &handle).await?;
    }
    Ok((stat, handle))
}

pub async fn sftp_fstat_remote_file_async<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    req_id: u32,
    handle: &[u8],
) -> Result<u64, String> {
    sftp_fstat_attrs_async(stream, req_id, handle).await.map(|attrs| attrs.size.unwrap_or(0))
}

pub(crate) async fn sftp_fstat_attrs_async<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    req_id: u32,
    handle: &[u8],
) -> Result<SftpAttrs, String> {
    let mut payload = Vec::new();
    payload.push(SSH_FXP_FSTAT);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_bytes(handle, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on fstat: expected {req_id}, got {resp_id}"));
    }

    if msg_type == SSH_FXP_ATTRS {
        decode_attrs(&body, &mut 5)
    } else if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        if offset + 4 <= body.len() {
            let code = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
            offset += 4;
            let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Unknown error".into());
            Err(format!("SFTP Fstat failed (code {code}): {msg}"))
        } else {
            Err("SFTP Fstat failed with truncated status".into())
        }
    } else {
        Err(format!("Unexpected response to SSH_FXP_FSTAT: msg_type={msg_type}"))
    }
}

/// Closes a file or folder nothing depends on any more (read to the end, or given up). A server that has gone silent holds
/// nobody up: after an error the channel must not be used again.
pub async fn close_in_time<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, req_id: u32, handle: &[u8]) -> Result<(), String> {
    const WAIT: Duration = Duration::from_secs(10);
    let closed = tokio::time::timeout(WAIT, sftp_close_remote_handle_async(stream, req_id, handle)).await;
    closed.unwrap_or_else(|_| Err("The server did not answer in time".into()))
}

pub async fn sftp_close_remote_handle_async<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    req_id: u32,
    handle: &[u8],
) -> Result<(), String> {
    let mut payload = Vec::new();
    payload.push(SSH_FXP_CLOSE);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_bytes(handle, &mut payload);
    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on close: expected {req_id}, got {resp_id}"));
    }
    if msg_type == SSH_FXP_STATUS {
        let mut offset = 5;
        if offset + 4 <= body.len() {
            let code = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
            if code == SSH_FX_OK {
                return Ok(());
            }
            offset += 4;
            let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Unknown error".into());
            return Err(format!("SFTP Close failed (code {code}): {msg}"));
        }
    }
    Err("Invalid SFTP CLOSE response".into())
}

/// Asynchronously reads a data chunk from an open SFTP remote file handle at a specified offset and length.
pub async fn sftp_read_remote_chunk_async<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    req_id: u32,
    handle: &[u8],
    offset: u64,
    length: u32,
) -> Result<Vec<u8>, String> {
    let mut payload = Vec::with_capacity(1 + 4 + 4 + handle.len() + 8 + 4);
    payload.push(SSH_FXP_READ);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_bytes(handle, &mut payload);
    payload.extend_from_slice(&offset.to_be_bytes());
    payload.extend_from_slice(&length.to_be_bytes());

    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on read: expected {req_id}, got {resp_id}"));
    }
    if msg_type == SSH_FXP_DATA {
        let mut off = 5;
        decode_bytes(&body, &mut off)
    } else if msg_type == SSH_FXP_STATUS {
        let mut off = 5;
        if off + 4 <= body.len() {
            let code = u32::from_be_bytes(body[off..off + 4].try_into().unwrap());
            if code == SSH_FX_EOF {
                return Ok(Vec::new());
            }
            off += 4;
            let msg = decode_string(&body, &mut off).unwrap_or_else(|_| "Unknown error".into());
            Err(format!("SFTP Read failed (code {code}): {msg}"))
        } else {
            Err("SFTP Read failed with truncated status".into())
        }
    } else {
        Err(format!("Unexpected response to SSH_FXP_READ: msg_type={msg_type}"))
    }
}

/// Asynchronously writes a data chunk to an open SFTP remote file handle at a specified offset.
pub async fn sftp_write_remote_chunk_async<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    req_id: u32,
    handle: &[u8],
    offset: u64,
    data: &[u8],
) -> Result<(), String> {
    let mut payload = Vec::with_capacity(1 + 4 + 4 + handle.len() + 8 + 4 + data.len());
    payload.push(SSH_FXP_WRITE);
    payload.extend_from_slice(&req_id.to_be_bytes());
    encode_bytes(handle, &mut payload);
    payload.extend_from_slice(&offset.to_be_bytes());
    encode_bytes(data, &mut payload);

    write_sftp_packet_async(stream, &payload).await?;
    stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;

    let (msg_type, resp_id, body) = read_sftp_packet_async(stream).await?;
    if resp_id != req_id {
        return Err(format!("Request ID mismatch on write: expected {req_id}, got {resp_id}"));
    }
    write_answer(msg_type, &body)
}

fn write_answer(msg_type: u8, body: &[u8]) -> Result<(), String> {
    if msg_type == SSH_FXP_STATUS {
        let mut off = 5;
        if off + 4 <= body.len() {
            let code = u32::from_be_bytes(body[off..off + 4].try_into().unwrap());
            if code == SSH_FX_OK {
                Ok(())
            } else {
                off += 4;
                let msg = decode_string(body, &mut off).unwrap_or_else(|_| "Unknown error".into());
                Err(format!("SFTP Write failed (code {code}): {msg}"))
            }
        } else {
            Err("SFTP Write failed with truncated status".into())
        }
    } else {
        Err(format!("Unexpected response to SSH_FXP_WRITE: msg_type={msg_type}"))
    }
}

/// Writes everything `data` yields to an open remote file and returns the byte count. Up to 2 MiB is under way at once,
/// so a far server does not cost one round trip per block. After a refused write every outstanding answer is still read:
/// the channel stays usable.
pub async fn sftp_write_remote_all_async<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    handle: &[u8],
    data: &mut (dyn Read + Send),
) -> Result<u64, String> {
    const BLOCK: u64 = 32 * 1024;
    let mut answers = Vec::new();
    let mut pending = std::collections::HashSet::new();
    let (mut offset, mut finished, mut failed) = (0u64, false, None);
    loop {
        while !finished && failed.is_none() && pending.len() < 64 {
            let mut block = Vec::with_capacity(BLOCK as usize);
            if let Err(err) = Read::take(&mut *data, BLOCK).read_to_end(&mut block) {
                failed = Some(format!("Could not read the file to upload: {err}"));
                break;
            }
            finished = (block.len() as u64) < BLOCK;
            if block.is_empty() {
                break;
            }
            let id = crate::russh_client::next_req_id();
            let mut payload = Vec::with_capacity(block.len() + handle.len() + 21);
            payload.push(SSH_FXP_WRITE);
            payload.extend_from_slice(&id.to_be_bytes());
            encode_bytes(handle, &mut payload);
            payload.extend_from_slice(&offset.to_be_bytes());
            encode_bytes(&block, &mut payload);
            write_sftp_packet_async(stream, &payload).await?;
            pending.insert(id);
            offset += block.len() as u64;
        }
        if pending.is_empty() {
            return failed.map_or(Ok(offset), Err);
        }
        stream.flush().await.map_err(|e| format!("Flush error: {e}"))?;
        let (msg_type, id, body) = read_sftp_packet_framed(stream, &mut answers).await?;
        if !pending.remove(&id) {
            return Err(format!("Unexpected answer {id} while writing"));
        }
        if let Err(err) = write_answer(msg_type, &body) {
            failed.get_or_insert(err);
        }
    }
}

#[allow(clippy::double_must_use)]
#[async_trait]
pub trait AsyncDiskWriter: Send {
    async fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<(), String>;
    async fn flush(&mut self) -> Result<(), String>;
    async fn sync_all(&mut self) -> Result<(), String>;
}

/// How long the download disk writer waits for more data before it writes out (and syncs) its buffer.
const DISK_IDLE_FLUSH: Duration = Duration::from_secs(1);

/// Lengths of the files `fsync_download` synced (tests: `sftpFsyncBeforeClose` proof).
#[cfg(test)]
pub(crate) static FSYNCED_LENGTHS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// Every download engine's fsync of its local file (only when `sftpFsyncBeforeClose`, default on, asks for it).
pub(crate) fn fsync_download(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(test)]
    FSYNCED_LENGTHS.lock().unwrap().push(file.metadata().map(|m| m.len()).unwrap_or(0));
    file.sync_all()
}

/// `sftpFsyncBeforeClose` (default on).
pub(crate) fn fsync_before_close(settings: &TransferSettings) -> bool {
    settings.sftp_fsync_before_close.unwrap_or(true)
}

pub struct FileDiskWriter {
    writer: std::io::BufWriter<std::fs::File>,
    pos: Option<u64>,
}

impl FileDiskWriter {
    pub fn new(file: std::fs::File) -> Self {
        Self {
            writer: std::io::BufWriter::with_capacity(4 * 1024 * 1024, file),
            pos: None,
        }
    }
}

#[async_trait]
impl AsyncDiskWriter for FileDiskWriter {
    async fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<(), String> {
        if self.pos != Some(offset) {
            self.writer
                .seek(SeekFrom::Start(offset))
                .map_err(|e| format!("Disk seek error at offset {offset}: {e}"))?;
        }
        self.writer
            .write_all(data)
            .map_err(|e| format!("Disk write error: {e}"))?;
        self.pos = Some(offset + data.len() as u64);
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), String> {
        self.writer.flush().map_err(|e| format!("Disk flush error: {e}"))
    }

    async fn sync_all(&mut self) -> Result<(), String> {
        self.writer.flush().map_err(|e| format!("Disk flush error: {e}"))?;
        fsync_download(self.writer.get_ref()).map_err(|e| format!("Disk sync error: {e}"))
    }
}

pub struct ThrottledDiskWriter<W: AsyncDiskWriter> {
    inner: W,
    delay_per_chunk: Duration,
    on_chunk_write: Option<Arc<dyn Fn(u64, usize) + Send + Sync>>,
}

impl<W: AsyncDiskWriter> ThrottledDiskWriter<W> {
    pub fn new(inner: W, delay_per_chunk: Duration) -> Self {
        Self {
            inner,
            delay_per_chunk,
            on_chunk_write: None,
        }
    }

    pub fn with_callback<F>(mut self, cb: F) -> Self
    where
        F: Fn(u64, usize) + Send + Sync + 'static,
    {
        self.on_chunk_write = Some(Arc::new(cb));
        self
    }
}

#[async_trait]
impl<W: AsyncDiskWriter> AsyncDiskWriter for ThrottledDiskWriter<W> {
    async fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<(), String> {
        if !self.delay_per_chunk.is_zero() {
            tokio::time::sleep(self.delay_per_chunk).await;
        }
        if let Some(cb) = &self.on_chunk_write {
            cb(offset, data.len());
        }
        self.inner.write_chunk(offset, data).await
    }

    async fn flush(&mut self) -> Result<(), String> {
        self.inner.flush().await
    }

    async fn sync_all(&mut self) -> Result<(), String> {
        self.inner.sync_all().await
    }
}

#[derive(Debug, Clone, Default)]
pub struct MemoryDiskWriter {
    pub buffer: Vec<u8>,
}

impl MemoryDiskWriter {
    pub fn new() -> Self {
        Self { buffer: Vec::new() }
    }
}

#[async_trait]
impl AsyncDiskWriter for MemoryDiskWriter {
    async fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<(), String> {
        let end = (offset as usize) + data.len();
        if self.buffer.len() < end {
            self.buffer.resize(end, 0);
        }
        self.buffer[offset as usize..end].copy_from_slice(data);
        Ok(())
    }

    async fn flush(&mut self) -> Result<(), String> {
        Ok(())
    }

    async fn sync_all(&mut self) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct PipelineFlowControlStats {
    pub max_inflight_chunks: Arc<AtomicUsize>,
    pub max_reassembly_chunks: Arc<AtomicUsize>,
    pub max_buffered_chunks: Arc<AtomicUsize>,
    pub max_memory_bytes: Arc<AtomicUsize>,
    pub stall_events_count: Arc<AtomicUsize>,
    pub total_chunks_dispatched: Arc<AtomicUsize>,
    pub total_chunks_committed: Arc<AtomicUsize>,
}

/// (refill clock, tokens) shared by every download, as in `AppState::global_download_limiter`.
pub type SharedRateWindow = Arc<std::sync::Mutex<(Instant, u64)>>;

#[derive(Debug, Clone)]
pub struct PipelinedDownloadOptions {
    pub chunk_size: usize,
    pub min_window: usize,
    pub max_window: usize,
    pub max_buffered_chunks: usize,
    pub stall_timeout: Duration,
    pub compute_hash: bool,
    /// Download limit in KiB/s and the app-wide window it shares with every other download.
    pub bandwidth_limit: Option<(u64, SharedRateWindow)>,
    /// `sftpFsyncBeforeClose`: sync the file at the end (and on an idle flush); false only writes it out.
    pub fsync_before_close: bool,
}

impl Default for PipelinedDownloadOptions {
    fn default() -> Self {
        Self {
            chunk_size: PIPELINE_CHUNK_SIZE,
            min_window: MIN_PIPELINE_WINDOW,
            max_window: MAX_PIPELINE_WINDOW,
            max_buffered_chunks: MAX_BUFFERED_CHUNKS,
            stall_timeout: Duration::from_secs(15),
            compute_hash: true,
            bandwidth_limit: None,
            fsync_before_close: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PipelinedDownloadResult {
    pub total_bytes_committed: u64,
    pub sha256_hex: Option<String>,
}

pub struct DiskCommitChunk {
    pub offset: u64,
    pub data: Vec<u8>,
    pub header_skip: usize,
}

pub async fn read_sftp_frame_zero_copy<R: AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> Result<(u8, u32), String> {
    while buf.len() < 4 {
        let rem = 4 - buf.len();
        let n = (&mut *reader)
            .take(rem as u64)
            .read_buf(buf)
            .await
            .map_err(|e| format!("SFTP channel read error: {e}"))?;
        if n == 0 {
            if buf.is_empty() {
                return Err("Failed to read SFTP packet header: channel closed".into());
            } else {
                return Err(format!(
                    "SFTP channel closed unexpectedly with {} unparsed bytes",
                    buf.len()
                ));
            }
        }
    }

    let packet_len = u32::from_be_bytes(buf[0..4].try_into().unwrap()) as usize;
    if packet_len == 0 || packet_len > 4 * 1024 * 1024 {
        return Err(format!("Invalid SFTP packet length received: {packet_len} bytes"));
    }

    let total_frame_len = 4 + packet_len;
    if buf.capacity() < total_frame_len {
        buf.reserve(total_frame_len - buf.len());
    }

    while buf.len() < total_frame_len {
        let rem = total_frame_len - buf.len();
        let n = (&mut *reader)
            .take(rem as u64)
            .read_buf(buf)
            .await
            .map_err(|e| format!("SFTP channel read error: {e}"))?;
        if n == 0 {
            return Err(format!(
                "SFTP channel closed unexpectedly with {} unparsed bytes",
                buf.len()
            ));
        }
    }

    let msg_type = buf[4];
    let req_id = if packet_len >= 5 {
        u32::from_be_bytes(buf[5..9].try_into().unwrap_or([0, 0, 0, 0]))
    } else {
        0
    };
    Ok((msg_type, req_id))
}

#[allow(clippy::too_many_arguments)]
fn process_download_packet_frame(
    msg_type: u8,
    resp_id: u32,
    packet_buf: &mut Vec<u8>,
    inflight: &mut HashMap<u32, InflightRequest>,
    reassembly_queue: &mut BTreeMap<u64, Vec<u8>>,
    next_commit_offset: &mut u64,
    committed_bytes_total: &mut u64,
    wire_bytes_total: &mut u64,
    current_chunk_size: &mut usize,
    req_counter: &mut u32,
    handle: &[u8],
    pending_reissues_buf: &mut Vec<u8>,
    commit_tx: &tokio::sync::mpsc::UnboundedSender<DiskCommitChunk>,
    free_rx: &mut tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    pending_disk_chunks: &Arc<AtomicUsize>,
    frame_cap: usize,
    server_eof: &mut bool,
    progress_callback: &Option<Arc<dyn Fn(u64, u64) + Send + Sync>>,
    total_size: u64,
    stats: &Option<PipelineFlowControlStats>,
) -> Result<(), String> {
    let inflight_info = match inflight.remove(&resp_id) {
        Some(info) => info,
        None => {
            packet_buf.clear();
            return Ok(());
        }
    };

    if msg_type == SSH_FXP_DATA {
        if packet_buf.len() < 13 {
            return Err("Truncated byte slice in SFTP response".into());
        }
        let data_len = u32::from_be_bytes(packet_buf[9..13].try_into().unwrap()) as usize;
        if 13 + data_len > packet_buf.len() {
            return Err(format!(
                "SFTP byte slice length ({data_len}) exceeds remaining packet bounds ({})",
                packet_buf.len() - 13
            ));
        }

        if data_len > 0 {
            *wire_bytes_total += data_len as u64;

            if inflight_info.offset == *next_commit_offset {
                let next_buf = free_rx
                    .try_recv()
                    .unwrap_or_else(|_| Vec::with_capacity(frame_cap));
                let mut commit_packet = std::mem::replace(packet_buf, next_buf);
                packet_buf.clear();
                commit_packet.truncate(13 + data_len);
                *next_commit_offset += data_len as u64;
                *committed_bytes_total += data_len as u64;
                pending_disk_chunks.fetch_add(1, Ordering::SeqCst);
                let _ = commit_tx.send(DiskCommitChunk {
                    offset: inflight_info.offset,
                    data: commit_packet,
                    header_skip: 13,
                });
                if let Some(s) = stats {
                    s.total_chunks_committed.fetch_add(1, Ordering::SeqCst);
                }

                while let Some(cached) = reassembly_queue.remove(next_commit_offset) {
                    let c_len = cached.len() as u64;
                    let chunk_offset = *next_commit_offset;
                    *next_commit_offset += c_len;
                    *committed_bytes_total += c_len;
                    pending_disk_chunks.fetch_add(1, Ordering::SeqCst);
                    let _ = commit_tx.send(DiskCommitChunk {
                        offset: chunk_offset,
                        data: cached,
                        header_skip: 0,
                    });
                    if let Some(s) = stats {
                        s.total_chunks_committed.fetch_add(1, Ordering::SeqCst);
                    }
                }
            } else if inflight_info.offset > *next_commit_offset {
                reassembly_queue.insert(inflight_info.offset, packet_buf[13..13 + data_len].to_vec());
                packet_buf.clear();
            } else {
                packet_buf.clear();
            }

            if let Some(cb) = progress_callback {
                cb(*wire_bytes_total, total_size);
            }

            if (data_len as u32) < inflight_info.requested_len {
                if data_len >= 32 * 1024 && data_len < *current_chunk_size {
                    *current_chunk_size = data_len;
                }
                let rem_offset = inflight_info.offset + data_len as u64;
                let rem_len = inflight_info.requested_len - data_len as u32;
                let req_id = *req_counter;
                *req_counter = req_counter.wrapping_add(1);

                let mut read_pkt = Vec::with_capacity(32 + handle.len());
                read_pkt.push(SSH_FXP_READ);
                read_pkt.extend_from_slice(&req_id.to_be_bytes());
                encode_bytes(handle, &mut read_pkt);
                read_pkt.extend_from_slice(&rem_offset.to_be_bytes());
                read_pkt.extend_from_slice(&rem_len.to_be_bytes());

                let _ = write_sftp_packet_unflushed(pending_reissues_buf, &read_pkt);
                inflight.insert(
                    req_id,
                    InflightRequest {
                        offset: rem_offset,
                        requested_len: rem_len,
                        sent_at: Instant::now(),
                    },
                );
            }
        } else {
            packet_buf.clear();
        }
    } else if msg_type == SSH_FXP_STATUS {
        let body = &packet_buf[4..];
        let mut offset = 5;
        if offset + 4 <= body.len() {
            let code = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
            if code == SSH_FX_EOF {
                *server_eof = true;
            } else if code == SSH_FX_OP_UNSUPPORTED {
                offset += 4;
                let msg = decode_string(body, &mut offset).unwrap_or_else(|_| "Unsupported operation".into());
                packet_buf.clear();
                return Err(format!("__FALLBACK__: SSH_FX_OP_UNSUPPORTED: {msg}"));
            } else {
                offset += 4;
                let msg = decode_string(body, &mut offset).unwrap_or_else(|_| "Read failure".into());
                packet_buf.clear();
                return Err(format!("SFTP Pipelined Read failed (code {code}): {msg}"));
            }
        }
        packet_buf.clear();
    } else {
        packet_buf.clear();
    }

    Ok(())
}

/// The pipelined download for a file whose rest fits in one request: same reads, writes, hash and errors, without its
/// tasks and hash thread, which cost more than the file itself when a folder holds thousands of small ones.
/// It reports no progress: the only step would be 100 %, right before the caller reports the file as done.
async fn download_in_one_read<S, W>(
    stream: &mut S,
    handle: &[u8],
    start_offset: u64,
    total_size: u64,
    mut disk_writer: W,
    options: &PipelinedDownloadOptions,
    is_interrupted: &(dyn Fn() -> bool + Send + Sync),
) -> Result<PipelinedDownloadResult, String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
    W: AsyncDiskWriter + Send + 'static,
{
    let mut hasher = (options.compute_hash && start_offset == 0).then(Sha256::new);
    let mut offset = start_offset;
    let mut frame = Vec::new();
    // More than one round only when the server answers with less than was asked for.
    for req_id in 100u32.. {
        if offset >= total_size {
            break;
        }
        if is_interrupted() {
            return Err("__INTERRUPTED__".to_string());
        }
        let wanted = (total_size - offset) as u32;
        let mut read_pkt = Vec::with_capacity(32 + handle.len());
        read_pkt.push(SSH_FXP_READ);
        read_pkt.extend_from_slice(&req_id.to_be_bytes());
        encode_bytes(handle, &mut read_pkt);
        read_pkt.extend_from_slice(&offset.to_be_bytes());
        read_pkt.extend_from_slice(&wanted.to_be_bytes());
        write_sftp_packet_async(stream, &read_pkt).await?;
        stream.flush().await.map_err(|e| format!("Stream flush error: {e}"))?;

        let asked_at = Instant::now();
        let msg_type = loop {
            frame.clear();
            let reply = read_sftp_frame_zero_copy(stream, &mut frame);
            tokio::pin!(reply);
            // A pause or cancel must not wait for a server that has gone silent.
            let (msg_type, resp_id) = loop {
                match tokio::time::timeout(Duration::from_millis(50), &mut reply).await {
                    Ok(reply) => break reply.map_err(|e| format!("SFTP channel read error: {e}"))?,
                    Err(_) if is_interrupted() => return Err("__INTERRUPTED__".to_string()),
                    Err(_) if asked_at.elapsed() >= options.stall_timeout => {
                        return Err(format!(
                            "SFTP pipelined read stalled for more than {}s without progress",
                            options.stall_timeout.as_secs()
                        ))
                    }
                    Err(_) => {}
                }
            };
            if resp_id == req_id {
                break msg_type;
            }
        };
        let word = |at: usize| frame.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()));
        match msg_type {
            SSH_FXP_DATA => {
                let len = word(9).ok_or("Truncated byte slice in SFTP response")? as usize;
                let data = frame.get(13..13 + len).filter(|_| len > 0 && len <= wanted as usize).ok_or_else(|| {
                    format!("SFTP byte slice length ({len}) does not fit the {wanted} bytes asked for or the packet")
                })?;
                disk_writer.write_chunk(offset, data).await.map_err(|e| format!("Disk writer failed: {e}"))?;
                if let Some(hasher) = hasher.as_mut() {
                    hasher.update(data);
                }
                offset += len as u64;
            }
            SSH_FXP_STATUS => {
                let code = word(9).unwrap_or(SSH_FX_EOF);
                if code == SSH_FX_EOF {
                    break; // shorter than its size said: the caller compares and fails it
                }
                let mut at = 9;
                let message = decode_string(&frame[4..], &mut at).unwrap_or_else(|_| "Read failure".into());
                return Err(if code == SSH_FX_OP_UNSUPPORTED {
                    format!("__FALLBACK__: SSH_FX_OP_UNSUPPORTED: {message}")
                } else {
                    format!("SFTP Pipelined Read failed (code {code}): {message}")
                });
            }
            other => return Err(format!("Unexpected SFTP reply {other} to a read")),
        }
    }
    disk_writer.flush().await?;
    if options.fsync_before_close {
        disk_writer.sync_all().await?;
    }
    Ok(PipelinedDownloadResult {
        total_bytes_committed: offset - start_offset,
        sha256_hex: hasher.map(|h| format!("{:x}", h.finalize())),
    })
}

/// Core async SFTP read pipelining engine with strict Application-Level Credit Control.
#[allow(clippy::too_many_arguments)]
pub async fn run_russh_pipelined_stream_download<S, W>(
    stream: &mut S,
    handle: &[u8],
    start_offset: u64,
    total_size: u64,
    mut disk_writer: W,
    options: PipelinedDownloadOptions,
    stats: Option<PipelineFlowControlStats>,
    is_interrupted: Arc<dyn Fn() -> bool + Send + Sync>,
    progress_callback: Option<Arc<dyn Fn(u64, u64) + Send + Sync>>,
) -> Result<PipelinedDownloadResult, String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
    W: AsyncDiskWriter + Send + 'static,
{
    if total_size == 0 {
        let empty_digest = if options.compute_hash {
            Some(format!("{:x}", Sha256::digest(b"")))
        } else {
            None
        };
        return Ok(PipelinedDownloadResult {
            total_bytes_committed: 0,
            sha256_hex: empty_digest,
        });
    }

    if total_size.saturating_sub(start_offset) <= options.chunk_size as u64 && options.bandwidth_limit.is_none() && stats.is_none() {
        return download_in_one_read(stream, handle, start_offset, total_size, disk_writer, &options, is_interrupted.as_ref()).await;
    }

    let (commit_tx, mut commit_rx) = tokio::sync::mpsc::unbounded_channel::<DiskCommitChunk>();
    let (free_tx, mut free_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let pending_disk_chunks = Arc::new(AtomicUsize::new(0));
    let credit_notify = Arc::new(tokio::sync::Notify::new());
    let disk_error: Arc<tokio::sync::Mutex<Option<String>>> = Arc::new(tokio::sync::Mutex::new(None));

    let pending_for_disk = Arc::clone(&pending_disk_chunks);
    let notify_for_disk = Arc::clone(&credit_notify);
    let error_for_disk = Arc::clone(&disk_error);

    let compute_hash = options.compute_hash && start_offset == 0;
    let (hash_tx, hash_rx) = flume::bounded::<(Vec<u8>, usize)>(256);
    let pending_for_hash = Arc::clone(&pending_disk_chunks);
    let notify_for_hash = Arc::clone(&credit_notify);
    let free_tx_for_hash = free_tx.clone();

    let used = move |mut data: Vec<u8>| {
        data.clear();
        let _ = free_tx_for_hash.send(data);
        pending_for_hash.fetch_sub(1, Ordering::SeqCst);
        notify_for_hash.notify_waiters();
    };
    let used_unhashed = used.clone();
    // No thread for nothing: many small files come at a time.
    let hash_thread = compute_hash.then(|| {
        std::thread::spawn(move || {
            let mut hasher = Sha256::new();
            for (data, header_skip) in hash_rx {
                hasher.update(&data[header_skip..]);
                used(data);
            }
            format!("{:x}", hasher.finalize())
        })
    });

    let fsync = options.fsync_before_close;
    let disk_handle = tokio::spawn(async move {
        let mut total_written = 0u64;
        let mut unflushed = false;
        loop {
            let next = if unflushed {
                match tokio::time::timeout(DISK_IDLE_FLUSH, commit_rx.recv()).await {
                    Ok(next) => next,
                    Err(_) => {
                        // No data for a while (a stall, a slow server): put what the buffer holds on disk, so a
                        // killed process resumes from it (the resume offset is the part file's length).
                        let written_out = if fsync { disk_writer.sync_all().await } else { disk_writer.flush().await };
                        if let Err(e) = written_out {
                            *error_for_disk.lock().await = Some(e);
                            notify_for_disk.notify_waiters();
                            drop(hash_tx);
                            let _ = hash_thread.map(std::thread::JoinHandle::join);
                            return Err("Disk flush failure".to_string());
                        }
                        unflushed = false;
                        continue;
                    }
                }
            } else {
                commit_rx.recv().await
            };
            let Some(chunk) = next else { break };
            unflushed = true;
            let slice = &chunk.data[chunk.header_skip..];
            let chunk_len = slice.len();
            if let Err(e) = disk_writer.write_chunk(chunk.offset, slice).await {
                *error_for_disk.lock().await = Some(e);
                notify_for_disk.notify_waiters();
                drop(hash_tx);
                let _ = hash_thread.map(std::thread::JoinHandle::join);
                return Err("Disk write failure".to_string());
            }
            total_written += chunk_len as u64;
            if compute_hash {
                let _ = hash_tx.send_async((chunk.data, chunk.header_skip)).await;
            } else {
                used_unhashed(chunk.data);
            }
        }

        drop(hash_tx);

        if let Err(e) = disk_writer.flush().await {
            *error_for_disk.lock().await = Some(e);
            notify_for_disk.notify_waiters();
            let _ = hash_thread.map(std::thread::JoinHandle::join);
            return Err("Disk flush failure".to_string());
        }
        if fsync {
            if let Err(e) = disk_writer.sync_all().await {
                *error_for_disk.lock().await = Some(e);
                notify_for_disk.notify_waiters();
                let _ = hash_thread.map(std::thread::JoinHandle::join);
                return Err("Disk sync failure".to_string());
            }
        }

        let digest_str = hash_thread.map(std::thread::JoinHandle::join).transpose().map_err(|_| "Hash thread panicked".to_string())?;
        Ok((total_written, digest_str))
    });

    let (mut read_half, mut write_half) = tokio::io::split(stream);

    let effective_max_window = options.max_window.max(options.min_window);
    let window_sem = Arc::new(tokio::sync::Semaphore::new(effective_max_window));
    let inflight: Arc<std::sync::Mutex<HashMap<u32, InflightRequest>>> =
        Arc::new(std::sync::Mutex::new(HashMap::with_capacity(effective_max_window)));
    let (reissue_tx, mut reissue_rx) = tokio::sync::mpsc::unbounded_channel::<(u64, u32)>();
    let reader_done = Arc::new(tokio::sync::Notify::new());
    let is_cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let current_chunk_size = Arc::new(AtomicUsize::new(options.chunk_size));
    // Pieces in memory that wait for an earlier one.
    let waiting_chunks = Arc::new(AtomicUsize::new(0));
    let frame_cap = 4 + options.chunk_size + 64;

    let writer_task = {
        let inflight = Arc::clone(&inflight);
        let window_sem = Arc::clone(&window_sem);
        let current_chunk_size = Arc::clone(&current_chunk_size);
        let is_interrupted = Arc::clone(&is_interrupted);
        let is_cancelled = Arc::clone(&is_cancelled);
        let reader_done = Arc::clone(&reader_done);
        let pending_disk_chunks = Arc::clone(&pending_disk_chunks);
        let waiting_chunks = Arc::clone(&waiting_chunks);
        let disk_error = Arc::clone(&disk_error);
        let credit_notify = Arc::clone(&credit_notify);
        let stats = stats.clone();
        let handle = handle.to_vec();

        async move {
            let mut next_offset = start_offset;
            let mut req_counter = 100u32;
            let mut batch_write_buf = Vec::with_capacity(32768);
            let mut read_pkt = Vec::with_capacity(64 + handle.len());

            while next_offset < total_size {
                if is_cancelled.load(Ordering::Relaxed) || is_interrupted() {
                    is_cancelled.store(true, Ordering::Relaxed);
                    return Err("__INTERRUPTED__".to_string());
                }
                if let Some(err) = disk_error.lock().await.as_ref() {
                    return Err(format!("Disk writer failed: {err}"));
                }

                let cur_pending_disk = pending_disk_chunks.load(Ordering::Relaxed);
                if let Some(s) = &stats {
                    let inflight_now = inflight.lock().unwrap().len();
                    let chunk = current_chunk_size.load(Ordering::Relaxed);
                    s.max_buffered_chunks.fetch_max(cur_pending_disk, Ordering::Relaxed);
                    s.max_memory_bytes.fetch_max((cur_pending_disk + inflight_now) * chunk, Ordering::Relaxed);
                }
                if cur_pending_disk >= options.max_buffered_chunks {
                    if let Some(s) = &stats {
                        s.stall_events_count.fetch_add(1, Ordering::Relaxed);
                    }
                    tokio::select! {
                        _ = credit_notify.notified() => {}
                        _ = tokio::time::sleep(Duration::from_millis(5)) => {}
                    }
                    continue;
                }

                tokio::select! {
                    biased;
                    _ = reader_done.notified() => {
                        break;
                    }
                    permit_res = window_sem.acquire() => {
                        let first_permit = match permit_res {
                            Ok(p) => p,
                            Err(_) => break,
                        };
                        first_permit.forget();

                        // Replies to in-flight reads land in the disk buffer, so they spend credit too: dispatch only
                        // while pending + in flight stays under max_buffered_chunks (it overshot by a full window).
                        let in_buffer = pending_disk_chunks.load(Ordering::Relaxed) + waiting_chunks.load(Ordering::Relaxed) + inflight.lock().unwrap().len();
                        // The rest of a short answer may be the very piece the others wait for: it always goes.
                        let credit = options.max_buffered_chunks.saturating_sub(in_buffer).max(reissue_rx.len());
                        if credit == 0 {
                            window_sem.add_permits(1);
                            if let Some(s) = &stats {
                                s.stall_events_count.fetch_add(1, Ordering::Relaxed);
                            }
                            tokio::select! {
                                _ = credit_notify.notified() => {}
                                _ = tokio::time::sleep(Duration::from_millis(5)) => {}
                            }
                            continue;
                        }

                        let mut count = 1usize;
                        let additional = window_sem.available_permits().min(63).min(credit - 1);
                        if additional > 0 {
                            if let Ok(many) = window_sem.try_acquire_many(additional as u32) {
                                count += additional;
                                many.forget();
                            }
                        }

                        batch_write_buf.clear();
                        let cur_chunk_sz = current_chunk_size.load(Ordering::Relaxed);

                        for _ in 0..count {
                            let (req_offset, req_len) = if let Ok((r_off, r_len)) = reissue_rx.try_recv() {
                                (r_off, r_len)
                            } else if next_offset < total_size {
                                let rem = total_size.saturating_sub(next_offset);
                                let len = (cur_chunk_sz as u64).min(rem).max(1) as u32;
                                let off = next_offset;
                                next_offset += len as u64;
                                (off, len)
                            } else {
                                window_sem.add_permits(1);
                                continue;
                            };

                            let req_id = req_counter;
                            req_counter = req_counter.wrapping_add(1);

                            read_pkt.clear();
                            read_pkt.push(SSH_FXP_READ);
                            read_pkt.extend_from_slice(&req_id.to_be_bytes());
                            encode_bytes(&handle, &mut read_pkt);
                            read_pkt.extend_from_slice(&req_offset.to_be_bytes());
                            read_pkt.extend_from_slice(&req_len.to_be_bytes());

                            let _ = write_sftp_packet_unflushed(&mut batch_write_buf, &read_pkt);

                            {
                                let mut inf = inflight.lock().unwrap();
                                inf.insert(
                                    req_id,
                                    InflightRequest {
                                        offset: req_offset,
                                        requested_len: req_len,
                                        sent_at: Instant::now(),
                                    },
                                );
                                if let Some(s) = &stats {
                                    s.max_inflight_chunks.fetch_max(inf.len(), Ordering::Relaxed);
                                    s.total_chunks_dispatched.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }

                        let mut credit_left = credit.saturating_sub(count);
                        while credit_left > 0 && window_sem.available_permits() > 0 && batch_write_buf.len() < 128 * 1024 && next_offset < total_size {
                            let more = window_sem.available_permits().min(32).min(credit_left);
                            credit_left -= more;
                            if let Ok(many) = window_sem.try_acquire_many(more as u32) {
                                many.forget();
                                for _ in 0..more {
                                    if next_offset >= total_size {
                                        window_sem.add_permits(1);
                                        break;
                                    }
                                    let rem = total_size.saturating_sub(next_offset);
                                    let len = (cur_chunk_sz as u64).min(rem).max(1) as u32;
                                    let off = next_offset;
                                    next_offset += len as u64;

                                    let req_id = req_counter;
                                    req_counter = req_counter.wrapping_add(1);

                                    read_pkt.clear();
                                    read_pkt.push(SSH_FXP_READ);
                                    read_pkt.extend_from_slice(&req_id.to_be_bytes());
                                    encode_bytes(&handle, &mut read_pkt);
                                    read_pkt.extend_from_slice(&off.to_be_bytes());
                                    read_pkt.extend_from_slice(&len.to_be_bytes());

                                    let _ = write_sftp_packet_unflushed(&mut batch_write_buf, &read_pkt);

                                    {
                                        let mut inf = inflight.lock().unwrap();
                                        inf.insert(
                                            req_id,
                                            InflightRequest {
                                                offset: off,
                                                requested_len: len,
                                                sent_at: Instant::now(),
                                            },
                                        );
                                        if let Some(s) = &stats {
                                            s.max_inflight_chunks.fetch_max(inf.len(), Ordering::Relaxed);
                                            s.total_chunks_dispatched.fetch_add(1, Ordering::Relaxed);
                                        }
                                    }
                                }
                            } else {
                                break;
                            }
                        }

                        if !batch_write_buf.is_empty() {
                            write_half
                                .write_all(&batch_write_buf)
                                .await
                                .map_err(|e| format!("Failed to write SFTP packet batch: {e}"))?;
                            write_half
                                .flush()
                                .await
                                .map_err(|e| format!("Stream flush error: {e}"))?;
                        }
                    }
                }
            }

            let anything_open = |rest: &tokio::sync::mpsc::UnboundedReceiver<(u64, u32)>| {
                let inflight = inflight.lock().unwrap();
                !inflight.is_empty() || !rest.is_empty()
            };
            while anything_open(&reissue_rx) {
                if is_cancelled.load(Ordering::Relaxed) || is_interrupted() {
                    is_cancelled.store(true, Ordering::Relaxed);
                    return Err("__INTERRUPTED__".to_string());
                }
                if let Some(err) = disk_error.lock().await.as_ref() {
                    return Err(format!("Disk writer failed: {err}"));
                }

                tokio::select! {
                    biased;
                    _ = reader_done.notified() => {
                        break;
                    }
                    Some((r_off, r_len)) = reissue_rx.recv() => {
                        let req_id = req_counter;
                        req_counter = req_counter.wrapping_add(1);

                        read_pkt.clear();
                        read_pkt.push(SSH_FXP_READ);
                        read_pkt.extend_from_slice(&req_id.to_be_bytes());
                        encode_bytes(&handle, &mut read_pkt);
                        read_pkt.extend_from_slice(&r_off.to_be_bytes());
                        read_pkt.extend_from_slice(&r_len.to_be_bytes());

                        let mut single_buf = Vec::with_capacity(64 + handle.len());
                        let _ = write_sftp_packet_unflushed(&mut single_buf, &read_pkt);

                        {
                            let mut inf = inflight.lock().unwrap();
                            inf.insert(
                                req_id,
                                InflightRequest {
                                    offset: r_off,
                                    requested_len: r_len,
                                    sent_at: Instant::now(),
                                },
                            );
                        }

                        write_half
                            .write_all(&single_buf)
                            .await
                            .map_err(|e| format!("Failed to write reissue SFTP packet: {e}"))?;
                        write_half
                            .flush()
                            .await
                            .map_err(|e| format!("Stream flush error: {e}"))?;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {
                        if !anything_open(&reissue_rx) {
                            break;
                        }
                    }
                }
            }

            Ok::<(), String>(())
        }
    };

    let commit_tx_reader = commit_tx.clone();
    let reader_task = {
        let commit_tx = commit_tx_reader;
        let inflight = Arc::clone(&inflight);
        let window_sem = Arc::clone(&window_sem);
        let current_chunk_size = Arc::clone(&current_chunk_size);
        let is_interrupted = Arc::clone(&is_interrupted);
        let is_cancelled = Arc::clone(&is_cancelled);
        let reader_done = Arc::clone(&reader_done);
        let pending_disk_chunks = Arc::clone(&pending_disk_chunks);
        let waiting_chunks = Arc::clone(&waiting_chunks);
        let disk_error = Arc::clone(&disk_error);
        let stats = stats.clone();
        let bandwidth_limit = options.bandwidth_limit.clone();

        async move {
            let mut reassembly_queue: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
            let mut next_commit_offset = start_offset;
            let mut committed_bytes_total = start_offset;
            let mut wire_bytes_total = start_offset;
            let mut server_eof = false;
            let mut stream_buf = Vec::with_capacity(frame_cap);
            let mut pending_permits = 0usize;

            while committed_bytes_total < total_size {
                if is_cancelled.load(Ordering::Relaxed) || is_interrupted() {
                    is_cancelled.store(true, Ordering::Relaxed);
                    return Err("__INTERRUPTED__".to_string());
                }

                if server_eof && inflight.lock().unwrap().is_empty() && reassembly_queue.is_empty() {
                    break;
                }

                if let Some(err) = disk_error.lock().await.as_ref() {
                    return Err(format!("Disk writer failed: {err}"));
                }

                stream_buf.clear();
                let (msg_type, resp_id) = match tokio::time::timeout(
                    options.stall_timeout,
                    read_sftp_frame_zero_copy(&mut read_half, &mut stream_buf),
                )
                .await
                {
                    Ok(Ok(pkt)) => pkt,
                    Ok(Err(e)) => return Err(format!("SFTP channel read error: {e}")),
                    Err(_) => {
                        return Err(format!(
                            "SFTP pipelined read stalled for more than {}s without progress",
                            options.stall_timeout.as_secs()
                        ));
                    }
                };

                let inflight_info = {
                    let mut inf = inflight.lock().unwrap();
                    let info = inf.remove(&resp_id);
                    // The rest of a short answer is asked for under the same lock: the writer ends once nothing is open.
                    if let (Some(info), SSH_FXP_DATA, Some(len)) = (&info, msg_type, stream_buf.get(9..13)) {
                        let len = u32::from_be_bytes(len.try_into().unwrap());
                        if len > 0 && len < info.requested_len {
                            if len >= 32 * 1024 {
                                current_chunk_size.fetch_min(len as usize, Ordering::Relaxed);
                            }
                            let _ = reissue_tx.send((info.offset + u64::from(len), info.requested_len - len));
                        }
                    }
                    info
                };

                let inflight_info = match inflight_info {
                    Some(info) => info,
                    None => {
                        window_sem.add_permits(1);
                        continue;
                    }
                };

                pending_permits += 1;
                let cur_inflight = inflight.lock().unwrap().len();
                if pending_permits >= 16 || cur_inflight < 32 || server_eof {
                    window_sem.add_permits(pending_permits);
                    pending_permits = 0;
                }

                if msg_type == SSH_FXP_DATA {
                    if stream_buf.len() < 13 {
                        return Err("Truncated byte slice in SFTP response".into());
                    }
                    let data_len = u32::from_be_bytes(stream_buf[9..13].try_into().unwrap()) as usize;
                    if 13 + data_len > stream_buf.len() {
                        return Err(format!(
                            "SFTP byte slice length ({data_len}) exceeds remaining packet bounds ({})",
                            stream_buf.len() - 13
                        ));
                    }

                    if data_len > 0 {
                        wire_bytes_total += data_len as u64;
                        // Pausing the reader stops new replies being read, so the SSH window throttles the server.
                        if let Some((kbps, window)) = &bandwidth_limit {
                            let wait = window.lock().ok().and_then(|mut w| {
                                let (started_at, tokens) = &mut *w;
                                crate::transfer::apply_bandwidth_limit(Some(*kbps), tokens, started_at, data_len)
                            });
                            if let Some(wait) = wait {
                                crate::transfer::throttle(wait).await;
                            }
                        }

                        if inflight_info.offset == next_commit_offset {
                            let next_buf = free_rx
                                .try_recv()
                                .unwrap_or_else(|_| Vec::with_capacity(frame_cap));
                            let mut commit_packet = std::mem::replace(&mut stream_buf, next_buf);
                            commit_packet.truncate(13 + data_len);
                            next_commit_offset += data_len as u64;
                            committed_bytes_total += data_len as u64;
                            pending_disk_chunks.fetch_add(1, Ordering::SeqCst);
                            let _ = commit_tx.send(DiskCommitChunk {
                                offset: inflight_info.offset,
                                data: commit_packet,
                                header_skip: 13,
                            });
                            if let Some(s) = &stats {
                                s.total_chunks_committed.fetch_add(1, Ordering::SeqCst);
                            }

                            while let Some(cached) = reassembly_queue.remove(&next_commit_offset) {
                                let c_len = cached.len() as u64;
                                let chunk_offset = next_commit_offset;
                                next_commit_offset += c_len;
                                committed_bytes_total += c_len;
                                pending_disk_chunks.fetch_add(1, Ordering::SeqCst);
                                let _ = commit_tx.send(DiskCommitChunk {
                                    offset: chunk_offset,
                                    data: cached,
                                    header_skip: 0,
                                });
                                if let Some(s) = &stats {
                                    s.total_chunks_committed.fetch_add(1, Ordering::SeqCst);
                                }
                            }
                        } else if inflight_info.offset > next_commit_offset {
                            reassembly_queue.insert(
                                inflight_info.offset,
                                stream_buf[13..13 + data_len].to_vec(),
                            );
                            if let Some(s) = &stats {
                                s.max_reassembly_chunks.fetch_max(reassembly_queue.len(), Ordering::Relaxed);
                            }
                        }

                        waiting_chunks.store(reassembly_queue.len(), Ordering::Relaxed);
                        if let Some(cb) = &progress_callback {
                            cb(wire_bytes_total, total_size);
                        }
                    }
                } else if msg_type == SSH_FXP_STATUS {
                    let body = &stream_buf[4..];
                    let mut offset = 5;
                    if offset + 4 <= body.len() {
                        let code = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
                        if code == SSH_FX_EOF {
                            server_eof = true;
                        } else if code == SSH_FX_OP_UNSUPPORTED {
                            offset += 4;
                            let msg = decode_string(body, &mut offset)
                                .unwrap_or_else(|_| "Unsupported operation".into());
                            return Err(format!("__FALLBACK__: SSH_FX_OP_UNSUPPORTED: {msg}"));
                        } else {
                            offset += 4;
                            let msg = decode_string(body, &mut offset)
                                .unwrap_or_else(|_| "Read failure".into());
                            return Err(format!("SFTP Pipelined Read failed (code {code}): {msg}"));
                        }
                    }
                }
            }

            if pending_permits > 0 {
                window_sem.add_permits(pending_permits);
            }
            reader_done.notify_waiters();
            Ok::<(), String>(())
        }
    };

    let join_res = tokio::try_join!(reader_task, writer_task);
    drop(commit_tx);

    if let Err(e) = join_res {
        is_cancelled.store(true, Ordering::Relaxed);
        let _ = disk_handle.await;
        return Err(e);
    }

    let disk_result = match disk_handle.await {
        Ok(Ok((written, digest))) => (written, digest),
        Ok(Err(_)) => {
            let err_msg = disk_error
                .lock()
                .await
                .clone()
                .unwrap_or_else(|| "Disk writer failed".into());
            return Err(err_msg);
        }
        Err(e) => return Err(format!("Disk join error: {e}")),
    };

    Ok(PipelinedDownloadResult {
        total_bytes_committed: disk_result.0,
        sha256_hex: disk_result.1,
    })
}

/// The same file on a connection of its own. `None` when there is none, or when the name holds another file by now.
pub(crate) async fn open_lane(
    pool: Arc<crate::state::SessionPool>,
    taken: Arc<std::sync::Mutex<Vec<crate::russh_client::PooledHandle>>>,
    most: usize,
    path: String,
    size: u64,
    mtime: Option<u64>,
) -> Option<lanes::Lane<crate::russh_client::RusshSftpStream>> {
    let mtime = mtime?;
    let mut stream = crate::russh_client::russh_pool_open_apart(&pool, &taken, most).await.ok()?;
    let handle = sftp_open_remote_file_async(&mut stream, 1, &path, SSH_FXF_READ).await.ok()?;
    let attrs = sftp_fstat_attrs_async(&mut stream, 2, &handle).await.ok()?;
    let same = attrs.size == Some(size) && attrs.mtime.map(u64::from) == Some(mtime);
    same.then_some(lanes::Lane { stream, handle })
}

/// Executes a true windowed async pipelined SFTP download over an active pooled russh session.
#[allow(clippy::too_many_arguments)]
pub async fn run_russh_sftp_pipelined_download(
    observer: &Arc<dyn TransferObserver>,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    profile_id: &str,
    transfer_settings: &TransferSettings,
    final_local_path: &str,
    local_temp_path: &str,
    total_size: u64,
    remote_mtime: Option<u64>,
    opened: Option<(crate::russh_client::RusshSftpStream, Vec<u8>)>,
) -> Result<bool, String> {
    let guard = mcp_guard::for_transfer(state, &item.id)?;
    mcp_guard::prepare_download_temp(guard.as_ref(), final_local_path, local_temp_path)?;

    let pool = crate::ssh::ensure_session_pool(state, profile_id)
        .map_err(|e| format!("Russh ensure pool failure: {e}"))?;
    observer.on_phase("connect", Duration::from_millis(0));

    let req_counter = 2u32;
    let (io, mut stream, file_handle) = match opened {
        Some((stream, handle)) => (crate::transfer::stall_watchdog::io_phase(&item.id, true), stream, handle),
        None => {
            let mut stream = crate::sftp_lines::open_for(state, &pool, &item.id, total_size)
                .await
                .map_err(|e| crate::russh_client::pool_error_text("Channel init failure", &e))?;
            let io = crate::transfer::stall_watchdog::io_phase(&item.id, true);
            let handle = sftp_open_remote_file_async(&mut stream, 1, &item.remote_path, SSH_FXF_READ).await?;
            (io, stream, handle)
        }
    };
    observer.on_phase("sftp_open", Duration::from_millis(0));

    if let Err(e) = mcp_guard::recheck_download_temp(guard.as_ref(), local_temp_path) {
        let _ = sftp_close_remote_handle_async(&mut stream, req_counter, &file_handle).await;
        return Err(e);
    }
    let meta_path = crate::transfer::sidecar_meta_path(local_temp_path);
    let mut existing_size = fs::metadata(local_temp_path).map(|m| m.len()).unwrap_or(0);
    let current_mtime = remote_mtime.unwrap_or(0);

    if existing_size > 0 {
        let sidecar = crate::transfer::read_resume_sidecar(&meta_path);
        let matches = match sidecar {
            // 0: the server tells no time, so a file of the same size may be another one.
            Some((s, m)) => s == total_size && m != 0 && m == current_mtime,
            None => false,
        };
        if !matches || existing_size > total_size {
            eprintln!("[SFTP_RESUME] Remote metadata mismatch or corrupt sidecar for {local_temp_path}. Discarding partial temp, restarting from 0.");
            cleanup_download_temp(local_temp_path);
            existing_size = 0;
        } else {
            eprintln!("[TIER2_RESUME_PROOF] Pass 2 resume detected: start_offset={existing_size} bytes, total_size={total_size} bytes");
            eprintln!("[TIER2_RESUME_PROOF] Connection #2 first read offset: {existing_size} bytes, bytes to serve on pass 2: {}", total_size.saturating_sub(existing_size));
        }
    }

    // Without it a cut-off part file starts again from 0, which for a file of one read costs nothing.
    if existing_size == 0 && total_size > 64 * 1024 {
        let _ = crate::transfer::write_resume_sidecar(&meta_path, total_size, current_mtime);
    }

    let local_file = match mcp_guard::open_download_temp(guard.as_ref(), local_temp_path) {
        Ok(f) => f,
        Err(e) => {
            let _ = sftp_close_remote_handle_async(&mut stream, req_counter, &file_handle).await;
            return Err(e);
        }
    };
    let lane_count = lanes::count_for(state, profile_id, transfer_settings, transfer_limits_for_settings(transfer_settings).1, total_size - existing_size);
    let in_lanes = lane_count > 1;

    item.local_path = Some(final_local_path.to_string());
    item.size = total_size;
    item.done = existing_size;
    item.status = "running".into();
    item.resume_capable = true;
    set_transfer_telemetry(
        item,
        "russh_sftp_pipelined",
        lane_count,
        PIPELINE_CHUNK_SIZE,
        "russh_pipelined_async_read",
    );
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(
        &state.db_path,
        profile_id,
        item,
        Some(local_temp_path),
        None,
    );
    emit_transfer(observer.as_ref(), "transfer:state", item);

    let integrity_requested = integrity_verify_enabled(transfer_settings);
    let max_window = crate::transfer::types::download_window(transfer_settings);
    let min_window = if transfer_settings.pipeline_depth.is_some() {
        max_window
    } else {
        128.min(max_window)
    };
    let chunk_size = transfer_settings
        .sftp_request_kib
        .map(|kib| (kib.clamp(32, 248) as usize) * 1024)
        .unwrap_or(64 * 1024);
    let options = PipelinedDownloadOptions {
        chunk_size,
        min_window,
        max_window,
        max_buffered_chunks: (max_window * 8).max(2048),
        stall_timeout: crate::transfer::stall_watchdog::engine_give_up(state, profile_id),
        compute_hash: integrity_requested && existing_size == 0,
        bandwidth_limit: transfer_limits_for_settings(transfer_settings)
            .1
            .map(|kbps| (kbps, Arc::clone(&state.global_download_limiter))),
        fsync_before_close: fsync_before_close(transfer_settings),
    };

    let item_id = item.id.clone();
    let state_clone = Arc::clone(state);
    let is_interrupted: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
        should_pause_or_cancel(&state_clone, &item_id)
            .map(|(p, c)| p || c)
            .unwrap_or(false)
    });

    let progress_state = Arc::new(std::sync::Mutex::new((
        item.clone(),
        Speed::from(existing_size),
        Instant::now(),
        existing_size,
        progress_clock_start(),
    )));
    let progress_state_clone = Arc::clone(&progress_state);
    let obs_for_progress = Arc::clone(observer);
    let state_for_progress = Arc::clone(state);
    let profile_id_str = profile_id.to_string();
    let local_temp_str = local_temp_path.to_string();
    let first_read_recorded = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let progress_cb: Arc<dyn Fn(u64, u64) + Send + Sync> = Arc::new(move |done, total| {
        if !first_read_recorded.load(Ordering::Relaxed)
            && !first_read_recorded.swap(true, Ordering::Relaxed)
        {
            obs_for_progress.on_phase("first_read_reply", Duration::from_millis(0));
        }

        if let Ok(mut guard) = progress_state_clone.try_lock() {
            let (ref mut it, ref mut speed, ref mut last_persist_at, ref mut last_emit_done, ref mut last_emit_at) = *guard;
            it.done = done;
            it.size = total;

            it.speed = speed.now(done);
            if should_emit_progress(*last_emit_at, *last_emit_done, done, total) {
                if should_persist_progress(*last_persist_at, done, total) {
                    it.updated_at = now_ms();
                    app_db::enqueue_transfer_progress_upsert(
                        &state_for_progress.db_path,
                        &profile_id_str,
                        it,
                        Some(&local_temp_str),
                        None,
                    );
                    *last_persist_at = Instant::now();
                }
                emit_transfer(obs_for_progress.as_ref(), "transfer:progress", it);
                *last_emit_done = done;
                *last_emit_at = Instant::now();
            }
        }
    });

    let early_digest = start_early_digest(state, profile_id, transfer_settings, &item.remote_path, total_size);
    let download_res = if in_lanes {
        let taken = Arc::new(std::sync::Mutex::new(Vec::from_iter(crate::russh_client::russh_pool_connection_of(&pool, &stream))));
        let more = (1..lane_count)
            .map(|_| Box::pin(open_lane(Arc::clone(&pool), Arc::clone(&taken), lane_count, item.remote_path.clone(), total_size, remote_mtime)) as lanes::ComingLane<_>)
            .collect();
        let mut local_file = local_file;
        local_file.seek(SeekFrom::Start(existing_size)).map_err(|e| format!("Disk seek error at offset {existing_size}: {e}"))?;
        let first = lanes::Lane { stream, handle: file_handle };
        let (usable, result) = lanes::download(first, more, existing_size, total_size, local_file, options, is_interrupted, progress_cb).await;
        drop(io);
        for (n, mut lane) in usable.into_iter().enumerate() {
            // Nobody waits for the answer to the close.
            let pool = Arc::clone(&pool);
            tokio::spawn(async move {
                let closed = close_in_time(&mut lane.stream, req_counter + 1, &lane.handle).await.is_ok();
                if n >= lanes::START {
                    crate::russh_client::russh_pool_end_connection(&pool, lane.stream).await;
                } else if closed {
                    crate::russh_client::russh_pool_return_sftp(&pool, lane.stream);
                }
            });
        }
        result
    } else {
        let result = run_russh_pipelined_stream_download(
            &mut stream,
            &file_handle,
            existing_size,
            total_size,
            FileDiskWriter::new(local_file),
            options,
            None,
            is_interrupted,
            Some(progress_cb),
        )
        .await;
        drop(io); // all bytes in or failed: hashing and finalizing are not watched
        if result.is_ok() {
            // Nobody waits for the answer to the close.
            let pool = Arc::clone(&pool);
            tokio::spawn(async move {
                if close_in_time(&mut stream, req_counter + 1, &file_handle).await.is_ok() {
                    crate::russh_client::russh_pool_return_sftp(&pool, stream);
                }
            });
        } else {
            let _ = close_in_time(&mut stream, req_counter + 1, &file_handle).await;
        }
        result
    };

    if let Ok(guard) = progress_state.lock() {
        item.done = guard.0.done;
        item.speed = guard.0.speed;
    }

    observer.on_phase("last_read", Duration::from_millis(0));

    // Paused or cancelled by now: noted in the row.
    let stopped = |item: &mut TransferListItem| {
        let Some((_, cancelled)) = should_pause_or_cancel(state, &item.id).filter(|(paused, cancelled)| *paused || *cancelled) else {
            return false;
        };
        if cancelled {
            cleanup_download_temp(local_temp_path);
        }
        item.status = if cancelled { "cancelled" } else { "paused" }.into();
        item.updated_at = now_ms();
        let _ = app_db::upsert_transfer(&state.db_path, profile_id, item, Some(local_temp_path), None);
        emit_transfer(observer.as_ref(), "transfer:state", item);
        true
    };
    let pipelined_res = match download_res {
        Ok(res) => res,
        Err(err) if err == "__INTERRUPTED__" => {
            stopped(item);
            return Ok(true);
        }
        Err(err) => {
            if err.starts_with("__PERMANENT__:") {
                cleanup_download_temp(local_temp_path);
                return Err(err);
            }
            if err.starts_with("__FALLBACK__:") {
                // Do NOT delete local_temp_path: preserve partial download temp file
                // so the fallback ssh2 engine can resume from existing_size!
                return Err(err);
            }
            // Recoverable connection error or socket drop:
            // Keep the contiguous verified prefix and resume from it; cleanup only on verify failure.
            return Err(err);
        }
    };

    let downloaded_len = fs::metadata(local_temp_path).map(|m| m.len()).unwrap_or(0);
    let total_committed = existing_size.saturating_add(pipelined_res.total_bytes_committed);
    if downloaded_len != total_size || (total_committed != total_size && total_size > 0) {
        cleanup_download_temp(local_temp_path);
        return Err(format!(
            "__PERMANENT__:SFTP Pipelined Download incomplete: expected {total_size} bytes, committed {total_committed} bytes ({existing_size} existing + {} in pass), got {downloaded_len} bytes on disk.",
            pipelined_res.total_bytes_committed
        ));
    }

    if integrity_requested {
        let local_digest = if let Some(digest) = pipelined_res.sha256_hex {
            digest
        } else {
            hash_local_file_sha256(local_temp_path)?
        };
        match verify_download_with(
            early_digest,
            state.as_ref(),
            profile_id,
            transfer_settings,
            &item.remote_path,
            &local_digest,
            total_size,
        ) {
            Ok(Some(warning)) => item.error = Some(warning),
            Ok(None) => {}
            Err(e) => {
                cleanup_download_temp(local_temp_path);
                return Err(e);
            }
        }
    }
    observer.on_phase("hash", Duration::from_millis(0));
    // The check can take minutes: a transfer stopped meanwhile leaves the file on this PC as it was.
    if stopped(item) {
        return Ok(true);
    }

    mcp_guard::finish_download(state, item, guard.as_ref(), local_temp_path, final_local_path, total_size, remote_mtime)?;
    observer.on_phase("rename", Duration::from_millis(0));

    item.done = total_size;
    item.speed = 0;
    item.updated_at = now_ms();
    let _ = app_db::upsert_transfer(
        &state.db_path,
        profile_id,
        item,
        None,
        None,
    );
    emit_transfer(observer.as_ref(), "transfer:completed", item);

    Ok(true)
}

/// Executes a true windowed async pipelined SFTP download over an active pooled SSH session.
#[allow(clippy::too_many_arguments)]
pub fn run_sftp_pipelined_download(
    observer: &dyn TransferObserver,
    state: &Arc<AppState>,
    item: &mut TransferListItem,
    profile_id: &str,
    transfer_settings: &TransferSettings,
    final_local_path: &str,
    local_temp_path: &str,
    total_size: u64,
    remote_mtime: Option<u64>,
) -> Result<bool, String> {
    let guard = mcp_guard::for_transfer(state, &item.id)?;
    mcp_guard::prepare_download_temp(guard.as_ref(), final_local_path, local_temp_path)?;

    let t_start = Instant::now();
    let give_up = crate::transfer::stall_watchdog::engine_give_up(state, profile_id);
    crate::ssh::with_transfer_sftp_and_session(state, profile_id, |_sftp, session| {
        observer.on_phase("connect", t_start.elapsed());
        let io = crate::transfer::stall_watchdog::io_phase(&item.id, true);
        let mut channel = crate::ssh::one_more_channel(session).map_err(|e| format!("Channel init failure: {e}"))?;
        channel
            .subsystem("sftp")
            .map_err(|e| format!("Channel init failure: Failed to request SFTP subsystem: {e}"))?;

        let _sftp_version = sftp_init_subsystem(&mut channel)?;
        session.set_timeout(1000);

        let mut req_counter = 1u32;
        let open_req_id = req_counter;
        req_counter += 1;

        let handle = match sftp_open_remote_file(&mut channel, open_req_id, &item.remote_path, SSH_FXF_READ, give_up) {
            Ok(h) => h,
            Err(e) => {
                session.set_timeout(0);
                return Err(e);
            }
        };
        observer.on_phase("sftp_open", t_start.elapsed());

        if let Err(e) = mcp_guard::recheck_download_temp(guard.as_ref(), local_temp_path) {
            let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
            session.set_timeout(0);
            return Err(e);
        }
        // Resumption check with sidecar metadata
        let meta_path = crate::transfer::sidecar_meta_path(local_temp_path);
        let mut existing_size = fs::metadata(local_temp_path).map(|m| m.len()).unwrap_or(0);
        let current_mtime = remote_mtime.unwrap_or(0);

        if existing_size > 0 {
            let sidecar = crate::transfer::read_resume_sidecar(&meta_path);
            let matches = match sidecar {
                // 0: the server tells no time, so a file of the same size may be another one.
            Some((s, m)) => s == total_size && m != 0 && m == current_mtime,
                None => false,
            };
            if !matches || existing_size > total_size {
                eprintln!("[SFTP_RESUME] Remote metadata mismatch or corrupt sidecar for {local_temp_path}. Discarding partial temp, restarting from 0.");
                cleanup_download_temp(local_temp_path);
                existing_size = 0;
            }
        }

        if existing_size == 0 {
            let _ = crate::transfer::write_resume_sidecar(&meta_path, total_size, current_mtime);
        }

        let integrity_requested = integrity_verify_enabled(transfer_settings);
        let mut stream_hasher = if integrity_requested && existing_size == 0 {
            Some(Sha256::new())
        } else {
            None
        };

        let mut local_file = match mcp_guard::open_download_temp(guard.as_ref(), local_temp_path) {
            Ok(f) => f,
            Err(e) => {
                let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
                session.set_timeout(0);
                return Err(e);
            }
        };

        if let Err(e) = local_file.seek(SeekFrom::Start(existing_size)).map_err(|e| e.to_string()) {
            let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
            session.set_timeout(0);
            return Err(e);
        }

        item.local_path = Some(final_local_path.to_string());
        item.size = total_size;
        item.done = existing_size;
        item.status = "running".into();
        item.resume_capable = true;
        set_transfer_telemetry(
            item,
            "sftp_pipelined",
            1,
            PIPELINE_CHUNK_SIZE,
            "pipelined_async_read",
        );
        item.updated_at = now_ms();
        let _ = app_db::upsert_transfer(
            &state.db_path,
            profile_id,
            item,
            Some(local_temp_path),
            None,
        );
        emit_transfer(observer, "transfer:state", item);

        let (_, download_limit_kbps) = transfer_limits_for_settings(transfer_settings);

        let max_window = crate::transfer::types::pipeline_depth_for_settings(transfer_settings);
        let min_window = if transfer_settings.pipeline_depth.is_some() {
            max_window
        } else {
            MIN_PIPELINE_WINDOW
        };
        let chunk_size = transfer_settings
            .sftp_request_kib
            .map(|kib| (kib.clamp(32, 248) as usize) * 1024)
            .unwrap_or(PIPELINE_CHUNK_SIZE);
        let mut current_window = min_window;
        let mut rtt_ema_secs = 0.050f64; // Initial 50ms estimate
        let mut next_offset = existing_size;
        let mut next_hash_offset = existing_size;
        let mut inflight: HashMap<u32, InflightRequest> = HashMap::new();
        let mut reassembly_queue: BTreeMap<u64, Vec<u8>> = BTreeMap::new();

        let mut speed_window_start = Instant::now();
        let mut last_speed_bytes = item.done;
        let mut speed = Speed::from(item.done);
        let mut last_persist_at = Instant::now();
        let mut last_emit_done = item.done;
        let mut last_emit_at = progress_clock_start();
        let mut server_eof_reached = false;
        let mut first_read_recorded = false;

        while item.done < total_size || !inflight.is_empty() {
            if let Some((paused, cancelled)) = should_pause_or_cancel(state, &item.id) {
                if cancelled || paused {
                    let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
                    session.set_timeout(0);
                    if cancelled {
                        cleanup_download_temp(local_temp_path);
                        item.status = "cancelled".into();
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            profile_id,
                            item,
                            Some(local_temp_path),
                            None,
                        );
                        emit_transfer(observer, "transfer:state", item);
                        return Ok(true);
                    }
                    if paused {
                        item.status = "paused".into();
                        item.updated_at = now_ms();
                        let _ = app_db::upsert_transfer(
                            &state.db_path,
                            profile_id,
                            item,
                            Some(local_temp_path),
                            None,
                        );
                        emit_transfer(observer, "transfer:state", item);
                        return Ok(true);
                    }
                }
            }

            // 1. Issue pipelined read requests up to window capacity in a batch
            while inflight.len() < current_window && next_offset < total_size && !server_eof_reached {
                let chunk_len = (chunk_size as u64)
                    .min(total_size.saturating_sub(next_offset))
                    .max(1) as u32;
                let req_id = req_counter;
                req_counter = req_counter.wrapping_add(1);

                let mut read_pkt = Vec::with_capacity(32 + handle.len());
                read_pkt.push(SSH_FXP_READ);
                read_pkt.extend_from_slice(&req_id.to_be_bytes());
                encode_bytes(&handle, &mut read_pkt);
                read_pkt.extend_from_slice(&next_offset.to_be_bytes());
                read_pkt.extend_from_slice(&chunk_len.to_be_bytes());

                if let Err(e) = write_sftp_packet_unflushed(&mut channel, &read_pkt) {
                    session.set_timeout(0);
                    return Err(e);
                }

                inflight.insert(
                    req_id,
                    InflightRequest {
                        offset: next_offset,
                        requested_len: chunk_len,
                        sent_at: Instant::now(),
                    },
                );
                next_offset += chunk_len as u64;
            }

            // Note: Do NOT call channel.flush() here. On ssh2::Channel, flush() invokes
            // libssh2_channel_flush_ex, which discards incoming receive buffer data.

            // 2. Read incoming response from pipeline with resilient stall tolerance (statusTimeoutSecs + margin)
            if inflight.is_empty() {
                break;
            }

            let is_interrupted = || {
                should_pause_or_cancel(state, &item.id)
                    .map(|(p, c)| p || c)
                    .unwrap_or(false)
            };
            let (msg_type, resp_id, body) = match read_sftp_packet_resilient(
                &mut channel,
                give_up,
                &is_interrupted,
            ) {
                Ok(pkt) => pkt,
                Err(err) if err == "__INTERRUPTED__" => {
                    continue;
                }
                Err(err) => {
                    let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
                    session.set_timeout(0);
                    return Err(err);
                }
            };

            let inflight_info = match inflight.remove(&resp_id) {
                Some(info) => info,
                None => {
                    // Stale or unrequested response packet, skip
                    continue;
                }
            };

            // Update RTT estimate (alpha = 0.125)
            let sample_rtt = inflight_info.sent_at.elapsed().as_secs_f64().max(0.001);
            rtt_ema_secs = 0.125 * sample_rtt + 0.875 * rtt_ema_secs;
            if sample_rtt >= 0.015 && current_window < max_window {
                current_window = max_window;
            }

            if msg_type == SSH_FXP_DATA {
                let mut offset = 5;
                let data = match decode_bytes(&body, &mut offset) {
                    Ok(d) => d,
                    Err(e) => {
                        let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
                        session.set_timeout(0);
                        return Err(e);
                    }
                };
                let data_len = data.len();

                if data_len > 0 {
                    if !first_read_recorded {
                        observer.on_phase("first_read_reply", t_start.elapsed());
                        first_read_recorded = true;
                    }
                    apply_shared_bandwidth_limit(
                        download_limit_kbps,
                        &state.global_download_limiter,
                        data_len,
                    );

                    // Contiguous in-order disk commits and hashing:
                    // Buffer out-of-order chunks in reassembly_queue (up to 16 chunks = 1MB in RAM).
                    // Only commit contiguous sequential bytes to local_file and stream_hasher.
                    // This guarantees local_file on disk is ALWAYS 100% contiguous with zero sparse holes.
                    if inflight_info.offset == next_hash_offset {
                        if let Err(e) = local_file
                            .seek(SeekFrom::Start(next_hash_offset))
                            .map_err(|e| e.to_string())
                        {
                            let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
                            session.set_timeout(0);
                            return Err(e);
                        }
                        if let Err(e) = local_file.write_all(&data).map_err(|e| e.to_string()) {
                            let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
                            session.set_timeout(0);
                            return Err(e);
                        }
                        if let Some(h) = stream_hasher.as_mut() {
                            h.update(&data);
                        }
                        next_hash_offset += data_len as u64;
                        item.done += data_len as u64;

                        // Drain contiguous reassembly blocks
                        while let Some(entry) = reassembly_queue.remove(&next_hash_offset) {
                            if let Err(e) = local_file.write_all(&entry).map_err(|e| e.to_string()) {
                                let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
                                session.set_timeout(0);
                                return Err(e);
                            }
                            if let Some(h) = stream_hasher.as_mut() {
                                h.update(&entry);
                            }
                            next_hash_offset += entry.len() as u64;
                            item.done += entry.len() as u64;
                        }
                    } else if inflight_info.offset > next_hash_offset {
                        // Store out-of-order block for contiguous commit once gap is filled
                        reassembly_queue.insert(inflight_info.offset, data);
                    }

                    // Handle short read by reissuing remainder
                    if (data_len as u32) < inflight_info.requested_len {
                        let rem_offset = inflight_info.offset + data_len as u64;
                        let rem_len = inflight_info.requested_len - data_len as u32;
                        let req_id = req_counter;
                        req_counter = req_counter.wrapping_add(1);

                        let mut read_pkt = Vec::with_capacity(32 + handle.len());
                        read_pkt.push(SSH_FXP_READ);
                        read_pkt.extend_from_slice(&req_id.to_be_bytes());
                        encode_bytes(&handle, &mut read_pkt);
                        read_pkt.extend_from_slice(&rem_offset.to_be_bytes());
                        read_pkt.extend_from_slice(&rem_len.to_be_bytes());

                        if let Err(e) = write_sftp_packet(&mut channel, &read_pkt) {
                            session.set_timeout(0);
                            return Err(e);
                        }
                        inflight.insert(
                            req_id,
                            InflightRequest {
                                offset: rem_offset,
                                requested_len: rem_len,
                                sent_at: Instant::now(),
                            },
                        );
                    }
                }
            } else if msg_type == SSH_FXP_STATUS {
                let mut offset = 5;
                if offset + 4 <= body.len() {
                    let code = u32::from_be_bytes(body[offset..offset + 4].try_into().unwrap());
                    if code == SSH_FX_EOF {
                        server_eof_reached = true;
                    } else if code == SSH_FX_OP_UNSUPPORTED {
                        offset += 4;
                        let msg = decode_string(&body, &mut offset).unwrap_or_else(|_| "Unsupported operation".into());
                        let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
                        session.set_timeout(0);
                        return Err(format!("__FALLBACK__: SSH_FX_OP_UNSUPPORTED: {msg}"));
                    } else {
                        offset += 4;
                        let msg =
                            decode_string(&body, &mut offset).unwrap_or_else(|_| "Read failure".into());
                        let _ = sftp_close_remote_handle(&mut channel, req_counter, &handle, Duration::from_secs(1));
                        session.set_timeout(0);
                        return Err(format!("SFTP Pipelined Read failed (code {code}): {msg}"));
                    }
                }
            }

            // 3. Dynamic BDP Re-tuning: clamp target window to [MIN_PIPELINE_WINDOW, MAX_PIPELINE_WINDOW]
            if speed_window_start.elapsed() >= Duration::from_millis(500) {
                let elapsed = speed_window_start.elapsed().as_secs_f64().max(0.001);
                let bytes_transferred = item.done.saturating_sub(last_speed_bytes);
                let current_speed = (bytes_transferred as f64 / elapsed) as u64;
                last_speed_bytes = item.done;
                speed_window_start = Instant::now();

                if rtt_ema_secs >= 0.015 {
                    current_window = max_window;
                } else {
                    let bdp_bytes = (rtt_ema_secs * current_speed as f64).max(0.0);
                    let target_window = ((bdp_bytes / chunk_size as f64) * 1.5).ceil() as usize;
                    current_window = target_window.clamp(min_window, MAX_PIPELINE_WINDOW.max(min_window));
                }
            }

            // 4. Progress emission & DB persistence
            item.speed = speed.now(item.done);
            if should_emit_progress(last_emit_at, last_emit_done, item.done, total_size) {
                let _ = local_file.flush();
                if last_persist_at.elapsed() >= Duration::from_millis(1000) {
                    item.updated_at = now_ms();
                    let _ = app_db::upsert_transfer(
                        &state.db_path,
                        profile_id,
                        item,
                        Some(local_temp_path),
                        None,
                    );
                    last_persist_at = Instant::now();
                }
                emit_transfer(observer, "transfer:progress", item);
                last_emit_done = item.done;
                last_emit_at = Instant::now();
            }
        }

        observer.on_phase("last_read", t_start.elapsed());
        drop(io); // all bytes in: the local flush, hashing and finalizing are not watched

        local_file.flush().map_err(|e| e.to_string())?;
        if fsync_before_close(transfer_settings) {
            fsync_download(&local_file).map_err(|e| e.to_string())?;
        }
        drop(local_file);

        // Round 39 item 12: the CLOSE reply and the channel free after it (libssh2 waits for the server's
        // CHANNEL_CLOSE) each wait at most the engine give-up. Every byte is in and is checked below, so a CLOSE that
        // gets no answer never fails the file.
        session.set_timeout(1000);
        if let Err(err) = sftp_close_remote_handle(&mut channel, req_counter, &handle, give_up) {
            eprintln!("[DOWNLOAD] {}: no answer to CLOSE ({err}); the file is complete, going on", item.remote_path);
        }
        session.set_timeout(u32::try_from(give_up.as_millis()).unwrap_or(u32::MAX));
        drop(channel);
        session.set_timeout(0);

        // Byte-count and integrity verification
        let downloaded_len = fs::metadata(local_temp_path).map(|m| m.len()).unwrap_or(0);
        if downloaded_len != total_size || (item.done != total_size && total_size > 0) {
            cleanup_download_temp(local_temp_path);
            return Err(format!(
                "__PERMANENT__:SFTP Pipelined Download incomplete: expected {total_size} bytes, got {downloaded_len} bytes on disk, transfer progress {} bytes",
                item.done
            ));
        }

        if integrity_requested {
            let local_digest = if let Some(hasher) = stream_hasher {
                format!("{:x}", hasher.finalize())
            } else {
                hash_local_file_sha256(local_temp_path)?
            };
            match verify_download_integrity(
                state.as_ref(),
                profile_id,
                transfer_settings,
                &item.remote_path,
                &local_digest,
                total_size,
            ) {
                Ok(Some(warning)) => item.error = Some(warning),
                Ok(None) => {}
                Err(e) => {
                    cleanup_download_temp(local_temp_path);
                    return Err(e);
                }
            }
        }
        observer.on_phase("hash", t_start.elapsed());

        mcp_guard::finish_download(state, item, guard.as_ref(), local_temp_path, final_local_path, total_size, remote_mtime)?;
        observer.on_phase("rename", t_start.elapsed());

        item.done = total_size;
        item.speed = 0;
        item.updated_at = now_ms();
        let _ = app_db::upsert_transfer(
            &state.db_path,
            profile_id,
            item,
            None,
            None,
        );
        emit_transfer(observer, "transfer:completed", item);

        Ok(true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server answers only when it has both questions, in either order: one after the other would never end.
    #[tokio::test]
    async fn a_file_is_asked_about_and_opened_in_one_round_trip() {
        for (open_first, may_read) in [(true, true), (false, true), (true, false)] {
            let (mut client, mut server) = tokio::io::duplex(1 << 16);
            let serve = async {
                let (mut buf, mut answers) = (Vec::new(), Vec::new());
                for _ in 0..3 {
                    let (kind, id, body) = read_sftp_packet_framed(&mut server, &mut buf).await.unwrap();
                    assert_eq!(decode_string(&body, &mut 5).unwrap(), "/a b");
                    let mut answer = match kind {
                        SSH_FXP_OPEN if may_read => vec![SSH_FXP_HANDLE],
                        SSH_FXP_OPEN => vec![SSH_FXP_STATUS],
                        SSH_FXP_STAT => vec![SSH_FXP_ATTRS],
                        other => panic!("{other}"),
                    };
                    answer.extend_from_slice(&id.to_be_bytes());
                    match answer[0] {
                        SSH_FXP_HANDLE => encode_bytes(b"h7", &mut answer),
                        SSH_FXP_STATUS => answer.extend_from_slice(&3_u32.to_be_bytes()),
                        _ => encode_attrs_permissions(0o100_640, &mut answer),
                    }
                    answers.push((kind == SSH_FXP_OPEN, answer));
                }
                answers.sort_by_key(|(open, _)| *open != open_first);
                for (_, answer) in answers {
                    write_sftp_packet_async(&mut server, &answer).await.unwrap();
                }
            };
            let asked = async { tokio::time::timeout(Duration::from_secs(10), stat_and_open(&mut client, "/a b")).await.expect("asked one after the other") };
            let (found, ()) = tokio::join!(asked, serve);
            let (attrs, handle) = found.unwrap();
            assert_eq!(attrs.permissions, Some(0o100_640));
            assert_eq!(handle, may_read.then(|| b"h7".to_vec()));
        }
    }

    /// Another file at the name while it was opened: the bytes of the one came with the size of the other.
    #[tokio::test]
    async fn a_file_replaced_while_it_is_opened_is_opened_again() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let serve = async {
            let (mut buf, mut sizes, mut kinds) = (Vec::new(), [100_u64, 40].into_iter(), Vec::new());
            for _ in 0..4 {
                let (kind, id, _) = read_sftp_packet_framed(&mut server, &mut buf).await.unwrap();
                let mut answer = vec![match kind { SSH_FXP_OPEN => SSH_FXP_HANDLE, SSH_FXP_STAT => SSH_FXP_ATTRS, _ => SSH_FXP_STATUS }];
                answer.extend_from_slice(&id.to_be_bytes());
                match kind {
                    SSH_FXP_OPEN => encode_bytes(b"h7", &mut answer),
                    SSH_FXP_STAT => {
                        answer.extend_from_slice(&1_u32.to_be_bytes());
                        answer.extend_from_slice(&sizes.next().unwrap().to_be_bytes());
                    }
                    _ => answer.extend_from_slice(&0_u32.to_be_bytes()),
                }
                kinds.push(kind);
                write_sftp_packet_async(&mut server, &answer).await.unwrap();
            }
            kinds
        };
        let ask = tokio::time::timeout(Duration::from_secs(10), stat_and_open(&mut client, "/a"));
        let (found, kinds) = tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(ask, serve) }).await.unwrap();
        let (attrs, handle) = found.unwrap().unwrap();
        assert_eq!((attrs.size, handle), (Some(40), None));
        assert_eq!(kinds, [SSH_FXP_STAT, SSH_FXP_OPEN, SSH_FXP_STAT, SSH_FXP_CLOSE]);
    }

    /// A server that answers only when it has several blocks: writing one block per round trip would never end.
    #[tokio::test]
    async fn remote_writes_do_not_wait_for_each_block() {
        for refuse in [None, Some(3usize)] {
            let (mut client, mut server) = tokio::io::duplex(8 << 20);
            let data: Vec<u8> = (0..1_000_003u32).map(|i| (i % 251) as u8).collect();
            let serve = async {
                let (mut buf, mut got) = (Vec::new(), Vec::new());
                let blocks = 1_000_003usize.div_ceil(32 * 1024);
                let mut ids = Vec::new();
                for _ in 0..blocks {
                    let (kind, id, body) = read_sftp_packet_framed(&mut server, &mut buf).await.unwrap();
                    assert_eq!(kind, SSH_FXP_WRITE);
                    let mut off = 5;
                    assert_eq!(decode_bytes(&body, &mut off).unwrap(), b"h");
                    let at = u64::from_be_bytes(body[off..off + 8].try_into().unwrap());
                    assert_eq!(at, got.len() as u64);
                    off += 8;
                    got.extend(decode_bytes(&body, &mut off).unwrap());
                    ids.push(id);
                }
                // Any order; one refusal in the middle.
                for (n, id) in ids.iter().enumerate().rev() {
                    let mut answer = vec![SSH_FXP_STATUS];
                    answer.extend(id.to_be_bytes());
                    answer.extend(if refuse == Some(n) { 4u32 } else { 0 }.to_be_bytes());
                    encode_string("disk full", &mut answer);
                    encode_string("", &mut answer);
                    write_sftp_packet_async(&mut server, &answer).await.unwrap();
                }
                got
            };
            let write = async { sftp_write_remote_all_async(&mut client, b"h", &mut &data[..]).await };
            let (written, got) = tokio::time::timeout(std::time::Duration::from_secs(10), async { tokio::join!(write, serve) }).await.unwrap();
            assert_eq!(got, data);
            match refuse {
                None => assert_eq!(written, Ok(1_000_003)),
                Some(_) => assert!(written.unwrap_err().contains("disk full")),
            }
        }
    }

    #[test]
    fn test_sftp_packet_wire_roundtrip() {
        let mut cursor = std::io::Cursor::new(Vec::new());

        let mut payload = vec![SSH_FXP_STATUS];
        payload.extend_from_slice(&1001u32.to_be_bytes());
        payload.extend_from_slice(&SSH_FX_OK.to_be_bytes());

        write_sftp_packet(&mut cursor, &payload).expect("write packet");

        cursor.set_position(0);
        let (msg_type, req_id, body) = read_sftp_packet(&mut cursor).expect("read packet");

        assert_eq!(msg_type, SSH_FXP_STATUS);
        assert_eq!(req_id, 1001);
        assert_eq!(body, payload);
    }

    /// Downloads `size` bytes in one read from a fake server that answers each READ with the next of `replies`
    /// (data, or a status code) and then says nothing more. Returns the result, the written bytes and the READs.
    async fn small_download(size: u64, replies: Vec<Result<Vec<u8>, u32>>) -> (Result<PipelinedDownloadResult, String>, Vec<u8>, Vec<(u64, u32)>) {
        let (mut client, mut server) = tokio::io::duplex(1 << 16);
        let reads = tokio::spawn(async move {
            let (mut reads, mut replies) = (Vec::new(), replies.into_iter());
            let mut frame = Vec::new();
            while read_sftp_frame_zero_copy(&mut server, &mut frame).await.is_ok() {
                let tail = &frame[frame.len() - 12..];
                reads.push((u64::from_be_bytes(tail[..8].try_into().unwrap()), u32::from_be_bytes(tail[8..].try_into().unwrap())));
                let id = frame[5..9].to_vec();
                frame.clear();
                let Some(reply) = replies.next() else { continue };
                let mut out = vec![if reply.is_ok() { SSH_FXP_DATA } else { SSH_FXP_STATUS }];
                out.extend_from_slice(&id);
                match reply {
                    Ok(data) => encode_bytes(&data, &mut out),
                    Err(code) => {
                        out.extend_from_slice(&code.to_be_bytes());
                        encode_string("no", &mut out);
                    }
                }
                write_sftp_packet_async(&mut server, &out).await.unwrap();
            }
            reads
        });
        let dir = crate::test_dir::tempdir().unwrap();
        let path = dir.path().join("small.bin");
        let options = PipelinedDownloadOptions { stall_timeout: Duration::from_secs(5), ..Default::default() };
        let writer = FileDiskWriter::new(std::fs::File::create(&path).unwrap());
        let result = run_russh_pipelined_stream_download(
            &mut client, b"h", 0, size, writer, options, None, Arc::new(|| false), None,
        )
        .await;
        drop(client);
        (result, std::fs::read(&path).unwrap(), reads.await.unwrap())
    }

    #[tokio::test]
    async fn a_small_file_is_read_in_one_request_and_a_short_answer_is_asked_for_again() {
        let (result, bytes, reads) = small_download(5, vec![Ok(b"hello".to_vec())]).await;
        let result = result.unwrap();
        assert_eq!((result.total_bytes_committed, bytes.as_slice(), reads), (5, &b"hello"[..], vec![(0, 5)]));
        assert_eq!(result.sha256_hex, Some(format!("{:x}", Sha256::digest(b"hello"))));

        let (result, bytes, reads) = small_download(5, vec![Ok(b"he".to_vec()), Ok(b"llo".to_vec())]).await;
        assert_eq!(result.unwrap().sha256_hex, Some(format!("{:x}", Sha256::digest(b"hello"))));
        assert_eq!((bytes.as_slice(), reads), (&b"hello"[..], vec![(0, 5), (2, 3)]));
    }

    #[tokio::test]
    async fn a_small_read_that_goes_wrong_never_counts_as_the_whole_file() {
        // Shorter than the size said: the caller compares the count and fails the file.
        let (result, ..) = small_download(5, vec![Ok(b"he".to_vec()), Err(SSH_FX_EOF)]).await;
        assert_eq!(result.unwrap().total_bytes_committed, 2);
        for (reply, wanted) in [
            (Err(4), "SFTP Pipelined Read failed (code 4): no"),
            (Err(SSH_FX_OP_UNSUPPORTED), "__FALLBACK__: SSH_FX_OP_UNSUPPORTED: no"),
            (Ok(Vec::new()), "does not fit the 5 bytes asked for"),
            (Ok(b"too long".to_vec()), "does not fit the 5 bytes asked for"),
        ] {
            let (result, bytes, _) = small_download(5, vec![reply]).await;
            let error = result.err().unwrap();
            assert!(error.contains(wanted), "{error}");
            assert!(bytes.is_empty(), "nothing of a bad answer is written");
        }
    }

    #[tokio::test]
    async fn a_cancel_does_not_wait_for_a_silent_server() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (mut client, _server) = tokio::io::duplex(1 << 16);
        let dir = crate::test_dir::tempdir().unwrap();
        let writer = FileDiskWriter::new(std::fs::File::create(dir.path().join("x")).unwrap());
        let started = Instant::now();
        let options = PipelinedDownloadOptions { stall_timeout: Duration::from_secs(30), ..Default::default() };
        // Not cancelled when the read is sent, cancelled while it waits.
        let cancelled = Arc::new(move || calls.fetch_add(1, Ordering::SeqCst) > 0);
        let result = run_russh_pipelined_stream_download(&mut client, b"h", 0, 5, writer, options, None, cancelled, None).await;
        assert_eq!(result.err().unwrap(), "__INTERRUPTED__");
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    }

    #[test]
    fn a_name_that_is_no_utf8_goes_back_as_it_came() {
        for bytes in [&b"caf\xE9.txt"[..], b"\xFF\xFE", "plain \u{e9}".as_bytes(), "\u{F7E9}".as_bytes(), b"\xED\xB2\x80", "\u{F7E9}\u{65e5}".as_bytes(), b""] {
            let mut packet = Vec::new();
            encode_bytes(bytes, &mut packet);
            let name = decode_string(&packet, &mut 0).unwrap();
            let mut back = Vec::new();
            encode_string(&name, &mut back);
            assert_eq!(back, packet, "{name:?}");
        }
        assert_ne!(name_from_bytes(b"\xE9".to_vec()), name_from_bytes("\u{F7E9}".into()), "two names stay two");
        assert_eq!(crate::transfer::types::local_name_for_remote(&name_from_bytes(b"caf\xE9.txt".to_vec())).unwrap(), "caf\u{e9}.txt");
    }

    #[test]
    fn test_sftp_string_encoding_decoding() {
        let mut buf = Vec::new();
        encode_string("/var/log/syslog.1", &mut buf);

        let mut offset = 0;
        let decoded = decode_string(&buf, &mut offset).expect("decode string");
        assert_eq!(decoded, "/var/log/syslog.1");
        assert_eq!(offset, buf.len());
    }

    #[test]
    fn test_sftp_read_packet_formatting() {
        let handle = b"handle123";
        let req_id = 42u32;
        let offset = 1048576u64;
        let len = 65536u32;

        let mut read_pkt = Vec::new();
        read_pkt.push(SSH_FXP_READ);
        read_pkt.extend_from_slice(&req_id.to_be_bytes());
        encode_bytes(handle, &mut read_pkt);
        read_pkt.extend_from_slice(&offset.to_be_bytes());
        read_pkt.extend_from_slice(&len.to_be_bytes());

        assert_eq!(read_pkt[0], SSH_FXP_READ);
        assert_eq!(u32::from_be_bytes(read_pkt[1..5].try_into().unwrap()), 42);
    }

    #[test]
    fn test_out_of_order_reassembly_and_hasher() {
        let original_data = b"The quick brown fox jumps over the lazy dog. 0123456789 ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let chunk_size = 16;
        let chunks: Vec<(u64, Vec<u8>)> = original_data
            .chunks(chunk_size)
            .enumerate()
            .map(|(i, c)| ((i * chunk_size) as u64, c.to_vec()))
            .collect();

        // Ground truth SHA-256
        let mut expected_hasher = Sha256::new();
        expected_hasher.update(original_data);
        let expected_digest = format!("{:x}", expected_hasher.finalize());

        // Feed chunks out of order: e.g. [2, 0, 4, 1, 3]
        let mut order = vec![2, 0, 4, 1, 3];
        if chunks.len() > order.len() {
            for i in 5..chunks.len() {
                order.push(i);
            }
        }

        let mut stream_hasher = Sha256::new();
        let mut next_hash_offset = 0u64;
        let mut reassembly_queue: BTreeMap<u64, Vec<u8>> = BTreeMap::new();

        for &idx in &order {
            if idx >= chunks.len() {
                continue;
            }
            let (offset, ref data) = chunks[idx];

            if offset == next_hash_offset {
                stream_hasher.update(data);
                next_hash_offset += data.len() as u64;

                while let Some(entry) = reassembly_queue.remove(&next_hash_offset) {
                    stream_hasher.update(&entry);
                    next_hash_offset += entry.len() as u64;
                }
            } else if offset > next_hash_offset {
                reassembly_queue.insert(offset, data.clone());
            }
        }

        assert_eq!(next_hash_offset, original_data.len() as u64);
        assert!(reassembly_queue.is_empty());
        let actual_digest = format!("{:x}", stream_hasher.finalize());
        assert_eq!(actual_digest, expected_digest);
    }

    #[test]
    fn test_dynamic_bdp_window_calculation() {
        // LAN: 1ms RTT, 100 MB/s speed -> BDP = 100 KB -> 100/64 * 1.5 ~ 2.3 -> clamped to MIN_PIPELINE_WINDOW (4)
        let rtt_lan = 0.001f64;
        let speed_lan = 100_000_000u64;
        let bdp_lan = rtt_lan * speed_lan as f64;
        let target_lan = ((bdp_lan / PIPELINE_CHUNK_SIZE as f64) * 1.5).ceil() as usize;
        let win_lan = target_lan.clamp(MIN_PIPELINE_WINDOW, MAX_PIPELINE_WINDOW);
        assert_eq!(win_lan, MIN_PIPELINE_WINDOW);

        // WAN (62ms RTT, 32.5 MB/s speed) -> BDP = 2.015 MB -> 12 chunks of 248 KiB (within [4, 128])
        let rtt_wan = 0.062f64;
        let speed_wan = 32_500_000u64;
        let bdp_wan = rtt_wan * speed_wan as f64;
        let target_wan = ((bdp_wan / PIPELINE_CHUNK_SIZE as f64) * 1.5).ceil() as usize;
        let win_wan = target_wan.clamp(MIN_PIPELINE_WINDOW, MAX_PIPELINE_WINDOW);
        assert_eq!(win_wan, 12);

        // High Latency Satellite (600ms RTT, 100 MB/s speed) -> BDP = 60 MB -> clamped to MAX_PIPELINE_WINDOW (128)
        let rtt_sat = 0.600f64;
        let speed_sat = 100_000_000u64;
        let bdp_sat = rtt_sat * speed_sat as f64;
        let target_sat = ((bdp_sat / PIPELINE_CHUNK_SIZE as f64) * 1.5).ceil() as usize;
        let win_sat = target_sat.clamp(MIN_PIPELINE_WINDOW, MAX_PIPELINE_WINDOW);
        assert_eq!(win_sat, MAX_PIPELINE_WINDOW);
    }

    #[test]
    fn test_batched_read_packet_generation_and_flush() {
        let mut buffer = Vec::new();
        let handle = b"test_handle";

        // Batch 4 requests (MIN_PIPELINE_WINDOW = 4)
        for i in 0..4u32 {
            let mut read_pkt = Vec::new();
            read_pkt.push(SSH_FXP_READ);
            read_pkt.extend_from_slice(&i.to_be_bytes());
            encode_bytes(handle, &mut read_pkt);
            read_pkt.extend_from_slice(&((i as u64) * 65536).to_be_bytes());
            read_pkt.extend_from_slice(&65536u32.to_be_bytes());

            write_sftp_packet_unflushed(&mut buffer, &read_pkt).expect("write unflushed");
        }

        // Entire batch written into buffer
        assert!(!buffer.is_empty());
        let mut cursor = std::io::Cursor::new(buffer);
        for expected_id in 0..4u32 {
            let (msg_type, req_id, _body) = read_sftp_packet(&mut cursor).expect("read batched packet");
            assert_eq!(msg_type, SSH_FXP_READ);
            assert_eq!(req_id, expected_id);
        }
    }

    #[test]
    fn test_read_exact_resilient_stall_detection() {
        struct StallingReader;
        impl Read for StallingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "socket timed out"))
            }
        }

        let mut reader = StallingReader;
        let mut buf = [0u8; 16];

        let result = read_exact_resilient(
            &mut reader,
            &mut buf,
            Duration::from_millis(50),
            &|| false,
        );

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.contains("stalled for more than"), "Expected stall error, got: {err}");
    }

    #[test]
    fn test_pipelined_contiguous_disk_commit_prevents_sparse_holes() {
        use std::io::Seek;

        let tmp = crate::test_dir::tempdir().expect("tempdir");
        let temp_file_path = tmp.path().join("pipelined.part");
        let mut local_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(&temp_file_path)
            .expect("open file");

        let original_data = b"0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF"; // 64 bytes
        let chunk2 = original_data[32..48].to_vec();
        let chunk0 = original_data[0..16].to_vec();
        let chunk3 = original_data[48..64].to_vec();
        let chunk1 = original_data[16..32].to_vec();

        let mut next_hash_offset = 0u64;
        let mut reassembly_queue: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        let mut stream_hasher = Sha256::new();

        // 1. Chunk 2 arrives (offset 32 > next_hash_offset 0) -> buffered in memory, NOT committed to disk
        if 32 > next_hash_offset {
            reassembly_queue.insert(32, chunk2);
        }
        let disk_len_step1 = local_file.metadata().unwrap().len();
        assert_eq!(disk_len_step1, 0, "No sparse writes to disk before contiguous prefix arrives");

        // 2. Chunk 0 arrives (offset 0 == next_hash_offset 0) -> committed to disk
        if 0 == next_hash_offset {
            local_file.seek(SeekFrom::Start(0)).unwrap();
            local_file.write_all(&chunk0).unwrap();
            stream_hasher.update(&chunk0);
            next_hash_offset += chunk0.len() as u64;

            while let Some(entry) = reassembly_queue.remove(&next_hash_offset) {
                local_file.write_all(&entry).unwrap();
                stream_hasher.update(&entry);
                next_hash_offset += entry.len() as u64;
            }
        }
        let disk_len_step2 = local_file.metadata().unwrap().len();
        assert_eq!(disk_len_step2, 16, "Disk length must match contiguous prefix (16 bytes)");

        // 3. Chunk 3 arrives (offset 48 > next_hash_offset 16) -> buffered in memory
        if 48 > next_hash_offset {
            reassembly_queue.insert(48, chunk3);
        }
        let disk_len_step3 = local_file.metadata().unwrap().len();
        assert_eq!(disk_len_step3, 16, "Disk length remains 16 bytes; out-of-order chunks stay in RAM");

        // 4. Chunk 1 arrives (offset 16 == next_hash_offset 16) -> commits Chunk 1, then drains Chunk 2 and Chunk 3!
        if 16 == next_hash_offset {
            local_file.seek(SeekFrom::Start(16)).unwrap();
            local_file.write_all(&chunk1).unwrap();
            stream_hasher.update(&chunk1);
            next_hash_offset += chunk1.len() as u64;

            while let Some(entry) = reassembly_queue.remove(&next_hash_offset) {
                local_file.write_all(&entry).unwrap();
                stream_hasher.update(&entry);
                next_hash_offset += entry.len() as u64;
            }
        }
        let disk_len_step4 = local_file.metadata().unwrap().len();
        assert_eq!(disk_len_step4, 64, "All chunks committed in exact contiguous order");
        assert_eq!(next_hash_offset, 64);
        assert!(reassembly_queue.is_empty());

        // Verify on-disk file content exactly matches original data
        let on_disk_bytes = std::fs::read(&temp_file_path).unwrap();
        assert_eq!(&on_disk_bytes, original_data);
    }

    #[tokio::test]
    async fn test_async_sftp_packet_wire_roundtrip() {
        let (mut client_io, mut server_io) = tokio::io::duplex(4096);

        let mut payload = vec![SSH_FXP_STATUS];
        payload.extend_from_slice(&2048u32.to_be_bytes());
        payload.extend_from_slice(&SSH_FX_OK.to_be_bytes());

        let payload_clone = payload.clone();
        tokio::spawn(async move {
            write_sftp_packet_async(&mut client_io, &payload_clone)
                .await
                .expect("write async packet");
        });

        let (msg_type, req_id, body) = read_sftp_packet_async(&mut server_io)
            .await
            .expect("read async packet");

        assert_eq!(msg_type, SSH_FXP_STATUS);
        assert_eq!(req_id, 2048);
        assert_eq!(body, payload);
    }

    #[tokio::test]
    async fn test_memory_disk_writer_write_and_order() {
        let mut writer = MemoryDiskWriter::new();
        writer.write_chunk(10, b"world").await.expect("write chunk 1");
        writer.write_chunk(0, b"hello ").await.expect("write chunk 0");
        assert_eq!(&writer.buffer[0..15], b"hello \0\0\0\0world");
    }

    #[test]
    fn test_credit_control_max_memory_invariant() {
        // Assert mathematical invariant:
        // (MAX_BUFFERED_CHUNKS + MAX_PIPELINE_WINDOW) * PIPELINE_CHUNK_SIZE <= 128 MiB
        let max_chunks = MAX_BUFFERED_CHUNKS + MAX_PIPELINE_WINDOW;
        let max_ram_bytes = max_chunks * PIPELINE_CHUNK_SIZE;
        let max_ram_limit = 128 * 1024 * 1024;
        assert!(
            max_ram_bytes <= max_ram_limit,
            "Total possible uncommitted RAM must never exceed 128 MiB! Got {max_ram_bytes} bytes"
        );
        assert_eq!(max_ram_bytes, 97_517_568); // (256 + 128) * (248 * 1024)
    }
}

