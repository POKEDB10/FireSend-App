use std::{sync::Arc, time::Duration};

use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;

use crate::{
    models::{ApiResponse, TerminalResizeInput, TerminalWriteInput},
    state::{AppState, TerminalHandle},
};

const MAX_ACTIVE_TERMINALS: usize = 4;
const MAX_TERMINAL_WRITE_BYTES: usize = 64 * 1024;
const MIN_TERMINAL_COLS: u32 = 20;
const MAX_TERMINAL_COLS: u32 = 800;
const MIN_TERMINAL_ROWS: u32 = 1;
const MAX_TERMINAL_ROWS: u32 = 400;

pub use crate::state::TerminalCommand;

fn sanitize_terminal_payload(payload: Vec<u8>) -> Result<Vec<u8>, String> {
    if payload.is_empty() {
        return Ok(payload);
    }
    if payload.len() > MAX_TERMINAL_WRITE_BYTES {
        // SECURITY: Cap PTY writes to prevent unbounded memory growth and input flooding from IPC.
        return Err(format!(
            "Terminal input too large (max {} bytes per write).",
            MAX_TERMINAL_WRITE_BYTES
        ));
    }

    // As typed, the zero byte of Ctrl+Space included: it starts a selection in Emacs and is a common tmux prefix.
    Ok(payload)
}

fn validate_terminal_resize(cols: u32, rows: u32) -> Result<(), String> {
    if !(MIN_TERMINAL_COLS..=MAX_TERMINAL_COLS).contains(&cols)
        || !(MIN_TERMINAL_ROWS..=MAX_TERMINAL_ROWS).contains(&rows)
    {
        // SECURITY: Reject abusive PTY resize payloads to keep terminal allocation bounded.
        return Err(format!(
            "Invalid terminal size. Use {}-{} cols and {}-{} rows.",
            MIN_TERMINAL_COLS, MAX_TERMINAL_COLS, MIN_TERMINAL_ROWS, MAX_TERMINAL_ROWS
        ));
    }
    Ok(())
}

/// Takes the text out of `buf`. A character that a packet cut in two stays in `buf` until its other half arrives.
fn take_text(buf: &mut Vec<u8>) -> String {
    let cut = buf.utf8_chunks().last().map_or(0, |chunk| match std::str::from_utf8(chunk.invalid()) {
        Err(err) if err.error_len().is_none() => chunk.invalid().len(),
        _ => 0,
    });
    let rest = buf.split_off(buf.len() - cut);
    let text = String::from_utf8_lossy(buf).into_owned();
    *buf = rest;
    text
}

/// Passes keys to the shell and its output to `emit` until either side ends or `stop` fires. Reading never waits for
/// writing: a shell that takes no input until its output is read (a large paste into `cat`) would wait forever.
async fn run_terminal(
    channel: russh::Channel<russh::client::Msg>,
    commands: flume::Receiver<TerminalCommand>,
    stop: Arc<tokio::sync::Notify>,
    emit: impl Fn(String),
) {
    /// Output is sent on at once, then at most this often and this much at a time: the page cannot be flooded.
    const PAUSE: Duration = Duration::from_millis(10);
    const MAX_OUTPUT: usize = 256 * 1024;

    let (mut reader, writer) = channel.split();
    let read = async {
        let (mut buf, mut next, mut open) = (Vec::new(), tokio::time::Instant::now(), true);
        while open {
            let first = reader.wait().await;
            let mut msg = first;
            loop {
                match msg {
                    Some(russh::ChannelMsg::Data { data } | russh::ChannelMsg::ExtendedData { data, .. }) => {
                        buf.extend_from_slice(&data)
                    }
                    Some(russh::ChannelMsg::Eof | russh::ChannelMsg::Close) | None => {
                        open = false;
                        break;
                    }
                    Some(_) => {}
                }
                if buf.len() >= MAX_OUTPUT {
                    tokio::time::sleep_until(next).await;
                    break;
                }
                match tokio::time::timeout_at(next, reader.wait()).await {
                    Ok(more) => msg = more,
                    Err(_) => break,
                }
            }
            let text = if open { take_text(&mut buf) } else { String::from_utf8_lossy(&buf).into_owned() };
            if !text.is_empty() {
                emit(text);
                next = tokio::time::Instant::now() + PAUSE;
            }
        }
    };
    let write = async {
        while let Ok(command) = commands.recv_async().await {
            match command {
                TerminalCommand::Input(bytes) => {
                    if writer.data(&bytes[..]).await.is_err() {
                        break;
                    }
                }
                TerminalCommand::Resize { cols, rows } => {
                    let _ = writer.window_change(cols.max(20), rows.max(1), 0, 0).await;
                }
                TerminalCommand::Close => break,
            }
        }
    };
    tokio::select! {
        _ = read => {}
        _ = write => {}
        _ = stop.notified() => {}
    }
    let _ = writer.eof().await;
    let _ = writer.close().await;
}

/// Hands a command to the terminal without waiting: these commands run on the window's thread, and a shell that takes
/// no input would freeze the window.
fn send_command(state: &AppState, id: &str, command: TerminalCommand) -> Result<(), String> {
    let terminals = state.active_terminals.lock().map_err(|_| "Terminal state unavailable".to_string())?;
    let handle = terminals.get(id).ok_or("Terminal not found")?;
    handle.cmd_tx.try_send(command).map_err(|err| match err {
        flume::TrySendError::Full(_) => "The remote shell is not taking any input right now.".to_string(),
        flume::TrySendError::Disconnected(_) => "Terminal not found".to_string(),
    })
}

/// `terminal_id`: made by the page, which listens for `pty-out:<id>` before it calls, so the first output is not lost.
#[tauri::command]
pub async fn terminal_open(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    profile_id: String,
    terminal_id: Option<Uuid>,
) -> Result<ApiResponse<String>, String> {
    if profile_id.trim().is_empty() {
        // SECURITY: Validate IPC input before profile lookup to avoid opening terminals for invalid IDs.
        return Ok(ApiResponse::err("Profile id is required"));
    }

    let id = terminal_id.unwrap_or_else(Uuid::new_v4).to_string();
    let (cmd_tx, cmd_rx) = flume::bounded::<TerminalCommand>(256);
    let stop = Arc::new(tokio::sync::Notify::new());
    // It has its place before the server is asked: two that start together would both find one left.
    {
        let mut limits = state
            .active_terminals
            .lock()
            .map_err(|_| "Terminal state unavailable".to_string())?;
        if limits.len() >= MAX_ACTIVE_TERMINALS {
            return Ok(ApiResponse::err(format!(
                "Maximum concurrent terminal limit ({MAX_ACTIVE_TERMINALS}) reached. Close an active terminal to open a new one."
            )));
        }
        limits.insert(id.clone(), TerminalHandle { id: id.clone(), profile_id: profile_id.clone(), cmd_tx, stop: Arc::clone(&stop) });
    }
    let (channel, place) = match open_shell(&state, &profile_id).await {
        Ok(shell) => shell,
        Err(err) => {
            if let Ok(mut terminals) = state.active_terminals.lock() {
                terminals.remove(&id);
            }
            return Err(err);
        }
    };

    let state = Arc::clone(state.inner());
    let task_id = id.clone();
    tokio::spawn(async move {
        run_terminal(channel, cmd_rx, stop, |text| {
            let _ = app.emit(&format!("pty-out:{task_id}"), text);
        })
        .await;
        drop(place);
        if let Ok(mut terminals) = state.active_terminals.lock() {
            terminals.remove(&task_id);
        }
        let _ = app.emit(&format!("pty-exit:{task_id}"), ());
    });

    Ok(ApiResponse::ok(id))
}

/// A login shell with a terminal, and its place on the connection.
async fn open_shell(state: &AppState, profile_id: &str) -> Result<(russh::Channel<russh::client::Msg>, Arc<()>), String> {
    let pool = crate::ssh::ensure_session_pool(state, profile_id)?;
    let (channel, place) = crate::russh_client::russh_pool_open_exec(&pool)
        .await
        .map_err(|e| format!("Failed to open SSH session channel: {e}"))?;

    channel
        .request_pty(false, "xterm-256color", 80, 24, 0, 0, &[])
        .await
        .map_err(|e| format!("PTY request rejected: {e}"))?;

    channel
        .request_shell(false)
        .await
        .map_err(|e| format!("Shell request failed: {e}"))?;
    Ok((channel, place))
}

#[tauri::command]
pub fn terminal_write(
    state: State<'_, Arc<AppState>>,
    input: TerminalWriteInput,
) -> Result<ApiResponse<serde_json::Value>, String> {
    if input.id.trim().is_empty() {
        // SECURITY: Reject empty terminal IDs from IPC to prevent accidental broadcast/misrouting.
        return Ok(ApiResponse::err("Terminal id is required"));
    }
    let payload = match sanitize_terminal_payload(input.payload) {
        Ok(value) => value,
        Err(err) => return Ok(ApiResponse::err(err)),
    };

    Ok(match send_command(&state, &input.id, TerminalCommand::Input(payload)) {
        Ok(()) => ApiResponse::ok(serde_json::json!({"sent": true})),
        Err(err) => ApiResponse::err(err),
    })
}

/// Whether the server is a game console (`server_commands`): the page wraps its lines, which no shell does.
#[tauri::command]
pub async fn terminal_is_console(state: State<'_, Arc<AppState>>, profile_id: String) -> Result<ApiResponse<bool>, String> {
    let state = Arc::clone(&state);
    let console = tauri::async_runtime::spawn_blocking(move || {
        let profile = crate::app_db::get_profile(&state.db_path, &profile_id)?.ok_or("Connection not found")?;
        Ok(crate::server_commands::is_console(&state, &profile))
    });
    let console: Result<bool, String> = console.await.map_err(|e| e.to_string())?;
    Ok(console.map_or_else(ApiResponse::err, ApiResponse::ok))
}

#[tauri::command]
pub fn terminal_resize(
    state: State<'_, Arc<AppState>>,
    input: TerminalResizeInput,
) -> Result<ApiResponse<serde_json::Value>, String> {
    if input.id.trim().is_empty() {
        // SECURITY: Reject empty terminal IDs from IPC to prevent accidental resize misrouting.
        return Ok(ApiResponse::err("Terminal id is required"));
    }
    if let Err(err) = validate_terminal_resize(input.cols, input.rows) {
        return Ok(ApiResponse::err(err));
    }

    Ok(match send_command(&state, &input.id, TerminalCommand::Resize { cols: input.cols, rows: input.rows }) {
        Ok(()) => ApiResponse::ok(serde_json::json!({"resized": true})),
        Err(err) => ApiResponse::err(err),
    })
}

#[tauri::command]
pub fn terminal_close(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<ApiResponse<serde_json::Value>, String> {
    if id.trim().is_empty() {
        // SECURITY: Validate terminal id input from IPC before mutating terminal state.
        return Ok(ApiResponse::err("Terminal id is required"));
    }
    let mut terminals = state
        .active_terminals
        .lock()
        .map_err(|_| "Terminal state unavailable".to_string())?;
    if let Some(handle) = terminals.remove(&id) {
        handle.stop.notify_one();
    }
    Ok(ApiResponse::ok(serde_json::json!({"closed": true})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_reach_the_shell_as_typed() {
        assert_eq!(sanitize_terminal_payload(b"a\0\x03".to_vec()).unwrap(), b"a\0\x03");
        assert!(sanitize_terminal_payload(vec![b'x'; MAX_TERMINAL_WRITE_BYTES + 1]).is_err());
    }
    use russh::{client, server, ChannelId};

    #[test]
    fn a_character_cut_between_two_packets_stays_whole() {
        let mut buf = b"caf\xC3".to_vec();
        assert_eq!(take_text(&mut buf), "caf");
        buf.extend(b"\xA9 \xFF ok \xF0\x9F");
        assert_eq!(take_text(&mut buf), "\u{e9} \u{fffd} ok ");
        buf.extend(b"\x98\x80");
        assert_eq!(take_text(&mut buf), "\u{1f600}");
        assert!(buf.is_empty());
    }

    /// A shell that takes 1,000 bytes of input and no more, and prints a line cut inside a character meanwhile.
    struct StuckShell;
    impl server::Handler for StuckShell {
        type Error = russh::Error;
        async fn auth_none(&mut self, _user: &str) -> Result<server::Auth, Self::Error> {
            Ok(server::Auth::Accept)
        }
        async fn channel_open_session(
            &mut self,
            _channel: russh::Channel<server::Msg>,
            reply: server::ChannelOpenHandle,
            _session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            Ok(())
        }
        fn adjust_window(&mut self, _channel: ChannelId, _current: u32) -> u32 {
            0
        }
        async fn shell_request(&mut self, channel: ChannelId, session: &mut server::Session) -> Result<(), Self::Error> {
            let handle = session.handle();
            tokio::spawn(async move {
                for part in [&b"caf\xC3"[..], b"\xA9"] {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let _ = handle.data(channel, part.to_vec()).await;
                }
            });
            Ok(())
        }
    }

    struct AnyKey;
    impl client::Handler for AnyKey {
        type Error = russh::Error;
        async fn check_server_key(&mut self, _key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
            Ok(true)
        }
    }

    /// Reading waited while a write waited for the shell, so nothing was shown and Close did nothing.
    #[tokio::test]
    async fn output_and_close_work_while_the_shell_takes_no_input() {
        let mut config = server::Config { window_size: 1000, ..Default::default() };
        config.keys.push(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]).into());
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            if let Ok(session) = server::run_stream(Arc::new(config), server_io, StuckShell).await {
                let _ = session.await;
            }
        });
        let mut handle = client::connect_stream(Default::default(), client_io, AnyKey).await.unwrap();
        assert!(handle.authenticate_none("u").await.unwrap().success());
        let channel = handle.channel_open_session().await.unwrap();
        channel.request_shell(false).await.unwrap();

        let (commands, command_rx) = flume::bounded(4);
        commands.send(TerminalCommand::Input(vec![b'x'; 5000])).unwrap();
        let (out, mut output) = tokio::sync::mpsc::unbounded_channel();
        let stop = Arc::new(tokio::sync::Notify::new());
        let task = tokio::spawn(run_terminal(channel, command_rx, Arc::clone(&stop), move |text| {
            let _ = out.send(text);
        }));
        for expected in ["caf", "\u{e9}"] {
            let text = tokio::time::timeout(Duration::from_secs(5), output.recv()).await.expect("no output shown");
            assert_eq!(text.as_deref(), Some(expected));
        }
        stop.notify_one();
        tokio::time::timeout(Duration::from_secs(5), task).await.expect("Close waited for the shell").unwrap();
    }
}
