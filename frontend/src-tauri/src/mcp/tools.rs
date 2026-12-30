use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    app_db,
    mcp::{
        remote_jail::{self, JailError, RemoteJail},
        resources, security, McpServerContext,
    },
    models::{
        ArchiveCreateRequest, ArchiveExtractRequest, ArchiveOpenRequest, DownloadBatchRequest,
        ProfileRecord, RemoteRelayRequest, RemoteUrlUploadRequest, TransferCommandRequest,
        TransferListItem, UploadRequest,
    },
    russh_client::{
        russh_pool_open_sftp, russh_pool_return_sftp, russh_remote_list_fast,
        russh_remote_mkdir, russh_remote_realpath, russh_remote_rename_direct,
        russh_remote_stat, russh_remove_recursive, russh_walk_tree_multiplexed_bfs,
        russh_remote_exec,
    },
    sftp_pipeline::{
        sftp_close_remote_handle_async, sftp_open_remote_file_async, sftp_read_remote_chunk_async,
    },
    ssh::ensure_session_pool,
    sync_plan,
    transfer,
};

fn entry_is_dir(entry_type: &str) -> bool {
    entry_type == "d" || entry_type == "dir" || entry_type == "directory"
}

fn entry_is_symlink(entry_type: &str) -> bool {
    entry_type == "l" || entry_type == "link" || entry_type == "symlink"
}

/// Of a list nobody asked for (what was left out, what went wrong) an answer names this many.
const NAMED: usize = 50;

/// Folders a walk could not list: the counts and matches do not include what is in them.
fn unreadable_json(folders: Vec<(String, String)>) -> Vec<Value> {
    let more = folders.len().saturating_sub(NAMED);
    let named = folders.into_iter().take(NAMED).map(|(path, error)| json!({ "path": path, "error": error }));
    named.chain((more > 0).then(|| json!({ "more": more }))).collect()
}

fn first_names(mut names: Vec<String>) -> Vec<String> {
    let more = names.len().saturating_sub(NAMED);
    names.truncate(NAMED);
    names.extend((more > 0).then(|| format!("and {more} more")));
    names
}

/// The server without the app has no page to tell.
struct NoPage;

impl crate::transfer_observer::TransferObserver for NoPage {
    fn on_state_changed(&self, _: &crate::models::TransferListItem) {}
    fn on_progress(&self, _: &crate::models::TransferListItem) {}
    fn on_completed(&self, _: &crate::models::TransferListItem) {}
    fn on_error(&self, _: &crate::models::TransferListItem) {}
}

/// Inside the app, transfers an MCP tool starts report exactly like the app's own.
fn transfer_observer(ctx: &McpServerContext) -> Arc<dyn crate::transfer_observer::TransferObserver> {
    ctx.gui.as_ref().map_or_else(|| Arc::new(NoPage) as _, |gui| Arc::clone(&gui.observer))
}

const B64_CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_CHARS[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_CHARS[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_CHARS[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_CHARS[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err("Invalid base64 length".to_string());
    }
    // "=" stands at the very end only, at most twice, and what it cuts off must be empty: else other bytes were meant.
    let text = clean.iter().rposition(|b| *b != b'=').map_or(0, |at| at + 1);
    let cut = clean.len() - text;
    let unused = |mask: usize| clean[..text].last().and_then(|last| B64_CHARS.iter().position(|c| c == last)).is_some_and(|value| value & mask != 0);
    if cut > 2 || clean[..text].contains(&b'=') || (cut == 1 && unused(0b11)) || (cut == 2 && unused(0b1111)) {
        return Err("Invalid base64 padding".to_string());
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.chunks(4) {
        let mut vals = [0u32; 4];
        for i in 0..4 {
            let b = chunk[i];
            if b == b'=' {
                vals[i] = 0;
            } else if let Some(idx) = B64_CHARS.iter().position(|&c| c == b) {
                vals[i] = idx as u32;
            } else {
                return Err(format!("Invalid base64 character: {}", b as char));
            }
        }
        let triple = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push(((triple >> 16) & 0xFF) as u8);
        if chunk[2] != b'=' {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if chunk[3] != b'=' {
            out.push((triple & 0xFF) as u8);
        }
    }
    Ok(out)
}

pub fn list_bookmarks(db_path: &Path, profile_id: Option<&str>) -> Result<Vec<Value>, String> {
    let conn = app_db::open_conn(db_path)?;
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare("SELECT profile_id, name, remote_path FROM bookmarks WHERE ?1 IS NULL OR profile_id = ?1") {
        let rows = stmt.query_map([profile_id], |r| {
            Ok(json!({
                "profile_id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "remote_path": r.get::<_, String>(2)?,
            }))
        });
        if let Ok(rows) = rows {
            out.extend(rows.flatten());
        }
    }

    if out.is_empty() {
        if let Ok(Some(json_str)) = app_db::get_setting_json(db_path, "bookmarks") {
            if let Ok(val) = serde_json::from_str::<Value>(&json_str) {
                if let Some(arr) = val.as_array() {
                    return Ok(arr.clone());
                }
            }
        }
    }

    Ok(out)
}

#[derive(Clone)]
pub struct CachedSnapshot {
    pub timestamp: Instant,
    /// What the assistant was allowed when the list was made (`rights`).
    pub rights: String,
    pub entries: Vec<Value>,
}

/// How long a cursor is good for.
const SNAPSHOT_LIFE: Duration = Duration::from_secs(600);

pub struct McpDirSnapshotCache {
    cache: Arc<Mutex<HashMap<String, CachedSnapshot>>>,
}

impl Default for McpDirSnapshotCache {
    fn default() -> Self {
        Self::new()
    }
}

impl McpDirSnapshotCache {
    pub fn new() -> Self {
        Self {
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn insert(&self, token: String, rights: String, entries: Vec<Value>) {
        if let Ok(mut lock) = self.cache.lock() {
            let now = Instant::now();
            lock.retain(|_, v| now.duration_since(v.timestamp) < SNAPSHOT_LIFE);
            lock.insert(
                token,
                CachedSnapshot {
                    timestamp: now,
                    rights,
                    entries,
                },
            );
        }
    }

    pub fn get_page(
        &self,
        token: &str,
        rights: &str,
        offset: usize,
        limit: usize,
    ) -> Option<(Vec<Value>, Option<String>, usize)> {
        if let Ok(lock) = self.cache.lock() {
            if let Some(snapshot) = lock.get(token).filter(|kept| kept.rights == rights && kept.timestamp.elapsed() < SNAPSHOT_LIFE) {
                let total = snapshot.entries.len();
                if offset >= total {
                    return Some((Vec::new(), None, total));
                }
                let end = (offset + limit).min(total);
                let page = snapshot.entries[offset..end].to_vec();
                let next_cursor = if end < total {
                    Some(format!("{token}:{end}"))
                } else {
                    None
                };
                return Some((page, next_cursor, total));
            }
        }
        None
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActiveLease {
    pub lease_id: String,
    pub profile_id: String,
    pub path: String,
    pub holder: String,
    pub acquired_at: u64,
    pub expires_at: u64,
}

pub struct McpLeaseManager {
    leases: Arc<Mutex<HashMap<String, ActiveLease>>>,
}

impl Default for McpLeaseManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpLeaseManager {
    pub fn new() -> Self {
        Self {
            leases: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn acquire(
        &self,
        profile_id: &str,
        path: &str,
        holder: &str,
        ttl_secs: u64,
    ) -> Result<ActiveLease, String> {
        let mut map = self.leases.lock().map_err(|e| e.to_string())?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        // Prune expired leases
        map.retain(|_, lease| lease.expires_at > now);

        let key = format!("{}:{}", profile_id, path);
        if let Some(existing) = map.get(&key) {
            if existing.holder != holder {
                return Err(format!(
                    "Path '{}' is currently leased by '{}' until timestamp {}",
                    path, existing.holder, existing.expires_at
                ));
            }
        }

        let lease_id = Uuid::new_v4().to_string();
        let expires_at = now + ttl_secs.clamp(10, 86400);
        let lease = ActiveLease {
            lease_id,
            profile_id: profile_id.to_string(),
            path: path.to_string(),
            holder: holder.to_string(),
            acquired_at: now,
            expires_at,
        };
        map.insert(key, lease.clone());
        Ok(lease)
    }

    pub fn release(
        &self,
        lease_id: Option<&str>,
        profile_id: Option<&str>,
        path: Option<&str>,
        holder: Option<&str>,
    ) -> Result<bool, String> {
        let mut map = self.leases.lock().map_err(|e| e.to_string())?;
        let initial_len = map.len();
        if let Some(lid) = lease_id {
            map.retain(|_, v| v.lease_id != lid);
        } else if let (Some(pid), Some(p)) = (profile_id, path) {
            let key = format!("{}:{}", pid, p);
            if let Some(existing) = map.get(&key) {
                if let Some(h) = holder {
                    if existing.holder != h {
                        return Err(format!("Cannot release lease held by '{}'", existing.holder));
                    }
                }
                map.remove(&key);
            }
        }
        Ok(map.len() < initial_len)
    }

    pub fn check_lease(&self, profile_id: &str, path: &str, holder: Option<&str>) -> Result<(), String> {
        let map = self.leases.lock().map_err(|e| e.to_string())?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let key = format!("{}:{}", profile_id, path);
        if let Some(lease) = map.get(&key) {
            if lease.expires_at > now {
                match holder {
                    Some(h) if h == lease.holder => Ok(()),
                    _ => Err(format!(
                        "Operation blocked: path '{}' is locked under active advisory lease held by '{}' (expires in {}s)",
                        path,
                        lease.holder,
                        lease.expires_at.saturating_sub(now)
                    )),
                }
            } else {
                Ok(())
            }
        } else {
            Ok(())
        }
    }
}

pub fn notify_gui_directory_mutated(ctx: &McpServerContext, profile_id: &str, path: &str) {
    if let Some(gui) = &ctx.gui {
        let payload = json!({
            "profileId": profile_id,
            "path": path,
            "timestamp": chrono::Utc::now().timestamp_millis()
        });
        (gui.emit)("remote:directory-changed", payload.clone());
        (gui.emit)("mcp:filesystem-mutated", payload);
    }
}

/// The server-side jail check for a tool that hands `path` to the queue (`create`: a destination that may not
/// exist yet). The engine checks again when it starts (`transfer::mcp_guard`).
async fn check_on_server(
    ctx: &McpServerContext,
    profile_id: &str,
    policy: &security::ProfileMcpPolicy,
    path: &str,
    create: bool,
) -> Result<(), String> {
    if policy.allowed_remote_root.is_none() {
        return Ok(());
    }
    let pool = ensure_session_pool(&ctx.state, profile_id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    let checked = remote_jail::check_path(&mut stream, policy, path, create).await;
    russh_pool_return_sftp(&pool, stream);
    checked.map(drop)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolDefinition {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str], annotations: Option<Value>) -> McpToolDefinition {
    let mut input_schema = json!({ "type": "object", "properties": properties });
    if !required.is_empty() {
        input_schema["required"] = json!(required);
    }
    McpToolDefinition { name: name.into(), description: description.into(), input_schema, annotations }
}

/// Every assistant session pays for all of this text. It says what a call deletes, replaces, needs and limits, and
/// nothing a name or the schema already says; what several tools share is said once.
pub fn list_all_tools() -> Vec<McpToolDefinition> {
    // The names MCP defines: clients run calls marked read-only without asking, and side by side.
    let reads = || Some(json!({ "readOnlyHint": true }));
    let deletes = || Some(json!({ "destructiveHint": true }));
    let text = || json!({ "type": "string" });
    let texts = || json!({ "type": "array", "items": { "type": "string" } });
    // The usual value goes without saying: false, the first one of a list.
    let number = || json!({ "type": "integer" });
    let flag = || json!({ "type": "boolean" });
    let one_of = |values: &[&str]| json!({ "type": "string", "enum": values });
    let wait = || json!({ "type": "integer", "default": 5000 });
    let listing = |place: Value| {
        let mut properties = json!({
            "path": text(),
            "cursor": text(),
            "max_results": number(),
            "include_hidden": flag(),
            "entry_type_filter": one_of(&["all", "file", "dir"]),
            "glob_filter": { "type": "string", "description": "e.g. *.log" },
            "sort_by": one_of(&["name", "size", "mtime"]),
            "sort_order": one_of(&["asc", "desc"])
        });
        properties.as_object_mut().unwrap().extend(place.as_object().unwrap().clone());
        properties
    };
    let overwrite = || json!({ "type": "boolean", "description": "Replace existing files. Without it they are named and nothing is written." });
    let bin = if cfg!(target_os = "linux") { "Trash" } else { "Recycle Bin" };
    let bin_switch = "the user's setting \"Allow moving local files to the Recycle Bin\"";
    let minutes = security::CONFIRMATION_TOKEN_TTL_SECS / 60;

    vec![
        // ── Connections ──────────────────────────────────────────────────────
        tool(
            "firesend_list_profiles",
            "List the saved server connections. A connection's id or name is the profile_id of the other tools.",
            json!({ "folder_id": text(), "tag": text(), "cursor": text(), "max_results": number() }),
            &[],
            reads(),
        ),
        tool(
            "firesend_add_connection",
            "Save a new server. Never ask for its password: the user signs in once themselves, as next_step says.",
            json!({
                "name": text(),
                "host": text(),
                "username": text(),
                "port": { "type": "integer", "default": 22 }
            }),
            &["name", "host", "username"],
            None,
        ),
        tool("firesend_test_connection", "Sign in to a server and measure the delay.", json!({ "profile_id": text() }), &["profile_id"], reads()),
        tool(
            "firesend_import_ssh_config",
            "List the hosts in an OpenSSH config file on this PC (not in ~/.ssh: there the user runs `firesend import-ssh-config`). Saves nothing.",
            json!({ "path": text(), "cursor": text(), "max_results": number() }),
            &["path"],
            reads(),
        ),
        tool(
            "firesend_list_bookmarks",
            "List the saved server folders.",
            json!({ "profile_id": text(), "cursor": text(), "max_results": number() }),
            &[],
            reads(),
        ),
        // ── Browse and search ────────────────────────────────────────────────
        tool(
            "firesend_list_remote_dir",
            "List a server folder (default: the connection's start folder), at most 500 entries per page. next_cursor in an answer means there is more: pass it as cursor. The same holds for every tool with a cursor.",
            listing(json!({ "profile_id": text() })),
            &["profile_id"],
            reads(),
        ),
        tool("firesend_list_local_dir", "List a folder on this PC.", listing(json!({})), &["path"], reads()),
        tool(
            "firesend_walk_remote_tree",
            "List everything below a server folder, at most 1000 entries per page.",
            json!({ "profile_id": text(), "root_path": text(), "cursor": text(), "max_results": number() }),
            &["profile_id"],
            reads(),
        ),
        tool(
            "firesend_search_files",
            "Find files and folders below root_path by name: a part of it, or a pattern with *. Case is ignored.",
            json!({
                "location": { "type": "string", "enum": ["remote", "local"] },
                "profile_id": { "type": "string", "description": "Needed for remote" },
                "root_path": text(),
                "pattern": text(),
                "max_results": number()
            }),
            &["location", "pattern"],
            reads(),
        ),
        tool(
            "firesend_stat_path",
            "Size, time, permissions and kind of a server path, or of a path on this PC when profile_id is left out.",
            json!({ "path": text(), "profile_id": text() }),
            &["path"],
            reads(),
        ),
        // ── Read and change files on the server ──────────────────────────────
        tool(
            "firesend_read_remote_file",
            "Read a server file: 32 KiB unless length_bytes is given, at most 248 KiB per call. reached_end_of_file false means there is more: go on at offset_bytes. tail_bytes reads the last length_bytes. Lines count from 1 within the part read. A file that is not text gives content only with mode base64.",
            json!({
                "profile_id": text(),
                "path": text(),
                "mode": one_of(&["utf8", "base64", "tail_bytes", "line_range"]),
                "offset_bytes": number(),
                "length_bytes": number(),
                "start_line": number(),
                "end_line": number(),
                "grep_pattern": { "type": "string", "description": "Only lines with this text" }
            }),
            &["profile_id", "path"],
            reads(),
        ),
        tool(
            "firesend_write_remote_file",
            "Write a server file. Replaces an existing one completely; if the write fails, the old one stays.",
            json!({ "profile_id": text(), "path": text(), "content": text(), "is_base64": flag() }),
            &["profile_id", "path", "content"],
            None,
        ),
        tool(
            "firesend_patch_remote_file",
            "Replace text in a server file (UTF-8, up to 4 MiB): each patch replaces the first exact match of search. If one is not found, nothing is changed.",
            json!({
                "profile_id": text(),
                "path": text(),
                "patches": {
                    "type": "array",
                    "items": { "type": "object", "properties": { "search": text(), "replace": text() }, "required": ["search", "replace"] }
                }
            }),
            &["profile_id", "path", "patches"],
            None,
        ),
        // ── Transfers ────────────────────────────────────────────────────────
        tool(
            "firesend_upload",
            "Upload a file or folder into the server folder remote_path; it keeps its name. A file of that name is replaced unless the connection is set to skip or rename. After wait_timeout_ms the answer is \"running\" and the transfer goes on.",
            json!({ "profile_id": text(), "local_path": text(), "remote_path": text(), "wait_timeout_ms": wait() }),
            &["profile_id", "local_path", "remote_path"],
            None,
        ),
        tool(
            "firesend_download",
            "Download a server file into the folder local_destination on this PC; otherwise like firesend_upload.",
            json!({ "profile_id": text(), "remote_path": text(), "local_destination": text(), "wait_timeout_ms": wait() }),
            &["profile_id", "remote_path", "local_destination"],
            None,
        ),
        tool(
            "firesend_relay_server_to_server",
            "Copy a file or folder from one server into the folder target_path of another. Answers at once with a transfer_id.",
            json!({ "source_profile_id": text(), "source_path": text(), "target_profile_id": text(), "target_path": text() }),
            &["source_profile_id", "source_path", "target_profile_id", "target_path"],
            None,
        ),
        tool(
            "firesend_remote_url_upload",
            "Fetch an http(s) address into a server folder. Answers at once with a transfer_id.",
            json!({ "profile_id": text(), "url": text(), "remote_destination_path": text() }),
            &["profile_id", "url", "remote_destination_path"],
            None,
        ),
        tool("firesend_get_transfer_status", "Progress, speed and error of a transfer.", json!({ "transfer_id": text() }), &["transfer_id"], reads()),
        tool(
            "firesend_manage_queue",
            "Pause, resume, cancel or retry a transfer.",
            json!({ "action": { "type": "string", "enum": ["pause", "resume", "cancel", "retry"] }, "transfer_id": text() }),
            &["action", "transfer_id"],
            None,
        ),
        // ── Folders, names, permissions, deletes ─────────────────────────────
        tool(
            "firesend_mkdir_batch",
            "Create server folders, in the given order: a parent must exist or come first.",
            json!({ "profile_id": text(), "directories": texts() }),
            &["profile_id", "directories"],
            None,
        ),
        tool(
            "firesend_rename_batch",
            "Rename or move paths on the server, or on this PC when profile_id is left out, in the given order; stops at the first error. On the server a file already at 'to' is replaced (a folder never is).",
            json!({
                "profile_id": text(),
                "items": {
                    "type": "array",
                    "items": { "type": "object", "properties": { "from": text(), "to": text() }, "required": ["from", "to"] }
                }
            }),
            &["items"],
            None,
        ),
        tool(
            "firesend_chmod",
            "Set the permissions of a server path; recursive also changes everything below a folder, except links.",
            json!({
                "profile_id": text(),
                "path": text(),
                "mode_octal": { "type": "string", "description": "e.g. 0755" },
                "recursive": flag()
            }),
            &["profile_id", "path", "mode_octal"],
            None,
        ),
        tool(
            "firesend_delete_preview",
            &format!("Step 1 of a delete on the server: counts what would go and gives a confirmation_token for exactly these paths, valid for {minutes} minutes. Deletes nothing."),
            json!({ "profile_id": text(), "paths": texts() }),
            &["profile_id", "paths"],
            reads(),
        ),
        tool(
            "firesend_delete_remote",
            "Step 2: delete the paths on the server for good, folders with everything in them. Needs the token of firesend_delete_preview and a connection that allows deletes.",
            json!({ "profile_id": text(), "paths": texts(), "confirmation_token": text() }),
            &["profile_id", "paths", "confirmation_token"],
            deletes(),
        ),
        tool(
            "firesend_delete_local_preview",
            &format!("Step 1 of moving paths on this PC to the {bin}: like firesend_delete_preview. Needs {bin_switch}."),
            json!({ "paths": texts() }),
            &["paths"],
            reads(),
        ),
        tool(
            "firesend_delete_local_recycle",
            &format!("Step 2: move the paths on this PC to the {bin}. Needs the token of firesend_delete_local_preview."),
            json!({ "paths": texts(), "confirmation_token": text() }),
            &["paths", "confirmation_token"],
            deletes(),
        ),
        // ── Sync and archives ────────────────────────────────────────────────
        tool(
            "firesend_sync_preview",
            "Compare a folder on this PC with one on the server; changes nothing. push (default): to the server, pull: to this PC. Gives counts, and the plan_id and confirmation_token for firesend_sync_apply.",
            json!({
                "profile_id": text(),
                "local_path": text(),
                "remote_path": text(),
                "mode": one_of(&["push", "pull", "twoway"]),
                "delete": { "type": "boolean", "description": "Also plan deletes of files the source side does not have (not in twoway)" }
            }),
            &["profile_id", "local_path", "remote_path"],
            reads(),
        ),
        tool(
            "firesend_sync_apply",
            "Queue all uploads and downloads of a previewed plan; older files are replaced, conflicts left alone.",
            json!({
                "plan_id": text(),
                "confirmation_token": text(),
                "include_deletes": {
                    "type": "boolean",
                    "description": format!("Also run the plan's deletes: on the server for good (the connection must allow deletes), on this PC to the {bin} (needs {bin_switch}). If a check fails, nothing is queued or deleted.")
                }
            }),
            &["plan_id", "confirmation_token"],
            None,
        ),
        tool(
            "firesend_archive_inspect",
            "List an archive on this PC (zip, tar, tar.gz, 7z) without unpacking it, at most 500 entries per page.",
            json!({ "path": text(), "max_results": number(), "cursor": text() }),
            &["path"],
            reads(),
        ),
        tool(
            "firesend_archive_extract",
            "Unpack an archive on this PC.",
            json!({ "archive_path": text(), "destination_dir": text(), "overwrite": overwrite() }),
            &["archive_path", "destination_dir"],
            None,
        ),
        tool(
            "firesend_archive_create",
            "Pack files and folders on this PC. The file name decides the kind: zip, 7z, tar, tar.gz, tar.bz2, tar.xz, tar.zst.",
            json!({ "archive_path": text(), "source_paths": texts(), "overwrite": overwrite() }),
            &["archive_path", "source_paths"],
            None,
        ),
        // ── Commands, scratch folders, leases ────────────────────────────────
        tool(
            "firesend_exec_preview",
            "Say whether firesend_exec_command would be allowed on a connection. Runs nothing.",
            json!({ "profile_id": text(), "command": text(), "cwd": text() }),
            &["profile_id", "command"],
            reads(),
        ),
        tool(
            "firesend_exec_command",
            "Run a shell command on the server: at most 15 seconds, last 32 KiB of output. The connection must allow commands and changes.",
            json!({ "profile_id": text(), "command": text(), "cwd": text() }),
            &["profile_id", "command"],
            deletes(),
        ),
        tool(
            "firesend_create_sandbox",
            "Create a new, empty scratch folder in the connection's start folder. Nothing removes it.",
            json!({ "profile_id": text(), "name": text() }),
            &["profile_id"],
            None,
        ),
        tool(
            "firesend_acquire_lease",
            "Reserve a server path among the assistants of this FireSend: firesend_write_remote_file and firesend_patch_remote_file then refuse it to calls without the same holder argument.",
            json!({ "profile_id": text(), "path": text(), "holder": text(), "ttl_seconds": { "type": "integer", "default": 300 } }),
            &["profile_id", "path", "holder"],
            None,
        ),
        tool(
            "firesend_release_lease",
            "End a lease, by lease_id or by profile_id, path and holder.",
            json!({ "lease_id": text(), "profile_id": text(), "path": text(), "holder": text() }),
            &[],
            None,
        ),
    ]
}

/// Leaves out what says nothing: nulls, a false mark, an empty list of exceptions. A list that was asked for stays.
fn tidy(value: &mut Value) {
    const ONLY_WHEN_THERE: &[&str] =
        &["is_symlink", "limit_reached", "unreadable_folders", "skipped_links", "skipped", "failed", "existed", "skipped_deletes", "results", "top_extensions", "tags"];
    match value {
        Value::Object(map) => map.retain(|key, v| {
            tidy(v);
            let empty = *v == Value::Bool(false) || v.as_array().is_some_and(Vec::is_empty);
            !(v.is_null() || (empty && ONLY_WHEN_THERE.contains(&key.as_str())))
        }),
        Value::Array(list) => list.iter_mut().for_each(tidy),
        _ => {}
    }
}

/// Whether a tool changes nothing, so calls of it may run side by side.
pub fn only_reads(name: &str) -> bool {
    static NAMES: std::sync::LazyLock<std::collections::HashSet<String>> = std::sync::LazyLock::new(|| {
        list_all_tools().into_iter().filter(|t| t.annotations.as_ref().is_some_and(|a| a["readOnlyHint"] == true)).map(|t| t.name).collect()
    });
    NAMES.contains(name)
}

pub async fn dispatch_tool_call(
    ctx: &Arc<McpServerContext>,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    ctx.total_tool_calls.fetch_add(1, Ordering::SeqCst);
    if !only_reads(name) && security::get_global_policy(&ctx.state.db_path)?.read_only {
        return Err(security::READ_ONLY.into());
    }

    let mut answer = match name {
        "firesend_list_profiles" => handle_list_profiles(ctx, args).await,
        "firesend_add_connection" => handle_add_connection(ctx, args),
        "firesend_test_connection" => handle_test_connection(ctx, args).await,
        "firesend_import_ssh_config" => handle_import_ssh_config(ctx, args).await,
        "firesend_list_bookmarks" => handle_list_bookmarks(ctx, args).await,
        "firesend_list_remote_dir" => handle_list_remote_dir(ctx, args).await,
        "firesend_list_local_dir" => handle_list_local_dir(ctx, args).await,
        "firesend_walk_remote_tree" => handle_walk_remote_tree(ctx, args).await,
        "firesend_search_files" => handle_search_files(ctx, args).await,
        "firesend_stat_path" => handle_stat_path(ctx, args).await,
        "firesend_read_remote_file" => handle_read_remote_file(ctx, args).await,
        "firesend_write_remote_file" => handle_write_remote_file(ctx, args).await,
        "firesend_patch_remote_file" => handle_patch_remote_file(ctx, args).await,
        "firesend_upload" => handle_upload(ctx, args).await,
        "firesend_download" => handle_download(ctx, args).await,
        "firesend_relay_server_to_server" => handle_relay(ctx, args).await,
        "firesend_remote_url_upload" => handle_remote_url_upload(ctx, args).await,
        "firesend_get_transfer_status" => handle_get_transfer_status(ctx, args).await,
        "firesend_manage_queue" => handle_manage_queue(ctx, args).await,
        "firesend_mkdir_batch" => handle_mkdir_batch(ctx, args).await,
        "firesend_rename_batch" => handle_rename_batch(ctx, args).await,
        "firesend_chmod" => handle_chmod(ctx, args).await,
        "firesend_delete_preview" => handle_delete_preview(ctx, args).await,
        "firesend_delete_remote" => handle_delete_remote(ctx, args).await,
        "firesend_delete_local_preview" => handle_delete_local_preview(ctx, args).await,
        "firesend_delete_local_recycle" => handle_delete_local_recycle(ctx, args).await,
        "firesend_sync_preview" => handle_sync_preview(ctx, args).await,
        "firesend_sync_apply" => handle_sync_apply(ctx, args).await,
        "firesend_archive_inspect" => handle_archive_inspect(ctx, args).await,
        "firesend_archive_extract" => handle_archive_extract(ctx, args).await,
        "firesend_archive_create" => handle_archive_create(ctx, args).await,
        "firesend_exec_preview" => handle_exec_preview(ctx, args).await,
        "firesend_exec_command" => handle_exec_command(ctx, args).await,
        "firesend_create_sandbox" => handle_create_sandbox(ctx, args).await,
        "firesend_acquire_lease" => handle_acquire_lease(ctx, args).await,
        "firesend_release_lease" => handle_release_lease(ctx, args).await,
        _ => Err(format!("Unknown MCP tool: '{name}'")),
    };
    if let Ok(answer) = &mut answer {
        tidy(answer);
    }
    answer
}

/// The size of a page: what was asked for, from 1 to `max`.
fn page_size(args: &Value, default: u64, max: u64) -> usize {
    args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(default).clamp(1, max) as usize
}

// ── Handlers ──────────────────────────────────────────────────────────────────

async fn handle_list_profiles(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let limit = page_size(args, 100, 500);
    if let Some(page) = cached_page(ctx, args, "profiles", limit)? {
        return Ok(page);
    }
    let folder_id = args.get("folder_id").and_then(|v| v.as_str());
    let tag = args.get("tag").and_then(|v| v.as_str());

    let all_profiles = app_db::list_profiles(&ctx.state.db_path)?;
    let read_only = security::only_reads(&ctx.state.db_path);
    let mut filtered = Vec::new();

    for p in all_profiles {
        if let Some(fid) = folder_id {
            if p.folder_id.as_deref() != Some(fid) {
                continue;
            }
        }
        if let Some(t) = tag {
            if let Some(tags) = &p.tags {
                if !tags.iter().any(|pt| pt.eq_ignore_ascii_case(t)) {
                    continue;
                }
            } else {
                continue;
            }
        }

        let policy = security::policy_under(&ctx.state.db_path, &p.id, read_only);
        filtered.push(json!({
            "id": p.id,
            "name": p.name,
            "host": p.host,
            "port": p.port,
            "username": p.username,
            "default_remote_path": p.default_remote_path,
            "allow_remote_exec": p.allow_remote_exec,
            "folder_id": p.folder_id,
            "tags": p.tags,
            "mcp_policy": policy,
        }));
    }

    let mut answer = first_page(ctx, args, "profiles", Value::Null, filtered, limit);
    answer["count"] = answer["total_count"].take();
    Ok(answer)
}

/// Saves the address only. Password, key and trust in the server's key come from the person, at a terminal or in the
/// app, and commands on the server stay off until they allow them there.
fn handle_add_connection(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).ok_or_else(|| format!("{key} argument is required"));
    let port = match args.get("port").filter(|port| !port.is_null()) {
        Some(port) => port.as_u64().and_then(|port| u16::try_from(port).ok()).filter(|port| *port != 0).ok_or("port must be a number from 1 to 65535")?,
        None => 22,
    };
    let input = crate::cli::new_server(&ctx.state.db_path, text("name")?, text("username")?, text("host")?, port, false, "sftp")?;
    // The limits belong to the saved connection, and its server is trusted already: a second one would be a way around them.
    // The same for a server the user removed: an SSH agent could sign in at once, without them.
    let server = |host: &str, port: i64| app_db::canonical_host_key_id(host, port as u16);
    let id = server(&input.host, input.port);
    if crate::ssh::was_trusted(&ctx.state.db_path, &id)? || app_db::list_profiles(&ctx.state.db_path)?.iter().any(|p| server(&p.host, p.port) == id) {
        return Err("This server is already saved, or was. Only the user can add it: `firesend add` in a terminal, or in the app.".into());
    }
    let saved = app_db::save_profile(&ctx.state.db_path, &input)?;
    let next_step = format!(
        "Ask the user to sign in once: in a terminal window with `firesend login {}`, or by opening \"{}\" in the FireSend app. Then use firesend_test_connection.",
        crate::cli::quoted(&saved.name), saved.name
    );
    Ok(json!({ "id": saved.id, "name": saved.name, "next_step": next_step }))
}

async fn handle_test_connection(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args
        .get("profile_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "profile_id argument is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, true, false)?;
    let pool = ensure_session_pool(&ctx.state, &prof.id)?;

    let t0 = Instant::now();
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    let realpath = russh_remote_realpath(&mut stream, ".").await?;
    let latency_ms = t0.elapsed().as_millis();
    russh_pool_return_sftp(&pool, stream);

    Ok(json!({ "status": "connected", "remote_home": realpath, "latency_ms": latency_ms }))
}

async fn handle_import_ssh_config(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let limit = page_size(args, 100, 500);
    if let Some(page) = cached_page(ctx, args, "candidates", limit)? {
        return Ok(page);
    }
    let path = args.get("path").and_then(|v| v.as_str()).ok_or(
        "path is required: a config file in a folder assistants may use. For their own ~/.ssh/config the user runs: firesend import-ssh-config",
    )?;
    // A local read like any other: inside the app-wide MCP folder, checked at its real location.
    let path = ctx.validate_local_path(None, path)?;
    ctx.local_guard(None)?.check(&path)?;

    let path_str = path.to_string_lossy().to_string();
    let existing_profiles = app_db::list_profiles(&ctx.state.db_path).unwrap_or_default();
    let scan_res = crate::ssh_config::scan_ssh_config(
        &crate::ssh_config::RealFileReader,
        Some(&path_str),
        dirs::home_dir(),
        &existing_profiles,
    )?;

    let candidates = scan_res.entries.iter().map(|entry| json!(entry)).collect();
    Ok(first_page(ctx, args, "candidates", json!({ "warnings": first_names(scan_res.global_warnings) }), candidates, limit))
}

async fn handle_list_bookmarks(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let limit = page_size(args, 100, 500);
    if let Some(page) = cached_page(ctx, args, "bookmarks", limit)? {
        return Ok(page);
    }
    let asked = args.get("profile_id").and_then(|v| v.as_str());
    let profile = asked.map(|id_or_name| security::resolve_profile(&ctx.state.db_path, id_or_name)).transpose()?;
    let bookmarks = list_bookmarks(&ctx.state.db_path, profile.as_ref().map(|p| p.id.as_str()))?;
    Ok(first_page(ctx, args, "bookmarks", Value::Null, bookmarks, limit))
}

/// What the assistant may do on the connection the question is about, and the limits for all of them.
fn rights(ctx: &McpServerContext, args: &Value) -> Result<String, String> {
    let db = &ctx.state.db_path;
    let of_connection = match args.get("profile_id").and_then(Value::as_str) {
        Some(id_or_name) => {
            let id = security::resolve_profile(db, id_or_name)?.id;
            let policy = security::get_profile_policy(db, &id);
            Some((id, policy))
        }
        None => None,
    };
    serde_json::to_string(&(of_connection, security::get_global_policy(db)?)).map_err(|e| e.to_string())
}

/// The page a cursor stands for; `None` without a cursor. A page is given only while the access is what it was when the
/// list was made; an expired one is an error: a fresh listing would hand out
/// the first page again as if it were the next.
fn cached_page(ctx: &McpServerContext, args: &Value, list: &str, limit: usize) -> Result<Option<Value>, String> {
    let Some(cursor) = args.get("cursor").and_then(|v| v.as_str()).filter(|c| !c.is_empty()) else { return Ok(None) };
    let rights = rights(ctx, args)?;
    let (entries, next_cursor, total) = cursor
        .split_once(':')
        .and_then(|(token, offset)| ctx.snapshot_cache.get_page(token, &rights, offset.parse().ok()?, limit))
        .ok_or("This cursor is not valid any more: it has expired (10 minutes), or the access was changed. List again without it.")?;
    Ok(Some(json!({ list: entries, "next_cursor": next_cursor, "total_count": total })))
}

/// The first page of a list, with what is said once about all of it. Only a list with more pages is kept.
fn first_page(ctx: &McpServerContext, args: &Value, list: &str, summary: Value, mut entries: Vec<Value>, limit: usize) -> Value {
    let total = entries.len();
    let mut next_cursor = None;
    if total > limit {
        if let Ok(rights) = rights(ctx, args) {
            let token = Uuid::new_v4().to_string();
            ctx.snapshot_cache.insert(token.clone(), rights, entries.clone());
            next_cursor = Some(format!("{token}:{limit}"));
        }
        entries.truncate(limit);
    }
    json!({ "summary": summary, list: entries, "next_cursor": next_cursor, "total_count": total })
}

/// One folder, on the server or here: filtered, counted, sorted, in pages. The path of an entry is the folder's and its name.
fn folder_answer(ctx: &McpServerContext, args: &Value, limit: usize, folder: &str, mut entries: Vec<Value>) -> Value {
    let text = |key: &str| args.get(key).and_then(|v| v.as_str()).unwrap_or_default();
    let include_hidden = args.get("include_hidden").and_then(|v| v.as_bool()).unwrap_or(false);
    let (kind, glob) = (text("entry_type_filter"), args.get("glob_filter").and_then(|v| v.as_str()));
    let (mut files, mut directories, mut total_bytes) = (0, 0, 0);
    let mut extensions: HashMap<String, usize> = HashMap::new();
    entries.retain(|e| {
        let name = e["name"].as_str().unwrap_or_default();
        let is_dir = e["is_dir"] == true;
        let shown = (include_hidden || !name.starts_with('.'))
            && !(kind == "file" && is_dir || kind == "dir" && !is_dir)
            && glob.is_none_or(|glob| wildcard_match(glob, name));
        if shown && is_dir {
            directories += 1;
        } else if shown {
            files += 1;
            total_bytes += e["size"].as_u64().unwrap_or(0);
            if let Some(dot) = name.rfind('.') {
                *extensions.entry(name[dot..].to_lowercase()).or_insert(0) += 1;
            }
        }
        shown
    });

    let sort_by = text("sort_by");
    entries.sort_by(|a, b| match sort_by {
        "size" => a["size"].as_u64().cmp(&b["size"].as_u64()),
        "mtime" => a["mtime"].as_i64().cmp(&b["mtime"].as_i64()),
        _ => a["name"].as_str().cmp(&b["name"].as_str()),
    });
    if text("sort_order") == "desc" {
        entries.reverse();
    }

    let mut extensions: Vec<_> = extensions.into_iter().collect();
    extensions.sort_by(|a, b| (b.1, &a.0).cmp(&(a.1, &b.0)));
    let top: Vec<String> = extensions.into_iter().take(3).map(|(ext, count)| format!("{ext} ({count})")).collect();
    let summary = json!({ "path": folder, "files": files, "directories": directories, "total_bytes": total_bytes, "top_extensions": top });
    first_page(ctx, args, "entries", summary, entries, limit)
}

pub async fn handle_list_remote_dir(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let limit = page_size(args, 100, 500);
    if let Some(page) = cached_page(ctx, args, "entries", limit)? {
        return Ok(page);
    }

    let id_or_name = args
        .get("profile_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "profile_id is required".to_string())?;
    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, true, false)?;

    let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let target_path = if raw_path == "." || raw_path.is_empty() {
        if !prof.default_remote_path.is_empty() {
            prof.default_remote_path.clone()
        } else {
            ".".to_string()
        }
    } else {
        raw_path.to_string()
    };

    let validated = ctx.security.validate_remote_path(&policy, &target_path)?;
    let pool = ensure_session_pool(&ctx.state, &prof.id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    remote_jail::check_path(&mut stream, &policy, &validated, false).await?;
    let raw_entries = russh_remote_list_fast(&mut stream, &validated, false).await?;
    russh_pool_return_sftp(&pool, stream);

    let entries = raw_entries
        .list
        .into_iter()
        .map(|e| {
            let is_dir = entry_is_dir(&e.entry_type);
            json!({
                "name": e.name,
                "is_dir": is_dir,
                "is_symlink": entry_is_symlink(&e.entry_type),
                "size": (!is_dir).then_some(e.size),
                "mtime": e.mtime,
                "permissions": e.permissions,
            })
        })
        .collect();
    Ok(folder_answer(ctx, args, limit, &validated, entries))
}

async fn handle_list_local_dir(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let limit = page_size(args, 100, 500);
    if let Some(page) = cached_page(ctx, args, "entries", limit)? {
        return Ok(page);
    }

    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "path argument is required".to_string())?;
    let validated = ctx.validate_local_path(None, raw_path)?;

    let _held = ctx.local_guard(None)?.hold_ancestors(&validated, true)?;
    let read_dir = std::fs::read_dir(&validated).map_err(|e| format!("Failed to read local dir: {e}"))?;
    let mut entries = Vec::new();
    for entry in read_dir.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        entries.push(json!({
            "name": entry.file_name().to_string_lossy(),
            "is_dir": meta.is_dir(),
            "is_symlink": meta.file_type().is_symlink(),
            "size": (!meta.is_dir()).then_some(meta.len()),
            "mtime": mtime
        }));
    }
    Ok(folder_answer(ctx, args, limit, &validated.to_string_lossy(), entries))
}

async fn handle_walk_remote_tree(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let limit = page_size(args, 200, 1000);
    if let Some(page) = cached_page(ctx, args, "entries", limit)? {
        return Ok(page);
    }

    let id_or_name = args
        .get("profile_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "profile_id is required".to_string())?;
    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, true, false)?;

    let root_path = args.get("root_path").and_then(|v| v.as_str()).unwrap_or(".");
    let validated = ctx.security.validate_remote_path(&policy, root_path)?;

    let pool = ensure_session_pool(&ctx.state, &prof.id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    let jail = remote_jail::check_path(&mut stream, &policy, &validated, false).await?;
    let tree = remote_jail::walk(&mut stream, jail.as_ref(), &validated).await?;
    russh_pool_return_sftp(&pool, stream);

    let mut entries_json = Vec::new();
    let mut total_bytes = 0u64;
    let mut file_count = 0;
    let mut dir_count = 0;

    for e in tree.entries {
        let is_dir = entry_is_dir(&e.entry_type);
        let is_symlink = entry_is_symlink(&e.entry_type);
        if is_dir {
            dir_count += 1;
        } else {
            file_count += 1;
            total_bytes += e.size;
        }
        entries_json.push(json!({
            "path": e.path,
            "is_dir": is_dir,
            "is_symlink": is_symlink,
            "size": (!is_dir).then_some(e.size),
            "mtime": e.mtime
        }));
    }

    let summary = json!({
        "files": file_count,
        "directories": dir_count,
        "total_bytes": total_bytes,
        "unreadable_folders": unreadable_json(tree.unreadable)
    });
    Ok(first_page(ctx, args, "entries", summary, entries_json, limit))
}

async fn handle_search_files(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let location = args
        .get("location")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "location ('remote' or 'local') is required".to_string())?;
    let pattern = args
        .get("pattern")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "pattern is required".to_string())?;
    let max_results = page_size(args, 50, 1000);

    let mut matches = Vec::new();
    let mut unreadable = Vec::new();

    if location == "local" {
        let root = args.get("root_path").and_then(|v| v.as_str()).unwrap_or(".");
        let validated = ctx.validate_local_path(None, root)?;

        let _held = ctx.local_guard(None)?.hold_ancestors(&validated, true)?;
        for entry in walkdir::WalkDir::new(&validated).into_iter().flatten() {
            let name = entry.file_name().to_string_lossy();
            if wildcard_match(pattern, &name) || name.to_lowercase().contains(&pattern.to_lowercase()) {
                matches.push(json!({
                    "path": entry.path().to_string_lossy().to_string(),
                    "is_dir": entry.file_type().is_dir(),
                    "size": entry.metadata().map(|m| m.len()).unwrap_or(0)
                }));
                if matches.len() >= max_results {
                    break;
                }
            }
        }
    } else {
        let id_or_name = args
            .get("profile_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "profile_id is required for remote search".to_string())?;
        let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
        let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
        ctx.security.check_profile_access(&policy, true, false)?;

        let root = args.get("root_path").and_then(|v| v.as_str()).unwrap_or(".");
        let validated = ctx.security.validate_remote_path(&policy, root)?;

        let pool = ensure_session_pool(&ctx.state, &prof.id)?;
        let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
        let jail = remote_jail::check_path(&mut stream, &policy, &validated, false).await?;
        let tree = remote_jail::walk(&mut stream, jail.as_ref(), &validated).await?;
        russh_pool_return_sftp(&pool, stream);

        unreadable = tree.unreadable;
        for e in tree.entries {
            let is_dir = entry_is_dir(&e.entry_type);
            let name = e.path.split('/').next_back().unwrap_or(&e.path);
            if wildcard_match(pattern, name) || name.to_lowercase().contains(&pattern.to_lowercase()) {
                matches.push(json!({
                    "path": e.path,
                    "is_dir": is_dir,
                    "size": e.size
                }));
                if matches.len() >= max_results {
                    break;
                }
            }
        }
    }

    Ok(json!({
        "count": matches.len(),
        "limit_reached": matches.len() >= max_results,
        "matches": matches,
        "unreadable_folders": unreadable_json(unreadable)
    }))
}

async fn handle_stat_path(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "path is required".to_string())?;

    if let Some(id_or_name) = args.get("profile_id").and_then(|v| v.as_str()) {
        let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
        let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
        ctx.security.check_profile_access(&policy, true, false)?;
        let validated = ctx.security.validate_remote_path(&policy, path)?;

        let pool = ensure_session_pool(&ctx.state, &prof.id)?;
        let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
        remote_jail::check_path(&mut stream, &policy, &validated, false).await?;
        let stat = russh_remote_stat(&mut stream, &validated).await?;
        russh_pool_return_sftp(&pool, stream);

        Ok(json!({
            "size": stat.size,
            "mtime": stat.mtime,
            "permissions": stat.permissions,
            "is_dir": entry_is_dir(&stat.entry_type),
            "is_symlink": entry_is_symlink(&stat.entry_type)
        }))
    } else {
        let validated = ctx.validate_local_path(None, path)?;
        let _held = ctx.local_guard(None)?.hold_ancestors(&validated, false)?;
        let meta = std::fs::symlink_metadata(&validated).map_err(|e| format!("Stat failed: {e}"))?;

        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        Ok(json!({
            "size": meta.len(),
            "mtime": mtime,
            "is_dir": meta.is_dir(),
            "is_symlink": meta.file_type().is_symlink()
        }))
    }
}

pub async fn handle_read_remote_file(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args
        .get("profile_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "profile_id is required".to_string())?;
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "path is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, true, false)?;
    let validated = ctx.security.validate_remote_path(&policy, path)?;

    let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("utf8");
    let length_bytes = args.get("length_bytes").and_then(|v| v.as_u64()).unwrap_or(32768).min(248 * 1024) as usize;

    let pool = ensure_session_pool(&ctx.state, &prof.id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    remote_jail::check_path(&mut stream, &policy, &validated, false).await?;

    // Determine read offset
    let mut offset = args.get("offset_bytes").and_then(|v| v.as_u64()).unwrap_or(0);
    let mut whole = None;
    if mode == "tail_bytes" {
        // Without a size it would be the beginning of the file, given as its end.
        let size = crate::russh_client::russh_remote_file_stat(&mut stream, &validated).await?.size;
        offset = size.saturating_sub(length_bytes as u64);
        whole = Some(size);
    }

    let handle = sftp_open_remote_file_async(&mut stream, 1, &validated, 0x00000001).await?;
    let mut accumulated = Vec::new();
    let mut cur_offset = offset;
    let mut req_counter = 2u32;

    let mut reached_end = false;
    while accumulated.len() < length_bytes {
        let chunk_to_read = (length_bytes - accumulated.len()).min(64 * 1024) as u32;
        let chunk = sftp_read_remote_chunk_async(&mut stream, req_counter, &handle, cur_offset, chunk_to_read).await?;
        req_counter = req_counter.wrapping_add(1);
        if chunk.is_empty() {
            reached_end = true;
            break;
        }
        cur_offset += chunk.len() as u64;
        accumulated.extend_from_slice(&chunk);
    }

    let _ = sftp_close_remote_handle_async(&mut stream, req_counter, &handle).await;
    russh_pool_return_sftp(&pool, stream);
    reached_end |= whole.is_some_and(|size| cur_offset >= size);

    let start_line = args.get("start_line").and_then(|v| v.as_u64()).map(|v| v as usize);
    let end_line = args.get("end_line").and_then(|v| v.as_u64()).map(|v| v as usize);
    let grep = args.get("grep_pattern").and_then(|v| v.as_str());

    match mode {
        "base64" => {
            let b64 = base64_encode(&accumulated);
            Ok(json!({
                "bytes_read": accumulated.len(),
                "offset": offset,
                "reached_end_of_file": reached_end,
                "encoding": "base64",
                "content": b64
            }))
        }
        // Escaped as text, 32 KiB of a program or picture cost an assistant 22,000 tokens and could not be used.
        _ if accumulated.contains(&0) => Ok(json!({
            "bytes_read": accumulated.len(),
            "offset": offset,
            "reached_end_of_file": reached_end,
            "encoding": "binary",
            "content": "",
            "note": "Not a text file (it holds zero bytes). Use mode base64 for its bytes, or firesend_download."
        })),
        _ => {
            let text = String::from_utf8_lossy(&accumulated).to_string();
            let final_content = if start_line.is_some() || end_line.is_some() || grep.is_some() {
                let lines: Vec<&str> = text.lines().collect();
                let start = start_line.unwrap_or(1).saturating_sub(1);
                let end = end_line.unwrap_or(lines.len()).min(lines.len());
                let slice = lines.get(start..end).unwrap_or_default();
                let filtered: Vec<&str> = slice
                    .iter()
                    .filter(|l| grep.map(|g| l.contains(g)).unwrap_or(true))
                    .copied()
                    .collect();
                filtered.join("\n")
            } else {
                text
            };

            Ok(json!({
                "bytes_read": accumulated.len(),
                "offset": offset,
                "reached_end_of_file": reached_end,
                "encoding": "utf8",
                "content": final_content
            }))
        }
    }
}

/// Replaces the server file `path` the way the editor saves: a temp next to it, the file's permissions kept, renamed into
/// place. `read_as`: the `(mtime, size)` the new content is based on; a file changed since then is refused. Answers the
/// content's SHA-256.
async fn write_remote(
    ctx: &McpServerContext,
    profile_id: &str,
    policy: &security::ProfileMcpPolicy,
    path: &str,
    data: &[u8],
    read_as: Option<(u64, u64)>,
) -> Result<String, String> {
    let pool = ensure_session_pool(&ctx.state, profile_id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    remote_jail::check_path(&mut stream, policy, path, true).await?;
    let target = crate::viewer::save_target(&mut stream, path).await?;
    remote_jail::check_path(&mut stream, policy, &target, true).await?;
    let temp = format!("{target}.firesend-edit-tmp-{}", Uuid::new_v4().simple());
    let unchanged = read_as.map(|before| {
        move |now: Option<(u64, u64)>| {
            if now == Some(before) { Ok(()) } else { Err("The file changed on the server in the meantime; nothing was written.".to_string()) }
        }
    });
    if let Err(e) = crate::viewer::save_remote(&mut stream, &target, &mut &data[..], unchanged, &temp).await {
        // Only this call's temp goes, never the target.
        let _ = crate::russh_client::russh_remote_remove_file(&mut stream, &temp).await;
        return Err(e);
    }
    russh_pool_return_sftp(&pool, stream);
    notify_gui_directory_mutated(ctx, profile_id, path);
    Ok(hex::encode(Sha256::digest(data)))
}

async fn handle_write_remote_file(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args
        .get("profile_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "profile_id is required".to_string())?;
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "path is required".to_string())?;
    let content_str = args
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "content is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, false, false)?;
    let validated = ctx.security.validate_remote_path(&policy, path)?;
    ctx.lease_manager.check_lease(&prof.id, &validated, args.get("holder").and_then(|v| v.as_str()))?;

    let is_base64 = args.get("is_base64").and_then(|v| v.as_bool()).unwrap_or(false);
    let data = if is_base64 {
        base64_decode(content_str)?
    } else {
        content_str.as_bytes().to_vec()
    };

    let digest = write_remote(ctx, &prof.id, &policy, &validated, &data, None).await?;

    Ok(json!({
        "status": "written",
        "bytes_written": data.len(),
        "sha256": digest
    }))
}

async fn handle_patch_remote_file(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args
        .get("profile_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "profile_id is required".to_string())?;
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "path is required".to_string())?;
    let patches = args
        .get("patches")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "patches array is required".to_string())?;

    if patches.is_empty() {
        return Err("Patches array must contain at least one patch block".to_string());
    }

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, false, false)?;
    let validated = ctx.security.validate_remote_path(&policy, path)?;
    ctx.lease_manager.check_lease(&prof.id, &validated, args.get("holder").and_then(|v| v.as_str()))?;

    // The whole file or nothing: what is read here is written back.
    const MAX_PATCH_BYTES: u64 = 4 * 1024 * 1024;
    let pool = ensure_session_pool(&ctx.state, &prof.id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    remote_jail::check_path(&mut stream, &policy, &validated, false).await?;
    let stat = russh_remote_stat(&mut stream, &validated).await?;
    if stat.size > MAX_PATCH_BYTES {
        return Err(format!("'{validated}' has {} bytes; files over 4 MiB cannot be patched. Nothing was changed.", stat.size));
    }
    let mut bytes = Vec::new();
    crate::russh_client::russh_remote_read_file_to_writer(&mut stream, &validated, &mut bytes).await?;
    russh_pool_return_sftp(&pool, stream);
    let read_as = (u64::try_from(stat.mtime).unwrap_or_default(), bytes.len() as u64);
    let mut file_content = String::from_utf8(bytes)
        .map_err(|_| format!("'{validated}' is not UTF-8 text, so a patch could damage it. Nothing was changed."))?;

    let mut applied_count = 0;
    for (idx, p) in patches.iter().enumerate() {
        let search = p.get("search").and_then(|v| v.as_str()).ok_or_else(|| format!("Patch #{idx} missing 'search' string"))?;
        let replace = p.get("replace").and_then(|v| v.as_str()).ok_or_else(|| format!("Patch #{idx} missing 'replace' string"))?;

        if !file_content.contains(search) {
            return Err(format!(
                "Patch verification failed on step #{idx}: Target search content not found in '{}'",
                validated
            ));
        }
        file_content = file_content.replacen(search, replace, 1);
        applied_count += 1;
    }

    let new_sha = write_remote(ctx, &prof.id, &policy, &validated, file_content.as_bytes(), Some(read_as)).await?;
    Ok(json!({
        "status": "patched",
        "patches_applied": applied_count,
        "new_sha256": new_sha
    }))
}

/// Waits up to `wait_ms` for all queued files and reports how it went; still under way is not an error. The id and
/// path (where it goes) are those of the first file, or of the one that did not complete.
async fn wait_for_transfers(ctx: &McpServerContext, what: &str, items: &[TransferListItem], wait_ms: u64) -> Result<Value, String> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let first = items.first().ok_or_else(|| format!("{what} queue returned no files"))?;
    let place = if first.direction == "up" { "remote_path" } else { "local_path" };
    let path_of = |t: &TransferListItem| if t.direction == "up" { Some(t.remote_path.clone()) } else { t.local_path.clone() };
    let (mut shown, mut done_bytes, mut total_bytes) = (None, 0, 0);
    for item in items {
        let t = loop {
            let t = app_db::get_transfer(&ctx.state.db_path, &item.id)?.unwrap_or_else(|| item.clone());
            match t.status.as_str() {
                "failed" | "permanently_failed" => return Err(format!("{what} of '{}' failed: {}", t.name, t.error.unwrap_or_default())),
                "completed" | "skipped" | "paused" | "cancelled" => break t,
                _ if Instant::now() >= deadline => {
                    return Ok(json!({
                        "status": "running",
                        "transfer_id": item.id,
                        "files": items.len(),
                        place: path_of(item)
                    }));
                }
                _ => tokio::time::sleep(Duration::from_millis(25)).await,
            }
        };
        done_bytes += t.done;
        total_bytes += t.size;
        if t.status != "completed" {
            shown = Some(t);
        }
    }
    let t = shown.unwrap_or_else(|| TransferListItem { status: "completed".into(), ..first.clone() });
    Ok(json!({
        "status": t.status,
        "error": t.error,
        "transfer_id": t.id,
        "files": items.len(),
        place: path_of(&t),
        "done_bytes": done_bytes,
        "total_bytes": total_bytes
    }))
}

async fn handle_upload(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args
        .get("profile_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "profile_id is required".to_string())?;
    let local_path = args
        .get("local_path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "local_path is required".to_string())?;
    let remote_path = args
        .get("remote_path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "remote_path is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, false, false)?;
    let valid_local = ctx.validate_local_path(Some(&policy), local_path)?;
    let valid_remote = ctx.security.validate_remote_path(&policy, remote_path)?;
    check_on_server(ctx, &prof.id, &policy, &valid_remote, true).await?;

    let wait_timeout_ms = args.get("wait_timeout_ms").and_then(|v| v.as_u64()).unwrap_or(5000);

    let upload_req = UploadRequest {
        local_paths: vec![valid_local.to_string_lossy().to_string()],
        remote_dir: valid_remote.clone(),
        conflict_policy: None,
        relative_paths: None,
    };

    let observer = transfer_observer(ctx);

    let roots = ctx.local_roots(Some(&policy))?;
    let res = transfer::enqueue_uploads_with_mcp_roots(observer, Arc::clone(&ctx.state), &prof.id, upload_req, Some(roots));
    if !res.ok {
        return Err(res.error.unwrap_or_else(|| "Upload enqueue failed".to_string()));
    }
    let items = res.data.unwrap_or_default();
    let result = wait_for_transfers(ctx, "Upload", &items, wait_timeout_ms).await?;
    if result["status"] == "completed" {
        notify_gui_directory_mutated(ctx, &prof.id, &valid_remote);
    }
    Ok(result)
}

async fn handle_download(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args
        .get("profile_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "profile_id is required".to_string())?;
    let remote_path = args
        .get("remote_path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "remote_path is required".to_string())?;
    let local_dest = args
        .get("local_destination")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "local_destination is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, true, false)?;
    let valid_remote = ctx.security.validate_remote_path(&policy, remote_path)?;
    let valid_local = ctx.validate_local_path(Some(&policy), local_dest)?;
    check_on_server(ctx, &prof.id, &policy, &valid_remote, false).await?;

    let wait_timeout_ms = args.get("wait_timeout_ms").and_then(|v| v.as_u64()).unwrap_or(5000);

    let dl_req = DownloadBatchRequest {
        remote_paths: vec![valid_remote.clone()],
        local_dir: valid_local.to_string_lossy().to_string(),
        conflict_policy: None,
        files_only: Some(true),
        relative_paths: None,
    };

    let observer = transfer_observer(ctx);

    let roots = ctx.local_roots(Some(&policy))?;
    let res = transfer::enqueue_download_batch_with_mcp_roots(observer, Arc::clone(&ctx.state), &prof.id, dl_req, Some(roots));
    if !res.ok {
        return Err(res.error.unwrap_or_else(|| "Download enqueue failed".to_string()));
    }
    let items = res.data.unwrap_or_default();
    wait_for_transfers(ctx, "Download", &items, wait_timeout_ms).await
}

async fn handle_relay(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let src_id = args.get("source_profile_id").and_then(|v| v.as_str()).ok_or_else(|| "source_profile_id is required".to_string())?;
    let src_path = args.get("source_path").and_then(|v| v.as_str()).ok_or_else(|| "source_path is required".to_string())?;
    let tgt_id = args.get("target_profile_id").and_then(|v| v.as_str()).ok_or_else(|| "target_profile_id is required".to_string())?;
    let tgt_path = args.get("target_path").and_then(|v| v.as_str()).ok_or_else(|| "target_path is required".to_string())?;

    let src_prof = security::resolve_profile(&ctx.state.db_path, src_id)?;
    let tgt_prof = security::resolve_profile(&ctx.state.db_path, tgt_id)?;

    let src_pol = security::get_profile_policy(&ctx.state.db_path, &src_prof.id);
    let tgt_pol = security::get_profile_policy(&ctx.state.db_path, &tgt_prof.id);

    ctx.security.check_profile_access(&src_pol, true, false)?;
    ctx.security.check_profile_access(&tgt_pol, false, false)?;

    let valid_src_path = ctx.security.validate_remote_path(&src_pol, src_path)?;
    let valid_tgt_path = ctx.security.validate_remote_path(&tgt_pol, tgt_path)?;
    check_relay_source(ctx, &src_prof.id, &src_pol, &valid_src_path).await?;
    check_on_server(ctx, &tgt_prof.id, &tgt_pol, &valid_tgt_path, true).await?;

    // Stored with the items: the relay checks both remote roots again when it starts.
    let roots = ctx.local_roots(Some(&tgt_pol))?;
    let relay_req = RemoteRelayRequest {
        dest_profile_id: tgt_prof.id.clone(),
        remote_paths: vec![valid_src_path],
        remote_dest_dir: valid_tgt_path,
    };

    let observer = transfer_observer(ctx);

    // By profile, on each server's own pool: no GUI relay session needed (headless MCP), and the GUI's active
    // connection is left alone.
    let state = Arc::clone(&ctx.state);
    let src_id = src_prof.id.clone();
    let res = tokio::task::spawn_blocking(move || transfer::queue::enqueue_remote_relay_for_profiles(observer, state, &src_id, relay_req, Some(&roots)))
        .await
        .map_err(|e| e.to_string())?;
    if !res.ok {
        return Err(res.error.unwrap_or_else(|| "Relay enqueue failed".to_string()));
    }
    let items = res.data.unwrap_or_default();
    let transfer_id = items.first().map(|i| i.id.clone()).unwrap_or_default();

    Ok(json!({
        "status": "running",
        "transfer_id": transfer_id
    }))
}

/// The relay source on the server: the path, and for a folder every entry below it, must resolve inside the
/// source's remote root (the relay expands a folder with its own walk).
async fn check_relay_source(
    ctx: &McpServerContext,
    profile_id: &str,
    policy: &security::ProfileMcpPolicy,
    path: &str,
) -> Result<(), String> {
    if policy.allowed_remote_root.is_none() {
        return Ok(());
    }
    let pool = ensure_session_pool(&ctx.state, profile_id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    if let Some(jail) = remote_jail::check_path(&mut stream, policy, path, false).await? {
        if entry_is_dir(&russh_remote_stat(&mut stream, path).await?.entry_type) {
            for entry in jail.walk(&mut stream, path).await?.entries {
                if entry.entry_type != "d" {
                    jail.check(&mut stream, &entry.path).await?;
                }
            }
        }
    }
    russh_pool_return_sftp(&pool, stream);
    Ok(())
}

async fn handle_remote_url_upload(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args.get("profile_id").and_then(|v| v.as_str()).ok_or_else(|| "profile_id is required".to_string())?;
    let url = args.get("url").and_then(|v| v.as_str()).ok_or_else(|| "url is required".to_string())?;
    let dest_path = args.get("remote_destination_path").and_then(|v| v.as_str()).ok_or_else(|| "remote_destination_path is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, false, false)?;
    let valid_dest = ctx.security.validate_remote_path(&policy, dest_path)?;
    check_on_server(ctx, &prof.id, &policy, &valid_dest, true).await?;
    // Stored with the item: the upload checks the remote root again when it starts.
    let roots = ctx.local_roots(Some(&policy))?;

    let req = RemoteUrlUploadRequest {
        url: url.to_string(),
        remote_dir: valid_dest.clone(),
        filename: None,
        http_auth_username: None,
        http_auth_password: None,
        custom_headers: None,
        prefer_server_exec: None,
    };

    let observer = transfer_observer(ctx);

    // The enqueue probes the URL with a blocking HTTP client, which must not run on the async executor (it panicked
    // and ended the whole MCP server).
    let state = Arc::clone(&ctx.state);
    let profile_id = prof.id.clone();
    let res = tokio::task::spawn_blocking(move || transfer::queue::enqueue_remote_url_for_profile(observer, state, &profile_id, req, Some(&roots)))
        .await
        .map_err(|e| e.to_string())?;
    if !res.ok {
        return Err(res.error.unwrap_or_else(|| "Remote URL enqueue failed".to_string()));
    }
    let item = res.data.ok_or_else(|| "No transfer created".to_string())?;

    Ok(json!({
        "status": "running",
        "transfer_id": item.id
    }))
}

async fn handle_get_transfer_status(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let transfer_id = args.get("transfer_id").and_then(|v| v.as_str()).ok_or_else(|| "transfer_id is required".to_string())?;
    if let Some(t) = app_db::get_transfer(&ctx.state.db_path, transfer_id)? {
        ctx.security.check_profile_access(&security::get_profile_policy(&ctx.state.db_path, &t.profile_id), true, false)?;
        Ok(json!({
            "name": t.name,
            "status": t.status,
            "done_bytes": t.done,
            "total_bytes": t.size,
            "speed_bps": t.speed,
            "eta_secs": t.eta_secs,
            "error": t.error
        }))
    } else {
        Err(format!("Transfer '{transfer_id}' not found"))
    }
}

async fn handle_manage_queue(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let action = args.get("action").and_then(|v| v.as_str()).ok_or_else(|| "action is required".to_string())?;
    let transfer_id = args.get("transfer_id").and_then(|v| v.as_str()).ok_or_else(|| "transfer_id is required".to_string())?;

    // As for starting one: a download needs read access to its connection, everything else write access.
    let item = app_db::get_transfer(&ctx.state.db_path, transfer_id)?.ok_or_else(|| format!("Transfer '{transfer_id}' not found"))?;
    let only_reads = item.direction.starts_with("down");
    ctx.security.check_profile_access(&security::get_profile_policy(&ctx.state.db_path, &item.profile_id), only_reads, false)?;

    // "ok" would say that the file was not sent.
    if matches!(action, "pause" | "resume" | "cancel") && matches!(item.status.as_str(), "completed" | "skipped") {
        return Err(format!("This transfer is {} already, there is nothing to {action}.", item.status));
    }

    let cmd = TransferCommandRequest {
        transfer_id: transfer_id.to_string(),
    };

    let observer = transfer_observer(ctx);

    let res = match action {
        "pause" => transfer::pause(observer.as_ref(), &ctx.state, &cmd),
        "resume" => transfer::resume(observer, Arc::clone(&ctx.state), &cmd),
        "cancel" => transfer::cancel(observer.as_ref(), &ctx.state, &cmd),
        "retry" => transfer::retry(observer, Arc::clone(&ctx.state), &cmd),
        _ => return Err(format!("Invalid queue action: '{action}'")),
    };

    if res.ok {
        Ok(json!({ "status": "ok" }))
    } else {
        Err(res.error.unwrap_or_else(|| format!("Could not {action} the transfer")))
    }
}

async fn handle_mkdir_batch(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args.get("profile_id").and_then(|v| v.as_str()).ok_or_else(|| "profile_id is required".to_string())?;
    let dirs = args.get("directories").and_then(|v| v.as_array()).ok_or_else(|| "directories is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, false, false)?;

    let pool = ensure_session_pool(&ctx.state, &prof.id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    let jail = RemoteJail::open(&mut stream, &policy).await?;

    let mut created = Vec::new();
    let mut existed = Vec::new();
    let mut failed = Vec::new();
    for d in dirs {
        let checked: Result<String, String> = async {
            let path = d.as_str().ok_or("Directory must be a string")?;
            let valid = ctx.security.validate_remote_path(&policy, path)?;
            if let Some(jail) = &jail {
                jail.check_create(&mut stream, &valid).await?;
            }
            Ok(valid)
        }.await;
        let valid = match checked {
            Ok(valid) => valid,
            Err(err) => {
                failed.push(json!({"path": d, "error": err}));
                continue;
            }
        };
        match crate::russh_client::russh_remote_mkdir_path(&mut stream, &valid).await {
            Ok(()) => created.push(valid),
            Err(err) => {
                if russh_remote_stat(&mut stream, &valid).await.is_ok_and(|stat| stat.entry_type == "d") {
                    existed.push(valid);
                } else {
                    failed.push(json!({"path": valid, "error": err}));
                }
            }
        }
    }
    russh_pool_return_sftp(&pool, stream);

    let mut result = json!({ "created": created, "existed": existed, "failed": failed });
    let Some(first) = created.first() else {
        tidy(&mut result);
        return Err(result.to_string());
    };
    notify_gui_directory_mutated(ctx, &prof.id, first);
    Ok(result)
}

fn rename_pair(item: &Value) -> Result<(&str, &str), String> {
    let text = |key: &str| item.get(key).and_then(|v| v.as_str()).filter(|v| !v.is_empty());
    text("from").zip(text("to")).ok_or_else(|| "Every item needs a 'from' and a 'to' path".to_string())
}

/// The error of a batch that stops at its first failure, with what was already done.
fn stopped_after(error: String, renamed: usize, total: usize) -> String {
    if total == 1 { error } else { format!("{error} (stopped there: {renamed} of {total} were renamed, in the given order)") }
}

async fn handle_rename_batch(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let items = args.get("items").and_then(|v| v.as_array()).ok_or_else(|| "items array is required".to_string())?;

    if let Some(id_or_name) = args.get("profile_id").and_then(|v| v.as_str()) {
        let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
        let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
        ctx.security.check_profile_access(&policy, false, false)?;

        let pool = ensure_session_pool(&ctx.state, &prof.id)?;
        let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
        let jail = RemoteJail::open(&mut stream, &policy).await?;

        let mut renamed = 0;
        let result: Result<(), String> = async {
            for item in items {
                let (from, to) = rename_pair(item)?;
                let v_from = ctx.security.validate_remote_path(&policy, from)?;
                let v_to = ctx.security.validate_remote_path(&policy, to)?;
                if let Some(jail) = &jail {
                    jail.check(&mut stream, &v_from).await?;
                    jail.check_create(&mut stream, &v_to).await?;
                }
                russh_remote_rename_direct(&mut stream, &v_from, &v_to).await?;
                renamed += 1;
            }
            Ok(())
        }
        .await;
        if renamed > 0 {
            notify_gui_directory_mutated(ctx, &prof.id, ".");
        }
        result.map_err(|e| stopped_after(e, renamed, items.len()))?;
        russh_pool_return_sftp(&pool, stream);
        Ok(json!({ "status": "ok", "renamed_count": renamed }))
    } else {
        let guard = ctx.local_guard(None)?;
        let mut renamed = 0;
        for item in items {
            let one = || -> Result<(), String> {
                let (from, to) = rename_pair(item)?;
                let v_from = ctx.validate_local_path(None, from)?;
                let v_to = ctx.validate_local_path(None, to)?;
                let held_from = guard.hold_ancestors(&v_from, false)?;
                let held_to = guard.hold_ancestors(&v_to, false)?;
                held_from.rename_to(&v_from, &held_to, &v_to).map_err(|e| format!("Local rename error: {e}"))
            };
            one().map_err(|e| stopped_after(e, renamed, items.len()))?;
            renamed += 1;
        }
        Ok(json!({ "status": "ok", "renamed_count": renamed }))
    }
}

async fn handle_chmod(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args.get("profile_id").and_then(|v| v.as_str()).ok_or_else(|| "profile_id is required".to_string())?;
    let path = args.get("path").and_then(|v| v.as_str()).ok_or_else(|| "path is required".to_string())?;
    let mode_octal = args.get("mode_octal").and_then(|v| v.as_str()).ok_or_else(|| "mode_octal is required".to_string())?;
    let recursive = args.get("recursive").and_then(|v| v.as_bool()).unwrap_or(false);

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, false, false)?;
    let validated = ctx.security.validate_remote_path(&policy, path)?;

    let mode = u32::from_str_radix(mode_octal.trim_start_matches("0o"), 8)
        .ok()
        .filter(|mode| *mode <= 0o7777)
        .ok_or_else(|| format!("Invalid octal mode: '{mode_octal}'"))?;

    // On this profile's own connection (it used the GUI's active session, i.e. possibly another server).
    let pool = ensure_session_pool(&ctx.state, &prof.id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    let jail = remote_jail::check_path(&mut stream, &policy, &validated, false).await?;
    let mut failures = crate::ssh::PermissionFailures::default();
    let mut skipped_links = Vec::new();
    let mut targets = vec![(validated.clone(), false)];
    let mut buf = Vec::new();
    while let Some((target, visited)) = targets.pop() {
        if let Some(jail) = &jail {
            match jail.check(&mut stream, &target).await {
                Err(JailError::Refused(_)) if target != validated => {
                    skipped_links.push(target);
                    continue;
                }
                res => res?,
            }
        }
        let attrs = transfer::upload::framed_lstat(&mut stream, &mut buf, &target).await?;
        let Some(current) = attrs.and_then(|a| a.permissions) else {
            failures.record(&target, "Cannot read file type");
            continue;
        };
        // Some servers report a directory link as a directory even in LSTAT.
        let mut linked = current & 0o170000 == 0o120000;
        if recursive && crate::ssh::is_dir_mode(current) && !matches!(target.as_str(), "/" | "." | "..") {
            let (parent, name) = target.rsplit_once('/').unwrap_or((".", &target));
            let parent = if parent.is_empty() { "/" } else { parent };
            let real_parent = russh_remote_realpath(&mut stream, parent).await?;
            linked = russh_remote_realpath(&mut stream, &target).await? != format!("{}/{name}", real_parent.trim_end_matches('/'));
        }
        // One selected link: its target (inside the jail, checked above) is changed, as chmod does.
        if linked && recursive {
            if target == validated {
                return Err(format!("Cannot change permissions through a link: {target}"));
            }
            skipped_links.push(target);
            continue;
        }
        if recursive && !visited && crate::ssh::is_dir_mode(current) {
            match russh_remote_list_fast(&mut stream, &target, false).await {
                Ok(children) => {
                    targets.push((target, true));
                    for child in children.list {
                        if !child.name.contains('/') {
                            targets.push((child.path, false));
                        }
                    }
                    continue;
                }
                Err(err) => failures.record(&target, err),
            }
        }
        let refused = transfer::upload::framed_status_request(&mut stream, &mut buf, |id, payload| {
            payload.push(9); // SSH_FXP_SETSTAT
            payload.extend_from_slice(&id.to_be_bytes());
            crate::sftp_pipeline::encode_string(&target, payload);
            crate::sftp_pipeline::encode_attrs_permissions(mode, payload);
        })
        .await?;
        if let Err((code, message)) = refused {
            failures.record(&target, format!("SFTP chmod failed (code {code}): {message}"));
        }
    }
    russh_pool_return_sftp(&pool, stream);

    notify_gui_directory_mutated(ctx, &prof.id, &validated);
    failures.finish()?;

    Ok(json!({
        "status": "chmod_applied",
        "skipped_links": first_names(skipped_links)
    }))
}

/// The paths a preview stands for, when they are not spelled as they were asked for (`..` resolved, say).
fn other_spelling(asked: &[Value], checked: &[String]) -> Option<Vec<String>> {
    (!asked.iter().filter_map(Value::as_str).eq(checked.iter().map(String::as_str))).then(|| checked.to_vec())
}

async fn handle_delete_preview(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args.get("profile_id").and_then(|v| v.as_str()).ok_or_else(|| "profile_id is required".to_string())?;
    let paths = args.get("paths").and_then(|v| v.as_array()).ok_or_else(|| "paths is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, true, false)?;

    let pool = ensure_session_pool(&ctx.state, &prof.id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    let jail = RemoteJail::open(&mut stream, &policy).await?;

    let mut validated_paths = Vec::new();
    let mut total_files = 0;
    let mut total_dirs = 0;
    let mut total_bytes = 0u64;
    let mut unreadable = Vec::new();

    for p in paths {
        if let Some(p_str) = p.as_str() {
            let valid = ctx.security.validate_remote_path(&policy, p_str)?;
            if let Some(jail) = &jail {
                jail.check(&mut stream, &valid).await?;
            }
            // What cannot be read is named, not counted as nothing.
            let stat = russh_remote_stat(&mut stream, &valid).await.map_err(|e| unreadable.push((valid.clone(), e)));
            let alone = remote_jail::is_link(&mut stream, &valid).await.unwrap_or(false);
            if let Ok(st) = stat {
                if alone {
                    total_files += 1;
                } else if entry_is_dir(&st.entry_type) {
                    total_dirs += 1;
                    match remote_jail::walk(&mut stream, jail.as_ref(), &valid).await {
                        Ok(sub) => {
                            unreadable.extend(sub.unreadable);
                            for se in sub.entries {
                                if entry_is_dir(&se.entry_type) {
                                    total_dirs += 1;
                                } else {
                                    total_files += 1;
                                    total_bytes += se.size;
                                }
                            }
                        }
                        Err(e) => unreadable.push((valid.clone(), e)),
                    }
                } else {
                    total_files += 1;
                    total_bytes += st.size;
                }
            }
            validated_paths.push(valid);
        }
    }
    russh_pool_return_sftp(&pool, stream);

    let token = ctx.security.issue_confirmation_token("delete_remote", &prof.id, &validated_paths);

    Ok(json!({
        "total_files": total_files,
        "total_dirs": total_dirs,
        "total_bytes": total_bytes,
        "unreadable_folders": unreadable_json(unreadable),
        "paths": other_spelling(paths, &validated_paths),
        "confirmation_token": token,
        "expires_in_seconds": security::CONFIRMATION_TOKEN_TTL_SECS
    }))
}

async fn handle_delete_remote(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args.get("profile_id").and_then(|v| v.as_str()).ok_or_else(|| "profile_id is required".to_string())?;
    let paths = args.get("paths").and_then(|v| v.as_array()).ok_or_else(|| "paths is required".to_string())?;
    let token = args.get("confirmation_token").and_then(|v| v.as_str()).ok_or_else(|| "confirmation_token is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, false, true)?;

    let mut path_strings = Vec::new();
    for p in paths {
        if let Some(s) = p.as_str() {
            path_strings.push(ctx.security.validate_remote_path(&policy, s)?);
        }
    }

    ctx.security.verify_confirmation_token(token, "delete_remote", &prof.id, &path_strings)?;

    let pool = ensure_session_pool(&ctx.state, &prof.id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    let jail = RemoteJail::open(&mut stream, &policy).await?;
    // Every path is checked before anything is deleted; `remove` checks each again right before.
    if let Some(jail) = &jail {
        for p in &path_strings {
            jail.check(&mut stream, p).await?;
        }
    }

    let mut outcomes = Vec::with_capacity(path_strings.len());
    for p in path_strings {
        let res = remote_jail::remove(&mut stream, jail.as_ref(), &p).await;
        outcomes.push((p, res));
    }
    russh_pool_return_sftp(&pool, stream);

    notify_gui_directory_mutated(ctx, &prof.id, ".");

    Ok(remote_delete_result(outcomes))
}

/// Shapes the firesend_delete_remote result: a path counts as deleted only if its removal succeeded; every other is named.
fn remote_delete_result(outcomes: Vec<(String, Result<(), String>)>) -> Value {
    let mut deleted = 0;
    let mut failed = Vec::new();
    for (path, res) in outcomes {
        match res {
            Ok(()) => deleted += 1,
            Err(error) => failed.push(json!({ "path": path, "error": error })),
        }
    }
    let status = match (deleted == 0, failed.is_empty()) {
        (_, true) => "deleted",
        (true, false) => "failed",
        (false, false) => "partial",
    };
    json!({
        "status": status,
        "deleted_count": deleted,
        "failed": failed
    })
}

const LOCAL_DELETE_OFF: &str = "Moving local files to the Recycle Bin is off for AI assistants. Turn on \"Allow moving local files to the Recycle Bin\" on the AI Assistants (MCP) page.";

/// Both Recycle Bin tools call this first. Read fresh on each call; an unreadable policy refuses (fail closed).
fn require_local_delete_allowed(ctx: &McpServerContext) -> Result<(), String> {
    if security::get_global_policy(&ctx.state.db_path)?.allow_local_delete {
        Ok(())
    } else {
        Err(LOCAL_DELETE_OFF.to_string())
    }
}

/// Phase 1 for `firesend_delete_local_recycle`. Paths are validated exactly as the recycle handler does,
/// so the token is bound to the same normalized strings.
async fn handle_delete_local_preview(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    require_local_delete_allowed(ctx)?;
    let paths = args.get("paths").and_then(|v| v.as_array()).ok_or_else(|| "paths is required".to_string())?;

    let mut path_strings = Vec::new();
    let (mut total_files, mut total_dirs, mut total_bytes) = (0u64, 0u64, 0u64);
    for p in paths {
        if let Some(s) = p.as_str() {
            let valid = ctx.validate_local_path(None, s)?;
            let meta = std::fs::symlink_metadata(&valid).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => format!("Path not found: {s}"),
                _ => format!("Cannot read '{s}': {e}"),
            })?;
            if meta.is_dir() {
                // walkdir does not follow links: a link inside is counted as one entry, as it is recycled.
                for entry in walkdir::WalkDir::new(&valid).into_iter().flatten() {
                    if entry.file_type().is_dir() {
                        total_dirs += 1;
                    } else {
                        total_files += 1;
                        total_bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
                    }
                }
            } else {
                total_files += 1;
                total_bytes += meta.len();
            }
            path_strings.push(valid.to_string_lossy().to_string());
        }
    }

    let token = ctx.security.issue_confirmation_token("delete_local_recycle", "local", &path_strings);
    Ok(json!({
        "total_files": total_files,
        "total_dirs": total_dirs,
        "total_bytes": total_bytes,
        "paths": other_spelling(paths, &path_strings),
        "confirmation_token": token,
        "expires_in_seconds": security::CONFIRMATION_TOKEN_TTL_SECS
    }))
}

async fn handle_delete_local_recycle(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    require_local_delete_allowed(ctx)?;
    let paths = args.get("paths").and_then(|v| v.as_array()).ok_or_else(|| "paths is required".to_string())?;
    let token = args.get("confirmation_token").and_then(|v| v.as_str()).ok_or_else(|| "confirmation_token is required".to_string())?;

    let mut path_bufs = Vec::new();
    let mut path_strings = Vec::new();
    for p in paths {
        if let Some(s) = p.as_str() {
            let valid = ctx.validate_local_path(None, s)?;
            path_strings.push(valid.to_string_lossy().to_string());
            path_bufs.push(valid);
        }
    }

    ctx.security.verify_confirmation_token(token, "delete_local_recycle", "local", &path_strings)?;
    let guard = ctx.local_guard(None)?;
    let _held = path_bufs.iter().map(|p| guard.hold_ancestors(p, false)).collect::<Result<Vec<_>, _>>()?;
    sync_plan::move_batch_to_recycle_bin(&path_bufs)?;

    Ok(json!({ "status": "moved_to_recycle_bin" }))
}

async fn handle_sync_preview(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args.get("profile_id").and_then(|v| v.as_str()).ok_or_else(|| "profile_id is required".to_string())?;
    let local_path = args.get("local_path").and_then(|v| v.as_str()).ok_or_else(|| "local_path is required".to_string())?;
    let remote_path = args.get("remote_path").and_then(|v| v.as_str()).ok_or_else(|| "remote_path is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, true, false)?;
    let valid_local = ctx.validate_local_path(Some(&policy), local_path)?;
    let valid_remote = ctx.security.validate_remote_path(&policy, remote_path)?;

    sync_plan::is_safe_sync_root(&valid_local.to_string_lossy(), false).map_err(|e| e.to_string())?;
    sync_plan::is_safe_sync_root(&valid_remote, true).map_err(|e| e.to_string())?;

    let mode_str = args.get("mode").and_then(|v| v.as_str()).unwrap_or("push");
    let mode = match mode_str {
        "pull" => sync_plan::SyncPlanMode::RemoteToLocal,
        "twoway" | "two_way" => sync_plan::SyncPlanMode::TwoWay,
        "push" => sync_plan::SyncPlanMode::LocalToRemote,
        other => return Err(format!("Unknown sync mode '{other}': use push, pull or twoway")),
    };
    // Plans deletes only; firesend_sync_apply runs them only with include_deletes and its checks.
    let delete_extraneous = args.get("delete").and_then(|v| v.as_bool()).unwrap_or(false);

    let state = Arc::clone(&ctx.state);
    let prof_id = prof.id.clone();
    let valid_local_clone = valid_local.clone();
    let valid_remote_clone = valid_remote.clone();
    let jailed = policy.allowed_remote_root.is_some();

    check_on_server(ctx, &prof.id, &policy, &valid_remote, false).await?;
    let (valid_remote, local_stats, remote_stats) = tokio::task::spawn_blocking(move || {
        let cancel_flag = std::sync::atomic::AtomicBool::new(false);
        let local_stats = sync_plan::walk_local_sync(&valid_local_clone, &cancel_flag, None)?;
        let (real_root, remote_stats) =
            sync_plan::scan_remote(&state, &prof_id, &valid_remote_clone, mode, delete_extraneous, &cancel_flag, None)?;
        // Inside an allowed folder the checked spelling stays: the jail judged that one.
        Ok::<_, String>((if jailed { valid_remote_clone } else { real_root }, local_stats, remote_stats))
    })
    .await
    .map_err(|e| e.to_string())??;
    // The sync walker may enter a folder link the server reports as a folder: nothing behind one is planned.
    let remote_stats = if policy.allowed_remote_root.is_some() {
        let pool = ensure_session_pool(&ctx.state, &prof.id)?;
        let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
        let jail = RemoteJail::open(&mut stream, &policy).await?;
        let kept = match &jail {
            Some(jail) => jail.drop_linked_out(&mut stream, &valid_remote, remote_stats).await,
            None => Ok(remote_stats),
        };
        russh_pool_return_sftp(&pool, stream);
        kept?
    } else {
        remote_stats
    };
    let plan_entries = sync_plan::plan_sync_entries(&local_stats, &remote_stats, mode, delete_extraneous);
    let totals = sync_plan::compute_totals(&plan_entries);

    let plan_id = Uuid::new_v4().to_string();

    let stored = sync_plan::StoredSyncPlan {
        plan_id: plan_id.clone(),
        profile_id: prof.id.clone(),
        local_root: valid_local.clone(),
        remote_root: valid_remote.clone(),
        mode,
        delete_extraneous,
        entries: plan_entries,
        totals: totals.clone(),
        created_at: Instant::now(),
        expires_at: Instant::now() + Duration::from_secs(600),
        is_complete: false,
    };
    sync_plan::store_sync_plan(Arc::new(stored));

    let token = ctx.security.issue_confirmation_token("sync_apply", &prof.id, std::slice::from_ref(&plan_id));
    let mut totals = serde_json::to_value(totals).map_err(|e| e.to_string())?;
    if let Some(totals) = totals.as_object_mut() {
        totals.retain(|_, count| *count != 0);
    }

    Ok(json!({
        "plan_id": plan_id,
        "totals": totals,
        "confirmation_token": token
    }))
}

async fn handle_sync_apply(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    use sync_plan::SyncPlanAction as A;
    let plan_id = args.get("plan_id").and_then(|v| v.as_str()).ok_or_else(|| "plan_id is required".to_string())?;
    let token = args.get("confirmation_token").and_then(|v| v.as_str()).ok_or_else(|| "confirmation_token is required".to_string())?;
    let include_deletes = args.get("include_deletes").and_then(|v| v.as_bool()).unwrap_or(false);

    let plan = sync_plan::get_sync_plan(plan_id).ok_or_else(|| format!("Plan '{plan_id}' expired or not found"))?;
    ctx.security.verify_confirmation_token(token, "sync_apply", &plan.profile_id, &[plan_id.to_string()])?;

    let policy = security::get_profile_policy(&ctx.state.db_path, &plan.profile_id);
    // The same check as firesend_upload / firesend_download for this connection.
    ctx.security.check_profile_access(&policy, false, false)?;
    let roots = ctx.local_roots(Some(&policy))?;

    let local_deletes = plan.mode == sync_plan::SyncPlanMode::RemoteToLocal;
    let mut selected = Vec::new();
    let mut deletes = Vec::new();
    let mut skipped_deletes = Vec::new();
    for e in &plan.entries {
        match e.action {
            A::UploadNew | A::UploadNewer | A::DownloadNew | A::DownloadNewer => selected.push(e.id.clone()),
            A::DeleteExtraneous => {
                if include_deletes {
                    deletes.push(e);
                } else {
                    skipped_deletes.push(json!({ "relative_path": e.relative_path, "reason": SYNC_DELETE_NOT_REQUESTED }));
                }
            }
            A::Conflict | A::Identical | A::Skipped { .. } => {}
        }
    }

    // Every delete check runs before anything is queued or deleted.
    if !deletes.is_empty() {
        if local_deletes {
            require_local_delete_allowed(ctx)?;
            if !cfg!(any(windows, target_os = "linux")) {
                return Err(SYNC_LOCAL_DELETE_NO_RECYCLE_BIN.to_string());
            }
            for e in &deletes {
                ctx.validate_local_path(Some(&policy), &plan.local_root.join(&e.relative_path).to_string_lossy())?;
            }
        } else {
            ctx.security.check_profile_access(&policy, false, true)?;
            let mut paths = Vec::with_capacity(deletes.len());
            for e in &deletes {
                paths.push(ctx.security.validate_remote_path(&policy, &sync_plan::posix_join(&plan.remote_root, &e.relative_path))?);
            }
            if policy.allowed_remote_root.is_some() {
                let pool = ensure_session_pool(&ctx.state, &plan.profile_id)?;
                let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
                if let Some(jail) = RemoteJail::open(&mut stream, &policy).await? {
                    for path in &paths {
                        jail.check(&mut stream, path).await?;
                    }
                }
                russh_pool_return_sftp(&pool, stream);
            }
        }
    }
    let confirm_deletes = !deletes.is_empty();
    selected.extend(deletes.iter().map(|e| e.id.clone()));
    let conflicts = plan.totals.conflict_count;
    let skipped_total = skipped_deletes.len();
    skipped_deletes.truncate(NAMED);

    if selected.is_empty() {
        return Ok(json!({
            "status": "nothing_to_do",
            "conflicts_not_applied": conflicts,
            "skipped_deletes_total": (skipped_total > NAMED).then_some(skipped_total),
            "skipped_deletes": skipped_deletes
        }));
    }

    let observer = transfer_observer(ctx);
    let res = sync_plan::sync_apply_core_with_mcp_roots(
        Arc::clone(&ctx.state),
        observer,
        sync_plan::SyncApplyInput {
            plan_id: plan_id.to_string(),
            selected_entry_ids: selected,
            options: Some(sync_plan::SyncApplyOptions { delete_extraneous: None, confirm_deletes: Some(confirm_deletes) }),
        },
        Some(roots),
    ).await?;

    let mut data = match (res.ok, res.data) {
        (true, Some(data)) => data,
        _ => return Err(res.error.unwrap_or_else(|| "Sync apply failed".to_string())),
    };
    // An assistant pays for every line: only what did not go as planned is named, the rest is counted.
    data.results.retain(|r| !matches!(r.status.as_str(), "queued" | "deleted"));
    let results_total = data.results.len();
    data.results.truncate(NAMED);
    let results: Vec<Value> =
        data.results.iter().map(|r| json!({ "relativePath": r.relative_path, "status": r.status, "message": r.message })).collect();
    Ok(json!({
        "status": "applied",
        "queued_transfers": data.queued_transfers,
        "deleted_entries": data.deleted_entries,
        "stale_entries": data.stale_entries,
        "conflicts_not_applied": conflicts,
        "skipped_deletes_total": (skipped_total > NAMED).then_some(skipped_total),
        "skipped_deletes": skipped_deletes,
        "results_total": results_total,
        "results": results
    }))
}

const SYNC_DELETE_NOT_REQUESTED: &str = "delete not requested (include_deletes is false)";
const SYNC_LOCAL_DELETE_NO_RECYCLE_BIN: &str =
    "Local sync deletes from AI assistants go to the Recycle Bin (Windows) or the Trash (Linux), which this OS does not have; nothing was queued or deleted. Run the sync without include_deletes.";

async fn handle_archive_inspect(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let limit = page_size(args, 100, 500);
    if let Some(page) = cached_page(ctx, args, "entries", limit)? {
        return Ok(page);
    }
    let path = args.get("path").and_then(|v| v.as_str()).ok_or_else(|| "path is required".to_string())?;
    let validated = ctx.validate_local_path(None, path)?;
    let guard = ctx.local_guard(None)?;

    let state = Arc::clone(&ctx.state);
    let req = ArchiveOpenRequest { profile_id: None,
        source: "local".to_string(),
        path: validated.to_string_lossy().to_string(),
    };
    let res = tokio::task::spawn_blocking(move || crate::archive::open_archive_checked(&state, req, Some(&guard)))
        .await
        .map_err(|e| e.to_string())?;
    let archive = res.data.ok_or_else(|| res.error.unwrap_or_else(|| "Failed to inspect archive".to_string()))?;
    let entries: Vec<Value> = archive
        .entries
        .iter()
        .map(|e| json!({ "path": e.path, "type": e.entry_type, "size": e.size, "mtime": e.modified }))
        .collect();
    let summary = json!({
        "archive_kind": archive.archive_kind,
        "total_bytes": archive.entries.iter().map(|e| e.size).sum::<u64>(),
        "message": archive.message
    });
    Ok(first_page(ctx, args, "entries", summary, entries, limit))
}

async fn handle_archive_extract(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let archive_path = args.get("archive_path").and_then(|v| v.as_str()).ok_or_else(|| "archive_path is required".to_string())?;
    let dest_dir = args.get("destination_dir").and_then(|v| v.as_str()).ok_or_else(|| "destination_dir is required".to_string())?;

    let val_archive = ctx.validate_local_path(None, archive_path)?;
    let val_dest = ctx.validate_local_path(None, dest_dir)?;
    let guard = ctx.local_guard(None)?;

    let state = Arc::clone(&ctx.state);
    let overwrite = args.get("overwrite").and_then(Value::as_bool);
    let req = ArchiveExtractRequest { profile_id: None,
        source: "local".to_string(),
        path: val_archive.to_string_lossy().to_string(),
        entries: Vec::new(),
        destination_source: "local".to_string(),
        destination: val_dest.to_string_lossy().to_string(),
        overwrite,
    };
    tokio::task::spawn_blocking(move || {
        let (payload, skipped) = crate::archive::extract_archive_checked(&state, req, Some(&guard))?;
        Ok(json!({ "extracted": payload.extracted, "skipped": first_names(skipped) }))
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn handle_archive_create(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let archive_path = args.get("archive_path").and_then(|v| v.as_str()).ok_or_else(|| "archive_path is required".to_string())?;
    let source_paths = args.get("source_paths").and_then(|v| v.as_array()).ok_or_else(|| "source_paths is required".to_string())?;

    let val_archive = ctx.validate_local_path(None, archive_path)?;
    let mut sources = Vec::new();
    for s in source_paths {
        if let Some(s_str) = s.as_str() {
            let val_s = ctx.validate_local_path(None, s_str)?;
            sources.push(val_s.to_string_lossy().to_string());
        }
    }
    let guard = ctx.local_guard(None)?;

    let state = Arc::clone(&ctx.state);
    let overwrite = args.get("overwrite").and_then(Value::as_bool);
    let req = ArchiveCreateRequest {
        source: "local".to_string(),
        source_paths: sources,
        destination_source: "local".to_string(),
        archive_path: val_archive.to_string_lossy().to_string(),
        overwrite,
        profile_id: None,
    };
    tokio::task::spawn_blocking(move || {
        let (payload, skipped) = crate::archive::create_archive_checked(&state, req, Some(&guard))?;
        Ok(json!({ "bytes_written": payload.bytes_written, "skipped": first_names(skipped) }))
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn handle_exec_preview(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args.get("profile_id").and_then(|v| v.as_str()).ok_or_else(|| "profile_id is required".to_string())?;
    args.get("command").and_then(|v| v.as_str()).ok_or_else(|| "command is required".to_string())?;

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    let refusal = exec_refusal(ctx, &prof, &policy).err();
    Ok(json!({ "allow_remote_exec": refusal.is_none(), "reason": refusal }))
}

/// A command can change anything on the server, so it needs a connection that may write (not Disabled or
/// ReadOnly) and allow_remote_exec. firesend_exec_preview reports the same answer.
fn exec_refusal(ctx: &McpServerContext, prof: &ProfileRecord, policy: &security::ProfileMcpPolicy) -> Result<(), String> {
    ctx.security.check_profile_access(policy, false, false)?;
    if !prof.allow_remote_exec {
        return Err(format!("Remote execution is disabled for profile '{}' (allow_remote_exec = false)", prof.name));
    }
    Ok(())
}

async fn handle_exec_command(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args.get("profile_id").and_then(|v| v.as_str()).ok_or_else(|| "profile_id is required".to_string())?;
    let command = args.get("command").and_then(|v| v.as_str()).ok_or_else(|| "command is required".to_string())?;
    let cwd = args.get("cwd").and_then(|v| v.as_str()).unwrap_or(".");

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    exec_refusal(ctx, &prof, &security::get_profile_policy(&ctx.state.db_path, &prof.id))?;

    let pool = ensure_session_pool(&ctx.state, &prof.id)?;
    let res = crate::russh_client::russh_remote_exec(&pool, cwd, command).await.map_err(|e| e.to_string())?;

    let (output, left_out) = last_part(&res.output, 32 * 1024);
    Ok(json!({ "exit_code": res.exit_code, "output": output, "output_bytes_left_out": (left_out > 0).then_some(left_out) }))
}

/// The end of a long output, where the result of a command is, and how many bytes come before it.
fn last_part(output: &str, max: usize) -> (&str, usize) {
    let mut start = output.len().saturating_sub(max);
    while !output.is_char_boundary(start) {
        start += 1;
    }
    (&output[start..], start)
}

async fn handle_create_sandbox(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args.get("profile_id").and_then(|v| v.as_str()).ok_or_else(|| "profile_id is required".to_string())?;
    let name_prefix = args.get("name").and_then(|v| v.as_str()).unwrap_or("sandbox");

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, false, false)?;

    let base = if prof.default_remote_path.is_empty() { "/tmp" } else { prof.default_remote_path.as_str() };
    let sandbox_id = Uuid::new_v4().to_string();
    let sandbox_path = format!("{}/.firesend-sbx-{}-{}", base.trim_end_matches('/'), name_prefix, &sandbox_id[..8]);
    let valid_path = ctx.security.validate_remote_path(&policy, &sandbox_path)?;

    let pool = ensure_session_pool(&ctx.state, &prof.id)?;
    let mut stream = russh_pool_open_sftp(&pool).await.map_err(|e| e.to_string())?;
    let (parent, name) = match valid_path.rsplit_once('/') {
        Some((p, n)) => (p, n),
        None => (".", valid_path.as_str()),
    };
    remote_jail::check_path(&mut stream, &policy, &valid_path, true).await?;
    russh_remote_mkdir(&mut stream, parent, name).await?;
    russh_pool_return_sftp(&pool, stream);

    notify_gui_directory_mutated(ctx, &prof.id, &valid_path);

    Ok(json!({ "remote_path": valid_path }))
}

async fn handle_acquire_lease(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let id_or_name = args.get("profile_id").and_then(|v| v.as_str()).ok_or_else(|| "profile_id is required".to_string())?;
    let path = args.get("path").and_then(|v| v.as_str()).ok_or_else(|| "path is required".to_string())?;
    let holder = args.get("holder").and_then(|v| v.as_str()).ok_or_else(|| "holder is required".to_string())?;
    let ttl_seconds = args.get("ttl_seconds").and_then(|v| v.as_u64()).unwrap_or(300);

    let prof = security::resolve_profile(&ctx.state.db_path, id_or_name)?;
    let policy = security::get_profile_policy(&ctx.state.db_path, &prof.id);
    ctx.security.check_profile_access(&policy, true, false)?;
    let valid_remote = ctx.security.validate_remote_path(&policy, path)?;

    let lease = ctx.lease_manager.acquire(&prof.id, &valid_remote, holder, ttl_seconds)?;

    Ok(json!({ "lease": { "lease_id": lease.lease_id, "expires_at": lease.expires_at } }))
}

async fn handle_release_lease(ctx: &Arc<McpServerContext>, args: &Value) -> Result<Value, String> {
    let lease_id = args.get("lease_id").and_then(|v| v.as_str());
    let asked = args.get("profile_id").and_then(|v| v.as_str()).filter(|_| lease_id.is_none());
    let profile = asked.map(|id_or_name| security::resolve_profile(&ctx.state.db_path, id_or_name)).transpose()?;
    let path = args.get("path").and_then(|v| v.as_str());
    let holder = args.get("holder").and_then(|v| v.as_str());

    let released = ctx.lease_manager.release(lease_id, profile.as_ref().map(|p| p.id.as_str()), path, holder)?;
    Ok(json!({ "released": released }))
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pat = pattern.to_lowercase();
    let txt = text.to_lowercase();

    if pat == "*" {
        return true;
    }
    if !pat.contains('*') {
        return txt.contains(&pat);
    }

    let parts: Vec<&str> = pat.split('*').collect();
    let mut cur_idx = 0;

    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 && !pat.starts_with('*') {
            if !txt.starts_with(part) {
                return false;
            }
            cur_idx = part.len();
        } else if i == parts.len() - 1 && !pat.ends_with('*') {
            return txt[cur_idx..].ends_with(part);
        } else {
            match txt[cur_idx..].find(part) {
                Some(pos) => cur_idx += pos + part.len(),
                None => return false,
            }
        }
    }
    true
}

#[cfg(test)]
mod app_wide_local_root_tests {
    use super::*;
    use crate::mcp::security::{McpGlobalPolicy, ProfileMcpPolicy};
    use std::path::{Path, PathBuf};

    const LIMIT: &str = "app-wide MCP folder limit";

    struct Fixture {
        _base: crate::test_dir::TestDir,
        ctx: Arc<McpServerContext>,
        allowed: PathBuf,
        outside: PathBuf,
    }

    /// base/allowed (the app-wide root, with in.txt and shared/) and base/outside (with out.txt).
    fn fixture() -> Fixture {
        let base = crate::test_dir::tempdir().unwrap();
        let allowed = base.path().join("allowed");
        let outside = base.path().join("outside");
        std::fs::create_dir_all(allowed.join("shared")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(allowed.join("in.txt"), b"inside").unwrap();
        std::fs::write(allowed.join("shared").join("both.txt"), b"both").unwrap();
        std::fs::write(outside.join("out.txt"), b"outside").unwrap();
        let state = crate::mcp::create_headless_app_state(base.path().join("mcp.sqlite"));
        let ctx = Arc::new(McpServerContext::new(state, None));
        Fixture { _base: base, ctx, allowed, outside }
    }

    fn set_app_root(ctx: &McpServerContext, root: Option<&Path>) {
        set_policy(ctx, root, false);
    }

    fn set_policy(ctx: &McpServerContext, root: Option<&Path>, allow_local_delete: bool) {
        let policy = McpGlobalPolicy { allowed_local_root: root.map(|r| r.to_string_lossy().into_owned()), allow_local_delete, ..Default::default() };
        security::set_global_policy(&ctx.state.db_path, &policy).unwrap();
    }

    fn s(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    async fn call(ctx: &Arc<McpServerContext>, tool: &str, args: Value) -> Result<Value, String> {
        dispatch_tool_call(ctx, tool, &args).await
    }

    fn assert_refused(res: Result<Value, String>, what: &str) {
        match res {
            Err(e) => assert!(e.contains(LIMIT), "{what}: wrong refusal: {e}"),
            Ok(v) => panic!("{what}: should be refused, got {v}"),
        }
    }

    #[test]
    fn every_local_tool_path_goes_through_the_context_check() {
        let src = include_str!("tools.rs");
        let needle = ["security", ".validate_local_path("].concat();
        assert!(!src.contains(&needle), "a tool bypasses the app-wide root");
    }

    #[tokio::test]
    async fn local_tools_refuse_paths_outside_the_app_wide_root_and_allow_inside() {
        let f = fixture();
        let ctx = &f.ctx;
        set_app_root(ctx, Some(&f.allowed));
        let (inside, outside) = (f.allowed.join("in.txt"), f.outside.join("out.txt"));

        // list / search / stat
        assert!(call(ctx, "firesend_list_local_dir", json!({ "path": s(&f.allowed) })).await.is_ok());
        assert_refused(call(ctx, "firesend_list_local_dir", json!({ "path": s(&f.outside) })).await, "list");
        assert_refused(
            call(ctx, "firesend_list_local_dir", json!({ "path": s(&f.allowed.join("..").join("outside")) })).await,
            "list via ..",
        );
        assert!(call(ctx, "firesend_search_files", json!({ "location": "local", "pattern": "in", "root_path": s(&f.allowed) })).await.is_ok());
        assert_refused(
            call(ctx, "firesend_search_files", json!({ "location": "local", "pattern": "out", "root_path": s(&f.outside) })).await,
            "search",
        );
        assert!(call(ctx, "firesend_stat_path", json!({ "path": s(&inside) })).await.is_ok());
        assert_refused(call(ctx, "firesend_stat_path", json!({ "path": s(&outside) })).await, "stat");

        // rename: both ends must be inside
        let renamed = f.allowed.join("renamed.txt");
        let rename = |from: &Path, to: &Path| json!({ "items": [{ "from": s(from), "to": s(to) }] });
        assert_refused(call(ctx, "firesend_rename_batch", rename(&inside, &f.outside.join("moved.txt"))).await, "rename out");
        assert_refused(call(ctx, "firesend_rename_batch", rename(&outside, &renamed)).await, "rename in");
        assert!(inside.exists() && outside.exists(), "refused renames touch nothing");
        assert!(call(ctx, "firesend_rename_batch", rename(&inside, &renamed)).await.is_ok());
        assert!(renamed.exists());

        // delete to the Recycle Bin (switch on): an inside path passes the path check and stops at the token, never deleting
        set_policy(ctx, Some(&f.allowed), true);
        let del = |p: &Path| json!({ "paths": [s(p)], "confirmation_token": "0.bad" });
        assert_refused(call(ctx, "firesend_delete_local_recycle", del(&outside)).await, "delete");
        let err = call(ctx, "firesend_delete_local_recycle", del(&renamed)).await.unwrap_err();
        assert!(err.to_lowercase().contains("confirmation token"), "inside path should reach the token check: {err}");
        assert!(outside.exists() && renamed.exists());

        // archives: create, inspect, extract
        let zip_in = f.allowed.join("a.zip");
        let create = |archive: &Path, src: &Path| json!({ "archive_path": s(archive), "source_paths": [s(src)] });
        assert_refused(call(ctx, "firesend_archive_create", create(&f.outside.join("b.zip"), &renamed)).await, "create to outside");
        assert_refused(call(ctx, "firesend_archive_create", create(&zip_in, &outside)).await, "create from outside");
        assert!(!zip_in.exists() && !f.outside.join("b.zip").exists());
        call(ctx, "firesend_archive_create", create(&zip_in, &renamed)).await.expect("create inside");
        assert!(call(ctx, "firesend_archive_inspect", json!({ "path": s(&zip_in) })).await.is_ok());
        // An archive of 100,000 files came back in one answer: now in pages.
        let many = f.allowed.join("many");
        std::fs::create_dir(&many).unwrap();
        for n in 0..250 {
            std::fs::write(many.join(format!("{n:03}.txt")), b"x").unwrap();
        }
        let zip_many = f.allowed.join("many.zip");
        call(ctx, "firesend_archive_create", create(&zip_many, &many)).await.expect("create");
        let mut args = json!({ "path": s(&zip_many) });
        let (mut names, mut pages) = (std::collections::HashSet::new(), 0);
        loop {
            let page = call(ctx, "firesend_archive_inspect", args.clone()).await.unwrap();
            assert!(page["entries"].as_array().unwrap().len() <= 100 && page["total_count"] == 251, "{page}");
            names.extend(page["entries"].as_array().unwrap().iter().map(|e| e["path"].to_string()));
            pages += 1;
            let Some(next) = page["next_cursor"].as_str() else { break };
            args["cursor"] = json!(next);
        }
        assert_eq!((names.len(), pages), (251, 3));
        std::fs::copy(&zip_in, f.outside.join("c.zip")).unwrap();
        assert_refused(call(ctx, "firesend_archive_inspect", json!({ "path": s(&f.outside.join("c.zip")) })).await, "inspect");
        let extract = |archive: &Path, dest: &Path| json!({ "archive_path": s(archive), "destination_dir": s(dest) });
        assert_refused(call(ctx, "firesend_archive_extract", extract(&zip_in, &f.outside.join("x"))).await, "extract to outside");
        assert_refused(call(ctx, "firesend_archive_extract", extract(&f.outside.join("c.zip"), &f.allowed.join("x"))).await, "extract from outside");
        assert!(!f.outside.join("x").exists());
        call(ctx, "firesend_archive_extract", extract(&zip_in, &f.allowed.join("x"))).await.expect("extract inside");
    }

    fn recycle_args(paths: &[&Path], token: &str) -> Value {
        json!({ "paths": paths.iter().map(|p| s(p)).collect::<Vec<_>>(), "confirmation_token": token })
    }

    #[tokio::test]
    async fn delete_local_preview_counts_and_issues_the_token_the_recycle_tool_needs() {
        let f = fixture();
        let ctx = &f.ctx;
        set_app_root(ctx, Some(&f.allowed));
        let doomed = f.allowed.join("doomed.txt");
        let keep = f.allowed.join("in.txt");
        std::fs::write(&doomed, b"12345").unwrap();
        let preview = |paths: Vec<String>| call(ctx, "firesend_delete_local_preview", json!({ "paths": paths }));

        // Off by default: both tools refuse before any path or token check, and nothing moves.
        assert_eq!(preview(vec![s(&doomed)]).await.unwrap_err(), LOCAL_DELETE_OFF);
        let forged = ctx.security.issue_confirmation_token("delete_local_recycle", "local", &[s(&doomed)]);
        assert_eq!(call(ctx, "firesend_delete_local_recycle", recycle_args(&[&doomed], &forged)).await.unwrap_err(), LOCAL_DELETE_OFF);
        assert_eq!(preview(vec![s(&f.outside.join("out.txt"))]).await.unwrap_err(), LOCAL_DELETE_OFF, "refused before the path check");
        assert!(doomed.exists());
        set_policy(ctx, Some(&f.allowed), true);

        // A folder is walked: shared/ (1 folder) + both.txt (4 B), plus doomed.txt (5 B).
        let counted = preview(vec![s(&f.allowed.join("shared")), s(&doomed)]).await.unwrap();
        assert_eq!(counted["total_files"], 2);
        assert_eq!(counted["total_dirs"], 1);
        assert_eq!(counted["total_bytes"], 9);
        assert_eq!(counted["expires_in_seconds"], security::CONFIRMATION_TOKEN_TTL_SECS);

        let missing = f.allowed.join("missing.txt");
        let err = preview(vec![s(&missing)]).await.unwrap_err();
        assert!(err.contains("Path not found") && err.contains(&s(&missing)), "{err}");
        assert_refused(preview(vec![s(&f.outside.join("out.txt"))]).await, "preview outside");

        let issued = preview(vec![s(&doomed)]).await.unwrap();
        assert_eq!(issued["paths"], Value::Null, "nothing is repeated");
        let roundabout = f.allowed.join("shared").join("..").join("doomed.txt");
        assert_eq!(preview(vec![s(&roundabout)]).await.unwrap()["paths"], json!([s(&doomed)]), "another spelling is named");
        let token = issued["confirmation_token"].as_str().unwrap().to_string();

        // The token is bound to the exact path list.
        for (paths, what) in [(vec![keep.as_path()], "other path"), (vec![doomed.as_path(), keep.as_path()], "longer list")] {
            let err = call(ctx, "firesend_delete_local_recycle", recycle_args(&paths, &token)).await.unwrap_err();
            assert!(err.contains("mismatch"), "{what}: {err}");
        }
        let mut tampered = token.clone();
        let last = if tampered.ends_with('0') { "1" } else { "0" };
        tampered.replace_range(tampered.len() - 1.., last);
        let err = call(ctx, "firesend_delete_local_recycle", recycle_args(&[&doomed], &tampered)).await.unwrap_err();
        assert!(err.contains("mismatch"), "tampered: {err}");
        let expired = ctx.security.issue_confirmation_token_expiring_at("delete_local_recycle", "local", &[s(&doomed)], 1);
        let err = call(ctx, "firesend_delete_local_recycle", recycle_args(&[&doomed], &expired)).await.unwrap_err();
        assert!(err.contains("expired"), "expired: {err}");
        assert!(doomed.exists() && keep.exists(), "refused tokens delete nothing");

        // Turned off again: the still-valid token is refused.
        set_policy(ctx, Some(&f.allowed), false);
        assert_eq!(call(ctx, "firesend_delete_local_recycle", recycle_args(&[&doomed], &token)).await.unwrap_err(), LOCAL_DELETE_OFF);
        assert!(doomed.exists());
        // An unreadable saved policy refuses too (fail closed).
        crate::app_db::set_setting_json(&ctx.state.db_path, "mcp_global_policy", "{not json").unwrap();
        let err = call(ctx, "firesend_delete_local_recycle", recycle_args(&[&doomed], &token)).await.unwrap_err();
        assert!(err.contains("cannot be read"), "{err}");
        assert!(doomed.exists());
        set_policy(ctx, Some(&f.allowed), true);

        let res = call(ctx, "firesend_delete_local_recycle", recycle_args(&[&doomed], &token)).await;
        #[cfg(windows)]
        {
            assert_eq!(res.expect("recycle with the preview token")["status"], "moved_to_recycle_bin");
            assert!(!doomed.exists() && keep.exists());
        }
        #[cfg(target_os = "linux")]
        {
            assert_eq!(res.expect("trash with the preview token")["status"], "moved_to_recycle_bin");
            assert!(!doomed.exists() && keep.exists());
            let moved = crate::sync_plan::linux_trash_tests::trashed(&doomed).expect("in the test Trash");
            assert_eq!(std::fs::read(moved).unwrap(), b"12345");
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            // Past the token check the Recycle Bin call itself refuses off Windows and Linux.
            assert!(res.unwrap_err().contains("only supported on Windows"));
            assert!(doomed.exists());
        }
    }

    #[tokio::test]
    async fn a_junction_inside_the_app_wide_root_cannot_reach_outside() {
        let f = fixture();
        let ctx = &f.ctx;
        set_app_root(ctx, Some(&f.allowed));
        let link = f.allowed.join("escape");
        crate::mcp::security::tests::make_dir_link(&link, &f.outside);

        assert_refused(call(ctx, "firesend_list_local_dir", json!({ "path": s(&link) })).await, "list junction");
        assert_refused(call(ctx, "firesend_stat_path", json!({ "path": s(&link.join("out.txt")) })).await, "stat via junction");
        assert_refused(
            call(ctx, "firesend_archive_create", json!({ "archive_path": s(&link.join("new.zip")), "source_paths": [s(&f.allowed.join("in.txt"))] })).await,
            "write via junction",
        );
        assert!(!f.outside.join("new.zip").exists());
    }

    #[tokio::test]
    async fn unset_root_keeps_todays_behaviour_and_changes_apply_at_once() {
        let f = fixture();
        let ctx = &f.ctx;
        let list_outside = || call(ctx, "firesend_list_local_dir", json!({ "path": s(&f.outside) }));

        assert!(list_outside().await.is_ok(), "no limit by default");
        assert!(call(ctx, "firesend_stat_path", json!({ "path": s(&f.outside.join("out.txt")) })).await.is_ok());
        set_app_root(ctx, Some(&f.allowed));
        assert_refused(list_outside().await, "same context after set");
        set_app_root(ctx, None);
        assert!(list_outside().await.is_ok(), "clearing lifts the limit");
    }

    #[tokio::test]
    async fn connection_tools_need_the_path_inside_both_roots() {
        let f = fixture();
        let ctx = &f.ctx;
        let db = &ctx.state.db_path;
        crate::app_db::save_profile(
            db,
            &crate::models::ProfileInput {
                id: Some("p1".into()),
                name: "Server".into(),
                host: "192.0.2.1".into(),
                port: 22,
                username: "u".into(),
                auth_kind: "password".into(),
                default_remote_path: "/".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let profile_root = |root: &Path| {
            let policy = ProfileMcpPolicy { allowed_local_root: Some(s(root)), ..Default::default() };
            security::set_profile_policy(db, "p1", &policy).unwrap();
            policy
        };
        set_app_root(ctx, Some(&f.allowed));
        let upload = |p: &Path| json!({ "profile_id": "p1", "local_path": s(p), "remote_path": "/up" });
        let download = |p: &Path| json!({ "profile_id": "p1", "remote_path": "/f", "local_destination": s(p) });
        let sync = |p: &Path| json!({ "profile_id": "p1", "local_path": s(p), "remote_path": "/srv/data" });

        // Profile root wider than the app-wide root: the app-wide root still refuses.
        let wide = profile_root(f.allowed.parent().unwrap());
        assert_refused(call(ctx, "firesend_upload", upload(&f.outside.join("out.txt"))).await, "upload");
        assert_refused(call(ctx, "firesend_download", download(&f.outside)).await, "download");
        assert_refused(call(ctx, "firesend_sync_preview", sync(&f.outside)).await, "sync preview");
        assert!(ctx.validate_local_path(Some(&wide), &s(&f.allowed.join("in.txt"))).is_ok());

        // Profile root narrower: the profile root still refuses what the app-wide root allows.
        let narrow = profile_root(&f.allowed.join("shared"));
        for res in [
            call(ctx, "firesend_upload", upload(&f.allowed.join("in.txt"))).await,
            call(ctx, "firesend_download", download(&f.allowed)).await,
            call(ctx, "firesend_sync_preview", sync(&f.allowed)).await,
        ] {
            let err = res.unwrap_err();
            assert!(err.contains("local chroot jail"), "profile root must refuse: {err}");
        }
        // Inside both passes (checked at the shared check so no transfer is queued).
        assert!(ctx.validate_local_path(Some(&narrow), &s(&f.allowed.join("shared").join("both.txt"))).is_ok());
    }
}

#[cfg(test)]
mod sync_apply_tests {
    use super::*;
    use crate::mcp::security::{McpAccessMode, McpGlobalPolicy, McpLocalRoots, ProfileMcpPolicy};
    use crate::sync_plan::{SyncEntryType, SyncPlanAction, SyncPlanEntry, SyncPlanMode, SyncPlanTotals, StoredSyncPlan};
    use std::path::{Path, PathBuf};

    struct Fixture {
        ctx: Arc<McpServerContext>,
        root: PathBuf,
        refs: usize,
        _server: crate::viewer::tests::live::Server,
        _base: crate::test_dir::TestDir,
    }

    /// Round 39 item 11: transfers this test queued stop before the folder with the database is deleted.
    impl Drop for Fixture {
        fn drop(&mut self) {
            crate::test_dir::stop_transfers(&self.ctx.state, self.refs);
        }
    }

    /// base/root is the app-wide MCP folder and the sync root (with up.txt and gone.txt); profile "p1" is a test server
    /// whose /srv/data holds new.txt and old.txt.
    fn fixture(mode: McpAccessMode, allow_local_delete: bool) -> Fixture {
        let base = crate::test_dir::tempdir().unwrap();
        let root = base.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("up.txt"), b"upload me").unwrap();
        std::fs::write(root.join("gone.txt"), b"extraneous").unwrap();
        let served = base.path().join("server");
        std::fs::create_dir_all(served.join("srv/data")).unwrap();
        for name in ["new.txt", "old.txt"] {
            std::fs::write(served.join("srv/data").join(name), b"on the server").unwrap();
        }
        let server = crate::viewer::tests::live::start_server(&served, &[]);
        let state = crate::mcp::create_headless_app_state(base.path().join("mcp.sqlite"));
        crate::viewer::tests::live::connect(&state, "p1", server.1);
        let ctx = Arc::new(McpServerContext::new(state, None));
        let db = &ctx.state.db_path;
        security::set_profile_policy(db, "p1", &ProfileMcpPolicy { access_mode: mode, ..Default::default() }).unwrap();
        let global = McpGlobalPolicy { allowed_local_root: Some(root.to_string_lossy().into_owned()), allow_local_delete, ..Default::default() };
        security::set_global_policy(db, &global).unwrap();
        let refs = Arc::strong_count(&ctx.state);
        Fixture { _base: base, _server: server, ctx, root, refs }
    }

    fn entry(id: &str, rel: &str, action: SyncPlanAction, entry_type: SyncEntryType) -> SyncPlanEntry {
        SyncPlanEntry {
            id: id.into(),
            relative_path: rel.into(),
            action_kind: format!("{action:?}"),
            action,
            skip_reason: None,
            conflict_reason: None,
            entry_type,
            local_size: None,
            local_mtime: None,
            remote_size: None,
            remote_mtime: None,
            selected: true,
        }
    }

    /// Stores a plan and returns (plan_id, token).
    fn store(f: &Fixture, mode: SyncPlanMode, entries: Vec<SyncPlanEntry>) -> (String, String) {
        let plan_id = Uuid::new_v4().to_string();
        sync_plan::store_sync_plan(Arc::new(StoredSyncPlan {
            plan_id: plan_id.clone(),
            profile_id: "p1".into(),
            local_root: f.root.clone(),
            remote_root: "/srv/data".into(),
            mode,
            delete_extraneous: true,
            totals: SyncPlanTotals::default(),
            entries,
            created_at: Instant::now(),
            expires_at: Instant::now() + Duration::from_secs(600),
            is_complete: true,
        }));
        let token = f.ctx.security.issue_confirmation_token("sync_apply", "p1", std::slice::from_ref(&plan_id));
        (plan_id, token)
    }

    async fn apply(f: &Fixture, plan_id: &str, token: &str, include_deletes: bool) -> Result<Value, String> {
        let args = json!({ "plan_id": plan_id, "confirmation_token": token, "include_deletes": include_deletes });
        dispatch_tool_call(&f.ctx, "firesend_sync_apply", &args).await
    }

    fn queued(f: &Fixture) -> Vec<crate::models::TransferListItem> {
        crate::app_db::list_transfers(&f.ctx.state.db_path).unwrap()
    }

    fn assert_nothing_queued(f: &Fixture, what: &str) {
        assert!(queued(f).is_empty(), "{what}: nothing may be queued");
    }

    #[tokio::test]
    async fn a_long_sync_is_answered_with_its_first_lines_and_the_count() {
        let f = fixture(McpAccessMode::FullAccess, true);
        let mut entries: Vec<_> = (0..250)
            .map(|n| entry(&format!("e{n}"), &format!("missing{n}.txt"), SyncPlanAction::UploadNew, SyncEntryType::File))
            .collect();
        entries.insert(0, entry("up", "up.txt", SyncPlanAction::UploadNew, SyncEntryType::File));
        let (plan, token) = store(&f, SyncPlanMode::LocalToRemote, entries);
        let out = apply(&f, &plan, &token, false).await.unwrap();
        assert_eq!((out["queued_transfers"].clone(), out["results_total"].clone()), (json!(1), json!(250)), "{out}");
        let listed = out["results"].as_array().unwrap();
        assert!(listed.len() == NAMED && listed.iter().all(|r| r["status"] != "queued"), "only what went wrong is named");
    }

    #[tokio::test]
    async fn the_plans_transfers_are_queued_with_the_mcp_roots_and_deletes_are_skipped_by_default() {
        let f = fixture(McpAccessMode::FullAccess, true);
        let roots = McpLocalRoots { profile_root: None, app_root: Some(f.root.to_string_lossy().into_owned()) };

        let (push, token) = store(&f, SyncPlanMode::LocalToRemote, vec![
            entry("up", "up.txt", SyncPlanAction::UploadNew, SyncEntryType::File),
            entry("del", "old.txt", SyncPlanAction::DeleteExtraneous, SyncEntryType::File),
            entry("c", "both.txt", SyncPlanAction::Conflict, SyncEntryType::File),
        ]);
        let out = apply(&f, &push, &token, false).await.unwrap();
        assert_eq!(out["status"], "applied", "{out}");
        assert_eq!(out["queued_transfers"], 1, "{out}");
        assert_eq!(out["deleted_entries"], 0, "{out}");
        assert_eq!(out["skipped_deletes"][0]["relative_path"], "old.txt", "{out}");
        assert_eq!(out["skipped_deletes"][0]["reason"], SYNC_DELETE_NOT_REQUESTED);

        let (pull, token) = store(&f, SyncPlanMode::RemoteToLocal, vec![
            entry("down", "new.txt", SyncPlanAction::DownloadNew, SyncEntryType::File),
            entry("del", "gone.txt", SyncPlanAction::DeleteExtraneous, SyncEntryType::File),
        ]);
        let out = apply(&f, &pull, &token, false).await.unwrap();
        assert_eq!(out["queued_transfers"], 1, "{out}");
        assert!(f.root.join("gone.txt").exists(), "a skipped local delete must leave the file alone");

        let items = queued(&f);
        assert_eq!(items.len(), 2, "one upload and one download");
        for item in &items {
            let stored = crate::app_db::get_transfer_mcp_roots(&f.ctx.state.db_path, &item.id).unwrap();
            assert_eq!(stored.as_ref(), Some(&roots), "{} {} must carry the MCP roots", item.direction, item.name);
        }
        let mut dirs: Vec<&str> = items.iter().map(|i| i.direction.as_str()).collect();
        dirs.sort();
        assert_eq!(dirs, ["down", "up"]);
    }

    #[tokio::test]
    async fn include_deletes_without_the_access_mode_or_the_switch_is_refused_and_queues_nothing() {
        let f = fixture(McpAccessMode::ReadWriteNoDelete, false);
        let (push, token) = store(&f, SyncPlanMode::LocalToRemote, vec![
            entry("up", "up.txt", SyncPlanAction::UploadNew, SyncEntryType::File),
            entry("del", "old.txt", SyncPlanAction::DeleteExtraneous, SyncEntryType::File),
        ]);
        let err = apply(&f, &push, &token, true).await.unwrap_err();
        assert!(err.contains("ReadWriteNoDelete"), "remote deletes need the access mode: {err}");
        assert_nothing_queued(&f, "remote delete refused");

        let (pull, token) = store(&f, SyncPlanMode::RemoteToLocal, vec![
            entry("down", "new.txt", SyncPlanAction::DownloadNew, SyncEntryType::File),
            entry("del", "gone.txt", SyncPlanAction::DeleteExtraneous, SyncEntryType::File),
        ]);
        let err = apply(&f, &pull, &token, true).await.unwrap_err();
        assert_eq!(err, LOCAL_DELETE_OFF, "local deletes need the Recycle Bin switch");
        assert_nothing_queued(&f, "local delete refused");
        assert!(f.root.join("gone.txt").exists());
    }

    #[tokio::test]
    async fn a_token_for_another_plan_or_a_read_only_connection_fails_and_queues_nothing() {
        let f = fixture(McpAccessMode::FullAccess, false);
        let up = || vec![entry("up", "up.txt", SyncPlanAction::UploadNew, SyncEntryType::File)];
        let (plan_a, token_a) = store(&f, SyncPlanMode::LocalToRemote, up());
        let (plan_b, _) = store(&f, SyncPlanMode::LocalToRemote, up());
        assert_ne!(plan_a, plan_b);
        assert!(apply(&f, &plan_b, &token_a, false).await.is_err(), "token of plan A must not apply plan B");
        assert_nothing_queued(&f, "foreign token");

        security::set_profile_policy(&f.ctx.state.db_path, "p1", &ProfileMcpPolicy { access_mode: McpAccessMode::ReadOnly, ..Default::default() }).unwrap();
        let err = apply(&f, &plan_a, &token_a, false).await.unwrap_err();
        assert!(err.contains("ReadOnly"), "{err}");
        assert_nothing_queued(&f, "read-only connection");
    }

    /// Round 84: one switch for all connections. It must stop every tool that changes something, also on this PC.
    #[tokio::test]
    async fn with_read_only_on_every_changing_tool_is_refused_and_reading_works() {
        let f = fixture(McpAccessMode::FullAccess, true);
        let db = &f.ctx.state.db_path;
        let set = |read_only| {
            let policy = McpGlobalPolicy { read_only, ..security::get_global_policy(db).unwrap() };
            security::set_global_policy(db, &policy).unwrap();
        };
        set(true);
        for tool in list_all_tools().iter().filter(|t| !only_reads(&t.name)) {
            let err = dispatch_tool_call(&f.ctx, &tool.name, &json!({ "profile_id": "p1", "profile": "p1" })).await.unwrap_err();
            assert_eq!(err, security::READ_ONLY, "{}", tool.name);
        }
        let list = json!({ "profile_id": "p1", "path": "/srv/data" });
        assert!(dispatch_tool_call(&f.ctx, "firesend_list_remote_dir", &list).await.unwrap().to_string().contains("new.txt"));
        assert_eq!(security::get_profile_policy(db, "p1").access_mode, McpAccessMode::ReadOnly);
        assert_eq!(security::saved_profile_policy(db, "p1").access_mode, McpAccessMode::FullAccess, "the user's own choice stays");
        security::set_profile_policy(db, "p1", &ProfileMcpPolicy { access_mode: McpAccessMode::Disabled, ..Default::default() }).unwrap();
        assert_eq!(security::get_profile_policy(db, "p1").access_mode, McpAccessMode::Disabled, "no access stays no access");
        set(false);
        let err = dispatch_tool_call(&f.ctx, "firesend_write_remote_file", &json!({ "profile_id": "p1" })).await.unwrap_err();
        assert_ne!(err, security::READ_ONLY);
    }

    #[tokio::test]
    async fn a_plan_with_nothing_to_do_says_so() {
        let f = fixture(McpAccessMode::FullAccess, true);
        std::fs::create_dir_all(f.root.join("extra")).unwrap();
        let (pull, token) = store(&f, SyncPlanMode::RemoteToLocal, vec![
            entry("dir", "extra", SyncPlanAction::DeleteExtraneous, SyncEntryType::Directory),
        ]);
        let out = apply(&f, &pull, &token, false).await.unwrap();
        assert_eq!(out["status"], "nothing_to_do", "{out}");
        assert_eq!(out["skipped_deletes"][0]["reason"], SYNC_DELETE_NOT_REQUESTED);
        assert!(f.root.join("extra").is_dir(), "the folder must stay");
        assert_nothing_queued(&f, "nothing to do");
    }

    fn pull_plan_with_folder_deletes(f: &Fixture) -> (String, String) {
        std::fs::create_dir_all(f.root.join("extra").join("inner")).unwrap();
        std::fs::create_dir_all(f.root.join("full")).unwrap();
        std::fs::write(f.root.join("full").join("new.txt"), b"arrived after the preview").unwrap();
        store(f, SyncPlanMode::RemoteToLocal, vec![
            entry("inner", "extra/inner", SyncPlanAction::DeleteExtraneous, SyncEntryType::Directory),
            entry("extra", "extra", SyncPlanAction::DeleteExtraneous, SyncEntryType::Directory),
            entry("full", "full", SyncPlanAction::DeleteExtraneous, SyncEntryType::Directory),
            entry("gone", "gone.txt", SyncPlanAction::DeleteExtraneous, SyncEntryType::File),
        ])
    }

    /// Local folder deletes from MCP go to the Recycle Bin / Trash (deepest first, empty folders only, like the GUI's
    /// rmdir), files too; a folder that gained a file since the preview stays.
    #[cfg(any(windows, target_os = "linux"))]
    #[tokio::test]
    async fn local_folder_and_file_deletes_go_to_the_recycle_bin() {
        let f = fixture(McpAccessMode::FullAccess, true);
        let (pull, token) = pull_plan_with_folder_deletes(&f);
        let out = apply(&f, &pull, &token, true).await.unwrap();
        assert_eq!(out["status"], "applied", "{out}");
        assert_eq!(out["deleted_entries"], 3, "{out}");
        assert!(!f.root.join("extra").exists(), "the folder went to the Recycle Bin");
        assert!(!f.root.join("gone.txt").exists());
        let full = out["results"].as_array().unwrap().iter().find(|r| r["relativePath"] == "full").unwrap();
        assert_eq!(full["status"], "error", "{out}");
        assert!(full["message"].as_str().unwrap().contains("not empty"), "{out}");
        assert_eq!(std::fs::read(f.root.join("full").join("new.txt")).unwrap(), b"arrived after the preview");
        #[cfg(target_os = "linux")]
        {
            use crate::sync_plan::linux_trash_tests::trashed;
            assert!(trashed(&f.root.join("gone.txt")).is_some() && trashed(&f.root.join("extra")).is_some());
            assert!(trashed(&f.root.join("extra").join("inner")).is_some(), "inner went first, on its own");
        }
    }

    #[tokio::test]
    async fn local_folder_deletes_with_the_switch_off_are_refused() {
        let f = fixture(McpAccessMode::FullAccess, false);
        let (pull, token) = pull_plan_with_folder_deletes(&f);
        assert_eq!(apply(&f, &pull, &token, true).await.unwrap_err(), LOCAL_DELETE_OFF);
        assert!(f.root.join("extra").join("inner").is_dir() && f.root.join("gone.txt").exists());
        assert_nothing_queued(&f, "switch off");
    }

    /// No Recycle Bin or Trash off Windows and Linux: local deletes are refused before anything is queued or deleted.
    #[cfg(not(any(windows, target_os = "linux")))]
    #[tokio::test]
    async fn local_deletes_are_refused_off_windows() {
        let f = fixture(McpAccessMode::FullAccess, true);
        let (pull, token) = store(&f, SyncPlanMode::RemoteToLocal, vec![
            entry("down", "new.txt", SyncPlanAction::DownloadNew, SyncEntryType::File),
            entry("extra", "extra", SyncPlanAction::DeleteExtraneous, SyncEntryType::Directory),
            entry("gone", "gone.txt", SyncPlanAction::DeleteExtraneous, SyncEntryType::File),
        ]);
        std::fs::create_dir_all(f.root.join("extra")).unwrap();
        assert_eq!(apply(&f, &pull, &token, true).await.unwrap_err(), SYNC_LOCAL_DELETE_NO_RECYCLE_BIN);
        assert!(f.root.join("extra").is_dir() && f.root.join("gone.txt").exists());
        assert_nothing_queued(&f, "off Windows");
    }
}

#[cfg(test)]
mod remote_delete_result_tests {
    use super::*;

    #[test]
    fn failures_are_reported_per_path_and_never_as_deleted() {
        let ok = |p: &str| (p.to_string(), Ok(()));
        let bad = |p: &str| (p.to_string(), Err(format!("Permission denied: {p}")));

        let all = remote_delete_result(vec![ok("/a"), ok("/b")]);
        assert_eq!(all["status"], "deleted");
        assert_eq!(all["deleted_count"], 2);
        assert_eq!(all["failed"], json!([]));

        let some = remote_delete_result(vec![ok("/a"), bad("/b")]);
        assert_eq!(some["status"], "partial");
        assert_eq!(some["deleted_count"], 1);
        assert_eq!(some["failed"], json!([{ "path": "/b", "error": "Permission denied: /b" }]));

        let none = remote_delete_result(vec![bad("/a")]);
        assert_eq!(none["status"], "failed");
        assert_eq!(none["deleted_count"], 0);
    }
}

/// Live, against tools/sftp_test_server.py on a port the OS picks: a rename the server refuses never removes the
/// file already at the new name (it used to be deleted before a second try), and successful renames keep their rules.
#[cfg(test)]
mod remote_rename_tests {
    use super::*;
    use crate::viewer::tests::live::{connect, start_server, Server};
    use crate::viewer::tests::names_in;
    use std::fs;
    use std::path::PathBuf;

    struct Fixture {
        _base: crate::test_dir::TestDir,
        root: PathBuf,
        ctx: Arc<McpServerContext>,
        _server: Server,
        refs: usize,
    }

    /// Round 39 item 11: transfers this test queued stop before the folder with the database is deleted.
    impl Drop for Fixture {
        fn drop(&mut self) {
            crate::test_dir::stop_transfers(&self.ctx.state, self.refs);
        }
    }

    fn fixture(extra: &[&str]) -> Fixture {
        let base = crate::test_dir::tempdir().unwrap();
        let root = base.path().join("server");
        fs::create_dir_all(&root).unwrap();
        let server = start_server(&root, extra);
        let state = crate::mcp::create_headless_app_state(base.path().join("mcp.sqlite"));
        connect(&state, "p1", server.1);
        let refs = Arc::strong_count(&state);
        Fixture { _base: base, root, ctx: Arc::new(McpServerContext::new(state, None)), _server: server, refs }
    }

    fn call(f: &Fixture, tool: &str, args: Value) -> Result<Value, String> {
        tauri::async_runtime::block_on(dispatch_tool_call(&f.ctx, tool, &args))
    }

    fn rename(f: &Fixture, from: &str, to: &str) -> Result<Value, String> {
        call(f, "firesend_rename_batch", json!({ "profile_id": "p1", "items": [{ "from": from, "to": to }] }))
    }

    /// It read at most 248 KiB (less when a read failed) and wrote that back as the whole file.
    #[test]
    fn a_patch_keeps_the_rest_of_a_large_file_and_its_permissions() {
        let f = fixture(&[]);
        let path = f.root.join("big.conf");
        let text = "key = value\n".repeat(50_000);
        fs::write(&path, format!("mode = old\n{text}")).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let patch = |path: &str| {
            let patches = json!([{ "search": "mode = old", "replace": "mode = new" }]);
            call(&f, "firesend_patch_remote_file", json!({ "profile_id": "p1", "path": path, "patches": patches }))
        };
        patch("/big.conf").expect("a patch of a 600 KB file");
        assert!(fs::read_to_string(&path).unwrap() == format!("mode = new\n{text}"), "the file was cut off or changed");
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);

        let latin = b"mode = old\ncaf\xe9\n";
        fs::write(f.root.join("latin.txt"), latin).unwrap();
        assert!(patch("/latin.txt").expect_err("not UTF-8").contains("Nothing was changed"));
        fs::write(f.root.join("huge.txt"), vec![b'x'; 4 * 1024 * 1024 + 1]).unwrap();
        assert!(patch("/huge.txt").expect_err("over the limit").contains("Nothing was changed"));
        assert_eq!(fs::read(f.root.join("latin.txt")).unwrap(), latin);
        assert_eq!(names_in(&f.root), ["big.conf", "huge.txt", "latin.txt"]);
    }

    /// A reversed line range crashed the tool, and a cut-off read or an old cursor looked complete.
    #[test]
    fn a_read_says_when_there_is_more_and_an_old_cursor_is_refused() {
        let f = fixture(&[]);
        fs::write(f.root.join("lines.txt"), "line\n".repeat(10_000)).unwrap();
        let read = |extra: Value| {
            let mut args = json!({ "profile_id": "p1", "path": "/lines.txt" });
            args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            call(&f, "firesend_read_remote_file", args).unwrap()
        };
        assert_eq!(read(json!({}))["reached_end_of_file"], false);
        assert_eq!(read(json!({ "length_bytes": 200_000 }))["reached_end_of_file"], true);
        assert_eq!(read(json!({ "start_line": 9, "end_line": 3 }))["content"], "");
        fs::write(f.root.join("program.bin"), [0u8, 1, 2, 255].repeat(8_000)).unwrap();
        let program = read(json!({ "path": "/program.bin" }));
        assert_eq!((program["encoding"].as_str(), program["content"].as_str()), (Some("binary"), Some("")));
        assert_eq!(read(json!({ "path": "/program.bin", "mode": "base64" }))["bytes_read"], 32_000);
        let error = call(&f, "firesend_list_remote_dir", json!({ "profile_id": "p1", "path": "/", "cursor": "gone:100" })).unwrap_err();
        assert!(error.contains("expired"), "{error}");
    }

    /// Any assistant could retry, resume or cancel every transfer of the app, also of a connection it has no access to.
    #[test]
    fn the_queue_tools_follow_the_access_of_the_connection() {
        use security::{McpAccessMode, ProfileMcpPolicy};
        let f = fixture(&[]);
        let db = &f.ctx.state.db_path;
        for direction in ["up", "down"] {
            let local = f.root.join("x").to_string_lossy().into_owned();
            let item = transfer::queue_item(
                direction.into(), "p1".into(), "x".into(), direction, Some(local), "/x".into(), None, None, None, None, None, None, 1, 0, "paused",
            );
            app_db::upsert_transfer(db, "p1", &item, None, None).unwrap();
        }
        let access = |mode| security::set_profile_policy(db, "p1", &ProfileMcpPolicy { access_mode: mode, ..Default::default() }).unwrap();
        let cancel = |id: &str| call(&f, "firesend_manage_queue", json!({ "action": "cancel", "transfer_id": id }));
        let status = |id: &str| call(&f, "firesend_get_transfer_status", json!({ "transfer_id": id }));
        crate::app_db::set_setting_json(db, "mcp_policy:p1", "{\"accessMode\":\"from a newer version\"}").unwrap();
        assert!(status("up").is_err(), "a rule that cannot be read gave full access");
        access(McpAccessMode::Disabled);
        assert!(cancel("up").is_err() && cancel("down").is_err() && status("up").is_err());
        let resource = |uri: &str| tauri::async_runtime::block_on(crate::mcp::resources::read_resource(&f.ctx, uri));
        assert!(resource("firesend://transfers/up").is_err());
        let queue = || resource("firesend://queue/active").unwrap()["contents"][0]["text"].as_str().unwrap().contains("\"up\"");
        assert!(!queue(), "the queue lists a connection with no access");
        access(McpAccessMode::ReadOnly);
        assert!(cancel("up").is_err());
        assert_eq!(status("up").unwrap()["status"], "paused");
        assert!(queue());
        cancel("down").expect("a download needs read access only");
        let mut done = app_db::get_transfer(db, "down").unwrap().unwrap();
        done.status = "completed".into();
        app_db::upsert_transfer(db, "p1", &done, None, None).unwrap();
        assert!(cancel("down").unwrap_err().contains("completed already"), "a finished transfer was reported as cancelled");
    }

    #[test]
    fn a_refused_rename_keeps_the_file_at_the_new_name() {
        let f = fixture(&["--fail-rename-matching", "src"]);
        fs::write(f.root.join("src.txt"), b"new").unwrap();
        fs::write(f.root.join("dst.txt"), b"keep me").unwrap();
        let error = rename(&f, "/src.txt", "/dst.txt").expect_err("the server refuses the rename");
        assert!(error.starts_with("SFTP Rename failed"), "{error}");
        assert_eq!(fs::read_to_string(f.root.join("dst.txt")).unwrap(), "keep me", "the target was removed");
        assert_eq!(fs::read_to_string(f.root.join("src.txt")).unwrap(), "new");
        assert_eq!(names_in(&f.root), ["dst.txt", "src.txt"], "no moved-aside file may stay");
    }

    #[test]
    fn a_write_whose_rename_is_refused_keeps_the_old_file() {
        let f = fixture(&["--fail-rename-into-place"]);
        fs::write(f.root.join("f.txt"), b"original").unwrap();
        let args = json!({ "profile_id": "p1", "path": "/f.txt", "content": "new content" });
        let error = call(&f, "firesend_write_remote_file", args).expect_err("the server refuses the rename");
        assert!(error.starts_with("SFTP Rename failed"), "{error}");
        assert_eq!(fs::read_to_string(f.root.join("f.txt")).unwrap(), "original", "the target was removed");
        assert!(!names_in(&f.root).iter().any(|n| n.contains(".firesend-old")), "{:?}", names_in(&f.root));
        assert_eq!(names_in(&f.root), ["f.txt"], "the refused write's temp is removed");
    }

    /// A write onto a folder is refused; its temp is removed and the folder kept.
    #[test]
    fn a_write_onto_a_folder_leaves_no_temp() {
        let f = fixture(&[]);
        fs::create_dir(f.root.join("dir")).unwrap();
        fs::write(f.root.join("dir").join("inside.txt"), b"inside").unwrap();
        let args = json!({ "profile_id": "p1", "path": "/dir", "content": "new content" });
        let error = call(&f, "firesend_write_remote_file", args).expect_err("a folder is never replaced");
        assert!(error.contains("is a folder on the server"), "{error}");
        assert_eq!(names_in(&f.root), ["dir"], "only the folder stays");
        assert_eq!(fs::read_to_string(f.root.join("dir").join("inside.txt")).unwrap(), "inside");
    }

    #[test]
    fn renames_and_writes_that_succeed_keep_their_rules() {
        let f = fixture(&[]);
        fs::write(f.root.join("a.txt"), b"a").unwrap();
        fs::write(f.root.join("c.txt"), b"c").unwrap();
        fs::create_dir(f.root.join("dir")).unwrap();
        fs::write(f.root.join("dir").join("inside.txt"), b"inside").unwrap();
        fs::create_dir(f.root.join("empty")).unwrap();

        rename(&f, "/a.txt", "/b.txt").expect("rename to a new name");
        assert_eq!(fs::read_to_string(f.root.join("b.txt")).unwrap(), "a");
        rename(&f, "/c.txt", "/b.txt").expect("a file at the new name is replaced");
        assert_eq!(fs::read_to_string(f.root.join("b.txt")).unwrap(), "c");
        for folder in ["/dir", "/empty"] {
            let error = rename(&f, "/b.txt", folder).expect_err("a folder at the new name is never replaced");
            assert!(error.starts_with("SFTP Rename failed"), "{error}");
        }
        assert_eq!(fs::read_to_string(f.root.join("dir").join("inside.txt")).unwrap(), "inside");
        assert!(f.root.join("empty").is_dir());
        rename(&f, "/empty", "/moved").expect("a folder can be renamed to a new name");

        let args = json!({ "profile_id": "p1", "path": "/b.txt", "content": "written" });
        call(&f, "firesend_write_remote_file", args).expect("write over an existing file");
        assert_eq!(fs::read_to_string(f.root.join("b.txt")).unwrap(), "written");
        assert_eq!(names_in(&f.root), ["b.txt", "dir", "moved"], "no temp or moved-aside file may stay");
    }
}

#[cfg(test)]
mod answer_size_tests {
    use super::*;

    /// Every assistant session pays for the whole list: it was 18,600 characters.
    #[test]
    fn the_tool_list_stays_short_and_uses_the_names_mcp_defines() {
        let tools = list_all_tools();
        let size = serde_json::to_string(&tools).unwrap().len();
        assert!(size < 14_800, "{size} characters");
        for tool in &tools {
            assert!(!tool.description.is_empty() && tool.input_schema["properties"].is_object(), "{}", tool.name);
            for needed in tool.input_schema["required"].as_array().into_iter().flatten() {
                assert!(tool.input_schema["properties"].get(needed.as_str().unwrap()).is_some(), "{}: {needed}", tool.name);
            }
        }
        assert!(only_reads("firesend_list_remote_dir") && only_reads("firesend_sync_preview"));
        for name in ["firesend_write_remote_file", "firesend_exec_command", "firesend_acquire_lease", "firesend_delete_remote", "nothing"] {
            assert!(!only_reads(name), "{name}");
        }
    }

    fn call(ctx: &Arc<McpServerContext>, name: &str, args: Value) -> Result<Value, String> {
        tauri::async_runtime::block_on(dispatch_tool_call(ctx, name, &args))
    }

    /// The local list took glob_filter, sort_by and sort_order and ignored them.
    #[test]
    fn a_folder_is_filtered_sorted_and_answered_without_empty_fields() {
        let base = crate::test_dir::tempdir().unwrap();
        let folder = base.path().join("folder");
        std::fs::create_dir_all(folder.join("sub.log")).unwrap();
        for (name, size) in [("a.log", 3), ("b.log", 9), ("c.log", 1), ("d.txt", 5), (".e.log", 7)] {
            std::fs::write(folder.join(name), vec![b'x'; size]).unwrap();
        }
        let ctx = Arc::new(McpServerContext::new(crate::mcp::create_headless_app_state(base.path().join("t.sqlite")), None));
        let args = json!({ "path": folder, "glob_filter": "*.log", "entry_type_filter": "file", "sort_by": "size", "sort_order": "desc", "max_results": 2 });
        let page = call(&ctx, "firesend_list_local_dir", args.clone()).unwrap();
        let names = |page: &Value| page["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!((names(&page), &page["total_count"]), (vec!["b.log".to_string(), "a.log".into()], &json!(3)), "{page}");
        assert_eq!((&page["summary"]["files"], &page["summary"]["total_bytes"]), (&json!(3), &json!(13)), "{page}");
        let entry = page["entries"][0].as_object().unwrap();
        assert_eq!(entry.keys().map(String::as_str).collect::<std::collections::BTreeSet<_>>(), ["is_dir", "mtime", "name", "size"].into(), "{page}");
        let last = call(&ctx, "firesend_list_local_dir", json!({ "path": folder, "max_results": 2, "cursor": page["next_cursor"] })).unwrap();
        assert_eq!(names(&last), ["c.log"]);
        assert!(last.get("next_cursor").is_none() && last.get("summary").is_none(), "{last}");
        assert_eq!(call(&ctx, "firesend_list_bookmarks", json!({})).unwrap()["bookmarks"], json!([]), "a list that was asked for stays");
    }

    /// The name of a connection found no bookmarks and released no lease.
    #[test]
    fn bookmarks_and_leases_take_the_name_of_a_connection() {
        let base = crate::test_dir::tempdir().unwrap();
        let ctx = Arc::new(McpServerContext::new(crate::mcp::create_headless_app_state(base.path().join("t.sqlite")), None));
        let db = &ctx.state.db_path;
        for n in 0..3 {
            let profile = crate::models::ProfileInput {
                id: Some(format!("id{n}")),
                name: format!("Server {n}"),
                host: "192.0.2.1".into(),
                port: 22,
                username: "user".into(),
                auth_kind: "password".into(),
                ..Default::default()
            };
            app_db::save_profile(db, &profile).unwrap();
        }
        let conn = app_db::open_conn(db).unwrap();
        conn.execute("INSERT INTO bookmarks (id, profile_id, name, remote_path, created_at) VALUES ('b', 'id1', 'Site', '/www', 1)", []).unwrap();
        drop(conn);
        let found = call(&ctx, "firesend_list_bookmarks", json!({ "profile_id": "Server 1" })).unwrap();
        assert_eq!(found["bookmarks"], json!([{ "profile_id": "id1", "name": "Site", "remote_path": "/www" }]));

        let lease = json!({ "profile_id": "Server 1", "path": "/f", "holder": "me" });
        call(&ctx, "firesend_acquire_lease", lease.clone()).unwrap();
        assert_eq!(call(&ctx, "firesend_release_lease", lease).unwrap()["released"], true);

        let page = call(&ctx, "firesend_list_profiles", json!({ "max_results": 2 })).unwrap();
        assert_eq!((page["profiles"].as_array().unwrap().len(), &page["count"]), (2, &json!(3)), "{page}");
        let rest = call(&ctx, "firesend_list_profiles", json!({ "max_results": 2, "cursor": page["next_cursor"] })).unwrap();
        let names: std::collections::BTreeSet<_> = [&page, &rest].iter().flat_map(|p| p["profiles"].as_array().unwrap()).map(|p| p["name"].to_string()).collect();
        assert_eq!(names.len(), 3, "each once: {page} {rest}");
    }

    /// Up to 4 MiB of a command's output went into one answer.
    #[test]
    fn a_long_output_is_cut_to_its_end() {
        assert_eq!(last_part("short", 32), ("short", 0));
        assert_eq!(last_part("\u{e9}\u{e9}\u{e9}", 3), ("\u{e9}", 4), "never in the middle of a letter");
    }
}
