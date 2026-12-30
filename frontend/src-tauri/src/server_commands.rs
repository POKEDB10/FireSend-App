//! Whether a server runs the commands FireSend sends. Game panels accept them, too, and type them into the console of
//! the running game, where the player sees them and nothing useful comes back. A server is asked once with a command
//! that only a shell answers; "no" is kept in the database, so that a console sees one line of ours, ever.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::models::ProfileRecord;
use crate::russh_client::RusshClientError;
use crate::state::AppState;
use crate::{app_db, ssh};

/// A shell works the sum out; Windows' `cmd` prints the text as it is; a console that repeats its input shows the `echo`.
const QUESTION: &str = "echo firesend-$((40+2))";
const WAIT: Duration = Duration::from_secs(10);

/// The answer per database and server. The inner lock: files that start together ask once.
type Answers = HashMap<String, Arc<Mutex<Option<bool>>>>;
static ANSWERS: LazyLock<Mutex<Answers>> = LazyLock::new(Default::default);

enum Reply {
    Text(String),
    Refused,
    /// Nothing within `WAIT`: a busy server or one that only listens.
    Silent,
    /// The connection failed: this says nothing about commands.
    Unknown,
}

/// `localhost` behind two jump hosts is two servers.
fn server_of(profile: &ProfileRecord) -> String {
    let via = profile.proxy_jump.as_deref().map(str::trim).filter(|jump| !jump.is_empty()).map(|jump| format!(" via {}", jump.to_lowercase()));
    format!("{}@{}:{}{}", profile.username, profile.host.to_lowercase(), profile.port, via.unwrap_or_default())
}

/// Called where the connection allows commands: do they work there?
pub(crate) fn work(state: &AppState, profile: &ProfileRecord) -> bool {
    let server = server_of(profile);
    let key = format!("{}|{server}", state.db_path.display());
    let slot = Arc::clone(ANSWERS.lock().unwrap_or_else(PoisonError::into_inner).entry(key).or_default());
    let mut answer = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if answer.is_none() {
        *answer = if app_db::runs_no_commands(&state.db_path, &server) {
            Some(false)
        } else {
            match ask(state, profile) {
                Reply::Text(text) if is_shell_answer(&text) => Some(true),
                Reply::Text(_) | Reply::Refused => {
                    if let Err(err) = app_db::set_runs_no_commands(&state.db_path, &server, true) {
                        eprintln!("[COMMANDS] could not store the answer: {err}");
                    }
                    Some(false)
                }
                Reply::Silent => Some(false),
                Reply::Unknown => None,
            }
        };
    }
    // Not known this time: without the command, which might land in a console. The next one asks again.
    answer.unwrap_or(false)
}

/// Known to be a console; a server that could not be asked is not called one.
pub(crate) fn is_console(state: &AppState, profile: &ProfileRecord) -> bool {
    profile.allow_remote_exec && !work(state, profile) && app_db::runs_no_commands(&state.db_path, &server_of(profile))
}

/// Commands were switched off for this server: switched on again, it is asked again.
pub(crate) fn forget(db_path: &Path, profile: &ProfileRecord) -> Result<(), String> {
    let server = server_of(profile);
    ANSWERS.lock().unwrap_or_else(PoisonError::into_inner).remove(&format!("{}|{server}", db_path.display()));
    app_db::set_runs_no_commands(db_path, &server, false)
}

fn is_shell_answer(text: &str) -> bool {
    text.lines().any(|line| line.trim() == "firesend-42") || Some(text.trim()) == QUESTION.strip_prefix("echo ")
}

fn ask(state: &AppState, profile: &ProfileRecord) -> Reply {
    let profile_id = &profile.id;
    // Connections of before an edit lead to another server: its answer says nothing about this one.
    if ssh::ensure_session_pool(state, profile_id).is_ok_and(|pool| server_of(&pool.profile) != server_of(profile)) {
        return Reply::Unknown;
    }
    if !ssh::should_use_russh(state, profile_id) {
        return ask_ssh2(state, profile_id);
    }
    let asked = crate::russh_client::with_russh_pool_sync(state, profile_id, |pool| async move {
        // Twice the time: a server with one channel at a time keeps the question waiting before it is even sent.
        let answer = tokio::time::timeout(2 * WAIT, crate::russh_client::russh_pool_ask(&pool, QUESTION.into(), WAIT)).await;
        Ok(match answer {
            Ok(Ok(out)) => Reply::Text(out.stdout),
            Ok(Err(RusshClientError::ChannelOpenFailed(why))) if why == crate::russh_client::COMMAND_REFUSED => Reply::Refused,
            Ok(Err(RusshClientError::Io(err))) if err.kind() == std::io::ErrorKind::TimedOut => Reply::Silent,
            _ => Reply::Unknown,
        })
    });
    asked.unwrap_or(Reply::Unknown)
}

fn ask_ssh2(state: &AppState, profile_id: &str) -> Reply {
    const LIBSSH2_ERROR_CHANNEL_REQUEST_DENIED: i32 = -22;
    let Ok((_, session)) = ssh::open_fresh_session_for_profile(&state.db_path, profile_id) else { return Reply::Unknown };
    session.set_timeout(3_000);
    let Ok(mut channel) = session.channel_session() else { return Reply::Unknown };
    if let Err(err) = channel.exec(QUESTION) {
        return if err.code() == ssh2::ErrorCode::Session(LIBSSH2_ERROR_CHANNEL_REQUEST_DENIED) { Reply::Refused } else { Reply::Unknown };
    }
    // As in `russh_pool_ask`.
    session.set_timeout(1_000);
    let (asked, mut input_open) = (Instant::now(), true);
    let (mut out, mut part) = (String::new(), [0u8; 4096]);
    let mut repeated: Option<Instant> = None;
    loop {
        if repeated.is_none() && out.contains(QUESTION) {
            repeated = Some(Instant::now());
            session.set_timeout(crate::russh_client::AFTER_REPEAT.as_millis() as u32);
        }
        if repeated.is_some_and(|at| at.elapsed() >= crate::russh_client::AFTER_REPEAT) {
            break;
        }
        if asked.elapsed() >= WAIT {
            return Reply::Silent;
        }
        if input_open && asked.elapsed() >= crate::russh_client::END_INPUT {
            let _ = channel.send_eof();
            input_open = false;
        }
        match channel.read(&mut part) {
            Ok(0) => break,
            Ok(n) => out.push_str(&String::from_utf8_lossy(&part[..n])),
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => return Reply::Unknown,
        }
    }
    Reply::Text(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_shell_gives_the_answer() {
        for shell in ["firesend-42\n", "Welcome!\r\nfiresend-42\r\n", "firesend-$((40+2))\r\n"] {
            assert!(is_shell_answer(shell), "{shell:?}");
        }
        for console in [
            "",
            "echo firesend-$((40+2))\n",
            "> echo firesend-$((40+2))\nUnknown or incomplete command, see below for error\necho firesend-$((40+2))<--[HERE]",
            "This service allows sftp connections only.\n",
        ] {
            assert!(!is_shell_answer(console), "{console:?}");
        }
    }

    #[test]
    fn a_stored_no_lasts_until_commands_are_switched_off_and_on() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("commands.sqlite"));
        let input = |allow: bool| crate::models::ProfileInput {
            id: Some("p1".into()), name: "Game".into(), host: "Panel.invalid".into(), port: 2022, username: "user".into(),
            auth_kind: "password".into(), default_remote_path: "/".into(), allow_remote_exec: allow, ..Default::default()
        };
        app_db::save_profile(&state.db_path, &input(true)).unwrap();
        app_db::set_runs_no_commands(&state.db_path, "user@panel.invalid:2022", true).unwrap();
        assert!(!ssh::get_profile_allows_exec(&state, "p1"));
        app_db::save_profile(&state.db_path, &input(true)).unwrap();
        assert!(!ssh::get_profile_allows_exec(&state, "p1"), "every login saves the connection");
        app_db::save_profile(&state.db_path, &input(false)).unwrap();
        assert!(!app_db::runs_no_commands(&state.db_path, "user@panel.invalid:2022"));
    }

    #[test]
    fn a_server_that_cannot_be_asked_gets_no_commands_and_is_asked_again() {
        let dir = crate::test_dir::tempdir().unwrap();
        let state = crate::mcp::create_headless_app_state(dir.path().join("commands.sqlite"));
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let input = |id: &str, jump: Option<&str>| crate::models::ProfileInput {
            id: Some(id.into()), name: id.into(), host: "127.0.0.1".into(), port: port.into(), username: "user".into(), auth_kind: "password".into(),
            default_remote_path: "/".into(), allow_remote_exec: true, proxy_jump: Some(jump.map(Into::into)), ..Default::default()
        };
        let direct = app_db::save_profile(&state.db_path, &input("direct", None)).unwrap();
        assert!(!work(&state, &direct));
        assert!(!app_db::runs_no_commands(&state.db_path, &server_of(&direct)), "not a stored no");
        assert!(!is_console(&state, &direct), "a terminal there is not called a game console");
        let kept = ANSWERS.lock().unwrap().iter().find(|(key, _)| key.ends_with(&server_of(&direct))).map(|(_, slot)| *slot.lock().unwrap());
        assert_eq!(kept, Some(None), "asked again next time");

        // Edited while connected: the connections still lead to the old server.
        let port_before = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let moved = app_db::save_profile(&state.db_path, &crate::models::ProfileInput { port: port_before.into(), ..input("direct", None) }).unwrap();
        assert!(matches!(ask(&state, &moved), Reply::Unknown));
        let jumped = app_db::save_profile(&state.db_path, &input("jumped", Some("me@Bastion"))).unwrap();
        assert_eq!(server_of(&jumped), format!("user@127.0.0.1:{port} via me@bastion"));
    }
}
