//! What the UI knows about the primary session (round 23): every change of its state is reported once as the
//! `connection:state` event (`ConnectionStatePayload`). `ssh.rs` reports after open, after a user Disconnect, when an
//! operation on the session fails with a transport error, when `connection_alive` finds it dead, and around
//! `connection_reconnect`.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use crate::models::{ConnectionState, ConnectionStatePayload};

pub const EVENT: &str = "connection:state";

/// Reason shown for a session that died under an operation or a liveness check.
pub const REASON_LOST: &str = "Connection lost";
/// The server is there but does not take the password or key.
pub const REASON_REFUSED: &str = "Wrong password or key";

type Listener = Arc<dyn Fn(&ConnectionStatePayload) + Send + Sync>;

/// The last state reported of each session (a few per run of the app); a report equal to it is not sent again.
#[derive(Default)]
pub struct Tracker {
    last: BTreeMap<String, ConnectionStatePayload>,
}

impl Tracker {
    /// Records `next`; true when it differs from the last report (session, state or reason).
    pub fn report(&mut self, next: &ConnectionStatePayload) -> bool {
        self.last.insert(next.session_id.clone(), next.clone()).as_ref() != Some(next)
    }

    /// The last report about `session_id`.
    pub fn known(&self, session_id: &str) -> Option<ConnectionStatePayload> {
        self.last.get(session_id).cloned()
    }
}

static TRACKER: Mutex<Tracker> = Mutex::new(Tracker { last: BTreeMap::new() });
static LISTENER: Mutex<Option<Listener>> = Mutex::new(None);

/// Who gets the reports: the GUI emits them as `connection:state`; tests collect them. None = record only.
pub fn set_listener(listener: Option<Listener>) {
    *LISTENER.lock().unwrap_or_else(|e| e.into_inner()) = listener;
}

/// Sends every report to the frontend as the `connection:state` event.
pub fn emit_to(app: tauri::AppHandle) {
    use tauri::Emitter;
    set_listener(Some(Arc::new(move |payload: &ConnectionStatePayload| {
        let _ = app.emit(EVENT, payload);
    })));
}

pub fn payload(session_id: &str, profile_id: &str, state: ConnectionState, reason: Option<String>) -> ConnectionStatePayload {
    ConnectionStatePayload { session_id: session_id.to_string(), profile_id: profile_id.to_string(), state, reason }
}

/// Reports `next` when it is a change; returns it.
pub fn report(next: ConnectionStatePayload) -> ConnectionStatePayload {
    let changed = TRACKER.lock().unwrap_or_else(|e| e.into_inner()).report(&next);
    if changed {
        let listener = LISTENER.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(listener) = listener {
            listener(&next);
        }
    }
    next
}

pub fn known(session_id: &str) -> Option<ConnectionStatePayload> {
    TRACKER.lock().unwrap_or_else(|e| e.into_inner()).known(session_id)
}

/// The UI text for a failed (re)connect or a failed operation. The host-key codes and the auth / connect texts are the
/// ones `ssh.rs` and libssh2 produce; a transport failure is whatever the retry classifier calls transient.
pub fn reason_for_error(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    let reason = if error.contains("HOST_KEY_MISMATCH") {
        "Server key changed"
    } else if error.contains("HOST_KEY_UNKNOWN") {
        "Server key not trusted"
    } else if lower.contains("authentication failed")
        || lower.contains("session(-18)") // LIBSSH2_ERROR_AUTHENTICATION_FAILED
        || lower.contains("session(-19)") // LIBSSH2_ERROR_PUBLICKEY_UNVERIFIED
    {
        REASON_REFUSED
    } else if lower.contains("failed on all resolved addresses")
        || lower.contains("dns resolution failed")
        || lower.contains("no address resolved")
    {
        "Server unreachable"
    } else if crate::ssh::is_transient_sftp_error(error) {
        REASON_LOST
    } else {
        "Connection failed"
    };
    reason.to_string()
}

/// The state after a failed (re)connect: a key with no pin (HOST_KEY_UNKNOWN) needs the user's Trust before any
/// reconnect can work, anything else (a changed key included) is "disconnected".
pub fn state_for_error(error: &str) -> ConnectionState {
    if error.contains("HOST_KEY_UNKNOWN") && !error.contains("HOST_KEY_MISMATCH") {
        ConnectionState::NeedsTrust
    } else {
        ConnectionState::Disconnected
    }
}

/// A liveness round trip that failed with an SFTP status still got an answer from the server; any session-level
/// error (send/receive/timeout/disconnect) means the session is gone.
pub fn probe_error_means_alive(error: &ssh2::Error) -> bool {
    matches!(error.code(), ssh2::ErrorCode::SFTP(_))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ConnectionState::*;

    fn p(session: &str, state: ConnectionState, reason: Option<&str>) -> ConnectionStatePayload {
        payload(session, "profile-1", state, reason.map(str::to_string))
    }

    #[test]
    fn each_change_is_reported_once() {
        let mut t = Tracker::default();
        assert!(t.report(&p("s1", Connected, None)), "open");
        assert!(!t.report(&p("s1", Connected, None)), "still connected: no event");
        assert!(t.report(&p("s1", Reconnecting, Some(REASON_LOST))), "transport error");
        assert!(t.report(&p("s1", Disconnected, Some("Server unreachable"))), "reconnect failed");
        assert!(!t.report(&p("s1", Disconnected, Some("Server unreachable"))), "same failure again");
        assert!(t.report(&p("s1", Disconnected, Some("Server key changed"))), "new reason");
        assert!(t.report(&p("s1", Reconnecting, None)), "user reconnect");
        assert!(t.report(&p("s1", Connected, None)), "back");
        assert!(t.report(&p("s1", Disconnected, None)), "user Disconnect");
        assert!(t.report(&p("s2", Connected, None)), "a new session");
    }

    #[test]
    fn a_key_with_no_pin_needs_trust_anything_else_is_disconnected() {
        let unknown = crate::ssh::host_key_unknown_error("[h]:2222", "aa");
        assert_eq!(state_for_error(&unknown), NeedsTrust);
        assert_eq!(reason_for_error(&unknown), "Server key not trusted");
        let received = crate::host_key_policy::ReceivedKey { key_type: "ssh-ed25519", sha256: "bb", md5: None };
        let changed = crate::host_key_policy::mismatch_error("h", &[], &received, "HOST_KEY_MISMATCH: changed".into());
        assert_eq!(state_for_error(&changed), Disconnected);
        assert_eq!(state_for_error("Connection refused"), Disconnected);
        let json = serde_json::to_value(p("s1", NeedsTrust, Some("Server key not trusted"))).unwrap();
        assert_eq!(json["state"], "needsTrust");
        assert_eq!(serde_json::from_value::<ConnectionState>(serde_json::json!("needsTrust")).unwrap(), NeedsTrust);
    }

    #[test]
    fn known_is_only_about_the_session_last_reported() {
        let mut t = Tracker::default();
        assert_eq!(t.known("s1"), None);
        t.report(&p("s1", Disconnected, Some(REASON_LOST)));
        assert_eq!(t.known("s1").map(|k| k.state), Some(Disconnected));
        t.report(&p("s2", Connected, None));
        assert_eq!(t.known("s1").map(|k| k.state), Some(Disconnected), "the other session's report changes nothing here");
        assert_eq!(t.known("s2").map(|k| k.state), Some(Connected));
    }

    #[test]
    fn payload_is_camel_case_with_lowercase_state_and_no_reason_when_none() {
        let json = serde_json::to_value(p("s1", Reconnecting, None)).unwrap();
        assert_eq!(json, serde_json::json!({"sessionId": "s1", "profileId": "profile-1", "state": "reconnecting"}));
        let json = serde_json::to_value(p("s1", Disconnected, Some("Server unreachable"))).unwrap();
        assert_eq!(json["state"], "disconnected");
        assert_eq!(json["reason"], "Server unreachable");
    }

    #[test]
    fn errors_map_to_short_reasons() {
        let cases = [
            ("HOST_KEY_MISMATCH: Host key changed before authentication. Expected aa, got bb (ssh-ed25519)", "Server key changed"),
            (r#"{"code":"HOST_KEY_UNKNOWN","error":"Unknown host key for 127.0.0.1:2"}"#, "Server key not trusted"),
            ("[Session(-18)] Authentication failed (username/password)", "Wrong password or key"),
            ("[Session(-18)] Username/PublicKey combination invalid", "Wrong password or key"),
            ("SSH authentication failed", "Wrong password or key"),
            ("Connection to 10.0.0.1:22 failed on all resolved addresses", "Server unreachable"),
            ("DNS resolution failed for nowhere.invalid: no such host", "Server unreachable"),
            ("[Session(-9)] Timed out waiting on socket", REASON_LOST),
            ("Connection reset by peer (os error 104)", REASON_LOST),
            // What ssh2 returns for an operation after the server was killed (seen live in round 23).
            ("[Session(-7)] Unable to send STAT/LSTAT/SETSTAT command", REASON_LOST),
            ("[Session(-43)] Failure while draining incoming flow", REASON_LOST),
            ("[SFTP(3)] Permission denied", "Connection failed"),
        ];
        for (error, reason) in cases {
            assert_eq!(reason_for_error(error), reason, "{error}");
        }
    }

    #[test]
    fn only_an_sftp_status_proves_the_session_alive() {
        assert!(probe_error_means_alive(&ssh2::Error::new(ssh2::ErrorCode::SFTP(2), "no such file")));
        for code in [-7, -9, -13, -43] {
            assert!(!probe_error_means_alive(&ssh2::Error::new(ssh2::ErrorCode::Session(code), "transport")), "{code}");
        }
    }
}
