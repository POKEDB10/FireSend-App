use std::collections::HashMap;
use std::fs::File;
use std::sync::LazyLock;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};

pub const MIN_CHUNK_SIZE: usize = 16 * 1024; // 16 KiB
pub const AVG_CHUNK_SIZE: usize = 64 * 1024; // 64 KiB
pub const MAX_CHUNK_SIZE: usize = 248 * 1024; // 248 KiB

const MASK_S: u64 = 0x0001_FFFF; // 17 bits for small window
const MASK_L: u64 = 0x0000_7FFF; // 15 bits for large window

pub static GEAR_TABLE: LazyLock<[u64; 256]> = LazyLock::new(|| {
    let mut table = [0u64; 256];
    let mut state = 0x123456789abcdef0u64;
    for slot in table.iter_mut() {
        state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        *slot = z ^ (z >> 31);
    }
    table
});

/// Level-1 normalized FastCDC cut-point finder.
/// Returns the length of the chunk starting at `data[0]`.
pub fn fastcdc_cut_point(data: &[u8]) -> usize {
    let len = data.len();
    if len <= MIN_CHUNK_SIZE {
        return len;
    }

    let max_len = len.min(MAX_CHUNK_SIZE);
    let mut fingerprint = 0u64;
    let mid = AVG_CHUNK_SIZE.min(max_len);

    // 1. Small mask phase (MIN .. AVG) - harder to cut
    for (i, &byte) in data.iter().enumerate().take(mid).skip(MIN_CHUNK_SIZE) {
        fingerprint = (fingerprint << 1).wrapping_add(GEAR_TABLE[byte as usize]);
        if (fingerprint & MASK_S) == 0 {
            return i + 1;
        }
    }

    // 2. Large mask phase (AVG .. MAX) - easier to cut
    for (i, &byte) in data.iter().enumerate().take(max_len).skip(mid) {
        fingerprint = (fingerprint << 1).wrapping_add(GEAR_TABLE[byte as usize]);
        if (fingerprint & MASK_L) == 0 {
            return i + 1;
        }
    }

    max_len
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkEntry {
    pub offset: u64,
    pub length: u32,
    pub sha256: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileChunkManifest {
    pub path: String,
    pub size: u64,
    pub mtime: i64,
    pub chunks: Vec<ChunkEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeltaOp {
    ReuseChunk {
        remote_offset: u64,
        local_offset: u64,
        length: u32,
    },
    WriteRange {
        local_offset: u64,
        remote_offset: u64,
        length: u32,
    },
}

#[derive(Debug, Clone)]
pub struct DeltaPlan {
    pub total_bytes: u64,
    pub reuploaded_bytes: u64,
    pub reused_bytes: u64,
    pub ops: Vec<DeltaOp>,
}

pub fn compute_local_manifest(data: &[u8], path: &str, mtime: i64) -> FileChunkManifest {
    let mut chunks = Vec::new();
    let mut cursor = 0usize;
    let total_len = data.len();

    while cursor < total_len {
        let remaining = &data[cursor..];
        let chunk_len = fastcdc_cut_point(remaining);
        let chunk_slice = &remaining[..chunk_len];

        let mut hasher = Sha256::new();
        hasher.update(chunk_slice);
        let sha256: [u8; 32] = hasher.finalize().into();

        chunks.push(ChunkEntry {
            offset: cursor as u64,
            length: chunk_len as u32,
            sha256,
        });

        cursor += chunk_len;
    }

    FileChunkManifest {
        path: path.to_string(),
        size: total_len as u64,
        mtime,
        chunks,
    }
}

pub fn build_delta_plan(
    local_manifest: &FileChunkManifest,
    remote_manifest: &FileChunkManifest,
) -> DeltaPlan {
    let mut remote_map: HashMap<[u8; 32], &ChunkEntry> = HashMap::with_capacity(remote_manifest.chunks.len());
    for chunk in &remote_manifest.chunks {
        remote_map.entry(chunk.sha256).or_insert(chunk);
    }

    let mut raw_ops = Vec::new();
    let mut reused_bytes = 0u64;
    let mut reuploaded_bytes = 0u64;

    for chunk in &local_manifest.chunks {
        if let Some(remote_chunk) = remote_map.get(&chunk.sha256) {
            reused_bytes += chunk.length as u64;
            raw_ops.push(DeltaOp::ReuseChunk {
                remote_offset: remote_chunk.offset,
                local_offset: chunk.offset,
                length: chunk.length,
            });
        } else {
            reuploaded_bytes += chunk.length as u64;
            raw_ops.push(DeltaOp::WriteRange {
                local_offset: chunk.offset,
                remote_offset: chunk.offset,
                length: chunk.length,
            });
        }
    }

    // Coalesce contiguous WriteRange operations
    let mut coalesced_ops = Vec::new();
    for op in raw_ops {
        match op {
            DeltaOp::WriteRange { local_offset, remote_offset, length } => {
                if let Some(DeltaOp::WriteRange {
                    local_offset: prev_loc,
                    remote_offset: prev_rem,
                    length: prev_len,
                }) = coalesced_ops.last_mut()
                {
                    if *prev_loc + (*prev_len as u64) == local_offset
                        && *prev_rem + (*prev_len as u64) == remote_offset
                    {
                        *prev_len += length;
                        continue;
                    }
                }
                coalesced_ops.push(DeltaOp::WriteRange { local_offset, remote_offset, length });
            }
            other => coalesced_ops.push(other),
        }
    }

    DeltaPlan {
        total_bytes: local_manifest.size,
        reuploaded_bytes,
        reused_bytes,
        ops: coalesced_ops,
    }
}

/// Applies delta upload to remote SFTP file in-place without truncate.
/// Writes only the modified byte ranges (`WriteRange`).
pub async fn apply_sftp_in_place_delta_upload<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    local_file: &File,
    remote_path: &str,
    plan: &DeltaPlan,
) -> Result<(), String> {
    use std::io::Seek;
    const SSH_FXF_WRITE: u32 = 0x00000002;
    const SSH_FXF_CREAT: u32 = 0x00000008;

    let mut req_id = 100u32;
    let handle = crate::sftp_pipeline::sftp_open_remote_file_async(
        stream,
        req_id,
        remote_path,
        SSH_FXF_WRITE | SSH_FXF_CREAT,
    )
    .await?;

    let mut read_buf = vec![0u8; 64 * 1024];

    for op in &plan.ops {
        if let DeltaOp::WriteRange { local_offset, remote_offset, length } = op {
            let mut remaining = *length as u64;
            let mut current_local = *local_offset;
            let mut current_remote = *remote_offset;

            #[cfg(target_os = "windows")]
            use std::os::windows::fs::FileExt;
            #[cfg(not(target_os = "windows"))]
            use std::os::unix::fs::FileExt;

            while remaining > 0 {
                let to_read = (read_buf.len() as u64).min(remaining) as usize;
                let chunk_buf = &mut read_buf[..to_read];

                #[cfg(target_os = "windows")]
                local_file
                    .seek_read(chunk_buf, current_local)
                    .map_err(|e| format!("Local file read error: {e}"))?;

                #[cfg(not(target_os = "windows"))]
                local_file
                    .read_at(chunk_buf, current_local)
                    .map_err(|e| format!("Local file read error: {e}"))?;

                req_id = req_id.wrapping_add(1);
                crate::sftp_pipeline::sftp_write_remote_chunk_async(
                    stream,
                    req_id,
                    &handle,
                    current_remote,
                    chunk_buf,
                )
                .await?;

                current_local += to_read as u64;
                current_remote += to_read as u64;
                remaining -= to_read as u64;
            }
        }
    }

    req_id = req_id.wrapping_add(1);
    crate::sftp_pipeline::sftp_close_remote_handle_async(stream, req_id, &handle).await?;
    Ok(())
}

pub fn init_chunk_manifest_schema(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS file_chunk_manifests (
            path TEXT PRIMARY KEY,
            size INTEGER NOT NULL,
            mtime INTEGER NOT NULL,
            chunk_count INTEGER NOT NULL,
            manifest_blob BLOB NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_chunk_manifests_mtime ON file_chunk_manifests(path, size, mtime);",
    )
}

pub fn save_file_manifest(conn: &rusqlite::Connection, manifest: &FileChunkManifest) -> rusqlite::Result<()> {
    init_chunk_manifest_schema(conn)?;
    let blob = serde_json::to_vec(manifest).map_err(|e| {
        rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            e.to_string(),
        )))
    })?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    conn.execute(
        "INSERT OR REPLACE INTO file_chunk_manifests (path, size, mtime, chunk_count, manifest_blob, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![
            &manifest.path,
            manifest.size as i64,
            manifest.mtime,
            manifest.chunks.len() as i64,
            blob,
            now,
        ],
    )?;
    Ok(())
}

pub fn load_file_manifest(
    conn: &rusqlite::Connection,
    path: &str,
    size: u64,
    mtime: i64,
) -> rusqlite::Result<Option<FileChunkManifest>> {
    init_chunk_manifest_schema(conn)?;
    let mut stmt = conn.prepare_cached(
        "SELECT manifest_blob FROM file_chunk_manifests WHERE path = ?1 AND size = ?2 AND mtime = ?3",
    )?;
    let mut rows = stmt.query(rusqlite::params![path, size as i64, mtime])?;
    if let Some(row) = rows.next()? {
        let blob: Vec<u8> = row.get(0)?;
        let manifest = serde_json::from_slice(&blob).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Blob, Box::new(e))
        })?;
        Ok(Some(manifest))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fastcdc_4kb_mutation_16mb_resync_under_256kb() {
        const TOTAL_SIZE: usize = 16 * 1024 * 1024; // 16 MiB
        let mut data1 = vec![0u8; TOTAL_SIZE];

        // Fill with deterministic pseudo-random bytes via SplitMix64
        let mut state = 0xabcdef1234567890u64;
        for chunk in data1.chunks_mut(8) {
            state = state.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            let val = (z ^ (z >> 31)).to_le_bytes();
            let n = chunk.len().min(8);
            chunk[..n].copy_from_slice(&val[..n]);
        }

        let manifest1 = compute_local_manifest(&data1, "file.bin", 1000);
        assert!(!manifest1.chunks.is_empty(), "Manifest 1 must have chunks");

        // Clone and mutate a 4 KiB span in the middle (at 8 MiB)
        let mut data2 = data1.clone();
        let mutate_start = 8 * 1024 * 1024;
        let mutate_len = 4 * 1024;
        for b in &mut data2[mutate_start..mutate_start + mutate_len] {
            *b ^= 0xFF;
        }

        let manifest2 = compute_local_manifest(&data2, "file.bin", 2000);
        let plan = build_delta_plan(&manifest2, &manifest1);

        assert_eq!(plan.total_bytes, TOTAL_SIZE as u64);
        assert_eq!(
            plan.reuploaded_bytes + plan.reused_bytes,
            TOTAL_SIZE as u64,
            "Total bytes must equal reuploaded + reused"
        );

        // FastCDC content-defined boundaries guarantee boundary re-synchronization.
        // Total re-uploaded bytes must be strictly under 256 KiB!
        assert!(
            plan.reuploaded_bytes < 256 * 1024,
            "Re-uploaded bytes ({} bytes) must be < 256 KiB",
            plan.reuploaded_bytes
        );

        // Vast majority (> 15.7 MiB) must be reused
        assert!(
            plan.reused_bytes > 15 * 1024 * 1024,
            "Reused bytes ({} bytes) must be > 15 MiB",
            plan.reused_bytes
        );
    }

    #[test]
    fn test_chunk_manifest_sqlite_caching() {
        let conn = rusqlite::Connection::open_in_memory().expect("open sqlite");
        init_chunk_manifest_schema(&conn).expect("init schema");

        let data = b"Sample FastCDC chunked content for database persistence test.";
        let manifest = compute_local_manifest(data, "/remote/path/sample.txt", 123456);

        save_file_manifest(&conn, &manifest).expect("save manifest");

        let loaded = load_file_manifest(&conn, "/remote/path/sample.txt", manifest.size, 123456)
            .expect("load manifest")
            .expect("manifest found");

        assert_eq!(loaded.path, manifest.path);
        assert_eq!(loaded.size, manifest.size);
        assert_eq!(loaded.chunks.len(), manifest.chunks.len());
    }
}
