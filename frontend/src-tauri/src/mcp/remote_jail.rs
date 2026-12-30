//! The MCP remote root on the server's real paths (round 30).
//!
//! `McpSecurityManager::validate_remote_path` checks a path as text. A link on the server inside the root (a
//! symlink, or a junction on a Windows server) can still lead out of it. So every MCP remote tool resolves the path
//! it is about to use with SSH_FXP_REALPATH, on the channel it then uses, right before the operation, and requires
//! the result inside the realpath of the root. A name that does not exist yet passes when its folder resolves
//! inside and nothing is at the name; creates also check the folder first. Folder walks (walk, search, chmod -R,
//! delete preview and delete, relay of a folder) descend only into folders whose realpath is the folder itself: a
//! link is an entry, never a way in. Transfers queued by MCP repeat the check when an engine starts
//! (`transfer::mcp_guard`).
//!
//! What it guarantees: at the moment of the check the path, and every link on the way, resolves inside the root.
//! What remains (TOCTOU): SFTP v3 has no openat and no O_NOFOLLOW, so whoever controls the server's files can swap a
//! folder for a link between the check and the request and redirect that one request. The check runs on the same
//! channel just before the request, so the window is one round trip; closing it needs support on the server.

use std::collections::VecDeque;

use crate::{
    mcp::security::{normalize_posix_path, ProfileMcpPolicy},
    models::RemoteEntry,
    sync_plan::SyncItemStat,
    russh_client::{
        russh_remote_exists, russh_remote_list_fast, russh_remote_realpath, russh_remote_remove_file, russh_remote_rmdir,
        russh_remote_stat, russh_remove_recursive, russh_walk_tree_multiplexed_bfs, RemoteTree, RusshSftpStream,
    },
};

/// `Refused`: the path leads outside the root (permanent for a transfer). `Failed`: the check could not run.
#[derive(Debug)]
pub(crate) enum JailError {
    Refused(String),
    Failed(String),
}

impl From<JailError> for String {
    fn from(e: JailError) -> String {
        match e {
            JailError::Refused(m) | JailError::Failed(m) => m,
        }
    }
}

pub(crate) struct RemoteJail {
    root: String,
    real_root: String,
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

fn parent_of(path: &str) -> String {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((parent, _)) => parent.into(),
    }
}

/// A status answer from the server (the path does not resolve) rather than a broken channel.
fn is_status(e: &str) -> bool {
    e.starts_with("SFTP Realpath failed")
}

impl RemoteJail {
    /// The jail of `policy` on this connection; `None` when the policy has no remote root or the root is `/`.
    pub(crate) async fn open(stream: &mut RusshSftpStream, policy: &ProfileMcpPolicy) -> Result<Option<Self>, JailError> {
        let Some(root) = policy.allowed_remote_root.as_deref() else { return Ok(None) };
        let norm = normalize_posix_path(root);
        if norm == "/" {
            return Ok(None);
        }
        let real = russh_remote_realpath(stream, &norm)
            .await
            .map_err(|e| JailError::Failed(format!("The remote root '{root}' cannot be resolved on the server: {e}")))?;
        let real_root = match real.trim_end_matches('/') {
            "" => "/".to_string(),
            r => r.to_string(),
        };
        Ok(Some(Self { root: root.to_string(), real_root }))
    }

    fn inside(&self, real: &str) -> bool {
        self.real_root == "/"
            || real == self.real_root
            || real.strip_prefix(&self.real_root).is_some_and(|rest| rest.starts_with('/'))
    }

    fn refusal(&self, path: &str) -> JailError {
        JailError::Refused(format!(
            "Path '{path}' violates remote chroot jail (allowed root: '{}'): a link on the server leads outside it",
            self.root
        ))
    }

    /// The real path of `path` when the server resolves it (inside the root), `None` for a name that does not exist
    /// yet in a folder inside the root. Refused: it resolves outside, or something the server cannot resolve (a
    /// dangling or looping link) is at the name.
    async fn resolve(&self, stream: &mut RusshSftpStream, path: &str) -> Result<Option<String>, JailError> {
        match russh_remote_realpath(stream, path).await {
            Ok(real) if self.inside(&real) => return Ok(Some(real)),
            Ok(_) => return Err(self.refusal(path)),
            Err(e) if !is_status(&e) => return Err(JailError::Failed(e)),
            Err(_) => {}
        }
        // Servers with a strict realpath refuse a name that does not exist: its folder must resolve inside.
        match russh_remote_realpath(stream, &parent_of(path)).await {
            Ok(real) if self.inside(&real) => {}
            Err(e) if !is_status(&e) => return Err(JailError::Failed(e)),
            _ => return Err(self.refusal(path)),
        }
        if russh_remote_exists(stream, path).await.map_err(JailError::Failed)? {
            return Err(self.refusal(path));
        }
        Ok(None)
    }

    pub(crate) async fn check(&self, stream: &mut RusshSftpStream, path: &str) -> Result<(), JailError> {
        self.resolve(stream, path).await.map(drop)
    }

    /// For a create: the folder that will hold `path`, then `path` itself.
    pub(crate) async fn check_create(&self, stream: &mut RusshSftpStream, path: &str) -> Result<(), JailError> {
        if normalize_posix_path(path) != normalize_posix_path(&self.root) {
            self.check(stream, &parent_of(path)).await?;
        }
        self.check(stream, path).await
    }

    /// For a create whose folders may not exist yet (a relay or URL upload creates them): the deepest folder on the
    /// way that exists must resolve inside the root, and nothing that cannot resolve (a dangling link) may sit on the
    /// way; a `path` that exists is checked itself.
    pub(crate) async fn check_create_nested(&self, stream: &mut RusshSftpStream, path: &str) -> Result<(), JailError> {
        let mut at = normalize_posix_path(path);
        loop {
            match russh_remote_realpath(stream, &at).await {
                Ok(real) if self.inside(&real) => return Ok(()),
                Ok(_) => return Err(self.refusal(path)),
                Err(e) if !is_status(&e) => return Err(JailError::Failed(e)),
                Err(_) => {}
            }
            if at == "/" || russh_remote_exists(stream, &at).await.map_err(JailError::Failed)? {
                return Err(self.refusal(path));
            }
            at = parent_of(&at);
        }
    }

    /// `root` and the folders below it. A folder is entered only when its realpath is the folder itself; a link
    /// is listed as an entry (type "l" when the server reports it as a folder) and never entered.
    pub(crate) async fn walk(&self, stream: &mut RusshSftpStream, root: &str) -> Result<RemoteTree, JailError> {
        let real_root = self.resolve(stream, root).await?.ok_or_else(|| JailError::Failed(format!("No such folder: {root}")))?;
        let mut out = RemoteTree::default();
        let mut queue = VecDeque::from([(root.trim_end_matches('/').to_string(), real_root)]);
        let mut first = true;
        while let Some((dir, real_dir)) = queue.pop_front() {
            let listing = match russh_remote_list_fast(stream, &real_dir, false).await {
                Ok(listing) => listing.list,
                Err(e) if first => return Err(JailError::Failed(e)),
                Err(e) => {
                    out.unreadable.push((dir, e));
                    continue;
                }
            };
            first = false;
            for mut entry in listing {
                if entry.name.contains('/') {
                    continue; // a name from the server, never a path
                }
                entry.path = join(&dir, &entry.name);
                if entry.entry_type == "d" {
                    let expected = join(&real_dir, &entry.name);
                    match russh_remote_realpath(stream, &expected).await {
                        Ok(real) if real == expected => queue.push_back((entry.path.clone(), real)),
                        _ => entry.entry_type = "l".into(),
                    }
                }
                out.entries.push(entry);
            }
        }
        Ok(out)
    }

    /// Removes `path` (a file, a link or a folder tree) without following a link below it: a link is removed
    /// itself (REMOVE, or RMDIR for a folder link such as a junction), never what it leads to.
    async fn remove(&self, stream: &mut RusshSftpStream, path: &str) -> Result<(), String> {
        self.check(stream, path).await?;
        if russh_remote_stat(stream, path).await?.entry_type != "d" {
            return russh_remote_remove_file(stream, path).await;
        }
        let mut folders = vec![path.to_string()];
        for entry in self.walk(stream, path).await?.entries {
            match entry.entry_type.as_str() {
                "d" => folders.push(entry.path),
                "l" if russh_remote_remove_file(stream, &entry.path).await.is_ok() => {}
                "l" => russh_remote_rmdir(stream, &entry.path).await?,
                _ => russh_remote_remove_file(stream, &entry.path).await?,
            }
        }
        // The walk is breadth first, so the reverse order empties the deepest folders first.
        for folder in folders.iter().rev() {
            russh_remote_rmdir(stream, folder).await?;
        }
        Ok(())
    }
}

impl RemoteJail {
    /// Drops the entries of a sync walk of `root` at and below a folder that leads outside the root (the sync
    /// walker may enter a folder link the server reports as a folder, such as a Windows junction).
    pub(crate) async fn drop_linked_out(
        &self,
        stream: &mut RusshSftpStream,
        root: &str,
        stats: Vec<SyncItemStat>,
    ) -> Result<Vec<SyncItemStat>, String> {
        let below = |path: &str, folder: &str| path == folder || path.strip_prefix(folder).is_some_and(|r| r.starts_with('/'));
        let mut folders: Vec<&str> = stats.iter().filter(|s| s.is_dir).map(|s| s.relative_path.as_str()).collect();
        folders.sort_by_key(|f| f.matches('/').count());
        let mut out: Vec<String> = Vec::new();
        for folder in folders {
            if out.iter().any(|o| below(folder, o)) {
                continue;
            }
            match self.check(stream, &join(root, folder)).await {
                Ok(()) => {}
                Err(JailError::Refused(_)) => out.push(folder.to_string()),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(stats.into_iter().filter(|s| !out.iter().any(|o| below(&s.relative_path, o))).collect())
    }
}

/// Opens the jail of `policy` on this channel and checks `path` (`create`: as a new name). `None`: no remote root.
pub(crate) async fn check_path(
    stream: &mut RusshSftpStream,
    policy: &ProfileMcpPolicy,
    path: &str,
    create: bool,
) -> Result<Option<RemoteJail>, String> {
    let Some(jail) = RemoteJail::open(stream, policy).await? else { return Ok(None) };
    if create {
        jail.check_create(stream, path).await?;
    } else {
        jail.check(stream, path).await?;
    }
    Ok(Some(jail))
}

/// The jailed walk, or the plain multiplexed walk when there is no remote root.
pub(crate) async fn walk(stream: &mut RusshSftpStream, jail: Option<&RemoteJail>, root: &str) -> Result<RemoteTree, String> {
    match jail {
        Some(jail) => Ok(jail.walk(stream, root).await?),
        None => russh_walk_tree_multiplexed_bfs(stream, root).await,
    }
}

/// `path` itself is a link. Some servers list a folder link (a junction) as a folder: its real path gives it away.
pub(crate) async fn is_link(stream: &mut RusshSftpStream, path: &str) -> Result<bool, String> {
    let attrs = crate::transfer::upload::framed_lstat(stream, &mut Vec::new(), path).await?.ok_or_else(|| format!("{path}: no such file or folder"))?;
    let path = normalize_posix_path(path);
    let name = path.rsplit('/').next().unwrap_or_default();
    Ok(match attrs.permissions.unwrap_or(0) & 0o170000 {
        0o120000 => true,
        0o040000 if !name.is_empty() => {
            let expected = join(&russh_remote_realpath(stream, &parent_of(&path)).await?, name);
            !russh_remote_realpath(stream, &path).await?.eq_ignore_ascii_case(&expected)
        }
        _ => false,
    })
}

/// The jailed remove, or the plain recursive remove when there is no remote root. A chosen link goes alone: what it
/// leads to stays.
pub(crate) async fn remove(stream: &mut RusshSftpStream, jail: Option<&RemoteJail>, path: &str) -> Result<(), String> {
    if is_link(stream, path).await? {
        if let Some(jail) = jail {
            jail.check(stream, path).await?;
        }
        return match russh_remote_remove_file(stream, path).await {
            Ok(()) => Ok(()),
            Err(_) => russh_remote_rmdir(stream, path).await,
        };
    }
    match jail {
        Some(jail) => jail.remove(stream, path).await,
        None => russh_remove_recursive(stream, path).await,
    }
}

/// Live, against tools/sftp_test_server.py on a port the OS picks. The server's folder `/jail` is the connection's
/// MCP remote root; `/jail/escape` (folder) and, off Windows, `/jail/fescape` (file) are links on the server to
/// `/secret`, outside the root; `/jail/inlink` and `/jail/finlink` are links that stay inside. Every MCP remote tool
/// must refuse a path that leads out through a link, leave the outside file untouched (SHA-256), never descend into
/// a link when it walks a folder, and keep working through the links that stay inside. Transfers queued by MCP are
/// re-checked when their engine starts (russh and ssh2).
#[cfg(test)]
mod tests {
    use crate::{
        app_db,
        mcp::{
            security::{self, tests::make_dir_link, McpAccessMode, McpLocalRoots, ProfileMcpPolicy},
            tools::dispatch_tool_call,
            McpServerContext,
        },
        models::TransferListItem,
        transfer::{
            maybe_start_next,
            mcp_guard::tests::live::{Engine, LIVE},
            queue_item, MockTransferObserver, TransferObserver,
        },
        viewer::tests::live::{start_server, Server},
    };
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use std::{
        path::{Path, PathBuf},
        sync::{atomic::Ordering, Arc},
        time::{Duration, Instant},
    };

    const JAIL: &str = "violates remote chroot jail";
    const SECRET: &[u8] = b"secret outside the jail";

    struct Fixture {
        _base: crate::test_dir::TestDir,
        server: PathBuf,
        local: PathBuf,
        ctx: Arc<McpServerContext>,
        misses: Vec<String>,
        _server: Server,
        refs: usize,
    }

    /// Round 39 item 11: transfers this test queued stop before the folder with the database is deleted.
    impl Drop for Fixture {
        fn drop(&mut self) {
            crate::test_dir::stop_transfers(&self.ctx.state, self.refs);
        }
    }

    fn sha(path: &Path) -> String {
        std::fs::read(path).map(|b| hex::encode(Sha256::digest(b))).unwrap_or_else(|e| format!("unreadable: {e}"))
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// A file link (symlink); Windows needs a privilege for it, so the file cases run off Windows only.
    #[cfg(unix)]
    fn file_link(link: &Path, target: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// Trusts the fixture's host key, then saves and primes "p1" (default folder `/`) and "p2" (default folder
    /// `/jail/escape`), both limited to `/jail` with full access.
    fn connect_profiles(ctx: &McpServerContext, port: u16) {
        let state = &ctx.state;
        let refused = crate::ssh::open_session_raw_verified("127.0.0.1", port as i64, "probe", None, None, None, None)
            .err()
            .expect("an untrusted host must be refused");
        let details: Value = serde_json::from_str(&refused).expect("HOST_KEY_UNKNOWN json");
        let trust = crate::models::HostKeyTrustInput {
            host: details["host"].as_str().unwrap().to_string(),
            fingerprint: details["receivedFingerprint"].as_str().unwrap().to_string(),
        };
        assert!(crate::ssh::trust_host_key(&state.db_path, &trust).ok);
        for (id, default_path) in [("p1", "/"), ("p2", "/jail/escape")] {
            let input = crate::models::ProfileInput {
                id: Some(id.to_string()),
                name: id.to_string(),
                host: "127.0.0.1".into(),
                port: port as i64,
                username: "user".into(),
                auth_kind: "password".into(),
                default_remote_path: default_path.into(),
                transfer_settings: crate::models::TransferSettings { retry_cap: Some(0), ..Default::default() },
                protocol: Some(Some("sftp".to_string())),
                ..Default::default()
            };
            app_db::save_profile(&state.db_path, &input).unwrap();
            let policy = ProfileMcpPolicy {
                access_mode: McpAccessMode::FullAccess,
                allowed_remote_root: Some("/jail".into()),
                allowed_local_root: None,
            };
            security::set_profile_policy(&state.db_path, id, &policy).unwrap();
            let record = app_db::list_profiles(&state.db_path).unwrap().into_iter().find(|p| p.id == id).unwrap();
            let password = Arc::new(secrecy::SecretString::from("pass".to_string()));
            crate::ssh::prime_session_pool(state, &record, Some(password), None, None);
        }
    }

    fn fixture() -> Fixture {
        let base = crate::test_dir::tempdir().unwrap();
        let server = base.path().join("server");
        let local = base.path().join("local");
        let (jail, secret) = (server.join("jail"), server.join("secret"));
        for d in [&jail.join("sub"), &jail.join("tree"), &secret, &local] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(jail.join("a.txt"), b"alpha\n").unwrap();
        std::fs::write(jail.join("sub").join("b.txt"), b"inside").unwrap();
        std::fs::write(jail.join("tree").join("x.txt"), b"x").unwrap();
        std::fs::write(secret.join("s.txt"), SECRET).unwrap();
        std::fs::write(local.join("up.txt"), b"uploaded").unwrap();
        make_dir_link(&jail.join("escape"), &secret);
        make_dir_link(&jail.join("tree").join("out"), &secret);
        make_dir_link(&jail.join("inlink"), &jail.join("sub"));
        #[cfg(unix)]
        {
            file_link(&jail.join("fescape"), &secret.join("s.txt"));
            file_link(&jail.join("finlink"), &jail.join("a.txt"));
            file_link(&jail.join("dangling"), &secret.join("new.txt"));
        }
        let srv = start_server(&server, &[]);
        let state = crate::mcp::create_headless_app_state(base.path().join("mcp.sqlite"));
        let ctx = Arc::new(McpServerContext::new(state, None));
        connect_profiles(&ctx, srv.1);
        let refs = Arc::strong_count(&ctx.state);
        Fixture { _base: base, server, local, ctx, misses: Vec::new(), _server: srv, refs }
    }

    impl Fixture {
        fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            tauri::async_runtime::block_on(dispatch_tool_call(&self.ctx, tool, &args))
        }

        /// Records a miss instead of panicking, so one run lists every tool that is not refused.
        #[track_caller]
        fn refused(&mut self, what: &str, tool: &str, args: Value) {
            let at = std::panic::Location::caller();
            match self.call(tool, args) {
                Err(e) if e.contains(JAIL) => {}
                Err(e) => self.misses.push(format!("{at} {what}: wrong refusal: {e}")),
                Ok(v) => self.misses.push(format!("{at} {what}: not refused: {v}")),
            }
        }

        #[track_caller]
        fn works(&mut self, what: &str, tool: &str, args: Value) -> Value {
            let at = std::panic::Location::caller();
            self.call(tool, args).unwrap_or_else(|e| {
                self.misses.push(format!("{at} {what}: failed: {e}"));
                Value::Null
            })
        }

        #[track_caller]
        fn expect(&mut self, ok: bool, what: String) {
            if !ok {
                let at = std::panic::Location::caller();
                self.misses.push(format!("{at} {what}"));
            }
        }

        fn secret_untouched(&mut self, when: &str) {
            let secret = self.server.join("secret");
            let ok = names(&secret) == vec!["s.txt".to_string()] && std::fs::read(secret.join("s.txt")).ok().as_deref() == Some(SECRET);
            let listing = names(&secret);
            self.expect(ok, format!("{when}: /secret changed: {listing:?}"));
        }

        fn finish(self) {
            assert!(self.misses.is_empty(), "{} miss(es):\n{}", self.misses.len(), self.misses.join("\n"));
        }
    }

    fn p1(extra: Value) -> Value {
        let mut args = json!({ "profile_id": "p1" });
        args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        args
    }

    fn paths_of(v: &Value, key: &str) -> Vec<String> {
        v[key].as_array().map(|a| a.iter().filter_map(|e| e["path"].as_str().map(String::from)).collect()).unwrap_or_default()
    }

    #[test]
    fn mcp_remote_tools_refuse_a_server_side_link_out_of_the_root_and_follow_links_that_stay_inside() {
        let mut f = fixture();
        let before = sha(&f.server.join("secret").join("s.txt"));
        let local = f.local.to_string_lossy().into_owned();

        // Read side: list, walk, search, stat, read.
        f.refused("list a linked folder", "firesend_list_remote_dir", p1(json!({ "path": "/jail/escape" })));
        f.refused("stat through a linked folder", "firesend_stat_path", p1(json!({ "path": "/jail/escape/s.txt" })));
        f.refused("read through a linked folder", "firesend_read_remote_file", p1(json!({ "path": "/jail/escape/s.txt" })));
        f.refused("walk a linked folder", "firesend_walk_remote_tree", p1(json!({ "root_path": "/jail/escape" })));
        let walk = f.works("walk the root", "firesend_walk_remote_tree", p1(json!({ "root_path": "/jail", "max_results": 1000 })));
        let walked = paths_of(&walk, "entries");
        f.expect(walked.iter().any(|p| p == "/jail/sub/b.txt"), format!("walk lists the root: {walked:?}"));
        f.expect(
            !walked.iter().any(|p| p.starts_with("/jail/escape/") || p.starts_with("/jail/tree/out/")),
            format!("walk descended into a link that leads out: {walked:?}"),
        );
        let found = f.works("search the root", "firesend_search_files", p1(json!({ "location": "remote", "pattern": "s.txt", "root_path": "/jail" })));
        let matches = paths_of(&found, "matches");
        f.expect(matches.is_empty(), format!("search found a file outside the root: {matches:?}"));
        f.refused("search a linked folder", "firesend_search_files", p1(json!({ "location": "remote", "pattern": "*", "root_path": "/jail/escape" })));
        f.refused("patch through a linked folder", "firesend_patch_remote_file",
            p1(json!({ "path": "/jail/escape/s.txt", "patches": [{ "search": "secret", "replace": "owned" }] })));

        // Write side: write, mkdir, rename, chmod, sandbox, upload, download, URL upload, relay.
        f.refused("write over a file through a linked folder", "firesend_write_remote_file", p1(json!({ "path": "/jail/escape/s.txt", "content": "owned" })));
        f.refused("create a file through a linked folder", "firesend_write_remote_file", p1(json!({ "path": "/jail/escape/new.txt", "content": "owned" })));
        f.refused("mkdir through a linked folder", "firesend_mkdir_batch", p1(json!({ "directories": ["/jail/escape/made"] })));
        f.refused("rename out of a linked folder", "firesend_rename_batch", p1(json!({ "items": [{ "from": "/jail/escape/s.txt", "to": "/jail/stolen.txt" }] })));
        f.refused("rename into a linked folder", "firesend_rename_batch", p1(json!({ "items": [{ "from": "/jail/a.txt", "to": "/jail/escape/a.txt" }] })));
        f.refused("chmod through a linked folder", "firesend_chmod", p1(json!({ "path": "/jail/escape/s.txt", "mode_octal": "0444" })));
        f.refused("sandbox in a linked folder", "firesend_create_sandbox", json!({ "profile_id": "p2", "name": "x" }));
        f.refused("upload into a linked folder", "firesend_upload",
            p1(json!({ "local_path": format!("{local}/up.txt"), "remote_path": "/jail/escape", "wait_timeout_ms": 10000 })));
        f.refused("download through a linked folder", "firesend_download",
            p1(json!({ "remote_path": "/jail/escape/s.txt", "local_destination": local.clone(), "wait_timeout_ms": 10000 })));
        f.refused("URL upload into a linked folder", "firesend_remote_url_upload",
            p1(json!({ "url": "http://127.0.0.1:9/x.bin", "remote_destination_path": "/jail/escape" })));
        f.refused("relay from a linked folder", "firesend_relay_server_to_server",
            json!({ "source_profile_id": "p1", "source_path": "/jail/escape/s.txt", "target_profile_id": "p2", "target_path": "/jail" }));
        f.refused("relay into a linked folder", "firesend_relay_server_to_server",
            json!({ "source_profile_id": "p1", "source_path": "/jail/a.txt", "target_profile_id": "p2", "target_path": "/jail/escape" }));
        f.refused("sync preview of a linked folder", "firesend_sync_preview",
            p1(json!({ "local_path": local.clone(), "remote_path": "/jail/escape", "mode": "pull" })));

        // A recursive chmod of the root changes nothing behind the links: Windows 0444 sets the read-only flag,
        // elsewhere 0700 (folders stay usable) replaces 0644.
        let (mode, back) = if cfg!(windows) { ("0444", "0644") } else { ("0700", "0755") };
        let changed = |p: &Path| {
            let Ok(meta) = std::fs::metadata(p) else { return false };
            #[cfg(unix)]
            return std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777 == 0o700;
            #[cfg(not(unix))]
            return meta.permissions().readonly();
        };
        f.works("recursive chmod of the root", "firesend_chmod", p1(json!({ "path": "/jail", "mode_octal": mode, "recursive": true })));
        let leaked = changed(&f.server.join("secret").join("s.txt"));
        f.expect(!leaked, "a recursive chmod went through a link and changed /secret/s.txt".into());
        let reached = changed(&f.server.join("jail").join("a.txt"));
        f.expect(reached, "the recursive chmod did not reach the files inside".into());
        f.works("recursive chmod back", "firesend_chmod", p1(json!({ "path": "/jail", "mode_octal": back, "recursive": true })));
        if let (true, Ok(meta)) = (leaked, std::fs::metadata(f.server.join("secret").join("s.txt"))) {
            let mut perms = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(f.server.join("secret").join("s.txt"), perms);
        }

        // A sync preview of a folder holding a link plans nothing behind it (a sync root needs depth 2).
        let preview = f.works("sync preview of a folder with a link", "firesend_sync_preview",
            p1(json!({ "local_path": local.clone(), "remote_path": "/jail/tree", "mode": "pull" })));
        if let Some(plan) = preview["plan_id"].as_str().and_then(crate::sync_plan::get_sync_plan) {
            let planned: Vec<String> = plan.entries.iter().map(|e| e.relative_path.clone()).collect();
            f.expect(planned.iter().any(|p| p == "x.txt"), format!("the sync plan misses x.txt: {planned:?}"));
            f.expect(!planned.iter().any(|p| p.starts_with("out/")), format!("the sync plan reaches behind a link: {planned:?}"));
        }

        // Deletes: the preview and the delete of a linked path are refused; a folder holding a link is deleted
        // without following it.
        f.refused("delete preview through a linked folder", "firesend_delete_preview", p1(json!({ "paths": ["/jail/escape/s.txt"] })));
        let forged = f.ctx.security.issue_confirmation_token("delete_remote", "p1", &["/jail/escape/s.txt".to_string()]);
        f.refused("delete through a linked folder", "firesend_delete_remote",
            p1(json!({ "paths": ["/jail/escape/s.txt"], "confirmation_token": forged })));
        let preview = f.works("delete preview of a folder with a link", "firesend_delete_preview", p1(json!({ "paths": ["/jail/tree"] })));
        let counts = (preview["total_files"].as_u64(), preview["total_dirs"].as_u64());
        f.expect(counts == (Some(2), Some(1)), format!("preview counts tree, x.txt and the link, not what is behind it: {counts:?}"));
        if let Some(token) = preview["confirmation_token"].as_str() {
            f.works("delete a folder with a link", "firesend_delete_remote", p1(json!({ "paths": ["/jail/tree"], "confirmation_token": token })));
        }
        let tree_gone = !f.server.join("jail").join("tree").exists();
        f.expect(tree_gone, "the folder with the link was not deleted".into());
        // A chosen link goes alone: what it leads to was emptied.
        crate::mcp::security::tests::make_dir_link(&f.server.join("jail").join("to_sub"), &f.server.join("jail").join("sub"));
        let preview = f.works("delete preview of a link", "firesend_delete_preview", p1(json!({ "paths": ["/jail/to_sub"] })));
        let counts = (preview["total_files"].as_u64(), preview["total_dirs"].as_u64());
        f.expect(matches!(counts, (Some(1), None | Some(0))), format!("a link counts as one file: {counts:?}"));
        f.works("delete a link", "firesend_delete_remote", p1(json!({ "paths": ["/jail/to_sub"], "confirmation_token": preview["confirmation_token"] })));
        let left = (names(&f.server.join("jail")).contains(&"to_sub".to_string()), f.server.join("jail").join("sub").join("b.txt").exists());
        f.expect(left == (false, true), format!("the link goes, its target stays: {left:?}"));

        // Off Windows: a file link out (and a dangling one) is refused; a file link inside works.
        #[cfg(unix)]
        {
            f.refused("read a file link", "firesend_read_remote_file", p1(json!({ "path": "/jail/fescape" })));
            f.refused("stat a file link", "firesend_stat_path", p1(json!({ "path": "/jail/fescape" })));
            f.refused("write through a file link", "firesend_write_remote_file", p1(json!({ "path": "/jail/fescape", "content": "owned" })));
            f.refused("write through a dangling link", "firesend_write_remote_file", p1(json!({ "path": "/jail/dangling", "content": "owned" })));
            f.refused("chmod a file link", "firesend_chmod", p1(json!({ "path": "/jail/fescape", "mode_octal": "0600" })));
            f.refused("download a file link", "firesend_download",
                p1(json!({ "remote_path": "/jail/fescape", "local_destination": local.clone(), "wait_timeout_ms": 10000 })));
            let read = f.works("read a file link inside", "firesend_read_remote_file", p1(json!({ "path": "/jail/finlink" })));
            f.expect(read["content"] == "alpha\n", format!("file link inside: {read}"));
        }

        // Links that stay inside keep working.
        let read = f.works("read through a link inside", "firesend_read_remote_file", p1(json!({ "path": "/jail/inlink/b.txt" })));
        f.expect(read["content"] == "inside", format!("read through a link inside: {read}"));
        f.works("list a link inside", "firesend_list_remote_dir", p1(json!({ "path": "/jail/inlink" })));
        f.works("stat through a link inside", "firesend_stat_path", p1(json!({ "path": "/jail/inlink/b.txt" })));
        f.works("write through a link inside", "firesend_write_remote_file", p1(json!({ "path": "/jail/inlink/w.txt", "content": "w" })));
        let written = std::fs::read(f.server.join("jail").join("sub").join("w.txt")).ok();
        f.expect(written.as_deref() == Some(b"w".as_slice()), "write through a link inside did not land".into());
        let dl = f.works("download through a link inside", "firesend_download",
            p1(json!({ "remote_path": "/jail/inlink/b.txt", "local_destination": local.clone(), "wait_timeout_ms": 20000 })));
        f.expect(dl["status"] == "completed", format!("download through a link inside: {dl}"));
        let up = f.works("upload through a link inside", "firesend_upload",
            p1(json!({ "local_path": format!("{local}/up.txt"), "remote_path": "/jail/inlink", "wait_timeout_ms": 20000 })));
        f.expect(up["status"] == "completed", format!("upload through a link inside: {up}"));
        f.works("plain read inside", "firesend_read_remote_file", p1(json!({ "path": "/jail/a.txt" })));

        f.secret_untouched("after every tool");
        let after = sha(&f.server.join("secret").join("s.txt"));
        f.expect(before == after, "SHA-256 of /secret/s.txt changed".into());
        f.finish();
    }

    /// A relay from MCP runs on each profile's own pool: it works without the GUI's relay session (headless
    /// `mcp --stdio` / `--http`) and leaves the GUI's active connection alone.
    #[test]
    fn mcp_relay_works_headless_on_each_profiles_pool() {
        let f = fixture();
        let res = f.call(
            "firesend_relay_server_to_server",
            json!({ "source_profile_id": "p1", "source_path": "/jail/a.txt", "target_profile_id": "p2", "target_path": "/jail/sub" }),
        );
        let id = res.expect("relay queued headless")["transfer_id"].as_str().unwrap().to_string();
        let row = run(&f, &id);
        assert_eq!(row.status, "completed", "{:?}", row.error);
        assert_eq!(std::fs::read(f.server.join("jail").join("sub").join("a.txt")).unwrap(), b"alpha\n");
        assert_eq!(*f.ctx.state.active_session_id.lock().unwrap(), None, "the GUI's active connection is untouched");
    }

    /// Queues an MCP item for p1 directly (as if the server swapped a folder for a link after the tool's check).
    fn queue_mcp(f: &Fixture, direction: &str, local: &Path, remote: &str) -> String {
        let item = queue_item(
            uuid::Uuid::new_v4().to_string(),
            "p1".into(),
            "f.txt".into(),
            direction,
            Some(local.to_string_lossy().into_owned()),
            remote.into(),
            None,
            None,
            None,
            None,
            None,
            None,
            SECRET.len() as u64,
            0,
            "queued",
        );
        let roots = McpLocalRoots { profile_root: None, app_root: Some(f.local.to_string_lossy().into_owned()) };
        app_db::upsert_transfers_batch_with_mcp_roots(&f.ctx.state.db_path, "p1", std::slice::from_ref(&item), Some(&roots))
            .unwrap();
        item.id
    }

    fn run(f: &Fixture, id: &str) -> TransferListItem {
        let observer: Arc<dyn TransferObserver> = Arc::new(MockTransferObserver::new());
        maybe_start_next(observer, Arc::clone(&f.ctx.state));
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let item = app_db::get_transfer(&f.ctx.state.db_path, id).unwrap().unwrap();
            let busy = matches!(item.status.as_str(), "queued" | "connecting" | "running")
                || f.ctx.state.active_transfer_count.load(Ordering::SeqCst) > 0;
            if !busy {
                return item;
            }
            assert!(Instant::now() < deadline, "transfer did not settle: {}", item.status);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn engine_refuses(engine: &str) {
        let _engine = Engine::pin(engine);
        let mut f = fixture();
        let down = queue_mcp(&f, "down", &f.local.join("dl").join("s.txt"), "/jail/escape/s.txt");
        let row = run(&f, &down);
        let error = row.error.clone().unwrap_or_default();
        f.expect(row.status == "permanently_failed" && error.contains(JAIL), format!("{engine} download: {} {error}", row.status));
        f.expect(!f.local.join("dl").join("s.txt").exists(), format!("{engine}: the outside file was downloaded"));

        let up = queue_mcp(&f, "up", &f.local.join("up.txt"), "/jail/escape/up.txt");
        let row = run(&f, &up);
        let error = row.error.clone().unwrap_or_default();
        f.expect(row.status == "permanently_failed" && error.contains(JAIL), format!("{engine} upload: {} {error}", row.status));

        let inside = queue_mcp(&f, "down", &f.local.join("in").join("b.txt"), "/jail/inlink/b.txt");
        let row = run(&f, &inside);
        f.expect(row.status == "completed", format!("{engine} download through a link inside: {} {:?}", row.status, row.error));
        f.secret_untouched(engine);
        f.finish();
    }

    #[test]
    fn mcp_transfers_are_rechecked_on_the_server_when_the_russh_engine_starts() {
        let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        engine_refuses("russh");
    }

    #[test]
    fn mcp_transfers_are_rechecked_on_the_server_when_the_ssh2_engine_starts() {
        let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        engine_refuses("ssh2");
    }
}
