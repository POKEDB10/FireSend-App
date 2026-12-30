//! `firesend mcp --http`: MCP JSON-RPC over plain HTTP for the CLI (the GUI uses stdio and the local socket / pipe).
//!
//! One request per connection: request line, headers (at most 16 KiB), then exactly `Content-Length` body bytes
//! (at most 4 MiB); the answer is sent and the connection closed. Every request needs `Authorization: Bearer <token>`;
//! the token comes from `FIRESEND_MCP_TOKEN` or the file `FIRESEND_MCP_TOKEN_FILE` names (a random one is generated
//! when neither is set). Loopback only (d17): a bind address that is not loopback is refused, and at most
//! `MAX_CONNECTIONS` authenticated requests are served at once (one more is answered 503 and closed). A connection
//! must send its whole head within `PRE_AUTH_TIMEOUT` and pass every head check (token included) before it takes
//! one of those slots, so slow unauthenticated connections cannot lock the client out. Browsers are kept out: no CORS headers,
//! a foreign `Origin` or `Host` (DNS rebinding) is refused, and only `application/json` bodies are read.

use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore},
};

use super::{create_headless_app_state, handle_mcp_request, McpError, McpRequest, McpResponse, McpServerContext};

const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: u64 = 4 * 1024 * 1024;
/// Whole request (head and body) must arrive within this time.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// The head (Host, Origin, token, ...) must arrive within this time; only then may the request take a slot.
const PRE_AUTH_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections still sending their head, at once; one more is closed unanswered.
const MAX_PRE_AUTH: usize = 64;
/// After answering, unread request bytes are discarded for at most this long, so closing does not reset the
/// connection before the client has read the answer.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];
/// Authenticated requests served at once (d17); one more is answered 503 and closed.
const MAX_CONNECTIONS: usize = 16;
/// The bearer token, when it is not generated.
pub const TOKEN_ENV: &str = "FIRESEND_MCP_TOKEN";
/// A file whose first line is the bearer token.
pub const TOKEN_FILE_ENV: &str = "FIRESEND_MCP_TOKEN_FILE";

pub async fn run_cli_http_server(db_path: PathBuf, bind_addr: &str) -> Result<(), String> {
    let env = |name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned());
    let (token, generated) = resolve_token(env(TOKEN_ENV), env(TOKEN_FILE_ENV).map(PathBuf::from))?;
    let addrs = loopback_bind(bind_addr).await?;
    let listener = TcpListener::bind(&addrs[..])
        .await
        .map_err(|e| format!("Failed to bind HTTP server to {bind_addr}: {e}"))?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    eprintln!("{}", startup_line(local, &token, generated));
    let ctx = Arc::new(McpServerContext::new(super::state_of_the_app(db_path), None));
    let policy = Arc::new(HttpPolicy { hosts: allowed_hosts(local), token });
    serve(listener, ctx, policy).await;
    Ok(())
}

/// d17: every address `bind_addr` names must be loopback; these are the ones bound (not looked up again).
async fn loopback_bind(bind_addr: &str) -> Result<Vec<SocketAddr>, String> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host(bind_addr)
        .await
        .map_err(|e| format!("--http {bind_addr}: {e}"))?
        .collect();
    if addrs.is_empty() || addrs.iter().any(|a| !a.ip().is_loopback()) {
        return Err(format!(
            "--http {bind_addr}: MCP over HTTP listens on loopback only (127.0.0.1, [::1] or localhost)"
        ));
    }
    Ok(addrs)
}

/// The token to require and whether it was generated: from `TOKEN_ENV` or the first line of the file
/// `TOKEN_FILE_ENV` names (not both), else a new one. An empty or unprintable token is refused.
fn resolve_token(env_token: Option<String>, token_file: Option<PathBuf>) -> Result<(String, bool), String> {
    let (token, from) = match (env_token, token_file) {
        (Some(_), Some(_)) => return Err(format!("Set {TOKEN_ENV} or {TOKEN_FILE_ENV}, not both")),
        (Some(token), None) => (token, TOKEN_ENV.to_string()),
        (None, Some(path)) => {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("{TOKEN_FILE_ENV}: cannot read {}: {e}", path.display()))?;
            let first = text.lines().next().unwrap_or("").to_string();
            (first, format!("{TOKEN_FILE_ENV} ({})", path.display()))
        }
        (None, None) => return Ok((generate_token(), true)),
    };
    if token.is_empty() {
        return Err(format!("{from}: the token must not be empty"));
    }
    if !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(format!("{from}: the token must be printable ASCII without spaces"));
    }
    Ok((token, false))
}

/// 64 hex chars, 244 random bits from the OS RNG (uuid v4 draws from getrandom).
fn generate_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

/// Line printed to stderr at start. A generated token appears here once and is never logged anywhere else.
fn startup_line(local: SocketAddr, token: &str, generated: bool) -> String {
    if generated {
        format!(
            "[MCP_HTTP] Listening on http://{local}/mcp - send the header \"Authorization: Bearer {token}\" \
             (token generated for this run; set {TOKEN_ENV} or {TOKEN_FILE_ENV} to choose one)"
        )
    } else {
        format!("[MCP_HTTP] Listening on http://{local}/mcp - send the header \"Authorization: Bearer <your token>\"")
    }
}

struct HttpPolicy {
    token: String,
    /// Lowercase host names accepted in the `Host` header (any port).
    hosts: Vec<String>,
}

/// The loopback names and the bound (loopback) address; never a host name from the bind address (no LAN names).
fn allowed_hosts(local: SocketAddr) -> Vec<String> {
    let mut hosts: Vec<String> = LOOPBACK_HOSTS.iter().map(|h| h.to_string()).collect();
    hosts.push(match local.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    });
    hosts
}

/// `name[:port]` or `[v6][:port]` -> lowercase host; `None` when the port is not digits or the form is broken.
fn host_without_port(value: &str) -> Option<String> {
    let value = value.trim();
    let (host, port) = if value.starts_with('[') {
        value.split_at(value.find(']')? + 1)
    } else {
        value.split_at(value.find(':').unwrap_or(value.len()))
    };
    // `port` is "" or ":<digits>".
    let port_ok = port.is_empty() || port.strip_prefix(':').is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    (!host.is_empty() && port_ok && !host.contains(char::is_whitespace)).then(|| host.to_ascii_lowercase())
}

fn origin_is_local(origin: &str) -> bool {
    url::Url::parse(origin.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|h| LOOPBACK_HOSTS.contains(&h.as_str()))
}

/// Compares every byte (no early exit on the first difference). The length is not secret.
fn same_token(given: &[u8], expected: &[u8]) -> bool {
    if given.len() != expected.len() {
        return false;
    }
    let diff = given.iter().zip(expected).fold(0u8, |acc, (a, b)| acc | (a ^ b));
    std::hint::black_box(diff) == 0
}

async fn serve(listener: TcpListener, ctx: Arc<McpServerContext>, policy: Arc<HttpPolicy>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let pre_auth = Arc::new(Semaphore::new(MAX_PRE_AUTH));
    // Refused connections are drained (so they read their answer) only this many at once; past it they are closed.
    let refusals = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        match listener.accept().await {
            Ok((socket, _)) => {
                // shortcut: a local process that keeps MAX_PRE_AUTH heads stalled can still delay new clients by up
                // to PRE_AUTH_TIMEOUT; a per-peer limit would be the next step if that is ever seen.
                let Ok(pending) = Arc::clone(&pre_auth).try_acquire_owned() else { continue };
                let (ctx, policy) = (Arc::clone(&ctx), Arc::clone(&policy));
                let (slots, refusals) = (Arc::clone(&slots), Arc::clone(&refusals));
                tokio::spawn(handle_connection(socket, pending, ctx, policy, slots, refusals));
            }
            // e.g. out of file handles: do not spin.
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

struct Reply {
    status: u16,
    content_type: &'static str,
    extra: Option<&'static str>,
    body: Vec<u8>,
}

impl Reply {
    fn text(status: u16, msg: &str) -> Self {
        Reply { status, content_type: "text/plain; charset=utf-8", extra: None, body: msg.as_bytes().to_vec() }
    }
    fn with(mut self, header: &'static str) -> Self {
        self.extra = Some(header);
        self
    }
    fn json(status: u16, resp: &McpResponse) -> Self {
        let body = serde_json::to_vec(resp).unwrap_or_default();
        Reply { status, content_type: "application/json", extra: None, body }
    }
    fn to_bytes(&self) -> Vec<u8> {
        let reason = match self.status {
            200 => "OK",
            202 => "Accepted",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            408 => "Request Timeout",
            411 => "Length Required",
            413 => "Content Too Large",
            415 => "Unsupported Media Type",
            431 => "Request Header Fields Too Large",
            501 => "Not Implemented",
            503 => "Service Unavailable",
            _ => "Error",
        };
        let mut out = format!("HTTP/1.1 {} {reason}\r\n", self.status);
        if !self.body.is_empty() {
            out.push_str(&format!("Content-Type: {}\r\n", self.content_type));
        }
        out.push_str(&format!("Content-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n", self.body.len()));
        if let Some(h) = self.extra {
            out.push_str(h);
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

/// Reads and checks the head under `PRE_AUTH_TIMEOUT` holding only `pending`; a request that passes takes a slot
/// for its body and its run. A refused request never holds a slot while it is answered.
async fn handle_connection(
    mut socket: TcpStream,
    pending: OwnedSemaphorePermit,
    ctx: Arc<McpServerContext>,
    policy: Arc<HttpPolicy>,
    slots: Arc<Semaphore>,
    refusals: Arc<Semaphore>,
) {
    let deadline = tokio::time::Instant::now() + REQUEST_TIMEOUT;
    let head = tokio::time::timeout(PRE_AUTH_TIMEOUT, read_head(&mut socket, &policy)).await;
    drop(pending);
    let (length, start) = match head {
        Err(_) => return refuse(socket, Some(Reply::text(408, "Request timed out")), &refusals).await,
        Ok(Err(reply)) => return refuse(socket, reply, &refusals).await,
        Ok(Ok(head)) => head,
    };
    let Ok(slot) = slots.try_acquire_owned() else {
        let busy = Reply::text(503, "Too many connections; try again").with("Retry-After: 1");
        return refuse(socket, Some(busy), &refusals).await;
    };
    let reply = match tokio::time::timeout_at(deadline, read_body(&mut socket, length, start)).await {
        Err(_) => Some(Reply::text(408, "Request timed out")),
        Ok(Err(reply)) => reply,
        Ok(Ok(body)) => Some(dispatch(&ctx, &body).await),
    };
    drop(slot);
    finish(socket, reply).await;
}

/// Answers a refused connection: drained like any answer while a refusal permit is free, else sent and closed.
async fn refuse(mut socket: TcpStream, reply: Option<Reply>, refusals: &Arc<Semaphore>) {
    if let Ok(_permit) = Arc::clone(refusals).try_acquire_owned() {
        return finish(socket, reply).await;
    }
    if let Some(reply) = reply {
        let _ = socket.write_all(&reply.to_bytes()).await;
    }
    let _ = socket.shutdown().await;
}

/// Sends `reply` (if any), closes the sending side and discards what the client still sends, for at most
/// `DRAIN_TIMEOUT`.
async fn finish(mut socket: TcpStream, reply: Option<Reply>) {
    if let Some(reply) = reply {
        let _ = socket.write_all(&reply.to_bytes()).await;
    }
    let _ = socket.shutdown().await;
    let mut sink = [0u8; 16 * 1024];
    let _ = tokio::time::timeout(DRAIN_TIMEOUT, async {
        while matches!(socket.read(&mut sink).await, Ok(n) if n > 0) {}
    })
    .await;
}

async fn dispatch(ctx: &Arc<McpServerContext>, body: &[u8]) -> Reply {
    let Ok(req) = serde_json::from_slice::<McpRequest>(body) else {
        let err = McpResponse {
            jsonrpc: "2.0".to_string(),
            id: serde_json::Value::Null,
            result: None,
            error: Some(McpError {
                code: -32700,
                message: "Parse error: Invalid JSON-RPC request".to_string(),
                data: None,
            }),
        };
        return Reply::json(400, &err);
    };
    ctx.active_client_count.fetch_add(1, Ordering::SeqCst);
    let resp = handle_mcp_request(ctx, req).await;
    ctx.active_client_count.fetch_sub(1, Ordering::SeqCst);
    match resp {
        Some(resp) => Reply::json(200, &resp),
        // A notification has no answer.
        None => Reply { status: 202, content_type: "", extra: None, body: Vec::new() },
    }
}

/// Reads and checks the head; `Ok` is the body length and the body bytes already read. `Err(None)` means the client
/// sent nothing.
async fn read_head(socket: &mut TcpStream, policy: &HttpPolicy) -> Result<(usize, Vec<u8>), Option<Reply>> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEAD_BYTES {
            return Err(Some(Reply::text(431, "Request headers exceed 16 KiB")));
        }
        let n = socket.read(&mut chunk).await.map_err(|_| None)?;
        if n == 0 {
            return Err(if buf.is_empty() { None } else { Some(Reply::text(400, "Incomplete request headers")) });
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    if head_end + 4 > MAX_HEAD_BYTES {
        return Err(Some(Reply::text(431, "Request headers exceed 16 KiB")));
    }
    let length = check_head(&buf[..head_end], policy).map_err(Some)?;
    Ok((length, buf.split_off(head_end + 4)))
}

/// Reads the rest of a body of `length` bytes that starts with `body`.
async fn read_body(socket: &mut TcpStream, length: usize, mut body: Vec<u8>) -> Result<Vec<u8>, Option<Reply>> {
    let mut chunk = [0u8; 8192];
    body.truncate(length);
    while body.len() < length {
        let want = (length - body.len()).min(chunk.len());
        let n = socket.read(&mut chunk[..want]).await.map_err(|_| None)?;
        if n == 0 {
            return Err(Some(Reply::text(400, "Request body is shorter than Content-Length")));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Ok(body)
}

/// The value of a header that must not repeat (a repeated security-relevant header is ambiguous: refused).
fn single_header<'a>(headers: &[(String, &'a str)], name: &str) -> Result<Option<&'a str>, Reply> {
    let mut found = headers.iter().filter(|(n, _)| n == name).map(|(_, v)| *v);
    match (found.next(), found.next()) {
        (v, None) => Ok(v),
        _ => Err(Reply::text(400, &format!("Repeated {name} header"))),
    }
}

/// Parses the request line and headers and applies every check before the body is read. Returns the body length.
fn check_head(head: &[u8], policy: &HttpPolicy) -> Result<usize, Reply> {
    let bad = |msg: &str| Reply::text(400, msg);
    let head = std::str::from_utf8(head).map_err(|_| bad("Request headers are not valid UTF-8"))?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let parts: Vec<&str> = request_line.split(' ').collect();
    let [method, target, version] = parts[..] else {
        return Err(bad("Malformed request line"));
    };
    if method.is_empty() || !target.starts_with('/') || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(bad("Malformed request line"));
    }
    let mut headers: Vec<(String, &str)> = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return Err(bad("Malformed header line"));
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(bad("Malformed header line"));
        }
        headers.push((name.to_ascii_lowercase(), value.trim()));
    }
    let single = |name: &str| single_header(&headers, name);

    let host_ok = single("host")?
        .and_then(host_without_port)
        .is_some_and(|h| policy.hosts.contains(&h));
    if !host_ok {
        return Err(Reply::text(403, "Host header missing or not allowed"));
    }
    if let Some(origin) = single("origin")? {
        if !origin_is_local(origin) {
            return Err(Reply::text(403, "Cross-origin requests are not allowed"));
        }
    }
    let path = target.split('?').next().unwrap_or("");
    if path != "/" && path != "/mcp" {
        return Err(Reply::text(404, "Not found; POST JSON-RPC to /mcp"));
    }
    if method != "POST" {
        return Err(Reply::text(405, "Only POST is allowed").with("Allow: POST"));
    }
    let authorized = single("authorization")?
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .is_some_and(|(_, t)| same_token(t.trim().as_bytes(), policy.token.as_bytes()));
    if !authorized {
        return Err(Reply::text(401, "Missing or wrong bearer token").with("WWW-Authenticate: Bearer"));
    }
    let media_type = single("content-type")?.map(|v| v.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
    if media_type.as_deref() != Some("application/json") {
        return Err(Reply::text(415, "Content-Type must be application/json"));
    }
    if single("transfer-encoding")?.is_some() {
        return Err(Reply::text(501, "Transfer-Encoding is not supported; send Content-Length"));
    }
    let Some(length) = single("content-length")? else {
        return Err(Reply::text(411, "Content-Length is required"));
    };
    if length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad("Invalid Content-Length"));
    }
    match length.parse::<u64>() {
        Ok(n) if n <= MAX_BODY_BYTES => Ok(n as usize),
        _ => Err(Reply::text(413, "Request body exceeds 4 MiB")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    const TOKEN: &str = "test-token-0123456789abcdef";
    const INIT: &str = r#"{"jsonrpc":"2.0","id":7,"method":"initialize","params":{}}"#;

    /// Server on an ephemeral 127.0.0.1 port; the temp dir holds its database.
    async fn start(token: &str) -> (SocketAddr, crate::test_dir::TestDir) {
        let dir = crate::test_dir::tempdir().unwrap();
        let ctx = Arc::new(McpServerContext::new(create_headless_app_state(dir.path().join("http.sqlite")), None));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        let policy = Arc::new(HttpPolicy { token: token.to_string(), hosts: allowed_hosts(local) });
        tokio::spawn(serve(listener, ctx, policy));
        (local, dir)
    }

    fn post(addr: SocketAddr, extra_headers: &str, body: &str) -> String {
        format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    fn bearer(token: &str) -> String {
        format!("Authorization: Bearer {token}\r\n")
    }

    /// Sends `parts` with a pause between them and returns the whole answer.
    async fn send(addr: SocketAddr, parts: &[&[u8]]) -> String {
        let mut s = TcpStream::connect(addr).await.unwrap();
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            s.write_all(part).await.unwrap();
        }
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut out)).await.unwrap().unwrap();
        String::from_utf8_lossy(&out).into_owned()
    }

    fn status(answer: &str) -> u16 {
        answer.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0)
    }

    fn assert_no_cors(answer: &str) {
        assert!(!answer.to_ascii_lowercase().contains("access-control-"), "CORS header in: {answer}");
    }

    #[tokio::test]
    async fn token_is_required_and_read_only_from_the_authorization_header() {
        let (addr, _dir) = start(TOKEN).await;
        let none = send(addr, &[post(addr, "", INIT).as_bytes()]).await;
        assert_eq!(status(&none), 401, "{none}");
        assert!(none.contains("WWW-Authenticate: Bearer"), "{none}");
        assert_eq!(status(&send(addr, &[post(addr, &bearer("wrong-token-0123456789abcd"), INIT).as_bytes()]).await), 401);
        assert_eq!(status(&send(addr, &[post(addr, &bearer(&TOKEN[1..]), INIT).as_bytes()]).await), 401);

        // The token anywhere else (body, query, another header) does not count.
        let in_body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"ping","params":{{"x":"Bearer {TOKEN} token={TOKEN}"}}}}"#);
        assert_eq!(status(&send(addr, &[post(addr, "", &in_body).as_bytes()]).await), 401);
        let in_query = post(addr, "", INIT).replacen("/mcp", &format!("/mcp?token={TOKEN}"), 1);
        assert_eq!(status(&send(addr, &[in_query.as_bytes()]).await), 401);
        let other = format!("X-Note: Bearer {TOKEN}\r\n");
        assert_eq!(status(&send(addr, &[post(addr, &other, INIT).as_bytes()]).await), 401);

        let ok = send(addr, &[post(addr, &bearer(TOKEN), INIT).as_bytes()]).await;
        assert_eq!(status(&ok), 200, "{ok}");
        assert_no_cors(&ok);
        let json: serde_json::Value = serde_json::from_str(ok.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(json["id"], 7);
        assert_eq!(json["result"]["serverInfo"]["name"], "firesend-mcp-server");
        // Scheme is case-insensitive; a notification gets 202 and no body.
        let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        let accepted = send(addr, &[post(addr, &format!("Authorization: bearer {TOKEN}\r\n"), note).as_bytes()]).await;
        assert_eq!(status(&accepted), 202, "{accepted}");
    }

    #[tokio::test]
    async fn browser_origin_foreign_host_and_options_are_refused_without_cors() {
        let (addr, _dir) = start(TOKEN).await;
        let auth = bearer(TOKEN);
        let evil = send(addr, &[post(addr, &format!("{auth}Origin: https://evil.example\r\n"), INIT).as_bytes()]).await;
        assert_eq!(status(&evil), 403, "{evil}");
        assert_no_cors(&evil);
        assert_eq!(status(&send(addr, &[post(addr, &format!("{auth}Origin: null\r\n"), INIT).as_bytes()]).await), 403);
        let local_origin = format!("{auth}Origin: http://localhost:5173\r\n");
        assert_eq!(status(&send(addr, &[post(addr, &local_origin, INIT).as_bytes()]).await), 200);

        let rebind = post(addr, &auth, INIT).replacen(&format!("Host: {addr}"), "Host: evil.example", 1);
        assert_eq!(status(&send(addr, &[rebind.as_bytes()]).await), 403);
        let suffix = post(addr, &auth, INIT).replacen(&format!("Host: {addr}"), "Host: 127.0.0.1.evil.example:80", 1);
        assert_eq!(status(&send(addr, &[suffix.as_bytes()]).await), 403);
        let no_host = post(addr, &auth, INIT).replacen(&format!("Host: {addr}\r\n"), "", 1);
        assert_eq!(status(&send(addr, &[no_host.as_bytes()]).await), 403);
        for lan in ["Host: 192.168.1.5:41920", "Host: my-pc", "Host: my-pc.lan:41920"] {
            let lan_host = post(addr, &auth, INIT).replacen(&format!("Host: {addr}"), lan, 1);
            assert_eq!(status(&send(addr, &[lan_host.as_bytes()]).await), 403, "{lan}");
        }
        let localhost = post(addr, &auth, INIT).replacen(&format!("Host: {addr}"), "Host: LocalHost:1", 1);
        assert_eq!(status(&send(addr, &[localhost.as_bytes()]).await), 200);

        let preflight = format!(
            "OPTIONS /mcp HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://localhost:3000\r\n\
             Access-Control-Request-Method: POST\r\n\r\n"
        );
        let answer = send(addr, &[preflight.as_bytes()]).await;
        assert_eq!(status(&answer), 405, "{answer}");
        assert_no_cors(&answer);
        assert!(answer.contains("Allow: POST"), "{answer}");
    }

    #[tokio::test]
    async fn content_type_framing_and_size_limits() {
        let (addr, _dir) = start(TOKEN).await;
        let auth = bearer(TOKEN);
        let plain = post(addr, &auth, INIT).replacen("application/json", "text/plain", 1);
        assert_eq!(status(&send(addr, &[plain.as_bytes()]).await), 415);
        let charset = post(addr, &auth, INIT).replacen("application/json", "Application/JSON; charset=utf-8", 1);
        assert_eq!(status(&send(addr, &[charset.as_bytes()]).await), 200);

        // Body split over two writes (and the head itself cut mid-line) is still read in full.
        let full = post(addr, &auth, INIT);
        let (a, b) = full.split_at(full.len() - 20);
        let (a1, a2) = a.split_at(10);
        let split = send(addr, &[a1.as_bytes(), a2.as_bytes(), b.as_bytes()]).await;
        assert_eq!(status(&split), 200, "{split}");
        assert!(split.contains("firesend-mcp-server"));

        // 5 MiB body: refused from Content-Length before it is read; the client still gets the answer.
        let big_body = vec![b' '; 5 * 1024 * 1024];
        let head = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\n\r\n",
            big_body.len()
        );
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(head.as_bytes()).await.unwrap();
        let (mut rd, mut wr) = s.into_split();
        let writer = tokio::spawn(async move {
            let _ = wr.write_all(&big_body).await;
            wr
        });
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), rd.read_to_end(&mut out)).await.unwrap().unwrap();
        drop(writer.await);
        let too_big = String::from_utf8_lossy(&out);
        assert_eq!(status(&too_big), 413, "{too_big}");

        // Malformed requests get a real status, not silence.
        assert_eq!(status(&send(addr, &[b"GARBAGE\r\n\r\n"]).await), 400);
        assert_eq!(status(&send(addr, &[post(addr, &auth, "{not json").as_bytes()]).await), 400);
        let short = post(addr, &auth, INIT).replacen(&format!("Content-Length: {}", INIT.len()), "Content-Length: 999", 1);
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(short.as_bytes()).await.unwrap();
        s.shutdown().await.unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut out)).await.unwrap().unwrap();
        assert_eq!(status(&String::from_utf8_lossy(&out)), 400);
        let no_len = post(addr, &auth, "").replacen("Content-Length: 0\r\n", "", 1);
        assert_eq!(status(&send(addr, &[no_len.as_bytes()]).await), 411);
        let wrong_path = post(addr, &auth, INIT).replacen("/mcp", "/admin", 1);
        assert_eq!(status(&send(addr, &[wrong_path.as_bytes()]).await), 404);
        let get = format!("GET /mcp HTTP/1.1\r\nHost: {addr}\r\n{auth}\r\n");
        assert_eq!(status(&send(addr, &[get.as_bytes()]).await), 405);
        let huge_head = format!("POST /mcp HTTP/1.1\r\nHost: {addr}\r\nX-Pad: {}\r\n\r\n", "a".repeat(20 * 1024));
        assert_eq!(status(&send(addr, &[huge_head.as_bytes()]).await), 431);
        let twice = post(addr, &format!("{auth}{auth}"), INIT);
        assert_eq!(status(&send(addr, &[twice.as_bytes()]).await), 400);
    }

    #[tokio::test]
    async fn generated_token_is_printed_once_and_accepted() {
        let (token, generated) = resolve_token(None, None).unwrap();
        assert!(generated);
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(token, resolve_token(None, None).unwrap().0);

        let (addr, _dir) = start(&token).await;
        let line = startup_line(addr, &token, true);
        assert_eq!(line.matches(token.as_str()).count(), 1, "{line}");
        assert!(line.contains(&format!("http://{addr}/mcp")) && line.contains("Authorization: Bearer"));
        assert!(line.contains(TOKEN_ENV) && line.contains(TOKEN_FILE_ENV), "{line}");
        let ok = send(addr, &[post(addr, &bearer(&token), INIT).as_bytes()]).await;
        assert_eq!(status(&ok), 200, "{ok}");
        // A given token is never printed.
        assert!(!startup_line(addr, TOKEN, false).contains(TOKEN));
    }

    /// d17: the token comes from FIRESEND_MCP_TOKEN or the file FIRESEND_MCP_TOKEN_FILE names, never both; an empty,
    /// unprintable or unreadable one is refused with the source named.
    #[test]
    fn token_comes_from_the_environment_or_a_file() {
        assert_eq!(resolve_token(Some(TOKEN.into()), None).unwrap(), (TOKEN.to_string(), false));
        let dir = crate::test_dir::tempdir().unwrap();
        let file = dir.path().join("token.txt");
        std::fs::write(&file, format!("{TOKEN}\r\nsecond line is ignored\n")).unwrap();
        assert_eq!(resolve_token(None, Some(file.clone())).unwrap(), (TOKEN.to_string(), false));

        let both = resolve_token(Some(TOKEN.into()), Some(file.clone())).unwrap_err();
        assert!(both.contains(TOKEN_ENV) && both.contains(TOKEN_FILE_ENV) && both.contains("not both"), "{both}");
        let empty_env = resolve_token(Some(String::new()), None).unwrap_err();
        assert!(empty_env.starts_with(TOKEN_ENV) && empty_env.contains("must not be empty"), "{empty_env}");
        assert!(resolve_token(Some("a b".into()), None).unwrap_err().contains("printable ASCII"));
        std::fs::write(&file, "\n").unwrap();
        let empty_file = resolve_token(None, Some(file.clone())).unwrap_err();
        assert!(empty_file.starts_with(TOKEN_FILE_ENV) && empty_file.contains("must not be empty"), "{empty_file}");
        let missing = resolve_token(None, Some(dir.path().join("none.txt"))).unwrap_err();
        assert!(missing.contains("cannot read") && missing.contains("none.txt"), "{missing}");
    }

    /// d17: a bind address that is not loopback is refused before anything listens; loopback forms are accepted.
    #[tokio::test]
    async fn only_loopback_bind_addresses_are_accepted() {
        for bad in ["0.0.0.0:0", "[::]:0", "192.168.1.5:41920", "8.8.8.8:41920"] {
            let err = loopback_bind(bad).await.unwrap_err();
            assert!(err.contains("loopback only") && err.contains(bad), "{bad}: {err}");
        }
        for good in ["127.0.0.1:0", "[::1]:0", "localhost:0"] {
            let addrs = loopback_bind(good).await.unwrap_or_else(|e| panic!("{good}: {e}"));
            assert!(addrs.iter().all(|a| a.ip().is_loopback()), "{good}: {addrs:?}");
        }
        // The CLI entry refuses it too (it would otherwise listen on every interface).
        let dir = crate::test_dir::tempdir().unwrap();
        let run = run_cli_http_server(dir.path().join("bind.sqlite"), "0.0.0.0:0");
        let err = tokio::time::timeout(Duration::from_secs(10), run).await.expect("refused, not serving").unwrap_err();
        assert!(err.contains("loopback only"), "{err}");
    }

    /// d17: 16 authenticated requests are served at once; the 17th is answered 503 and closed. When they end, every task they
    /// took is gone and new requests are served again.
    #[tokio::test]
    async fn at_most_16_connections_and_the_17th_gets_503_without_a_leak() {
        let (addr, _dir) = start(TOKEN).await;
        let metrics = tokio::runtime::Handle::current().metrics();
        let idle = metrics.num_alive_tasks();
        let wait_tasks = |want: usize, what: &'static str| {
            let metrics = metrics.clone();
            async move {
                let deadline = std::time::Instant::now() + Duration::from_secs(15);
                while metrics.num_alive_tasks() != want {
                    assert!(std::time::Instant::now() < deadline, "{what}: {} tasks, want {want}", metrics.num_alive_tasks());
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        };
        // Each holder sends an authenticated head and holds its body back, so it keeps its slot until it closes.
        let head = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n{}Content-Length: 10\r\n\r\n",
            bearer(TOKEN)
        );
        let mut held = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(head.as_bytes()).await.unwrap();
            held.push(s);
        }
        wait_tasks(idle + MAX_CONNECTIONS, "16 connections accepted").await;
        for _ in 0..3 {
            let busy = send(addr, &[post(addr, &bearer(TOKEN), INIT).as_bytes()]).await;
            assert_eq!(status(&busy), 503, "{busy}");
            assert!(busy.contains("Retry-After: 1") && !busy.contains("firesend-mcp-server"), "{busy}");
        }
        wait_tasks(idle + MAX_CONNECTIONS, "refusals leave no task").await;
        drop(held);
        wait_tasks(idle, "closed connections leave no task").await;
        let mut clients = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            clients.push(tokio::spawn(async move { status(&send(addr, &[post(addr, &bearer(TOKEN), INIT).as_bytes()]).await) }));
        }
        for client in clients {
            assert_eq!(client.await.unwrap(), 200);
        }
        wait_tasks(idle, "served connections leave no task").await;
    }

    /// d17 review: a connection that has not shown the token never holds one of the 16 slots. 16 connections that
    /// send part of a head and stall do not keep an authenticated client out, and each is answered 408 after the
    /// short pre-auth timeout.
    #[tokio::test]
    async fn stalled_unauthenticated_connections_do_not_lock_out_the_client() {
        let (addr, _dir) = start(TOKEN).await;
        let partial = format!("POST /mcp HTTP/1.1\r\nHost: {addr}\r\n");
        let mut stalled = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(partial.as_bytes()).await.unwrap();
            stalled.push(s);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let started = std::time::Instant::now();
        let answer = send(addr, &[post(addr, &bearer(TOKEN), INIT).as_bytes()]).await;
        assert_eq!(status(&answer), 200, "authenticated client behind 16 stalled connections: {answer}");
        assert!(started.elapsed() < Duration::from_secs(3), "served only after {:?}", started.elapsed());
        for mut s in stalled {
            let mut out = Vec::new();
            tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut out)).await.unwrap().unwrap();
            assert_eq!(status(&String::from_utf8_lossy(&out)), 408);
        }
    }

    #[test]
    fn host_origin_and_bind_warning_rules() {
        assert_eq!(host_without_port("[::1]:41920").as_deref(), Some("[::1]"));
        assert_eq!(host_without_port("LOCALHOST").as_deref(), Some("localhost"));
        assert_eq!(host_without_port("127.0.0.1:8080").as_deref(), Some("127.0.0.1"));
        assert_eq!(host_without_port("localhost:abc"), None);
        assert_eq!(host_without_port("localhost:"), None);
        assert_eq!(host_without_port("::1"), None);
        assert_eq!(host_without_port(""), None);

        // Loopback names and the bound loopback address only: no LAN name or address.
        let hosts = allowed_hosts("127.0.0.2:41920".parse().unwrap());
        assert_eq!(hosts, ["localhost", "127.0.0.1", "[::1]", "127.0.0.2"]);
        assert_eq!(allowed_hosts("[::1]:41920".parse().unwrap()), ["localhost", "127.0.0.1", "[::1]", "[::1]"]);

        assert!(origin_is_local("http://127.0.0.1:3000") && origin_is_local("http://[::1]") && origin_is_local("http://localhost"));
        assert!(!origin_is_local("https://evil.example") && !origin_is_local("null") && !origin_is_local("http://localhost.evil.example"));
        assert!(same_token(b"abc", b"abc") && !same_token(b"abd", b"abc") && !same_token(b"ab", b"abc"));
    }
}
