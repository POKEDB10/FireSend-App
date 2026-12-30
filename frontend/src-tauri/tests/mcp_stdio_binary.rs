//! Drives the real `firesend mcp --stdio` binary over JSON-RPC: no GUI, no network, no ports.
//! Its data lives in a temp `FIRESEND_DATA_DIR`, and USERNAME/USER are set to a unique value so the CLI
//! cannot find (and forward to) a running FireSend GUI's pipe; the test refuses to go on if it did.
//!
//! See the exchange: cargo nextest run --test mcp_stdio_binary --no-capture

use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use firesend_desktop::mcp::security::{set_global_policy, McpGlobalPolicy};
use serde_json::{json, Value};

struct McpProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Drop for McpProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl McpProcess {
    fn start(data_dir: &Path) -> Self {
        let user = format!("firesend-stdio-test-{}", std::process::id());
        let mut child = Command::new(env!("CARGO_BIN_EXE_firesend"))
            .args(["mcp", "--stdio"])
            .env("FIRESEND_DATA_DIR", data_dir)
            // Linux: the Trash goes to <data_dir>/Trash, never the user's.
            .env("XDG_DATA_HOME", data_dir)
            .env("USERNAME", &user)
            .env("USER", &user)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start firesend mcp --stdio");

        // The router prints one [MCP_CLI] line before serving: it must be the headless one, on our temp DB.
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        while !line.contains("[MCP_CLI]") {
            line.clear();
            assert!(stderr.read_line(&mut line).unwrap() > 0, "firesend exited before serving");
        }
        println!("stderr: {}", line.trim_end());
        assert!(line.contains("headless") && line.contains(&*data_dir.to_string_lossy()), "not headless on the temp DB: {line}");
        std::thread::spawn(move || stderr.lines().for_each(drop));

        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self { child, stdin, stdout, next_id: 0 }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let request = json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params });
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{request}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        assert!(self.stdout.read_line(&mut line).unwrap() > 0, "no reply to {method}");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], self.next_id);
        reply
    }

    /// Ok(tool result JSON) or Err(error text), printed for the report.
    fn tool(&mut self, name: &str, arguments: Value) -> Result<Value, String> {
        println!("-> {name} {arguments}");
        let reply = self.request("tools/call", json!({ "name": name, "arguments": arguments }));
        let text = reply["result"]["content"][0]["text"].as_str().unwrap().to_string();
        println!("<- isError={} {}", reply["result"]["isError"], text.replace('\n', " "));
        if reply["result"]["isError"] == true {
            Err(text)
        } else {
            Ok(serde_json::from_str(&text).unwrap())
        }
    }
}

#[test]
fn stdio_binary_lists_the_preview_tool_and_applies_the_app_wide_folder() {
    let base = firesend_desktop::test_dir::tempdir().unwrap();
    let data_dir = base.path().join("data");
    let inside = base.path().join("inside");
    let outside = base.path().join("outside");
    for dir in [&data_dir, &inside, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let doomed = inside.join("doomed.txt");
    std::fs::write(&doomed, b"recycle me").unwrap();
    std::fs::write(outside.join("out.txt"), b"outside").unwrap();
    let s = |p: &Path| p.to_string_lossy().into_owned();

    let mut mcp = McpProcess::start(&data_dir);
    let init = mcp.request("initialize", json!({ "protocolVersion": "2024-11-05", "capabilities": {} }));
    println!("<- initialize {}", init["result"]["serverInfo"]);
    assert_eq!(init["result"]["serverInfo"]["name"], "firesend-mcp-server");

    let tools = mcp.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    println!("<- tools/list: {} tools, firesend_delete_local_preview listed: {}", names.len(), names.contains(&"firesend_delete_local_preview"));
    assert!(names.contains(&"firesend_delete_local_preview") && names.contains(&"firesend_delete_local_recycle"));

    // Same setting the GUI writes (key mcp_global_policy), written while the server runs.
    set_global_policy(
        &data_dir.join("firesend-desktop.sqlite"),
        &McpGlobalPolicy { allowed_local_root: Some(s(&inside)), allow_local_delete: false, ..Default::default() },
    )
    .unwrap();
    println!("set mcp_global_policy.allowedLocalRoot = {}", s(&inside));

    let listed = mcp.tool("firesend_list_local_dir", json!({ "path": s(&inside) })).expect("list inside");
    assert_eq!(listed["total_count"], 1);
    let refused = mcp.tool("firesend_list_local_dir", json!({ "path": s(&outside) })).unwrap_err();
    assert!(refused.contains("app-wide MCP folder limit"), "{refused}");

    // The Recycle Bin switch is off: both tools refuse.
    let off = "Moving local files to the Recycle Bin is off for AI assistants. Turn on \"Allow moving local files to the Recycle Bin\" on the AI Assistants (MCP) page.";
    let refused = mcp.tool("firesend_delete_local_preview", json!({ "paths": [s(&doomed)] })).unwrap_err();
    assert!(refused.contains(off), "{refused}");
    let refused = mcp.tool("firesend_delete_local_recycle", json!({ "paths": [s(&doomed)], "confirmation_token": "0.x" })).unwrap_err();
    assert!(refused.contains(off), "{refused}");
    assert!(doomed.exists());

    set_global_policy(
        &data_dir.join("firesend-desktop.sqlite"),
        &McpGlobalPolicy { allowed_local_root: Some(s(&inside)), allow_local_delete: true, ..Default::default() },
    )
    .unwrap();
    println!("set mcp_global_policy.allowLocalDelete = true");

    let preview = mcp.tool("firesend_delete_local_preview", json!({ "paths": [s(&doomed)] })).expect("preview");
    assert_eq!(preview["total_files"], 1);
    let token = preview["confirmation_token"].as_str().unwrap().to_string();
    let recycled = mcp.tool("firesend_delete_local_recycle", json!({ "paths": [s(&doomed)], "confirmation_token": token }));
    if cfg!(windows) {
        assert_eq!(recycled.expect("recycle")["status"], "moved_to_recycle_bin");
        assert!(!doomed.exists());
    } else if cfg!(target_os = "linux") {
        assert_eq!(recycled.expect("trash")["status"], "moved_to_recycle_bin");
        assert!(!doomed.exists());
        let trash = data_dir.join("Trash");
        assert_eq!(std::fs::read(trash.join("files").join("doomed.txt")).unwrap(), b"recycle me");
        let info = std::fs::read_to_string(trash.join("info").join("doomed.txt.trashinfo")).unwrap();
        assert!(info.contains(&format!("Path={}", s(&std::fs::canonicalize(&inside).unwrap().join("doomed.txt")))), "{info}");
    } else {
        assert!(recycled.unwrap_err().contains("only supported on Windows"));
        assert!(doomed.exists());
    }

    drop(mcp.stdin.take()); // EOF ends the server loop
    let status = mcp.child.wait().unwrap();
    println!("firesend exited: {status}");
    assert!(status.success());
}
