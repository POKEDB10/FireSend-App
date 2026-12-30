//! End-to-end suite for the MCP server (round 28): every tool `tools/list` returns, called through the real
//! `firesend` binary over stdio (`firesend mcp --stdio`) and over HTTP (`firesend mcp --http 127.0.0.1:0 --token ..`),
//! against `tools/sftp_test_server.py` (port 0, `--no-auth`, so no secret is stored anywhere). Each tool has a success
//! case and the jail / policy refusal that applies to it; HTTP also proves the bearer token is required.
//!
//! Layout (all in one temp dir the test creates):
//!   remote/            fixture root: jail/{a.txt, sub/b.txt}, secret/s.txt (outside the connection's remote root)
//!   local/app/         the app-wide MCP folder (mcp_global_policy.allowedLocalRoot)
//!   local/app/conn/    the "main" connection's local root
//!   local/app/other/   inside the app-wide folder, outside the connection root
//!   local/outside/     outside both
//!   data/              FIRESEND_DATA_DIR (the server's database; on Linux also XDG_DATA_HOME, so the Trash is here)
//! Every deleted path is under that temp dir; on Windows the Recycle Bin test moves one file the test created.
//! How to run and what it needs: `tools/e2e/README.md`.

mod common;

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

use firesend_desktop::{
    app_db,
    mcp::security::{self, McpAccessMode, McpGlobalPolicy, ProfileMcpPolicy},
    models::ProfileInput,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

// ── Fixture server ───────────────────────────────────────────────────────────

struct Fixture {
    child: Child,
    port: u16,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn fixture(root: &Path, extra: &[&str]) -> Fixture {
    std::fs::create_dir_all(root).unwrap();
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/sftp_test_server.py");
    let mut child = Command::new("python")
        .arg(script)
        .args(["--host", "127.0.0.1", "--port", "0", "--root"])
        .arg(root)
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start tools/sftp_test_server.py (python with asyncssh on PATH)");
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let port = loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0, "fixture exited before listening");
        if let Some(rest) = line.split("listening on 127.0.0.1:").nth(1) {
            break rest.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<u16>().unwrap();
        }
    };
    std::thread::spawn(move || reader.lines().for_each(drop));
    Fixture { child, port }
}

// ── Transports ───────────────────────────────────────────────────────────────

trait Transport {
    /// One JSON-RPC request; returns the reply object.
    fn request(&mut self, method: &str, params: Value) -> Value;
    fn name(&self) -> &'static str;
}

fn spawn_server(data: &Path, args: &[&str]) -> Child {
    spawn_server_with(data, args, None)
}

/// `token`: FIRESEND_MCP_TOKEN for `mcp --http` (never inherited from the test's own environment).
fn spawn_server_with(data: &Path, args: &[&str], token: Option<&str>) -> Child {
    let user = format!("firesend-mcp-e2e-{}", std::process::id());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_firesend"));
    cmd.env_remove("FIRESEND_MCP_TOKEN").env_remove("FIRESEND_MCP_TOKEN_FILE");
    if let Some(token) = token {
        cmd.env("FIRESEND_MCP_TOKEN", token);
    }
    cmd.args(args)
        .env("FIRESEND_DATA_DIR", data)
        .env("XDG_DATA_HOME", data)
        .env("SSH_AUTH_SOCK", data.join("no-agent"))
        .env("USERNAME", &user)
        .env("USER", &user)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start firesend mcp")
}

/// Reads stderr until a line contains `needle`, keeps draining the rest.
fn wait_stderr(child: &mut Child, needle: &str) -> String {
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains(needle) {
        line.clear();
        assert!(stderr.read_line(&mut line).unwrap() > 0, "firesend exited before printing {needle:?}");
    }
    // The server's log goes to the test output (shown when a test fails).
    std::thread::spawn(move || stderr.lines().map_while(Result::ok).for_each(|l| eprintln!("[server] {l}")));
    line
}

struct Stdio_ {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    id: u64,
}

impl Stdio_ {
    fn start(data: &Path) -> Self {
        let mut child = spawn_server(data, &["mcp", "--stdio"]);
        let line = wait_stderr(&mut child, "[MCP_CLI]");
        assert!(line.contains("headless") && line.contains(&*data.to_string_lossy()), "not headless on the temp DB: {line}");
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self { child, stdin, stdout, id: 0 }
    }
}

impl Drop for Stdio_ {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Transport for Stdio_ {
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params })).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        assert!(self.stdout.read_line(&mut line).unwrap() > 0, "no reply to {method}");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], self.id);
        reply
    }
    fn name(&self) -> &'static str {
        "stdio"
    }
}

const TOKEN: &str = "e2e-token-0123456789abcdef";

struct Http {
    child: Child,
    port: u16,
    id: u64,
}

impl Drop for Http {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Http {
    fn start(data: &Path) -> Self {
        let mut child = spawn_server_with(data, &["mcp", "--http", "127.0.0.1:0"], Some(TOKEN));
        let line = wait_stderr(&mut child, "[MCP_HTTP] Listening on http://127.0.0.1:");
        assert!(!line.contains(TOKEN), "a given token is never printed: {line}");
        let port = line.split("127.0.0.1:").nth(1).unwrap().chars().take_while(char::is_ascii_digit).collect::<String>();
        Self { child, port: port.parse().unwrap(), id: 0 }
    }

    /// Raw POST /mcp: (status, body).
    fn post(&self, headers: &str, body: &str) -> (u16, String) {
        let mut sock = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(300))).unwrap();
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.port,
            body.len()
        );
        sock.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).unwrap();
        let status = resp.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = resp.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
        (status, body)
    }
}

impl Transport for Http {
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let body = json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params }).to_string();
        let (status, text) = self.post(&format!("Authorization: Bearer {TOKEN}\r\n"), &body);
        assert_eq!(status, 200, "{method}: {text}");
        let reply: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(reply["id"], self.id);
        reply
    }
    fn name(&self) -> &'static str {
        "http"
    }
}

/// Ok(tool result JSON) or Err(error text).
fn tool(t: &mut dyn Transport, name: &str, args: Value) -> Result<Value, String> {
    let reply = t.request("tools/call", json!({ "name": name, "arguments": args }));
    if let Some(err) = reply.get("error").filter(|e| !e.is_null()) {
        return Err(err["message"].as_str().unwrap_or_default().to_string());
    }
    let text = reply["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{name}: {reply}")).to_string();
    if reply["result"]["isError"] == true {
        Err(text)
    } else {
        Ok(serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: not JSON ({e}): {text}")))
    }
}

thread_local! {
    /// Refusals that did not happen: collected so one run lists every gap, asserted empty at the end of the scenario.
    static MISSED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The call must fail and the error must contain `text` (recorded, checked at the end of the scenario).
#[track_caller]
fn refused(res: Result<Value, String>, text: &str) {
    let at = std::panic::Location::caller();
    let miss = match res {
        Err(e) if e.contains(text) => return,
        Err(e) => format!("{at}: wrong refusal, expected {text:?}: {e}"),
        Ok(v) => format!("{at}: should be refused with {text:?}, got {v}"),
    };
    println!("MISSED {miss}");
    MISSED.with(|m| m.borrow_mut().push(miss));
}

#[track_caller]
fn ok(res: Result<Value, String>) -> Value {
    res.unwrap_or_else(|e| panic!("tool failed: {e}"))
}

// ── Scenario ─────────────────────────────────────────────────────────────────

/// Every tool `tools/list` returns. A new tool fails the suite until the scenario below covers it.
const TOOLS: &[&str] = &[
    "firesend_list_profiles", "firesend_add_connection", "firesend_test_connection", "firesend_import_ssh_config", "firesend_list_bookmarks",
    "firesend_list_remote_dir", "firesend_list_local_dir", "firesend_walk_remote_tree", "firesend_search_files",
    "firesend_stat_path", "firesend_read_remote_file", "firesend_write_remote_file", "firesend_patch_remote_file",
    "firesend_upload", "firesend_download", "firesend_relay_server_to_server", "firesend_remote_url_upload",
    "firesend_get_transfer_status", "firesend_manage_queue", "firesend_mkdir_batch", "firesend_rename_batch",
    "firesend_chmod", "firesend_delete_preview", "firesend_delete_remote", "firesend_delete_local_preview",
    "firesend_delete_local_recycle", "firesend_sync_preview", "firesend_sync_apply", "firesend_archive_inspect",
    "firesend_archive_extract", "firesend_archive_create", "firesend_exec_preview", "firesend_exec_command",
    "firesend_create_sandbox", "firesend_acquire_lease", "firesend_release_lease",
];

const OFF: &str = "MCP access is disabled for this profile";
const READ_ONLY: &str = "Profile policy is ReadOnly";
const NO_DELETE: &str = "Profile policy is ReadWriteNoDelete";
const REMOTE_JAIL: &str = "violates remote chroot jail";
const CONN_JAIL: &str = "local chroot jail";
const APP_JAIL: &str = "app-wide MCP folder limit";
const LOCAL_DELETE_OFF: &str = "Moving local files to the Recycle Bin is off for AI assistants";

struct World {
    _base: firesend_desktop::test_dir::TestDir,
    _fx: Fixture,
    _fx_untrusted: Fixture,
    untrusted_port: u16,
    data: PathBuf,
    db: PathBuf,
    remote: PathBuf,
    app: PathBuf,
    conn: PathBuf,
    other: PathBuf,
    outside: PathBuf,
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn sha(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))))
}

fn profile(db: &Path, id: &str, port: u16, exec: bool, remote_root: &str, mode: McpAccessMode, local_root: Option<&Path>) {
    let input = ProfileInput {
        id: Some(id.into()),
        name: id.into(),
        host: "127.0.0.1".into(),
        port: port as i64,
        username: "user".into(),
        auth_kind: "password".into(),
        default_remote_path: remote_root.into(),
        allow_remote_exec: exec,
        protocol: Some(Some("sftp".into())),
        ..Default::default()
    };
    app_db::save_profile(db, &input).unwrap();
    let policy = ProfileMcpPolicy {
        access_mode: mode,
        allowed_remote_root: Some(remote_root.into()),
        allowed_local_root: local_root.map(s),
    };
    security::set_profile_policy(db, id, &policy).unwrap();
}

/// A directory link that the OS follows: a junction on Windows (no privilege needed), a symlink elsewhere.
fn dir_link(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let out = Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(out.status.success(), "mklink /J: {}", String::from_utf8_lossy(&out.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

fn world() -> World {
    let base = firesend_desktop::test_dir::tempdir().unwrap();
    let b = base.path();
    let (data, remote) = (b.join("data"), b.join("remote"));
    let (app, outside) = (b.join("local").join("app"), b.join("local").join("outside"));
    let (conn, other) = (app.join("conn"), app.join("other"));
    for d in [&data, &conn, &other, &outside, &remote.join("jail").join("sub"), &remote.join("secret")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(remote.join("jail").join("a.txt"), b"alpha\nbeta\ngamma\n").unwrap();
    std::fs::write(remote.join("jail").join("sub").join("b.txt"), b"inside the sub folder").unwrap();
    std::fs::write(remote.join("secret").join("s.txt"), b"secret outside the jail").unwrap();
    std::fs::write(conn.join("up.bin"), (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>()).unwrap();
    std::fs::write(other.join("o.txt"), b"other").unwrap();
    std::fs::write(outside.join("out.txt"), b"outside").unwrap();
    // Links that lead out: local conn/escape -> outside, remote jail/escape -> secret.
    dir_link(&conn.join("escape"), &outside);
    dir_link(&remote.join("jail").join("escape"), &remote.join("secret"));

    let fx = fixture(&remote, &["--no-auth"]);
    let fx_untrusted = fixture(&b.join("remote-untrusted"), &["--no-auth"]);
    let db = data.join("firesend-desktop.sqlite");
    app_db::init(&db).unwrap();
    common::trust_test_server(&db, "127.0.0.1", fx.port);
    profile(&db, "main", fx.port, true, "/jail", McpAccessMode::FullAccess, Some(&conn));
    profile(&db, "nodel", fx.port, false, "/jail", McpAccessMode::ReadWriteNoDelete, None);
    profile(&db, "ro", fx.port, true, "/jail", McpAccessMode::ReadOnly, None);
    profile(&db, "off", fx.port, true, "/jail", McpAccessMode::Disabled, None);
    profile(&db, "untrusted", fx_untrusted.port, false, "/", McpAccessMode::FullAccess, None);
    let conn_db = rusqlite::Connection::open(&db).unwrap();
    conn_db
        .execute("INSERT INTO bookmarks (id, profile_id, name, remote_path, created_at) VALUES ('bm1', 'main', 'Jail', '/jail', 1)", [])
        .unwrap();
    security::set_global_policy(&db, &McpGlobalPolicy { allowed_local_root: Some(s(&app)), allow_local_delete: false, ..Default::default() }).unwrap();
    let untrusted_port = fx_untrusted.port;
    World { _base: base, _fx: fx, _fx_untrusted: fx_untrusted, untrusted_port, data, db, remote, app, conn, other, outside }
}

fn host_key_rows(db: &Path) -> Vec<(String, Option<String>, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn.prepare("SELECT host, key_type, fingerprint FROM host_keys ORDER BY host, key_type").unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

/// Polls firesend_get_transfer_status until the transfer ends (at most 60 s).
fn wait_transfer(t: &mut dyn Transport, id: &str) -> Value {
    let started = Instant::now();
    loop {
        let st = ok(tool(t, "firesend_get_transfer_status", json!({ "transfer_id": id })));
        let status = st["status"].as_str().unwrap_or_default().to_string();
        if ["completed", "failed", "permanently_failed", "cancelled", "canceled", "paused"].contains(&status.as_str()) {
            return st;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "transfer {id} still {status}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// One-file HTTP server on 127.0.0.1:0 for firesend_remote_url_upload; answers every request with `body`.
fn http_file_server(body: &'static [u8]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut sock in listener.incoming().map_while(Result::ok) {
            let mut buf = [0u8; 8192];
            let n = sock.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let mut resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nContent-Disposition: attachment; filename=\"fetched.bin\"\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            if !head.starts_with("HEAD") {
                resp.extend_from_slice(body);
            }
            let _ = sock.write_all(&resp);
        }
    });
    port
}

fn scenario(t: &mut dyn Transport, w: &World) {
    let who = t.name();
    println!("== scenario over {who}");
    let pins_before = host_key_rows(&w.db);

    // initialize + tools/list: every tool is covered here; no host-key tool exists.
    let init = t.request("initialize", json!({ "protocolVersion": "2024-11-05", "capabilities": {} }));
    assert_eq!(init["result"]["serverInfo"]["name"], "firesend-mcp-server");
    let tools = t.request("tools/list", json!({}));
    let names: BTreeSet<String> =
        tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, TOOLS.iter().map(|n| n.to_string()).collect(), "tools/list differs from the tools this suite covers");
    for n in &names {
        let lower = n.to_lowercase();
        assert!(!["host_key", "hostkey", "known_host", "trust", "pin"].iter().any(|k| lower.contains(k)), "{n} looks like a host-key tool");
    }
    refused(tool(t, "firesend_trust_host_key", json!({ "host": "127.0.0.1", "fingerprint": "00" })), "Unknown MCP tool");
    refused(tool(t, "firesend_known_host_remove", json!({})), "Unknown MCP tool");

    // ── profiles and connection
    let profiles = ok(tool(t, "firesend_list_profiles", json!({})));
    assert_eq!(profiles["count"], 5);
    assert!(!profiles.to_string().to_lowercase().contains("password\":\""), "no secret in the profile list");
    let conn = ok(tool(t, "firesend_test_connection", json!({ "profile_id": "main" })));
    assert_eq!(conn["status"], "connected");
    refused(tool(t, "firesend_test_connection", json!({ "profile_id": "nosuch" })), "Profile not found");
    refused(tool(t, "firesend_test_connection", json!({ "profile_id": "off" })), OFF);
    // An untrusted server is refused before login, and MCP never stores its key.
    refused(tool(t, "firesend_test_connection", json!({ "profile_id": "untrusted" })), "HOST_KEY_UNKNOWN");
    assert!(
        !host_key_rows(&w.db).iter().any(|(h, _, _)| h.contains(&w.untrusted_port.to_string())),
        "MCP stored a host key"
    );

    // A new server is saved without a password, and only a person can sign in to it.
    let new = json!({ "name": "added", "host": "localhost", "username": "user", "port": w.untrusted_port });
    let added = ok(tool(t, "firesend_add_connection", new.clone()));
    assert!(added["next_step"].as_str().unwrap().contains("firesend login added"), "{added}");
    refused(tool(t, "firesend_add_connection", new), "already saved");
    // Under another name it would be free of the limits the user gave the saved one.
    let port = firesend_desktop::app_db::get_profile(&w.db, "main").unwrap().unwrap().port;
    let again = json!({ "name": "again", "host": "127.0.0.1", "username": "other", "port": port });
    refused(tool(t, "firesend_add_connection", again), "Only the user can add it");
    // Nor one that the user removed: its key is still trusted.
    firesend_desktop::app_db::save_host_key_port(&w.db, "gone.example", 22, "SHA256:x").unwrap();
    refused(tool(t, "firesend_add_connection", json!({ "name": "gone", "host": "gone.example", "username": "u" })), "Only the user can add it");
    assert!(firesend_desktop::app_db::remove_host_key(&w.db, "gone.example", "", "SHA256:x", "test").unwrap());
    refused(tool(t, "firesend_add_connection", json!({ "name": "x; reboot", "host": "a", "username": "b" })), "cannot be the name");
    refused(tool(t, "firesend_add_connection", json!({ "name": "x", "host": "a", "username": "b", "port": 70000 })), "port must be");
    refused(tool(t, "firesend_test_connection", json!({ "profile_id": "added" })), "HOST_KEY_UNKNOWN");
    let saved = firesend_desktop::app_db::get_profile(&w.db, added["id"].as_str().unwrap()).unwrap().unwrap();
    assert!(!saved.allow_remote_exec, "commands stay off until the user allows them");
    firesend_desktop::app_db::delete_profile(&w.db, &saved.id).unwrap();

    let ssh_config = w.conn.join("ssh_config");
    std::fs::write(&ssh_config, "Host e2e-imported\n  HostName 192.0.2.9\n  User x\n").unwrap();
    let parsed = ok(tool(t, "firesend_import_ssh_config", json!({ "path": s(&ssh_config) })));
    assert_eq!(parsed["total_count"], 1, "{parsed}");
    std::fs::write(w.outside.join("ssh_config"), "Host leak\n  HostName 192.0.2.10\n").unwrap();
    refused(tool(t, "firesend_import_ssh_config", json!({ "path": s(&w.outside.join("ssh_config")) })), APP_JAIL);

    let bm = ok(tool(t, "firesend_list_bookmarks", json!({ "profile_id": "main" })));
    assert_eq!(bm["bookmarks"][0]["remote_path"], "/jail", "{bm}");
    assert_eq!(ok(tool(t, "firesend_list_bookmarks", json!({ "profile_id": "nodel" })))["bookmarks"], json!([]));

    // ── browse, walk, search, stat
    let listed = ok(tool(t, "firesend_list_remote_dir", json!({ "profile_id": "main", "path": "/jail" })));
    let entry_names: BTreeSet<&str> = listed["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert!(entry_names.contains("a.txt") && entry_names.contains("sub"), "{listed}");
    refused(tool(t, "firesend_list_remote_dir", json!({ "profile_id": "main", "path": "/secret" })), REMOTE_JAIL);
    refused(tool(t, "firesend_list_remote_dir", json!({ "profile_id": "main", "path": "/jail/../secret" })), REMOTE_JAIL);
    refused(tool(t, "firesend_list_remote_dir", json!({ "profile_id": "off", "path": "/jail" })), OFF);

    let local = ok(tool(t, "firesend_list_local_dir", json!({ "path": s(&w.conn) })));
    assert!(local["entries"].as_array().unwrap().iter().any(|e| e["name"] == "up.bin"), "{local}");
    refused(tool(t, "firesend_list_local_dir", json!({ "path": s(&w.outside) })), APP_JAIL);
    refused(tool(t, "firesend_list_local_dir", json!({ "path": s(&w.conn.join("escape")) })), "outside");

    let walked = ok(tool(t, "firesend_walk_remote_tree", json!({ "profile_id": "main", "root_path": "/jail/sub" })));
    assert_eq!(walked["summary"]["files"], 1, "{walked}");
    refused(tool(t, "firesend_walk_remote_tree", json!({ "profile_id": "main", "root_path": "/secret" })), REMOTE_JAIL);

    let found = ok(tool(t, "firesend_search_files", json!({ "location": "remote", "profile_id": "main", "root_path": "/jail/sub", "pattern": "b.t" })));
    assert_eq!(found["count"], 1, "{found}");
    let found = ok(tool(t, "firesend_search_files", json!({ "location": "local", "root_path": s(&w.other), "pattern": "o.txt" })));
    assert_eq!(found["count"], 1, "{found}");
    refused(tool(t, "firesend_search_files", json!({ "location": "local", "root_path": s(&w.outside), "pattern": "out" })), APP_JAIL);
    refused(tool(t, "firesend_search_files", json!({ "location": "remote", "profile_id": "main", "root_path": "/secret", "pattern": "s" })), REMOTE_JAIL);

    let st = ok(tool(t, "firesend_stat_path", json!({ "profile_id": "main", "path": "/jail/a.txt" })));
    assert_eq!((st["size"].as_u64(), st["is_dir"].as_bool()), (Some(17), Some(false)), "{st}");
    let st = ok(tool(t, "firesend_stat_path", json!({ "path": s(&w.conn.join("up.bin")) })));
    assert_eq!(st["size"], 200_000);
    refused(tool(t, "firesend_stat_path", json!({ "profile_id": "main", "path": "/secret/s.txt" })), REMOTE_JAIL);
    refused(tool(t, "firesend_stat_path", json!({ "profile_id": "off", "path": "/jail/a.txt" })), OFF);
    refused(tool(t, "firesend_stat_path", json!({ "path": s(&w.outside.join("out.txt")) })), APP_JAIL);

    // ── read, write, patch
    let read = ok(tool(t, "firesend_read_remote_file", json!({ "profile_id": "ro", "path": "/jail/a.txt" })));
    assert_eq!(read["content"], "alpha\nbeta\ngamma\n");
    let tail = ok(tool(t, "firesend_read_remote_file", json!({ "profile_id": "main", "path": "/jail/a.txt", "mode": "tail_bytes", "length_bytes": 6 })));
    assert_eq!(tail["content"], "gamma\n");
    refused(tool(t, "firesend_read_remote_file", json!({ "profile_id": "main", "path": "/secret/s.txt" })), REMOTE_JAIL);
    // A link on the server inside the root (jail/escape -> secret) leads out of it: refused on the real path
    // (round 30; every tool is covered in src/mcp/remote_jail.rs).
    refused(tool(t, "firesend_read_remote_file", json!({ "profile_id": "main", "path": "/jail/escape/s.txt" })), REMOTE_JAIL);

    let written = ok(tool(t, "firesend_write_remote_file", json!({ "profile_id": "main", "path": "/jail/w.txt", "content": "one two three" })));
    assert_eq!(written["sha256"], hex::encode(Sha256::digest(b"one two three")));
    assert_eq!(std::fs::read(w.remote.join("jail").join("w.txt")).unwrap(), b"one two three");
    refused(tool(t, "firesend_write_remote_file", json!({ "profile_id": "ro", "path": "/jail/ro.txt", "content": "x" })), READ_ONLY);
    refused(tool(t, "firesend_write_remote_file", json!({ "profile_id": "main", "path": "/secret/w.txt", "content": "x" })), REMOTE_JAIL);
    assert!(!w.remote.join("jail").join("ro.txt").exists() && !w.remote.join("secret").join("w.txt").exists());

    ok(tool(t, "firesend_patch_remote_file", json!({ "profile_id": "main", "path": "/jail/w.txt", "patches": [{ "search": "two", "replace": "2" }] })));
    assert_eq!(std::fs::read(w.remote.join("jail").join("w.txt")).unwrap(), b"one 2 three");
    refused(tool(t, "firesend_patch_remote_file", json!({ "profile_id": "main", "path": "/jail/w.txt", "patches": [{ "search": "absent", "replace": "x" }] })), "not found");
    refused(tool(t, "firesend_patch_remote_file", json!({ "profile_id": "ro", "path": "/jail/w.txt", "patches": [{ "search": "one", "replace": "1" }] })), READ_ONLY);
    assert_eq!(std::fs::read(w.remote.join("jail").join("w.txt")).unwrap(), b"one 2 three");

    // ── upload, download, status, queue
    let up = ok(tool(t, "firesend_upload", json!({ "profile_id": "main", "local_path": s(&w.conn.join("up.bin")), "remote_path": "/jail", "wait_timeout_ms": 60000 })));
    assert_eq!(up["status"], "completed", "{up}");
    assert_eq!(sha(&w.remote.join("jail").join("up.bin")), sha(&w.conn.join("up.bin")));
    let up_id = up["transfer_id"].as_str().unwrap().to_string();
    refused(tool(t, "firesend_upload", json!({ "profile_id": "main", "local_path": s(&w.other.join("o.txt")), "remote_path": "/jail" })), CONN_JAIL);
    refused(tool(t, "firesend_upload", json!({ "profile_id": "nodel", "local_path": s(&w.outside.join("out.txt")), "remote_path": "/jail" })), APP_JAIL);
    refused(tool(t, "firesend_upload", json!({ "profile_id": "main", "local_path": s(&w.conn.join("escape").join("out.txt")), "remote_path": "/jail" })), "outside");
    refused(tool(t, "firesend_upload", json!({ "profile_id": "ro", "local_path": s(&w.conn.join("up.bin")), "remote_path": "/jail" })), READ_ONLY);
    assert!(!w.remote.join("jail").join("o.txt").exists() && !w.remote.join("jail").join("out.txt").exists());

    let dl_dir = w.conn.join(format!("dl-{who}"));
    std::fs::create_dir_all(&dl_dir).unwrap();
    let down = ok(tool(t, "firesend_download", json!({ "profile_id": "main", "remote_path": "/jail/a.txt", "local_destination": s(&dl_dir), "wait_timeout_ms": 60000 })));
    assert_eq!(down["status"], "completed", "{down}");
    assert_eq!(std::fs::read(dl_dir.join("a.txt")).unwrap(), b"alpha\nbeta\ngamma\n");
    refused(tool(t, "firesend_download", json!({ "profile_id": "main", "remote_path": "/jail/a.txt", "local_destination": s(&w.other) })), CONN_JAIL);
    refused(tool(t, "firesend_download", json!({ "profile_id": "nodel", "remote_path": "/jail/a.txt", "local_destination": s(&w.outside) })), APP_JAIL);
    refused(tool(t, "firesend_download", json!({ "profile_id": "main", "remote_path": "/jail/a.txt", "local_destination": s(&w.conn.join("escape")) })), "outside");
    refused(tool(t, "firesend_download", json!({ "profile_id": "main", "remote_path": "/secret/s.txt", "local_destination": s(&dl_dir) })), REMOTE_JAIL);
    assert!(!w.outside.join("a.txt").exists() && !w.other.join("a.txt").exists() && !dl_dir.join("s.txt").exists());

    let status = ok(tool(t, "firesend_get_transfer_status", json!({ "transfer_id": up_id })));
    assert_eq!((status["status"].as_str(), status["done_bytes"].as_u64()), (Some("completed"), Some(200_000)), "{status}");
    refused(tool(t, "firesend_get_transfer_status", json!({ "transfer_id": "no-such-transfer" })), "not found");
    let retried = ok(tool(t, "firesend_manage_queue", json!({ "action": "retry", "transfer_id": up_id })));
    assert_eq!(retried["status"], "ok", "{retried}");
    wait_transfer(t, &up_id);
    refused(tool(t, "firesend_manage_queue", json!({ "action": "explode", "transfer_id": up_id })), "Invalid queue action");

    // ── relay and remote URL (both into the jail)
    // Headless relay (round 30): queued by profile on each server's own pool, no GUI relay session needed. The
    // source is "nodel" (no remote exec), so the SFTP bridge copies the bytes; with exec the fixture only mocks the
    // server-to-server rsync.
    let relay = ok(tool(t, "firesend_relay_server_to_server", json!({ "source_profile_id": "nodel", "source_path": "/jail/a.txt", "target_profile_id": "main", "target_path": format!("/jail/relay-{who}") })));
    let relayed = wait_transfer(t, relay["transfer_id"].as_str().unwrap());
    assert_eq!(relayed["status"], "completed", "{relayed}");
    assert_eq!(std::fs::read(w.remote.join("jail").join(format!("relay-{who}")).join("a.txt")).unwrap(), b"alpha\nbeta\ngamma\n");
    refused(tool(t, "firesend_relay_server_to_server", json!({ "source_profile_id": "main", "source_path": "/jail/a.txt", "target_profile_id": "ro", "target_path": "/jail" })), READ_ONLY);
    refused(tool(t, "firesend_relay_server_to_server", json!({ "source_profile_id": "main", "source_path": "/secret/s.txt", "target_profile_id": "nodel", "target_path": "/jail" })), REMOTE_JAIL);

    let http_port = http_file_server(b"fetched over http\n");
    let url_dir = format!("/jail/url-{who}");
    std::fs::create_dir_all(w.remote.join(url_dir.trim_start_matches('/'))).unwrap();
    // The URL is fetched (a local HTTP thread) and the file lands on main's server, not another open connection.
    let fetched = ok(tool(t, "firesend_remote_url_upload", json!({ "profile_id": "main", "url": format!("http://127.0.0.1:{http_port}/fetched.bin"), "remote_destination_path": url_dir })));
    assert_eq!(fetched["status"], "running", "{fetched}");
    let done = wait_transfer(t, fetched["transfer_id"].as_str().unwrap());
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(std::fs::read(w.remote.join(url_dir.trim_start_matches('/')).join("fetched.bin")).unwrap(), b"fetched over http\n");
    refused(tool(t, "firesend_remote_url_upload", json!({ "profile_id": "ro", "url": format!("http://127.0.0.1:{http_port}/x"), "remote_destination_path": "/jail" })), READ_ONLY);
    refused(tool(t, "firesend_remote_url_upload", json!({ "profile_id": "main", "url": "file:///etc/passwd", "remote_destination_path": "/jail" })), "Only HTTP and HTTPS");

    // ── mkdir, rename, chmod
    let made = ok(tool(t, "firesend_mkdir_batch", json!({ "profile_id": "main", "directories": [format!("/jail/made-{who}")] })));
    assert_eq!(made["created"].as_array().unwrap().len(), 1);
    assert!(w.remote.join("jail").join(format!("made-{who}")).is_dir());
    refused(tool(t, "firesend_mkdir_batch", json!({ "profile_id": "ro", "directories": ["/jail/ro-dir"] })), READ_ONLY);
    refused(tool(t, "firesend_mkdir_batch", json!({ "profile_id": "main", "directories": ["/secret/x"] })), REMOTE_JAIL);
    assert!(!w.remote.join("jail").join("ro-dir").exists() && !w.remote.join("secret").join("x").exists());

    ok(tool(t, "firesend_rename_batch", json!({ "profile_id": "main", "items": [{ "from": "/jail/w.txt", "to": format!("/jail/w-{who}.txt") }] })));
    assert!(w.remote.join("jail").join(format!("w-{who}.txt")).is_file() && !w.remote.join("jail").join("w.txt").exists());
    refused(tool(t, "firesend_rename_batch", json!({ "profile_id": "main", "items": [{ "from": format!("/jail/w-{who}.txt"), "to": "/secret/stolen.txt" }] })), REMOTE_JAIL);
    let lfrom = w.conn.join(format!("ren-{who}.txt"));
    std::fs::write(&lfrom, b"r").unwrap();
    ok(tool(t, "firesend_rename_batch", json!({ "items": [{ "from": s(&lfrom), "to": s(&w.conn.join(format!("ren2-{who}.txt"))) }] })));
    assert!(w.conn.join(format!("ren2-{who}.txt")).is_file());
    refused(tool(t, "firesend_rename_batch", json!({ "items": [{ "from": s(&w.conn.join(format!("ren2-{who}.txt"))), "to": s(&w.outside.join("moved.txt")) }] })), APP_JAIL);
    assert!(w.conn.join(format!("ren2-{who}.txt")).is_file() && !w.outside.join("moved.txt").exists());

    let chmod = ok(tool(t, "firesend_chmod", json!({ "profile_id": "main", "path": "/jail/a.txt", "mode_octal": "0644" })));
    assert_eq!(chmod["status"], "chmod_applied", "{chmod}");
    refused(tool(t, "firesend_chmod", json!({ "profile_id": "ro", "path": "/jail/a.txt", "mode_octal": "0777" })), READ_ONLY);
    refused(tool(t, "firesend_chmod", json!({ "profile_id": "main", "path": "/secret/s.txt", "mode_octal": "0777" })), REMOTE_JAIL);

    // ── two-phase remote delete
    let doomed = format!("/jail/doomed-{who}");
    std::fs::create_dir_all(w.remote.join(doomed.trim_start_matches('/'))).unwrap();
    std::fs::write(w.remote.join(doomed.trim_start_matches('/')).join("d.txt"), b"bye").unwrap();
    let preview = ok(tool(t, "firesend_delete_preview", json!({ "profile_id": "main", "paths": [doomed] })));
    assert_eq!(preview["total_files"], 1, "{preview}");
    let token = preview["confirmation_token"].as_str().unwrap().to_string();
    refused(tool(t, "firesend_delete_preview", json!({ "profile_id": "main", "paths": ["/secret"] })), REMOTE_JAIL);
    refused(tool(t, "firesend_delete_remote", json!({ "profile_id": "main", "paths": [doomed], "confirmation_token": "forged" })), "Malformed confirmation token");
    refused(tool(t, "firesend_delete_remote", json!({ "profile_id": "main", "paths": ["/jail/a.txt"], "confirmation_token": token })), "Invalid confirmation token");
    refused(tool(t, "firesend_delete_remote", json!({ "profile_id": "nodel", "paths": [doomed], "confirmation_token": token })), NO_DELETE);
    assert!(w.remote.join(doomed.trim_start_matches('/')).join("d.txt").exists() && w.remote.join("jail").join("a.txt").exists());
    let deleted = ok(tool(t, "firesend_delete_remote", json!({ "profile_id": "main", "paths": [doomed], "confirmation_token": token })));
    assert_eq!(deleted["status"], "deleted", "{deleted}");
    assert!(!w.remote.join(doomed.trim_start_matches('/')).exists());

    // ── two-phase local delete (Recycle Bin / Trash), app-wide switch off then on
    let victim = w.conn.join(format!("recycle-{who}.txt"));
    std::fs::write(&victim, b"recycle me").unwrap();
    refused(tool(t, "firesend_delete_local_preview", json!({ "paths": [s(&victim)] })), LOCAL_DELETE_OFF);
    refused(tool(t, "firesend_delete_local_recycle", json!({ "paths": [s(&victim)], "confirmation_token": "0.x" })), LOCAL_DELETE_OFF);
    security::set_global_policy(&w.db, &McpGlobalPolicy { allowed_local_root: Some(s(&w.app)), allow_local_delete: true, ..Default::default() }).unwrap();
    refused(tool(t, "firesend_delete_local_preview", json!({ "paths": [s(&w.outside.join("out.txt"))] })), APP_JAIL);
    let lpreview = ok(tool(t, "firesend_delete_local_preview", json!({ "paths": [s(&victim)] })));
    assert_eq!(lpreview["total_files"], 1);
    let ltoken = lpreview["confirmation_token"].as_str().unwrap().to_string();
    refused(tool(t, "firesend_delete_local_recycle", json!({ "paths": [s(&victim)], "confirmation_token": "0.forged" })), "onfirmation token");
    refused(tool(t, "firesend_delete_local_recycle", json!({ "paths": [s(&w.other.join("o.txt"))], "confirmation_token": ltoken })), "onfirmation token");
    assert!(victim.exists() && w.other.join("o.txt").exists());
    let recycled = tool(t, "firesend_delete_local_recycle", json!({ "paths": [s(&victim)], "confirmation_token": ltoken }));
    if cfg!(any(windows, target_os = "linux")) {
        assert_eq!(ok(recycled)["status"], "moved_to_recycle_bin");
        assert!(!victim.exists());
    } else {
        refused(recycled, "only supported");
    }
    security::set_global_policy(&w.db, &McpGlobalPolicy { allowed_local_root: Some(s(&w.app)), allow_local_delete: false, ..Default::default() }).unwrap();

    // ── sync preview / apply (push a folder into the jail)
    let sync_local = w.conn.join(format!("sync-{who}"));
    std::fs::create_dir_all(&sync_local).unwrap();
    for i in 0..3 {
        std::fs::write(sync_local.join(format!("f{i}.txt")), format!("file {i}")).unwrap();
    }
    let sync_remote = format!("/jail/sync-{who}");
    std::fs::create_dir_all(w.remote.join(sync_remote.trim_start_matches('/'))).unwrap();
    std::fs::write(w.remote.join(sync_remote.trim_start_matches('/')).join("extra.txt"), b"only remote").unwrap();
    let plan = ok(tool(t, "firesend_sync_preview", json!({ "profile_id": "main", "local_path": s(&sync_local), "remote_path": sync_remote, "mode": "push", "delete": true })));
    assert_eq!((plan["totals"]["uploadNewCount"].as_u64(), plan["totals"]["deleteExtraneousCount"].as_u64()), (Some(3), Some(1)), "{plan}");
    refused(tool(t, "firesend_sync_preview", json!({ "profile_id": "main", "local_path": s(&w.other), "remote_path": "/jail" })), CONN_JAIL);
    refused(tool(t, "firesend_sync_preview", json!({ "profile_id": "main", "local_path": s(&sync_local), "remote_path": "/secret" })), REMOTE_JAIL);
    let plan_id = plan["plan_id"].as_str().unwrap();
    refused(tool(t, "firesend_sync_apply", json!({ "plan_id": plan_id, "confirmation_token": "forged" })), "onfirmation token");
    let applied = ok(tool(t, "firesend_sync_apply", json!({ "plan_id": plan_id, "confirmation_token": plan["confirmation_token"] })));
    assert_eq!((applied["queued_transfers"].as_u64(), applied["skipped_deletes"].as_array().map(Vec::len)), (Some(3), Some(1)), "{applied}");
    let started = Instant::now();
    while (0..3).any(|i| std::fs::read(w.remote.join(sync_remote.trim_start_matches('/')).join(format!("f{i}.txt"))).ok() != Some(format!("file {i}").into_bytes())) {
        assert!(started.elapsed() < Duration::from_secs(60), "sync uploads did not finish");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(w.remote.join(sync_remote.trim_start_matches('/')).join("extra.txt").exists(), "deletes not requested stay");
    // The same plan with include_deletes on a connection that may not delete: refused, nothing deleted.
    let plan2 = ok(tool(t, "firesend_sync_preview", json!({ "profile_id": "nodel", "local_path": s(&w.app), "remote_path": sync_remote, "mode": "push", "delete": true })));
    refused(tool(t, "firesend_sync_apply", json!({ "plan_id": plan2["plan_id"], "confirmation_token": plan2["confirmation_token"], "include_deletes": true })), NO_DELETE);
    assert!(w.remote.join(sync_remote.trim_start_matches('/')).join("extra.txt").exists());

    // ── archives
    let zip = w.conn.join(format!("a-{who}.zip"));
    let created = ok(tool(t, "firesend_archive_create", json!({ "archive_path": s(&zip), "source_paths": [s(&w.conn.join("up.bin"))] })));
    assert!(zip.is_file(), "{created}");
    refused(tool(t, "firesend_archive_create", json!({ "archive_path": s(&w.conn.join("bad.zip")), "source_paths": [s(&w.outside.join("out.txt"))] })), APP_JAIL);
    refused(tool(t, "firesend_archive_create", json!({ "archive_path": s(&w.outside.join("bad.zip")), "source_paths": [s(&w.conn.join("up.bin"))] })), APP_JAIL);
    assert!(!w.conn.join("bad.zip").exists() && !w.outside.join("bad.zip").exists());
    let inspected = ok(tool(t, "firesend_archive_inspect", json!({ "path": s(&zip) })));
    assert!(inspected.to_string().contains("up.bin"), "{inspected}");
    std::fs::copy(&zip, w.outside.join("copy.zip")).unwrap();
    refused(tool(t, "firesend_archive_inspect", json!({ "path": s(&w.outside.join("copy.zip")) })), APP_JAIL);
    let unzip = w.conn.join(format!("unzip-{who}"));
    ok(tool(t, "firesend_archive_extract", json!({ "archive_path": s(&zip), "destination_dir": s(&unzip) })));
    assert_eq!(sha(&unzip.join("up.bin")), sha(&w.conn.join("up.bin")));
    refused(tool(t, "firesend_archive_extract", json!({ "archive_path": s(&zip), "destination_dir": s(&w.outside.join("x")) })), APP_JAIL);
    assert!(!w.outside.join("x").exists());

    // ── exec, sandbox, leases
    let pre = ok(tool(t, "firesend_exec_preview", json!({ "profile_id": "main", "command": "echo hi" })));
    assert_eq!(pre["allow_remote_exec"], true);
    let pre = ok(tool(t, "firesend_exec_preview", json!({ "profile_id": "nodel", "command": "echo hi" })));
    assert_eq!(pre["allow_remote_exec"], false);
    let pre = ok(tool(t, "firesend_exec_preview", json!({ "profile_id": "ro", "command": "echo hi" })));
    if pre["allow_remote_exec"] != false {
        // Soft like refused(), so the exec_command and lease cases below still run and report.
        let miss = format!("{}: a read-only connection does not run commands: {pre}", std::panic::Location::caller());
        println!("MISSED {miss}");
        MISSED.with(|m| m.borrow_mut().push(miss));
    }
    let ran = ok(tool(t, "firesend_exec_command", json!({ "profile_id": "main", "command": "echo e2e-hello" })));
    assert_eq!((ran["exit_code"].as_i64(), ran["output"].as_str().map(str::trim)), (Some(0), Some("e2e-hello")), "{ran}");
    refused(tool(t, "firesend_exec_command", json!({ "profile_id": "nodel", "command": "echo x" })), "allow_remote_exec = false");
    refused(tool(t, "firesend_exec_command", json!({ "profile_id": "ro", "command": "echo x" })), READ_ONLY);
    refused(tool(t, "firesend_exec_command", json!({ "profile_id": "off", "command": "echo x" })), OFF);

    let sbx = ok(tool(t, "firesend_create_sandbox", json!({ "profile_id": "main", "name": who })));
    let sbx_path = sbx["remote_path"].as_str().unwrap();
    assert!(sbx_path.starts_with("/jail/.firesend-sbx-") && w.remote.join(sbx_path.trim_start_matches('/')).is_dir(), "{sbx}");
    refused(tool(t, "firesend_create_sandbox", json!({ "profile_id": "ro" })), READ_ONLY);

    let lease = ok(tool(t, "firesend_acquire_lease", json!({ "profile_id": "main", "path": "/jail/a.txt", "holder": "agent-a" })));
    let lease_id = lease["lease"]["lease_id"].as_str().unwrap().to_string();
    refused(tool(t, "firesend_acquire_lease", json!({ "profile_id": "main", "path": "/jail/a.txt", "holder": "agent-b" })), "currently leased");
    refused(tool(t, "firesend_write_remote_file", json!({ "profile_id": "main", "path": "/jail/a.txt", "content": "clobber", "holder": "agent-b" })), "advisory lease");
    refused(tool(t, "firesend_acquire_lease", json!({ "profile_id": "main", "path": "/secret/s.txt", "holder": "agent-a" })), REMOTE_JAIL);
    refused(tool(t, "firesend_acquire_lease", json!({ "profile_id": "off", "path": "/jail/a.txt", "holder": "agent-a" })), OFF);
    refused(tool(t, "firesend_release_lease", json!({ "profile_id": "main", "path": "/jail/a.txt", "holder": "agent-b" })), "Cannot release lease held by");
    let released = ok(tool(t, "firesend_release_lease", json!({ "lease_id": lease_id })));
    assert_eq!(released["released"], true);
    assert_eq!(std::fs::read(w.remote.join("jail").join("a.txt")).unwrap(), b"alpha\nbeta\ngamma\n");

    let missed = MISSED.with(|m| std::mem::take(&mut *m.borrow_mut()));
    assert!(missed.is_empty(), "{} refusal(s) missing over {who}:\n{}", missed.len(), missed.join("\n"));
    // Nothing above added, replaced or removed a pin.
    assert_eq!(host_key_rows(&w.db), pins_before, "an MCP call changed the host-key pins");
    println!("== scenario over {who}: every tool passed");
}

#[test]
fn mcp_live_every_tool_over_stdio() {
    let w = world();
    let mut t = Stdio_::start(&w.data);
    scenario(&mut t, &w);
    drop(t.stdin.take()); // EOF ends the server loop
    assert!(t.child.wait().unwrap().success());
}

#[test]
fn mcp_live_every_tool_over_http_and_the_token_is_required() {
    let w = world();
    let mut t = Http::start(&w.data);
    let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }).to_string();
    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "firesend_list_profiles", "arguments": {} } }).to_string();
    for (headers, status) in [
        ("", 401),
        ("Authorization: Bearer wrong-token-0123456789\r\n", 401),
        ("Authorization: Basic ZTJlOmUyZQ==\r\n", 401),
        (&*format!("Authorization: Bearer {TOKEN}\r\nOrigin: http://evil.example\r\n"), 403),
    ] {
        for body in [&init, &list] {
            let (got, text) = t.post(headers, body);
            assert_eq!(got, status, "{headers:?}: {text}");
            assert!(!text.contains("profiles"), "a refused request got data: {text}");
        }
    }
    scenario(&mut t, &w);
}

/// `firesend mcp --http` refuses an empty token and never starts without one it can print.
#[test]
fn mcp_live_http_refuses_an_empty_token_and_prints_a_generated_one_once() {
    let base = firesend_desktop::test_dir::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_firesend"))
        .args(["mcp", "--http", "127.0.0.1:0"])
        .env("FIRESEND_DATA_DIR", base.path())
        .env("FIRESEND_MCP_TOKEN", "")
        .env_remove("FIRESEND_MCP_TOKEN_FILE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("FIRESEND_MCP_TOKEN: the token must not be empty"));

    let mut child = spawn_server(base.path(), &["mcp", "--http", "127.0.0.1:0"]);
    let line = wait_stderr(&mut child, "[MCP_HTTP] Listening");
    let _ = child.kill();
    let _ = child.wait();
    let token = line.split("Bearer ").nth(1).unwrap().split('"').next().unwrap();
    assert_eq!(token.len(), 64, "generated token printed once: {line}");
}
