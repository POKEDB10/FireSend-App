#[cfg(target_os = "linux")]
pub(crate) mod beneath;
pub mod http;
pub(crate) mod remote_jail;
pub mod resources;
pub mod security;
pub mod tools;
#[cfg(unix)]
pub mod unix_socket;
pub mod windows_pipe_security;

pub use http::run_cli_http_server;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    app_db,
    models::TransferSettings,
    progress_batcher::ProgressBatcher,
    state::{AppState, TransferAutotuneState},
};

/// Sends an event with its data to the app's windows.
pub type EmitToGui = dyn Fn(&str, Value) + Send + Sync;

/// The app's windows, as the assistant tools see them. No `AppHandle` here: the handle alone links GTK and WebKit into
/// the command line, which then does not start on a Linux server without them (round 83).
pub struct Gui {
    pub emit: Box<EmitToGui>,
    /// Transfers an assistant starts inside the app report exactly like the app's own.
    pub observer: Arc<dyn crate::transfer_observer::TransferObserver>,
}

pub struct McpServerContext {
    pub state: Arc<AppState>,
    pub security: security::McpSecurityManager,
    pub snapshot_cache: tools::McpDirSnapshotCache,
    pub lease_manager: Arc<tools::McpLeaseManager>,
    pub active_client_count: Arc<AtomicUsize>,
    pub total_tool_calls: Arc<AtomicU64>,
    /// Only inside the app.
    pub gui: Option<Gui>,
}

impl McpServerContext {
    pub fn new(state: Arc<AppState>, gui: Option<Gui>) -> Self {
        Self {
            state,
            security: security::McpSecurityManager::new(),
            snapshot_cache: tools::McpDirSnapshotCache::new(),
            lease_manager: Arc::new(tools::McpLeaseManager::new()),
            active_client_count: Arc::new(AtomicUsize::new(0)),
            total_tool_calls: Arc::new(AtomicU64::new(0)),
            gui,
        }
    }

    /// Local path check for every MCP tool: the profile root (when given) and the app-wide root (when set)
    /// both apply. The app-wide root is read from SQLite each time (one cached-statement read), so a change
    /// takes effect at once, also in a headless server process. An unreadable setting refuses the path.
    pub fn validate_local_path(
        &self,
        policy: Option<&security::ProfileMcpPolicy>,
        local_path: &str,
    ) -> Result<PathBuf, String> {
        let global = security::get_global_policy(&self.state.db_path)?;
        self.security
            .validate_local_path_with_app_root(policy, global.allowed_local_root.as_deref(), local_path)
    }

    /// The re-check at the OS call for the same roots `validate_local_path` applies (see `LocalPathGuard`).
    pub fn local_guard(&self, policy: Option<&security::ProfileMcpPolicy>) -> Result<security::LocalPathGuard, String> {
        self.local_roots(policy).map(|roots| roots.guard())
    }

    /// The same roots, in the form a queued transfer stores them (see `transfer::mcp_guard`).
    pub fn local_roots(&self, policy: Option<&security::ProfileMcpPolicy>) -> Result<security::McpLocalRoots, String> {
        let global = security::get_global_policy(&self.state.db_path)?;
        Ok(security::McpLocalRoots {
            profile_root: policy.and_then(|p| p.allowed_local_root.clone()),
            app_root: global.allowed_local_root,
        })
    }
}

// ── OS CRT stdout Descriptor Lock ─────────────────────────────────────────────

#[cfg(windows)]
extern "C" {
    fn _dup(fd: i32) -> i32;
    fn _dup2(src: i32, dst: i32) -> i32;
    fn _get_osfhandle(fd: i32) -> isize;
}

#[cfg(not(windows))]
extern "C" {
    fn dup(fd: i32) -> i32;
    fn dup2(src: i32, dst: i32) -> i32;
}

pub fn lock_stdout_for_mcp_stdio() -> Result<tokio::fs::File, String> {
    #[cfg(windows)]
    {
        // SAFETY: Invokes CRT _dup to duplicate stdout (FD 1), and _dup2 to redirect FD 1 to stderr (FD 2).
        // Then we retrieve the OS handle for the duplicated descriptor and wrap it in an exclusive tokio File.
        let (_, os_handle) = unsafe {
            let d_fd = _dup(1);
            if d_fd < 0 {
                return Err("Failed to duplicate stdout file descriptor (_dup)".to_string());
            }
            if _dup2(2, 1) < 0 {
                return Err("Failed to redirect stdout descriptor to stderr (_dup2)".to_string());
            }
            let handle = _get_osfhandle(d_fd);
            if handle == -1 {
                return Err("Failed to get OS handle from duplicated fd".to_string());
            }
            (d_fd, handle)
        };
        use std::os::windows::io::FromRawHandle;
        let std_file = unsafe { std::fs::File::from_raw_handle(os_handle as std::os::windows::io::RawHandle) };
        Ok(tokio::fs::File::from_std(std_file))
    }

    #[cfg(not(windows))]
    {
        // SAFETY: Invokes POSIX dup to duplicate stdout (FD 1), and dup2 to redirect FD 1 to stderr (FD 2).
        let dupped_fd = unsafe {
            let d_fd = dup(1);
            if d_fd < 0 {
                return Err("Failed to duplicate stdout file descriptor (dup)".to_string());
            }
            if dup2(2, 1) < 0 {
                return Err("Failed to redirect stdout descriptor to stderr (dup2)".to_string());
            }
            d_fd
        };
        use std::os::unix::io::FromRawFd;
        let std_file = unsafe { std::fs::File::from_raw_fd(dupped_fd) };
        Ok(tokio::fs::File::from_std(std_file))
    }
}

// ── Gapless Named Pipe GUI Bridge ─────────────────────────────────────────────

pub fn gui_bridge_endpoint() -> String {
    #[cfg(windows)]
    let raw_user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "default".to_string());
    #[cfg(windows)]
    let clean_user: String = raw_user
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    #[cfg(windows)]
    {
        format!(r"\\.\pipe\firesend-mcp-bridge-{clean_user}")
    }
    #[cfg(not(windows))]
    {
        unix_socket::bridge_socket_path().display().to_string()
    }
}

pub fn start_gui_mcp_bridge_listener(ctx: Arc<McpServerContext>) {
    let endpoint = gui_bridge_endpoint();

    std::thread::Builder::new()
        .name("firesend-mcp-bridge".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("[MCP_BRIDGE] Failed to build Tokio runtime: {e}");
                    return;
                }
            };

            rt.block_on(async move {
                #[cfg(windows)]
                {
                    use tokio::net::windows::named_pipe::ServerOptions;
                    let mut server = match windows_pipe_security::create_hardened_named_pipe_server(&endpoint, true) {
                        Ok(s) => s,
                        Err(e) => {
                            eprintln!("[MCP_BRIDGE] Failed to create initial hardened named pipe {}: {}", endpoint, e);
                            return;
                        }
                    };
                    eprintln!("[MCP_BRIDGE] Live GUI Hardened Named-Pipe bridge listening at {}", endpoint);

                    loop {
                        if server.connect().await.is_ok() {
                            let connected_client = server;
                            // Immediately create the next hardened pipe instance BEFORE spawning client task
                            let next_server = match windows_pipe_security::create_hardened_named_pipe_server(&endpoint, false) {
                                Ok(s) => s,
                                Err(e) => {
                                    eprintln!("[MCP_BRIDGE] Failed to recreate hardened named pipe {}: {}", endpoint, e);
                                    tokio::time::sleep(Duration::from_millis(200)).await;
                                    match windows_pipe_security::create_hardened_named_pipe_server(&endpoint, false) {
                                        Ok(s2) => s2,
                                        Err(_) => return,
                                    }
                                }
                            };
                            server = next_server;
                            let client_ctx = Arc::clone(&ctx);
                            tokio::spawn(async move {
                                client_ctx.active_client_count.fetch_add(1, Ordering::SeqCst);
                                let (reader, writer) = tokio::io::split(connected_client);
                                let _ = serve_async_stream(client_ctx.clone(), reader, writer).await;
                                client_ctx.active_client_count.fetch_sub(1, Ordering::SeqCst);
                            });
                        }
                    }
                }

                #[cfg(not(windows))]
                {
                    let bound = match unix_socket::bind_bridge(Path::new(&endpoint)) {
                        Ok(Some(b)) => b,
                        Ok(None) => {
                            eprintln!("[MCP_BRIDGE] Another FireSend bridge already answers at {endpoint}; not starting a second listener");
                            return;
                        }
                        Err(e) => {
                            eprintln!("[MCP_BRIDGE] Not starting the bridge: {e}");
                            return;
                        }
                    };
                    unix_socket::remember_gui_socket(&bound);
                    if let Err(e) = serve_unix_bridge(ctx, bound.listener).await {
                        eprintln!("[MCP_BRIDGE] Bridge socket {endpoint} failed: {e}");
                    }
                }
            });
        })
        .expect("Failed to spawn MCP bridge listener thread");
}

/// Accept loop for the bridge socket: only peers running as this user are served.
#[cfg(unix)]
async fn serve_unix_bridge(ctx: Arc<McpServerContext>, listener: std::os::unix::net::UnixListener) -> Result<(), String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let listener = tokio::net::UnixListener::from_std(listener).map_err(|e| e.to_string())?;
    let euid = unix_socket::euid();
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let peer = stream.peer_cred().ok().map(|c| c.uid());
        if !unix_socket::peer_allowed(peer, euid) {
            eprintln!("[MCP_BRIDGE] Dropped a bridge connection from uid {peer:?} (this user is uid {euid})");
            continue;
        }
        let client_ctx = Arc::clone(&ctx);
        tokio::spawn(async move {
            client_ctx.active_client_count.fetch_add(1, Ordering::SeqCst);
            let (reader, writer) = tokio::io::split(stream);
            let _ = serve_async_stream(client_ctx.clone(), reader, writer).await;
            client_ctx.active_client_count.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// Remove the GUI's bridge socket on a clean exit (only the file this process bound). No-op on Windows.
pub fn remove_gui_bridge_socket() {
    #[cfg(unix)]
    unix_socket::remove_gui_socket();
}

/// Carries the requests of `input` to the app and its answers to `output`. When the input ends, the answers still open
/// are waited for: a Windows pipe cannot be closed in one direction only, so they are counted.
async fn forward_to_app<S, R, W>(app: S, input: R, mut output: W)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite,
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let (mut answers, mut requests) = tokio::io::split(app);
    let asked = AtomicUsize::new(0);
    let send = async {
        let (mut input, mut line) = (BufReader::new(input), Vec::new());
        while input.read_until(b'\n', &mut line).await.is_ok_and(|n| n > 0) {
            if !line.ends_with(b"\n") {
                line.push(b'\n');
            }
            // As `serve_async_stream`: no answer to an empty line and to a notification.
            let silent = line.trim_ascii().is_empty() || serde_json::from_slice::<McpRequest>(&line).is_ok_and(|r| r.id.is_none());
            asked.fetch_add(usize::from(!silent), Ordering::SeqCst);
            if requests.write_all(&line).await.is_err() || requests.flush().await.is_err() {
                break;
            }
            line.clear();
        }
    };
    tokio::pin!(send);
    let (mut sent_all, mut answered, mut buf) = (false, 0, vec![0; 64 * 1024]);
    while !sent_all || answered < asked.load(Ordering::SeqCst) {
        tokio::select! {
            () = &mut send, if !sent_all => sent_all = true,
            read = answers.read(&mut buf) => {
                let Some(part) = read.ok().filter(|n| *n > 0).map(|n| &buf[..n]) else { return };
                if output.write_all(part).await.is_err() || output.flush().await.is_err() {
                    return;
                }
                answered += part.iter().filter(|b| **b == b'\n').count();
            }
        }
    }
}

/// `own_db`: the database was named with `--db`. The open app works with its own, so it is not asked then.
pub async fn run_cli_stdio_router(db_path: PathBuf, own_db: bool) -> Result<(), String> {
    let exclusive_stdout = lock_stdout_for_mcp_stdio()?;
    if own_db {
        let ctx = Arc::new(McpServerContext::new(state_of_the_app(db_path), None));
        return serve_async_stream(ctx, tokio::io::stdin(), exclusive_stdout).await;
    }
    let endpoint = gui_bridge_endpoint();

    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        let mut pipe_client = None;
        for _ in 0..5 {
            match ClientOptions::new().security_qos_flags(0x00010000).open(&endpoint) {
                Ok(client) => {
                    pipe_client = Some(client);
                    break;
                }
                Err(e) if e.raw_os_error() == Some(231) => { // ERROR_PIPE_BUSY == 231
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(_) => {
                    break;
                }
            }
        }

        if let Some(client) = pipe_client {
            eprintln!("[MCP_CLI] Connected to active FireSend Desktop GUI pipe bridge: {endpoint}");
            forward_to_app(client, tokio::io::stdin(), exclusive_stdout).await;
            return Ok(());
        }
    }

    #[cfg(not(windows))]
    {
        let stream = match unix_socket::connect_bridge(Path::new(&endpoint)).await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[MCP_CLI] Not using the GUI bridge socket: {e}");
                None
            }
        };
        if let Some(stream) = stream {
            eprintln!("[MCP_CLI] Connected to active FireSend Desktop GUI socket bridge: {endpoint}");
            forward_to_app(stream, tokio::io::stdin(), exclusive_stdout).await;
            return Ok(());
        }
    }

    eprintln!("[MCP_CLI] Desktop GUI not running. Initializing headless in-process MCP server with db: {}", db_path.display());
    let state = state_of_the_app(db_path);
    let ctx = Arc::new(McpServerContext::new(state, None));
    serve_async_stream(ctx, tokio::io::stdin(), exclusive_stdout).await
}

// ── JSON-RPC 2.0 Async Stream Engine ──────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpRequest {
    pub jsonrpc: String,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<McpError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// How many calls that change nothing run at once for one client.
const SIDE_BY_SIDE: usize = 8;

/// Answers one client. Calls that change nothing run side by side. One that changes something waits for all before it,
/// and all after it wait for it, so "write, then read" sent without waiting still reads what was written.
pub async fn serve_async_stream<R, W>(ctx: Arc<McpServerContext>, reader: R, writer: W) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut lines = BufReader::new(reader).lines();
    let writer = Arc::new(tokio::sync::Mutex::new(writer));
    let mut running = tokio::task::JoinSet::new();

    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<McpRequest>(trimmed) else {
            write_answer(&writer, &failure(Value::Null, -32700, "Parse error: Invalid JSON-RPC request")).await?;
            continue;
        };
        let Some(id) = req.id.clone() else { continue }; // a notification: nothing to do
        if !changes_nothing(&req) {
            while running.join_next().await.is_some() {}
            if let Some(resp) = handle_mcp_request(&ctx, req).await {
                write_answer(&writer, &resp).await?;
            }
            continue;
        }
        while running.try_join_next().is_some() {}
        if running.len() >= SIDE_BY_SIDE {
            running.join_next().await;
        }
        let (ctx, writer) = (Arc::clone(&ctx), Arc::clone(&writer));
        running.spawn(async move {
            // A task of its own: a call that panics still gets an answer.
            let answer = tokio::spawn(async move { handle_mcp_request(&ctx, req).await }).await;
            let answer = answer.unwrap_or_else(|_| Some(failure(id, -32603, "Internal error")));
            if let Some(resp) = answer {
                let _ = write_answer(&writer, &resp).await;
            }
        });
    }
    while running.join_next().await.is_some() {}
    Ok(())
}

fn changes_nothing(req: &McpRequest) -> bool {
    match req.method.as_str() {
        "tools/call" => req.params.get("name").and_then(|v| v.as_str()).is_some_and(tools::only_reads),
        method => method == "ping" || method.ends_with("/list") || method.ends_with("/read") || method.ends_with("/get"),
    }
}

fn failure(id: Value, code: i64, message: &str) -> McpResponse {
    let error = McpError { code, message: message.to_string(), data: None };
    McpResponse { jsonrpc: "2.0".to_string(), id, result: None, error: Some(error) }
}

async fn write_answer<W: tokio::io::AsyncWrite + Unpin>(writer: &tokio::sync::Mutex<W>, resp: &McpResponse) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let mut line = serde_json::to_vec(resp).map_err(|e| e.to_string())?;
    line.push(b'\n');
    let mut writer = writer.lock().await;
    writer.write_all(&line).await.map_err(|e| e.to_string())?;
    writer.flush().await.map_err(|e| e.to_string())
}

pub async fn handle_mcp_request(
    ctx: &Arc<McpServerContext>,
    req: McpRequest,
) -> Option<McpResponse> {
    let id = req.id?; // a notification gets no answer

    let result: Result<Value, McpError> = match req.method.as_str() {
        "initialize" => {
            let protocol_version = req
                .params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05");

            Ok(json!({
                "protocolVersion": protocol_version,
                // Nothing is ever sent unasked: no subscriptions, no "list changed".
                "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
                "serverInfo": {
                    "name": "firesend-mcp-server",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            let tool_list = tools::list_all_tools();
            Ok(json!({ "tools": tool_list }))
        }
        "tools/call" => {
            let name = req.params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let empty_map = json!({});
            let arguments = req.params.get("arguments").unwrap_or(&empty_map);

            match tools::dispatch_tool_call(ctx, name, arguments).await {
                Ok(val) => {
                    let text = if val.is_string() {
                        val.as_str().unwrap().to_string()
                    } else {
                        val.to_string() // not indented: an assistant pays for every character
                    };
                    Ok(json!({
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    }))
                }
                Err(err) => {
                    let scrubbed_err = ctx.security.scrub_secrets(&err);
                    Ok(json!({
                        "content": [{ "type": "text", "text": scrubbed_err }],
                        "isError": true
                    }))
                }
            }
        }
        "resources/list" => {
            let resources = resources::list_static_resources();
            Ok(json!({ "resources": resources }))
        }
        "resources/templates/list" => {
            let templates = resources::list_resource_templates();
            Ok(json!({ "resourceTemplates": templates }))
        }
        "resources/read" => {
            let uri = req.params.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            match resources::read_resource(ctx, uri).await {
                Ok(res_val) => Ok(res_val),
                Err(err) => Err(McpError {
                    code: -32602,
                    message: ctx.security.scrub_secrets(&err),
                    data: None,
                }),
            }
        }
        "prompts/list" => {
            let prompt_list = resources::list_prompts();
            Ok(json!({ "prompts": prompt_list }))
        }
        "prompts/get" => {
            let name = req.params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let empty_map = json!({});
            let arguments = req.params.get("arguments").unwrap_or(&empty_map);
            match resources::get_prompt(name, arguments) {
                Ok(p_val) => Ok(p_val),
                Err(err) => Err(McpError {
                    code: -32602,
                    message: err,
                    data: None,
                }),
            }
        }
        _ => Err(McpError {
            code: -32601,
            message: format!("Method not found: '{}'", req.method),
            data: None,
        }),
    };

    Some(match result {
        Ok(res_val) => McpResponse {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(res_val),
            error: None,
        },
        Err(err) => McpResponse {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(err),
        },
    })
}

// ── Shared IDE Auto-Installer ─────────────────────────────────────────────────

pub fn resolve_firesend_binary() -> PathBuf {
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let winapps_exe = PathBuf::from(local_app_data)
            .join("Microsoft")
            .join("WindowsApps")
            .join("firesend.exe");
        if winapps_exe.exists() {
            return winapps_exe;
        }
    }
    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(parent) = current_exe.parent() {
            let firesend_sibling = parent.join(format!("firesend{}", std::env::consts::EXE_SUFFIX));
            if firesend_sibling.exists() {
                return firesend_sibling;
            }
        }
        return current_exe;
    }
    PathBuf::from("firesend.exe")
}

#[cfg(not(target_os = "linux"))]
const CLIENTS: &[&str] = &["antigravity", "claude", "cursor", "windsurf", "vscode", "copilot"];
#[cfg(target_os = "linux")]
const CLIENTS: &[&str] = &["antigravity", "claude-code", "cursor", "windsurf", "vscode", "copilot", "gemini"];

/// (installed: the folder or file the app creates exists, config file, servers key)
fn client_config(client: &str, user_profile: &Path, app_data: &Path) -> Result<(bool, PathBuf, &'static str), String> {
    Ok(match client {
        "antigravity" => {
            let dir = user_profile.join(".gemini");
            (dir.is_dir(), dir.join("config").join("mcp_config.json"), "mcpServers")
        }
        "claude" if cfg!(target_os = "linux") => {
            return Err("Claude Desktop has no official Linux build, so it cannot be set up here. For Claude Code use \"claude-code\".".into())
        }
        "claude" => {
            let dir = app_data.join("Claude");
            (dir.is_dir(), dir.join("claude_desktop_config.json"), "mcpServers")
        }
        // Claude Code keeps user-scope MCP servers in ~/.claude.json and its other files in ~/.claude.
        "claude-code" if cfg!(target_os = "linux") => {
            (user_profile.join(".claude").is_dir(), user_profile.join(".claude.json"), "mcpServers")
        }
        "cursor" => {
            let dir = user_profile.join(".cursor");
            (dir.is_dir(), dir.join("mcp.json"), "mcpServers")
        }
        "windsurf" => {
            let dir = user_profile.join(".codeium").join("windsurf");
            (dir.is_dir(), dir.join("mcp_config.json"), "mcpServers")
        }
        "vscode" => {
            let dir = app_data.join("Code");
            (dir.is_dir(), dir.join("User").join("mcp.json"), "servers")
        }
        "copilot" => {
            let dir = user_profile.join(".copilot");
            (dir.is_dir(), dir.join("mcp-config.json"), "mcpServers")
        }
        // Gemini CLI: ~/.gemini/settings.json (~/.gemini alone may be Antigravity's).
        "gemini" if cfg!(target_os = "linux") => {
            let file = user_profile.join(".gemini").join("settings.json");
            (file.is_file(), file, "mcpServers")
        }
        unknown => return Err(format!("Unknown client target '{unknown}'. Supported: {}, all", CLIENTS.join(", "))),
    })
}

fn client_folders() -> (PathBuf, PathBuf) {
    let user_profile = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    #[cfg(not(target_os = "linux"))]
    let app_data = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| user_profile.join("AppData").join("Roaming"));
    // Linux: VS Code keeps its user folder in $XDG_CONFIG_HOME (default ~/.config).
    #[cfg(target_os = "linux")]
    let app_data = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| user_profile.join(".config"));
    (user_profile, app_data)
}

pub fn install_mcp_into_clients(target: &str) -> Result<Value, String> {
    let firesend_bin = resolve_firesend_binary();
    let (user_profile, app_data) = client_folders();
    if crate::local_fs::in_store_package() {
        store_refusal(target, &firesend_bin.to_string_lossy(), &user_profile, &app_data)?;
    }
    install_mcp_into_clients_at(target, &firesend_bin.to_string_lossy(), &user_profile, &app_data)
}

/// What we write below AppData from the Store's package stays invisible to other apps: "added" would be a lie there.
fn store_refusal(target: &str, bin: &str, user_profile: &Path, app_data: &Path) -> Result<(), String> {
    let target = target.to_lowercase();
    if target == "all" {
        return Err("The Microsoft Store version of FireSend sets up one app at a time: name it.".into());
    }
    let (_, config_path, key) = client_config(&target, user_profile, app_data)?;
    if !config_path.starts_with(app_data) {
        return Ok(());
    }
    Err(format!(
        "Windows does not let the Microsoft Store version of FireSend change this file, so add it by hand. Open {} and put this under \"{key}\": \"firesend\": {}",
        config_path.display(),
        server_entry(key, bin)
    ))
}

fn server_entry(key: &str, bin: &str) -> Value {
    let mut entry = json!({ "command": bin, "args": ["mcp", "--stdio"] });
    if key == "servers" {
        entry["type"] = json!("stdio");
    }
    entry
}

fn install_mcp_into_clients_at(
    target: &str,
    bin_path_str: &str,
    user_profile: &Path,
    app_data: &Path,
) -> Result<Value, String> {
    let target_lower = target.to_lowercase();
    let install_all = target_lower == "all";
    let targets_to_run: Vec<&str> = if install_all {
        CLIENTS.to_vec()
    } else {
        vec![target_lower.as_str()]
    };

    // Merge every config first, so a file that cannot be merged stops the call before anything is written.
    let mut planned: Vec<(PathBuf, String)> = Vec::new();
    for t in targets_to_run {
        let (installed, config_path, key_type) = client_config(t, user_profile, app_data)?;

        // "all" configures only apps that are installed; a named app is set up even if its folder is new.
        if install_all && !installed {
            continue;
        }
        // A config that is a link (dotfile managers) is updated where it points, so the link stays.
        #[cfg(unix)]
        let config_path = if config_path.is_symlink() {
            std::fs::canonicalize(&config_path).unwrap_or(config_path)
        } else {
            config_path
        };

        let shown = config_path.display();
        let mut config_root: Value = match std::fs::read_to_string(&config_path) {
            Ok(content) if content.trim().is_empty() => json!({}),
            Ok(content) => serde_json::from_str(&content).map_err(|e| {
                format!("{shown} is not plain JSON ({e}), so it was left unchanged. Add the firesend server to it by hand.")
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
            Err(e) => return Err(format!("Failed to read {shown}: {e}")),
        };
        let Some(map) = config_root.as_object_mut() else {
            return Err(format!("{shown} does not hold a JSON object, so it was left unchanged."));
        };
        let Some(servers_obj) = map.entry(key_type).or_insert_with(|| json!({})).as_object_mut() else {
            return Err(format!("\"{key_type}\" in {shown} is not an object, so the file was left unchanged."));
        };

        servers_obj.insert("firesend".to_string(), server_entry(key_type, bin_path_str));

        let formatted = serde_json::to_string_pretty(&config_root).map_err(|e| e.to_string())?;
        planned.push((config_path, formatted));
    }

    let mut installed_paths = Vec::new();
    for (config_path, formatted) in planned {
        write_config(&config_path, &formatted)?;
        installed_paths.push(config_path.to_string_lossy().to_string());
    }

    Ok(json!({
        "status": "success",
        "binary_registered": bin_path_str,
        "config_paths": installed_paths
    }))
}

/// Takes FireSend out of the settings of AI apps where the entry starts a program in `folder`: that copy goes away.
/// Everything else in those files stays; a file that is not plain JSON is left alone and named.
pub fn remove_mcp_from_clients(folder: &Path) -> Result<(), String> {
    let (user_profile, app_data) = client_folders();
    remove_mcp_from_clients_at(folder, &user_profile, &app_data)
}

fn remove_mcp_from_clients_at(folder: &Path, user_profile: &Path, app_data: &Path) -> Result<(), String> {
    let mut left = Vec::new();
    for client in CLIENTS {
        let (_, config_path, key_type) = client_config(client, user_profile, app_data)?;
        let config_path = std::fs::canonicalize(&config_path).unwrap_or(config_path);
        let text = match std::fs::read_to_string(&config_path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                left.push(format!("{} ({err})", config_path.display()));
                continue;
            }
        };
        if !text.contains("firesend") {
            continue;
        }
        let Ok(mut config) = serde_json::from_str::<Value>(&text) else {
            left.push(config_path.display().to_string());
            continue;
        };
        let ours = config[key_type]["firesend"]["command"].as_str().is_some_and(|command| {
            let same = |path: &Path| {
                let path = path.to_string_lossy();
                PathBuf::from(if cfg!(windows) { path.to_lowercase() } else { path.into_owned() })
            };
            let command = same(Path::new(command));
            ["firesend.exe", "firesend_desktop.exe", "FireSend Desktop.exe", "firesend", "firesend_desktop"]
                .iter()
                .any(|name| command == same(&folder.join(name)))
        });
        if ours {
            if let Some(servers) = config[key_type].as_object_mut() {
                servers.remove("firesend");
            }
            let formatted = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
            if let Err(err) = write_config(&config_path, &formatted) {
                left.push(err);
            }
        }
    }
    if left.is_empty() { Ok(()) } else { Err(format!("FireSend is still in {}", left.join(", "))) }
}

fn write_config(config_path: &Path, formatted: &str) -> Result<(), String> {
    let shown = config_path.display();
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
    }
    // Temp + rename, so a failed write never leaves a half-written config behind.
    let temp_path = config_path.with_extension(format!("json.firesend-{}", uuid::Uuid::new_v4().simple()));
    write_config_temp(&temp_path, config_path, formatted.as_bytes()).map_err(|e| format!("Failed to write {shown}: {e}"))?;
    if let Err(e) = std::fs::rename(&temp_path, config_path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!("Failed to write {shown}: {e}"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn write_config_temp(temp_path: &Path, _config_path: &Path, data: &[u8]) -> std::io::Result<()> {
    std::fs::write(temp_path, data)
}

/// The temp file is created 0600 (configs can hold tokens) and then given the replaced config's permission bits.
#[cfg(unix)]
fn write_config_temp(temp_path: &Path, config_path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let _ = std::fs::remove_file(temp_path);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(temp_path)?;
    file.write_all(data)?;
    if let Ok(meta) = std::fs::metadata(config_path) {
        file.set_permissions(std::fs::Permissions::from_mode(meta.permissions().mode() & 0o777))?;
    }
    file.sync_all()
}

// ── State Initialization Helpers ──────────────────────────────────────────────

/// The state of an assistant server without the window: the app's own transfer settings.
fn state_of_the_app(db_path: PathBuf) -> Arc<AppState> {
    let state = create_headless_app_state(db_path);
    let settings = app_db::saved_transfer_settings(&state.db_path);
    crate::ssh::apply_connect_settings(&settings);
    *state.default_transfer_settings.lock().unwrap_or_else(|e| e.into_inner()) = settings;
    state
}

pub fn create_headless_app_state(db_path: PathBuf) -> Arc<AppState> {
    let _ = app_db::init(&db_path);
    Arc::new(AppState {
        db_path,
        started_at: chrono::Utc::now().timestamp_millis(),
        sessions: Mutex::new(HashMap::new()),
        session_pools: Mutex::new(HashMap::new()),
        active_session_id: Mutex::new(None),
        active_profile_id: Mutex::new(None),
        secondary_session_id: Mutex::new(None),
        active_transfers: Mutex::new(HashMap::new()),
        queue_enqueue_lock: Mutex::new(()),
        auto_sync_jobs: Mutex::new(HashMap::new()),
        active_terminals: Mutex::new(HashMap::new()),
        active_transfer_count: AtomicUsize::new(0),
        is_quitting: AtomicBool::new(false),
        close_to_tray_when_idle: AtomicBool::new(false),
        default_transfer_settings: Mutex::new(TransferSettings::default()),
        transfer_autotune: Mutex::new(TransferAutotuneState::default()),
        progress_batcher: Arc::new(ProgressBatcher::new()),
        global_download_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        global_upload_limiter: Arc::new(Mutex::new((Instant::now(), 0))),
        russh_success_count: AtomicUsize::new(0),
        russh_fallback_count: AtomicUsize::new(0),
    })
}

static GUI_BRIDGE_CTX: std::sync::OnceLock<Arc<McpServerContext>> = std::sync::OnceLock::new();

pub fn init_gui_mcp_bridge(app_handle: tauri::AppHandle, state: Arc<AppState>) -> Arc<McpServerContext> {
    let ctx = GUI_BRIDGE_CTX.get_or_init(|| {
        let observer = crate::transfer_observer::TauriTransferObserver::new_arc(&app_handle, Arc::clone(&state.progress_batcher));
        let emit = Box::new(move |event: &str, payload: Value| {
            let _ = tauri::Emitter::emit(&app_handle, event, payload);
        });
        let ctx = Arc::new(McpServerContext::new(state, Some(Gui { emit, observer })));
        start_gui_mcp_bridge_listener(Arc::clone(&ctx));
        ctx
    });
    Arc::clone(ctx)
}

pub fn get_gui_bridge_context() -> Option<Arc<McpServerContext>> {
    GUI_BRIDGE_CTX.get().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::tempdir;

    fn test_ctx() -> Arc<McpServerContext> {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("test.sqlite");
        let state = create_headless_app_state(db_path);
        Arc::new(McpServerContext::new(state, None))
    }

    fn bin() -> &'static str {
        r"C:\Apps\firesend.exe"
    }

    /// The uninstaller takes out only what starts the copy that goes away.
    #[test]
    fn an_uninstalled_copy_leaves_the_settings_of_ai_apps() {
        let dir = tempdir().unwrap();
        let (home, app_data, folder) = (dir.path().join("home"), dir.path().join("config"), dir.path().join("Apps").join("FireSend"));
        let write = |path: PathBuf, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        let entry = |folder: &Path, key: &str| {
            let command = folder.join("firesend.exe");
            json!({ "theme": "dark", key: { "firesend": { "command": command }, "other": { "command": "x" } } }).to_string()
        };
        // Upper and lower case are the same folder on Windows.
        let upper = if cfg!(windows) { PathBuf::from(folder.to_string_lossy().to_uppercase()) } else { folder.clone() };
        let ours = write(home.join(".cursor").join("mcp.json"), &entry(&upper, "mcpServers"));
        let code = write(app_data.join("Code").join("User").join("mcp.json"), &entry(&folder, "servers"));
        let portable_text = entry(&dir.path().join("Portable"), "mcpServers");
        let portable = write(home.join(".copilot").join("mcp-config.json"), &portable_text);
        let commented_text = format!("// mine\n{}", entry(&folder, "mcpServers"));
        let commented = write(home.join(".codeium").join("windsurf").join("mcp_config.json"), &commented_text);

        let err = remove_mcp_from_clients_at(&folder, &home, &app_data).unwrap_err();
        assert!(err.contains("windsurf") && !err.contains("cursor"), "{err}");
        for (path, key) in [(&ours, "mcpServers"), (&code, "servers")] {
            let left: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(left, json!({ "theme": "dark", key: { "other": { "command": "x" } } }));
        }
        assert_eq!(std::fs::read_to_string(&portable).unwrap(), portable_text);
        assert_eq!(std::fs::read_to_string(&commented).unwrap(), commented_text);
        assert!(!home.join(".gemini").exists(), "nothing is made for apps that are not there");
        // A script of the user's own next to the program is not ours.
        std::fs::remove_file(&commented).unwrap();
        let own_text = entry(&folder, "mcpServers").replace("firesend.exe", "my-wrapper.cmd");
        std::fs::write(&ours, &own_text).unwrap();
        remove_mcp_from_clients_at(&folder, &home, &app_data).unwrap();
        assert_eq!(std::fs::read_to_string(&ours).unwrap(), own_text);
    }

    /// Without the window running, the assistant server ignored the speed limits and the SHA-256 switch of the app.
    #[test]
    fn the_server_without_the_window_uses_the_saved_transfer_settings() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("saved.sqlite");
        let settings = |state: &AppState| state.default_transfer_settings.lock().unwrap().clone();
        assert_eq!(settings(&state_of_the_app(db.clone())).integrity_verify_sha256, Some(true), "nothing saved: as the app starts");
        let mut saved = TransferSettings::app_defaults();
        saved.download_bandwidth_limit_kbps = Some(500);
        saved.integrity_verify_sha256 = Some(false);
        app_db::set_transfer_settings(&db, &saved).unwrap();
        let state = state_of_the_app(db);
        assert_eq!(settings(&state).download_bandwidth_limit_kbps, Some(500));
        assert_eq!(settings(&state).integrity_verify_sha256, Some(false));
    }

    /// Out of the Store's package a new file below AppData is seen by nobody else, so "added" would not be true.
    #[test]
    fn the_store_version_does_not_claim_to_have_set_up_an_app_it_cannot_reach() {
        let (home, app_data) = (Path::new("home"), Path::new("home").join("AppData").join("Roaming"));
        let err = store_refusal("VSCode", bin(), home, &app_data).unwrap_err();
        assert!(err.contains("mcp.json") && err.contains("\"servers\"") && err.contains("\"stdio\"") && err.contains("--stdio"), "{err}");
        assert!(store_refusal("all", bin(), home, &app_data).is_err());
        assert!(store_refusal("cursor", bin(), home, &app_data).is_ok(), "in the home folder everybody sees the file");
        assert!(!crate::local_fs::in_store_package(), "the tests run without a package");
    }

    #[test]
    fn install_refuses_jsonc_config_and_leaves_it_byte_identical() {
        let dir = tempdir().unwrap();
        let (home, app_data) = (dir.path().join("home"), dir.path().join("roaming"));
        let cursor = home.join(".cursor");
        std::fs::create_dir_all(&cursor).unwrap();
        let original = "{\n  // my servers\n  \"mcpServers\": { \"other\": { \"command\": \"x\" } },\n}\n";
        std::fs::write(cursor.join("mcp.json"), original).unwrap();

        let err = install_mcp_into_clients_at("cursor", bin(), &home, &app_data).unwrap_err();
        assert!(err.contains("mcp.json"), "error must name the file: {err}");
        assert_eq!(std::fs::read_to_string(cursor.join("mcp.json")).unwrap(), original);
        assert!(!cursor.join("mcp.json.firesend-tmp").exists());

        // "all" stops before writing any app when one config cannot be merged.
        std::fs::create_dir_all(home.join(".copilot")).unwrap();
        assert!(install_mcp_into_clients_at("all", bin(), &home, &app_data).is_err());
        assert!(!home.join(".copilot").join("mcp-config.json").exists());
        assert_eq!(std::fs::read_to_string(cursor.join("mcp.json")).unwrap(), original);
    }

    #[test]
    fn install_all_skips_apps_that_are_not_installed_and_keeps_other_servers() {
        let dir = tempdir().unwrap();
        let (home, app_data) = (dir.path().join("home"), dir.path().join("roaming"));
        let cursor = home.join(".cursor");
        std::fs::create_dir_all(&cursor).unwrap();
        std::fs::write(cursor.join("mcp.json"), r#"{"mcpServers":{"other":{"command":"x"}},"theme":1}"#).unwrap();

        let reply = install_mcp_into_clients_at("all", bin(), &home, &app_data).unwrap();
        let paths = reply["config_paths"].as_array().unwrap();
        assert_eq!(paths.len(), 1, "only the installed app is configured: {reply}");
        let written: Value = serde_json::from_str(&std::fs::read_to_string(cursor.join("mcp.json")).unwrap()).unwrap();
        assert_eq!(written["mcpServers"]["other"]["command"], "x");
        assert_eq!(written["mcpServers"]["firesend"]["command"], bin());
        assert_eq!(written["theme"], 1);
        assert!(!home.join(".gemini").exists() && !app_data.join("Claude").exists() && !home.join(".copilot").exists());

        // A named app is configured even when its folder does not exist yet.
        install_mcp_into_clients_at("vscode", bin(), &home, &app_data).unwrap();
        let vscode_path = app_data.join("Code").join("User").join("mcp.json");
        let vscode: Value = serde_json::from_str(&std::fs::read_to_string(vscode_path).unwrap()).unwrap();
        assert_eq!(vscode["servers"]["firesend"]["type"], "stdio");
    }

    /// Linux targets: Claude Code (~/.claude.json), Gemini CLI (~/.gemini/settings.json), VS Code under the XDG config
    /// dir; Claude Desktop refused; file modes kept; a linked config is updated through the link.
    #[cfg(target_os = "linux")]
    #[test]
    fn install_on_linux_uses_the_linux_config_paths_and_keeps_modes_and_links() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let (home, config) = (dir.path().join("home"), dir.path().join("xdg-config"));
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let claude_json = home.join(".claude.json");
        std::fs::write(&claude_json, r#"{"numStartups":3,"mcpServers":{"other":{"command":"x"}}}"#).unwrap();
        std::fs::set_permissions(&claude_json, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::create_dir_all(home.join(".gemini")).unwrap(); // Antigravity's folder, no Gemini CLI settings
        let dotfiles = dir.path().join("dotfiles");
        std::fs::create_dir_all(&dotfiles).unwrap();
        std::fs::write(dotfiles.join("cursor-mcp.json"), "{}").unwrap();
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        std::os::unix::fs::symlink(dotfiles.join("cursor-mcp.json"), home.join(".cursor").join("mcp.json")).unwrap();

        let reply = install_mcp_into_clients_at("all", "/usr/bin/firesend", &home, &config).unwrap();
        let paths: Vec<&str> = reply["config_paths"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
        assert_eq!(paths.len(), 3, "claude-code, cursor and antigravity (~/.gemini exists): {reply}");
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&claude_json).unwrap()).unwrap();
        assert_eq!(written["numStartups"], 3);
        assert_eq!(written["mcpServers"]["other"]["command"], "x");
        assert_eq!(written["mcpServers"]["firesend"]["command"], "/usr/bin/firesend");
        assert_eq!(written["mcpServers"]["firesend"]["args"], json!(["mcp", "--stdio"]));
        assert_eq!(std::fs::metadata(&claude_json).unwrap().permissions().mode() & 0o777, 0o600, "mode kept");
        assert!(home.join(".cursor").join("mcp.json").is_symlink(), "the link stays a link");
        let cursor: Value = serde_json::from_str(&std::fs::read_to_string(dotfiles.join("cursor-mcp.json")).unwrap()).unwrap();
        assert_eq!(cursor["mcpServers"]["firesend"]["command"], "/usr/bin/firesend");
        assert!(!home.join(".gemini").join("settings.json").exists(), "Gemini CLI is not installed");

        // Named targets: Gemini CLI and VS Code ($XDG_CONFIG_HOME/Code/User/mcp.json, "servers" + type stdio).
        install_mcp_into_clients_at("gemini", "/usr/bin/firesend", &home, &config).unwrap();
        let gemini: Value = serde_json::from_str(&std::fs::read_to_string(home.join(".gemini/settings.json")).unwrap()).unwrap();
        assert_eq!(gemini["mcpServers"]["firesend"]["command"], "/usr/bin/firesend");
        install_mcp_into_clients_at("vscode", "/usr/bin/firesend", &home, &config).unwrap();
        let vscode: Value = serde_json::from_str(&std::fs::read_to_string(config.join("Code/User/mcp.json")).unwrap()).unwrap();
        assert_eq!(vscode["servers"]["firesend"]["type"], "stdio");

        let err = install_mcp_into_clients_at("claude", "/usr/bin/firesend", &home, &config).unwrap_err();
        assert!(err.contains("no official Linux build"), "{err}");
        assert!(!config.join("Claude").exists());
    }

    /// Same-uid client end to end: bind in a temp runtime dir, serve, connect with the client checks, initialize.
    #[cfg(unix)]
    #[tokio::test]
    async fn unix_bridge_initialize_round_trip() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let base = tempdir().unwrap();
        let state = create_headless_app_state(base.path().join("bridge.sqlite"));
        let ctx = Arc::new(McpServerContext::new(state, None));
        let path = base.path().join(unix_socket::DIR_NAME).join(unix_socket::SOCKET_NAME);
        let bound = unix_socket::bind_bridge(&path).unwrap().expect("bound");
        let server = tokio::spawn(serve_unix_bridge(ctx, bound.listener));

        let stream = unix_socket::connect_bridge(&path).await.unwrap().expect("bridge answers");
        let (reader, mut writer) = tokio::io::split(stream);
        writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"initialize\",\"params\":{}}\n")
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(10), BufReader::new(reader).lines().next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], 7);
        assert_eq!(reply["result"]["serverInfo"]["name"], "firesend-mcp-server");
        server.abort();
    }

    fn asks(id: u64, method: &str, params: Value) -> String {
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string() + "\n"
    }

    /// One slow call held up all others of the same assistant. What changes something still runs alone and in order.
    #[tokio::test(flavor = "multi_thread")]
    async fn calls_that_change_nothing_run_side_by_side_and_changes_keep_their_order() {
        let base = tempdir().unwrap();
        let state = create_headless_app_state(base.path().join("t.sqlite"));
        // A server that takes the connection, says nothing and hangs up.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for held in silent.incoming().flatten() {
                std::thread::sleep(Duration::from_millis(500));
                drop(held);
            }
        });
        let profile = crate::models::ProfileInput {
            id: Some("slow".into()),
            name: "slow".into(),
            host: "127.0.0.1".into(),
            port: port.into(),
            username: "user".into(),
            auth_kind: "password".into(),
            ..Default::default()
        };
        app_db::save_profile(&state.db_path, &profile).unwrap();
        let (old, new) = (base.path().join("old.txt"), base.path().join("new.txt"));
        std::fs::write(&old, b"x").unwrap();
        let call = |id: u64, name: &str, arguments: Value| asks(id, "tools/call", json!({ "name": name, "arguments": arguments }));
        let input = [
            call(1, "firesend_test_connection", json!({ "profile_id": "slow" })),
            asks(2, "ping", json!({})),
            call(3, "firesend_rename_batch", json!({ "items": [{ "from": old, "to": new }] })),
            call(4, "firesend_stat_path", json!({ "path": new })),
        ]
        .concat();

        let (writer, mut reader) = tokio::io::duplex(1 << 20);
        serve_async_stream(Arc::new(McpServerContext::new(state, None)), input.as_bytes(), writer).await.unwrap();
        let mut out = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut reader, &mut out).await.unwrap();
        let answers: Vec<Value> = out.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let order: Vec<u64> = answers.iter().map(|a| a["id"].as_u64().unwrap()).collect();
        assert_eq!(order, [2, 1, 3, 4], "{out}");
        assert_eq!(answers[3]["result"]["isError"], false, "the new name is there after the rename: {out}");
    }

    /// `firesend mcp --stdio` next to the running app ended with its input and dropped the answers still on the way.
    #[tokio::test]
    async fn the_end_of_the_input_does_not_drop_open_answers() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (app, client) = tokio::io::duplex(1 << 16);
        let served = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(app);
            let mut lines = BufReader::new(reader).lines();
            for _ in 0..3 {
                lines.next_line().await.unwrap().unwrap();
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            writer.write_all(b"{\"id\":1}\n").await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            writer.write_all(b"{\"id\":2}\n").await.unwrap();
            (lines, writer) // the app keeps its end open
        });
        let notification = "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n";
        let input = [&asks(1, "ping", json!({})), notification, asks(2, "ping", json!({})).trim_end()].concat();
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), forward_to_app(client, input.as_bytes(), &mut out)).await.expect("it ends");
        assert_eq!(String::from_utf8(out).unwrap(), "{\"id\":1}\n{\"id\":2}\n");
        drop(served);
    }

    /// `resources/subscribe` was offered and never sent anything.
    #[tokio::test]
    async fn only_what_exists_is_offered() {
        let ctx = test_ctx();
        let ask = |method: &str| McpRequest { jsonrpc: "2.0".into(), id: Some(json!(1)), method: method.into(), params: json!({ "uri": "firesend://status" }) };
        let offered = handle_mcp_request(&ctx, ask("initialize")).await.unwrap().result.unwrap();
        assert_eq!(offered["capabilities"], json!({ "tools": {}, "resources": {}, "prompts": {} }));
        assert_eq!(handle_mcp_request(&ctx, ask("resources/subscribe")).await.unwrap().error.unwrap().code, -32601);
        let tools: Vec<String> = tools::list_all_tools().into_iter().map(|t| t.name).collect();
        for prompt in resources::list_prompts() {
            let text = resources::get_prompt(&prompt.name, &json!({ "log_path": "/x", "profile_id": "p" })).unwrap().to_string();
            for word in text.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| w.starts_with("firesend_")) {
                assert!(tools.iter().any(|t| t == word), "{} names {word}, which does not exist", prompt.name);
            }
        }
    }

    #[test]
    fn test_tool_catalog_count() {
        let tools = tools::list_all_tools();
        assert!(tools.len() >= 28, "Expected at least 28 tools, found {}", tools.len());
    }

    #[tokio::test]
    async fn test_jsonrpc_initialize() {
        let ctx = test_ctx();
        let req = McpRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(1)),
            method: "initialize".to_string(),
            params: json!({
                "protocolVersion": "2024-11-05",
                "clientInfo": { "name": "test-client", "version": "1.0.0" }
            }),
        };
        let resp = handle_mcp_request(&ctx, req).await;
        assert!(resp.is_some());
        let res = resp.unwrap();
        assert_eq!(res.id, json!(1));
        assert!(res.error.is_none());
        let val = res.result.unwrap();
        assert_eq!(val["serverInfo"]["name"], "firesend-mcp-server");
        assert!(val["capabilities"]["tools"].is_object());
    }

    #[tokio::test]
    async fn test_jsonrpc_tools_list() {
        let ctx = test_ctx();
        let req = McpRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(2)),
            method: "tools/list".to_string(),
            params: json!({}),
        };
        let resp = handle_mcp_request(&ctx, req).await;
        assert!(resp.is_some());
        let res = resp.unwrap();
        let val = res.result.unwrap();
        let list = val["tools"].as_array().unwrap();
        assert!(list.len() >= 28, "Expected at least 28 tools in tools/list response");
    }

    #[tokio::test]
    async fn test_jsonrpc_resources_list() {
        let ctx = test_ctx();
        let req = McpRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(3)),
            method: "resources/list".to_string(),
            params: json!({}),
        };
        let resp = handle_mcp_request(&ctx, req).await;
        assert!(resp.is_some());
        let res = resp.unwrap();
        let val = res.result.unwrap();
        let res_list = val["resources"].as_array().unwrap();
        assert_eq!(res_list.len(), 4, "Expected 4 static resources");
    }

    #[tokio::test]
    async fn test_jsonrpc_prompts_list_and_get() {
        let ctx = test_ctx();
        let req = McpRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(4)),
            method: "prompts/list".to_string(),
            params: json!({}),
        };
        let resp = handle_mcp_request(&ctx, req).await;
        assert!(resp.is_some());
        let res = resp.unwrap();
        let val = res.result.unwrap();
        let p_list = val["prompts"].as_array().unwrap();
        assert_eq!(p_list.len(), 5, "Expected 5 prompts");

        let get_req = McpRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(5)),
            method: "prompts/get".to_string(),
            params: json!({
                "name": "firesend_server_audit",
                "arguments": { "profile_id": "test-prof" }
            }),
        };
        let get_resp = handle_mcp_request(&ctx, get_req).await;
        assert!(get_resp.is_some());
        let get_res = get_resp.unwrap();
        let get_val = get_res.result.unwrap();
        assert!(get_val["messages"].as_array().unwrap().len() > 0);
    }
}
