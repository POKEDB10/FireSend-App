//! Host-key pinning by key type (round 17, F1a), one policy for both SSH engines (ssh2 and russh) and so for the
//! GUI, the CLI and MCP, which connect through them.
//!
//! - Every stored key has a key type (`ssh-ed25519`, `ecdsa-sha2-nistp256/384/521`, `ssh-rsa`); rows stored before
//!   key types were recorded are legacy rows (no type, SHA-256 or MD5 fingerprint).
//! - A host with a typed key: both engines offer that key type first, so a server with several host keys answers
//!   with the pinned one. If the pinned type is the default's first (Ed25519), the default order goes out unchanged.
//! - A pinned host answering with another key type or fingerprint is `HOST_KEY_MISMATCH`, never trust on first use.
//! - A legacy row: the answer must match the stored SHA-256 or MD5 fingerprint exactly; up to 6 handshakes, each
//!   but the first offering a single key type, find the type, which is then recorded with the SHA-256 fingerprint.
//! - A new host: default order (Ed25519 first); after the user trusts it, the key type is stored with it.
//! - DSA host keys are refused. `ssh-rsa` signatures (SHA-1) are offered only to hosts listed in the setting
//!   `host_key_ssh_rsa_hosts` (canonical host ids); RSA keys otherwise sign with rsa-sha2-512/256.
//! - Round 21 (F1b): every pin write is one transaction with its row in the append-only `host_key_history`, which
//!   no decision here reads. MCP has no writer.
//! - Round 21b (human decision 2026-12-11): pins are add-only. Writers: `trust` (the app's Trust step: adds a key of
//!   a type the host has no pin for, never replaces one), `add_new` (CLI `--accept-new` in a terminal, a host with
//!   no pin only), `remove` (Known Hosts in the app, one pin named by type and exact fingerprint), `record` (legacy
//!   row typed, last seen). CLI `--hostkey` only compares.
//! - Round 36 (human scope): `learn` (russh engine only, after a verified handshake) adds a key the server proved
//!   (`hostkeys-prove-00@openssh.com`) of a type the host has no pin for, next to the pin its key matched. No caller
//!   can ask for it; ssh2 (libssh2) has no such extension.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use crate::app_db::{self, HostKeyPin, HostKeyRow};
use crate::models::{HostKeyDetails, HostKeyMismatch, HostKeyNotice, HostKeyView, KnownHost, StoredHostKey};

/// History `source` of a pin written by the user's Trust step in the app.
pub const SOURCE_DIALOG: &str = "dialog";
/// History `source` of a pin added by the CLI's `--accept-new` (a host with no pin only).
pub const SOURCE_CLI_ACCEPT_NEW: &str = "cli-accept-new";
/// History `source` of a pin removed in the app's Known Hosts list.
pub const SOURCE_KNOWN_HOSTS: &str = "known-hosts";
/// History `source` of a pin whose fingerprint the user typed for the connect ("Expected host key fingerprint").
pub const SOURCE_TYPED: &str = "typed-fingerprint";
/// Code at the start of a refused Trust step.
pub const TRUST_REFUSED: &str = "HOST_KEY_TRUST_REFUSED";
/// Code at the start of a refused Known Hosts removal.
pub const REMOVE_REFUSED: &str = "HOST_KEY_REMOVE_REFUSED";

/// Default host-key algorithm order of both engines (russh's default without DSA and without `ssh-rsa`).
pub const DEFAULT_ALGORITHMS: [&str; 6] = [
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "rsa-sha2-512",
    "rsa-sha2-256",
];
/// RSA with SHA-1 signatures: only for hosts with the per-host override.
pub const SHA1_RSA: &str = "ssh-rsa";
/// Key types a legacy row is resolved through, one handshake each after the default-order one (6 at most).
pub const KEY_TYPES: [&str; 5] = ["ssh-ed25519", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521", "ssh-rsa"];
/// Settings key: JSON array of canonical host ids allowed to use `ssh-rsa` (SHA-1) signatures.
pub const SSH_RSA_HOSTS_SETTING: &str = "host_key_ssh_rsa_hosts";

/// The signature algorithms that prove a key of `key_type`.
pub fn algorithms_for_key_type(key_type: &str, allow_sha1: bool) -> Vec<&'static str> {
    match key_type {
        "ssh-rsa" if allow_sha1 => vec!["rsa-sha2-512", "rsa-sha2-256", SHA1_RSA],
        "ssh-rsa" => vec!["rsa-sha2-512", "rsa-sha2-256"],
        other => DEFAULT_ALGORITHMS.iter().copied().filter(|alg| *alg == other).collect(),
    }
}

/// What to offer: the pinned key type first (the newest typed row), then the rest of the default order; the
/// default order unchanged when nothing is typed or the pinned type already leads it.
pub fn offered_algorithms(pins: &[HostKeyPin], allow_sha1: bool) -> Vec<&'static str> {
    let mut default: Vec<&'static str> = DEFAULT_ALGORITHMS.to_vec();
    if allow_sha1 {
        default.push(SHA1_RSA);
    }
    let Some(pinned) = pins.iter().find_map(|pin| pin.key_type.as_deref()) else {
        return default;
    };
    let first = algorithms_for_key_type(pinned, allow_sha1);
    if first.is_empty() || first.first() == default.first() {
        return default;
    }
    let mut order = first.clone();
    order.extend(default.into_iter().filter(|alg| !first.contains(alg)));
    order
}

/// The next key type to offer alone while resolving a typeless key, or `None` when every type was tried.
pub fn next_key_type(tried: &[String]) -> Option<&'static str> {
    KEY_TYPES.iter().copied().find(|key_type| !tried.iter().any(|seen| seen == key_type))
}

/// The offer for one attempt: `None` = the normal offer, `Some(key_type)` = only that key type's algorithms.
pub fn attempt_algorithms(pins: &[HostKeyPin], allow_sha1: bool, single: Option<&str>) -> Vec<&'static str> {
    match single {
        None => offered_algorithms(pins, allow_sha1),
        Some(key_type) => algorithms_for_key_type(key_type, allow_sha1),
    }
}

/// The answer of a server, as both engines see it.
#[derive(Debug, Clone)]
pub struct ReceivedKey<'a> {
    pub key_type: &'a str,
    /// lower-case hex, no colons
    pub sha256: &'a str,
    /// lower-case hex, no colons; `None` where the engine cannot compute it (russh)
    pub md5: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The key matches a stored key (or the fingerprint supplied for this connect).
    Accept,
    /// Accepted through a legacy row, which is to be upgraded with this key type and SHA-256 fingerprint.
    AcceptLegacy { legacy_fingerprint: String },
    /// No stored key and none supplied: refuse before authentication (`HOST_KEY_UNKNOWN`).
    Unknown,
    /// `HOST_KEY_MISMATCH`. `try_other_types`: the stored key has no type (legacy row or supplied fingerprint), so
    /// a handshake offering another single key type may still find the exact key.
    Mismatch { expected: String, try_other_types: bool },
    /// Refused whatever is stored (DSA).
    Refused(String),
}

/// A fingerprint as stored and compared: lower-case hex without colons. Also takes OpenSSH's `SHA256:<base64>`
/// (padding optional) and `MD5:aa:bb:...`; an unreadable `SHA256:` value never equals a stored one.
pub fn normalize(fingerprint: &str) -> String {
    let fingerprint = fingerprint.trim();
    if let Some(b64) = fingerprint.strip_prefix("SHA256:") {
        return format!("SHA256:{}", b64.trim_end_matches('='))
            .parse::<russh::keys::ssh_key::Fingerprint>()
            .ok()
            .and_then(|parsed| parsed.sha256())
            .map(hex::encode)
            .unwrap_or_else(|| format!("invalid:{b64}"));
    }
    fingerprint.strip_prefix("MD5:").unwrap_or(fingerprint).replace(':', "").to_ascii_lowercase()
}

/// OpenSSH's form (`SHA256:<base64>`) of a SHA-256 fingerprint stored as hex; None for anything else (MD5 rows).
pub fn openssh_sha256(hex_fingerprint: &str) -> Option<String> {
    let bytes: [u8; 32] = hex::decode(normalize(hex_fingerprint)).ok()?.try_into().ok()?;
    Some(russh::keys::ssh_key::Fingerprint::Sha256(bytes).to_string())
}

/// Weak-type banner data: hosts that identify with `ssh-rsa` or an ECDSA key get an info notice, never an error.
pub fn weak_key_notice(key_type: &str) -> Option<HostKeyNotice> {
    let what = match key_type {
        "ssh-rsa" => "an RSA host key",
        "ecdsa-sha2-nistp256" | "ecdsa-sha2-nistp384" | "ecdsa-sha2-nistp521" => "an ECDSA host key",
        _ => return None,
    };
    Some(HostKeyNotice {
        code: "HOST_KEY_WEAK_TYPE".into(),
        key_type: key_type.into(),
        message: format!(
            "This server identifies itself with {what}. That still works; Ed25519 is the modern choice, and the server's admin can add an Ed25519 host key."
        ),
    })
}

/// A typeless fingerprint (legacy row or supplied for this connect) against the answer: SHA-256, or MD5 for a
/// 32-digit fingerprint.
fn typeless_match(fingerprint: &str, received: &ReceivedKey<'_>) -> bool {
    let fingerprint = normalize(fingerprint);
    if fingerprint.len() == 32 {
        received.md5.is_some_and(|md5| normalize(md5) == fingerprint)
    } else {
        normalize(received.sha256) == fingerprint
    }
}

/// The one host-key decision both engines make, before any credential is sent.
pub fn check(pins: &[HostKeyPin], supplied: Option<&str>, received: &ReceivedKey<'_>) -> Verdict {
    if received.key_type == "ssh-dss" {
        return Verdict::Refused("HOST_KEY_MISMATCH: DSA host keys are not accepted.".into());
    }
    let typed: Vec<&HostKeyPin> = pins.iter().filter(|pin| pin.key_type.is_some()).collect();
    if typed
        .iter()
        .any(|pin| pin.key_type.as_deref() == Some(received.key_type) && normalize(&pin.fingerprint) == normalize(received.sha256))
    {
        return Verdict::Accept;
    }
    let legacy: Vec<&HostKeyPin> = pins.iter().filter(|pin| pin.key_type.is_none()).collect();
    if let Some(pin) = legacy.iter().find(|pin| typeless_match(&pin.fingerprint, received)) {
        return Verdict::AcceptLegacy { legacy_fingerprint: pin.fingerprint.clone() };
    }
    if !pins.is_empty() {
        let expected = typed
            .iter()
            .find(|pin| pin.key_type.as_deref() == Some(received.key_type))
            .or_else(|| typed.first())
            .or_else(|| legacy.first())
            .map(|pin| pin.fingerprint.clone())
            .unwrap_or_default();
        return Verdict::Mismatch { expected, try_other_types: typed.is_empty() };
    }
    match supplied.map(str::trim).filter(|fp| !fp.is_empty()) {
        Some(fp) if typeless_match(fp, received) => Verdict::Accept,
        Some(fp) => Verdict::Mismatch { expected: fp.to_string(), try_other_types: true },
        None => Verdict::Unknown,
    }
}

/// Stored keys of a host id (typed first).
pub fn load_pins(db_path: &Path, host_id: &str) -> Result<Vec<HostKeyPin>, String> {
    app_db::list_host_keys(db_path, host_id)
}

/// Stored keys of a host id with their dates, in `load_pins` order. The engines' check reads these once: the same
/// rows give `check` its pins (`pins_of`) and a refusal its `HostKeyMismatch` payload.
pub fn load_pin_rows(db_path: &Path, host_id: &str) -> Result<Vec<HostKeyRow>, String> {
    app_db::list_host_key_rows(db_path, host_id)
}

pub fn pins_of(rows: &[HostKeyRow]) -> Vec<HostKeyPin> {
    rows.iter().map(|(key_type, fingerprint, _, _)| HostKeyPin { key_type: key_type.clone(), fingerprint: fingerprint.clone() }).collect()
}

/// Code of a refused host key of a pinned host.
pub const MISMATCH: &str = "HOST_KEY_MISMATCH";

/// The port of a canonical host id (`[host]:port`, else 22).
fn port_of(host_id: &str) -> u16 {
    host_id.rsplit_once("]:").and_then(|(_, port)| port.parse().ok()).unwrap_or(22)
}

/// The one constructor of the `HOST_KEY_MISMATCH` payload (D1), filled from the rows the failed check read and the
/// key the server presented. `text` is the plain text that path showed before (its Display).
pub fn mismatch(host_id: &str, rows: &[HostKeyRow], received: &ReceivedKey<'_>, text: String) -> HostKeyMismatch {
    let reason = trust_refusal(host_id, &pins_of(rows), Some(received.key_type), received.sha256);
    let sha256 = normalize(received.sha256);
    HostKeyMismatch {
        code: MISMATCH.into(),
        error: text,
        host: host_id.to_string(),
        port: port_of(host_id),
        key_type_presented: received.key_type.to_string(),
        presented_fingerprint: openssh_sha256(&sha256).unwrap_or_else(|| sha256.clone()),
        stored: rows
            .iter()
            .map(|(key_type, fingerprint, first, last)| StoredHostKey {
                key_type: key_type.clone(),
                fingerprint: openssh_sha256(fingerprint).unwrap_or_else(|| fingerprint.clone()),
                first_trusted: *first,
                last_seen: *last,
            })
            .collect(),
        trust_allowed: reason.is_none(),
        trust_refused_reason: reason,
        known_fingerprint: rows.first().map(|(_, fingerprint, _, _)| fingerprint.clone()).unwrap_or_default(),
        received_fingerprint: sha256,
    }
}

/// `mismatch` as the error string every path passes on (JSON, like HOST_KEY_UNKNOWN).
pub fn mismatch_error(host_id: &str, rows: &[HostKeyRow], received: &ReceivedKey<'_>, text: String) -> String {
    let payload = mismatch(host_id, rows, received, text);
    serde_json::to_string(&payload).unwrap_or(payload.error)
}

/// The payload of an error string that is a `HOST_KEY_MISMATCH` JSON object.
pub fn parse_mismatch(error: &str) -> Option<HostKeyMismatch> {
    let trimmed = error.trim();
    if !trimmed.starts_with('{') || !trimmed.contains(MISMATCH) {
        return None;
    }
    serde_json::from_str::<HostKeyMismatch>(trimmed).ok().filter(|payload| payload.code == MISMATCH)
}

/// The text a person sees for an error (transfer rows, CLI): a `HOST_KEY_MISMATCH` payload, also after a context
/// prefix an engine added, becomes its plain text; anything else is unchanged.
pub fn plain_error(error: String) -> String {
    match find_mismatch(&error) {
        Some((at, payload)) => format!("{}{}", &error[..at], payload.error),
        None => error,
    }
}

/// A `HOST_KEY_MISMATCH` payload at the end of an error string (also after a context prefix) and where it starts.
pub fn find_mismatch(error: &str) -> Option<(usize, HostKeyMismatch)> {
    let at = error.find(&format!("{{\"code\":\"{MISMATCH}\""))?;
    parse_mismatch(&error[at..]).map(|payload| (at, payload))
}

/// Whether the host has the per-host override for `ssh-rsa` (SHA-1) signatures.
pub fn allow_sha1(db_path: &Path, host_id: &str) -> bool {
    app_db::get_setting_json(db_path, SSH_RSA_HOSTS_SETTING)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str::<Vec<String>>(&json).ok())
        .is_some_and(|hosts| hosts.iter().any(|host| host == host_id))
}

/// Applies an accepted verdict: a legacy row gets its key type and SHA-256 fingerprint (one transaction with its
/// history row); a pinned key that answered gets its "last seen" time. Never adds or replaces a pin.
pub fn record(db_path: &Path, host_id: &str, verdict: &Verdict, received: &ReceivedKey<'_>) -> Result<(), String> {
    if matches!(verdict, Verdict::Accept | Verdict::AcceptLegacy { .. }) {
        // The server now presents an accepted key: a refused key it showed before is no longer what it presents.
        if let Ok(mut last) = LAST_REFUSED.lock() {
            if last.get(host_id).is_some_and(|(_, sha256, _)| *sha256 != normalize(received.sha256)) {
                last.remove(host_id);
            }
        }
    }
    match verdict {
        Verdict::AcceptLegacy { legacy_fingerprint } => {
            app_db::upgrade_legacy_host_key(db_path, host_id, legacy_fingerprint, received.key_type, &normalize(received.sha256))
        }
        // A supplied fingerprint (no pin) matches no row, so this writes nothing.
        Verdict::Accept => app_db::touch_host_key_seen(db_path, host_id, received.key_type, &normalize(received.sha256)),
        _ => Ok(()),
    }
}

/// Key types seen in `HOST_KEY_UNKNOWN` refusals, so the trust step can store the type with the fingerprint the
/// user confirmed: (host id, SHA-256) -> key type.
static UNKNOWN_KEY_TYPES: LazyLock<Mutex<HashMap<(String, String), String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// (key type, SHA-256 hex, when) of a refused key.
type Refusal = (String, String, i64);
/// The last refused key (unknown or mismatch) per host id, for the mismatch screen.
static LAST_REFUSED: LazyLock<Mutex<HashMap<String, Refusal>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn remember_unknown(host_id: &str, received: &ReceivedKey<'_>) {
    if let Ok(mut seen) = UNKNOWN_KEY_TYPES.lock() {
        if seen.len() > 1024 {
            seen.clear();
        }
        seen.insert((host_id.to_string(), normalize(received.sha256)), received.key_type.to_string());
    }
    if let Ok(mut last) = LAST_REFUSED.lock() {
        if last.len() > 1024 {
            last.clear();
        }
        let at = chrono::Utc::now().timestamp_millis();
        last.insert(host_id.to_string(), (received.key_type.to_string(), normalize(received.sha256), at));
    }
}

pub fn unknown_key_type(host_id: &str, fingerprint: &str) -> Option<String> {
    UNKNOWN_KEY_TYPES.lock().ok()?.get(&(host_id.to_string(), normalize(fingerprint))).cloned()
}

/// The pending-verification record of exactly this host id: (key type, SHA-256 hex) of the key it presented in its
/// last refused connect, unless it has since presented an accepted key.
fn pending(host_id: &str) -> Option<(String, String)> {
    LAST_REFUSED.lock().ok()?.get(host_id).map(|(key_type, sha256, _)| (key_type.clone(), sha256.clone()))
}

/// Drops the host's pending-verification record (its pins changed: trusted or removed).
fn forget_pending(host_id: &str) {
    if let Ok(mut last) = LAST_REFUSED.lock() {
        last.remove(host_id);
    }
}

/// What the Trust step does to the stored keys (`HostKeyDetails.trustReplaces`): false = it only adds (round 21b).
pub const TRUST_REPLACES: bool = false;

/// Why the Trust step may not store this key next to the host's pins (a sentence, without the code); None = it may.
/// Human rule (2026-12-11): Trust only adds a key of a type the host has no pin for; it never overwrites a pin and
/// never takes a changed key of a pinned type. A legacy row (no type) could be any type, so it blocks every add.
/// `key_type` None = not known (no refused connect of this app run showed this key).
pub fn trust_refusal(host_id: &str, pins: &[HostKeyPin], key_type: Option<&str>, fingerprint: &str) -> Option<String> {
    const REMOVE_FIRST: &str = "If you have verified the change with the server's admin, remove the old key in Known Hosts, then connect again. Nothing was changed.";
    if key_type == Some("ssh-dss") {
        return Some("DSA host keys are not accepted. Nothing was changed.".into());
    }
    if pins.is_empty() {
        return None;
    }
    let Some(key_type) = key_type else {
        return Some(format!(
            "FireSend has not seen this key in a refused connect since it started, so its type is not known and it cannot be added next to the trusted keys of {host_id}. Connect again, then trust it. Nothing was changed."
        ));
    };
    if let Some(pin) = pins.iter().find(|pin| pin.key_type.as_deref() == Some(key_type)) {
        if normalize(&pin.fingerprint) == normalize(fingerprint) {
            return None; // already trusted: nothing to add
        }
        return Some(format!(
            "{host_id} already trusts another {key_type} key ({}). A changed key of the same type is never trusted from the connect screen. {REMOVE_FIRST}",
            openssh_sha256(&pin.fingerprint).unwrap_or_else(|| pin.fingerprint.clone())
        ));
    }
    if pins.iter().any(|pin| pin.key_type.is_none()) {
        return Some(format!(
            "{host_id} has a trusted key stored without its key type, so this key could be its replacement. {REMOVE_FIRST}"
        ));
    }
    None
}

/// The Trust step (app only): the fingerprint the user confirmed is added with the key type the server presented.
/// D1: it must be exactly the key this host id presents now (its pending-verification record: the key of its last
/// refused connect, dropped once it presents an accepted key), so a stale dialog or another host's refusal can never
/// pin a key. Add-only: refused (`HOST_KEY_TRUST_REFUSED: ...`, nothing written) whenever `trust_refusal` says so.
pub fn trust(db_path: &Path, host_id: &str, fingerprint: &str) -> Result<(), String> {
    let fingerprint = normalize(fingerprint);
    let key_type = match pending(host_id) {
        None => {
            return Err(format!(
                "{TRUST_REFUSED}: FireSend has not seen {host_id} present a key it refused since it started. Connect again, then trust the key it shows. Nothing was changed."
            ))
        }
        Some((_, presented)) if presented != fingerprint => {
            return Err(format!(
                "{TRUST_REFUSED}: {host_id} now presents {}, not the key you confirmed. Connect again and check the key it shows. Nothing was changed.",
                openssh_sha256(&presented).unwrap_or(presented)
            ))
        }
        Some((key_type, _)) => Some(key_type),
    };
    let pins = load_pins(db_path, host_id)?;
    if let Some(reason) = trust_refusal(host_id, &pins, key_type.as_deref(), &fingerprint) {
        return Err(format!("{TRUST_REFUSED}: {reason}"));
    }
    if pins.iter().any(|pin| pin.key_type == key_type && normalize(&pin.fingerprint) == fingerprint) {
        return Ok(()); // already trusted
    }
    if app_db::add_host_key(db_path, host_id, key_type.as_deref().unwrap_or(""), &fingerprint, SOURCE_DIALOG, false)? {
        forget_pending(host_id);
        Ok(())
    } else {
        Err(format!("{TRUST_REFUSED}: the trusted keys of {host_id} changed meanwhile; connect again. Nothing was changed."))
    }
}

/// Add-only trust for a host with no stored key (CLI `--accept-new` in a terminal): the key the server just proved
/// in its handshake becomes the pin. A host that has any pin is refused and nothing is written.
pub fn add_new(db_path: &Path, host_id: &str, received: &ReceivedKey<'_>, source: &str) -> Result<(), String> {
    if received.key_type == "ssh-dss" {
        return Err("HOST_KEY_MISMATCH: DSA host keys are not accepted.".into());
    }
    if app_db::add_host_key(db_path, host_id, received.key_type, &normalize(received.sha256), source, true)? {
        Ok(())
    } else {
        Err(format!("{host_id} already has a trusted host key; nothing was added (the CLI never changes a pin)."))
    }
}

/// History `source` of a key the server proved on a connection whose key matched a pin (round 36, russh).
pub const SOURCE_HOSTKEYS_PROVE: &str = "hostkeys-prove";

/// Round 36: which announced keys (key type, SHA-256 hex) the engine asks the server to prove: one per key type this
/// host id has no pin for, of a type FireSend pins (never DSA), and none while the host has an untyped (legacy) row
/// or for a changed key of a pinned type (`trust_refusal`). Indexes into `announced`.
pub fn learnable(host_id: &str, pins: &[HostKeyPin], announced: &[(String, String)]) -> Vec<usize> {
    let mut picked: Vec<usize> = Vec::new();
    for (index, (key_type, sha256)) in announced.iter().enumerate() {
        let new_type = KEY_TYPES.contains(&key_type.as_str())
            && !pins.iter().any(|pin| pin.key_type.as_deref() == Some(key_type.as_str()))
            && !picked.iter().any(|&seen| announced[seen].0 == *key_type);
        if new_type && trust_refusal(host_id, pins, Some(key_type), sha256).is_none() {
            picked.push(index);
        }
    }
    picked
}

/// Round 36: stores a key the server just proved, add-only (`app_db::learn_host_key`): only next to the pin `anchor`
/// (key type, SHA-256) the connection's key matched, while it is still stored, and only for a key type the host has
/// no pin for. Never replaces or removes a pin. Called only by the russh engine after a proof (`learn_host_keys`).
pub(crate) fn learn(db_path: &Path, host_id: &str, anchor: (&str, &str), key_type: &str, sha256: &str) -> Result<bool, String> {
    if !KEY_TYPES.contains(&key_type) {
        return Ok(false);
    }
    app_db::learn_host_key(db_path, host_id, key_type, &normalize(sha256), anchor.0, &normalize(anchor.1), SOURCE_HOSTKEYS_PROVE)
}

/// Known Hosts removal (app only): removes the pin of `host_id` with this key type (None = the legacy row) when its
/// fingerprint is exactly `fingerprint` (any form `normalize` reads), in one transaction with its `removed` history
/// row; the next connect to a host left with no pin is HOST_KEY_UNKNOWN again. Refused, nothing written
/// (`HOST_KEY_REMOVE_REFUSED: ...`), when there is no such pin or its fingerprint is another (a stale confirm).
pub fn remove(db_path: &Path, host_id: &str, key_type: Option<&str>, fingerprint: &str) -> Result<(), String> {
    let what = key_type.unwrap_or("untyped");
    let pins = load_pins(db_path, host_id)?;
    let Some(pin) = pins.iter().find(|pin| pin.key_type.as_deref() == key_type) else {
        return Err(format!("{REMOVE_REFUSED}: {host_id} has no trusted {what} key. Nothing was removed."));
    };
    let wanted = normalize(fingerprint);
    if wanted.is_empty() || normalize(&pin.fingerprint) != wanted {
        return Err(format!(
            "{REMOVE_REFUSED}: the trusted {what} key of {host_id} is {}, not the key you confirmed. Nothing was removed; reload Known Hosts.",
            openssh_sha256(&pin.fingerprint).unwrap_or_else(|| pin.fingerprint.clone())
        ));
    }
    if app_db::remove_host_key(db_path, host_id, key_type.unwrap_or(""), &pin.fingerprint, SOURCE_KNOWN_HOSTS)? {
        forget_pending(host_id);
        Ok(())
    } else {
        Err(format!("{REMOVE_REFUSED}: the trusted keys of {host_id} changed meanwhile. Nothing was removed; reload Known Hosts."))
    }
}

/// Every pinned host with its keys and dates (Known Hosts list), hosts in id order.
pub fn known_hosts(db_path: &Path) -> Result<Vec<KnownHost>, String> {
    let learned = app_db::learned_host_keys(db_path, None, SOURCE_HOSTKEYS_PROVE)?;
    let mut hosts: Vec<KnownHost> = Vec::new();
    for (host, (key_type, fingerprint, first, last)) in app_db::list_all_host_key_rows(db_path)? {
        let mut key = view(key_type, fingerprint, first, last);
        key.learned = was_learned(&learned, &host, &key);
        match hosts.last_mut() {
            Some(known) if known.host == host => known.keys.push(key),
            _ => hosts.push(KnownHost { host, keys: vec![key] }),
        }
    }
    Ok(hosts)
}

/// Whether a fingerprint the user typed or pasted names this SHA-256 fingerprint (any form `normalize` reads).
pub fn fingerprint_matches(pasted: &str, sha256: &str) -> bool {
    let pasted = normalize(pasted);
    !pasted.is_empty() && pasted == normalize(sha256)
}

fn view(key_type: Option<String>, fingerprint: String, first_trusted_at: Option<i64>, last_seen_at: Option<i64>) -> HostKeyView {
    HostKeyView { fingerprint_sha256: openssh_sha256(&fingerprint), key_type, fingerprint, first_trusted_at, last_seen_at, learned: false }
}

/// Whether the stored `key` of `host` is the one its last `learned` history row names (`app_db::learned_host_keys`).
fn was_learned(learned: &[(String, String, String)], host: &str, key: &HostKeyView) -> bool {
    let key_type = key.key_type.as_deref().unwrap_or("");
    learned.iter().any(|(h, t, fp)| h == host && t == key_type && normalize(fp) == normalize(&key.fingerprint))
}

/// The mismatch screen's data for a host id: stored keys with dates, the last refused key of this run (with its
/// weak-type notice), what Trust does, and whether `pasted` names the refused key. Reads only; changes nothing.
pub fn details(db_path: &Path, host_id: &str, pasted: Option<&str>) -> Result<HostKeyDetails, String> {
    let learned = app_db::learned_host_keys(db_path, Some(host_id), SOURCE_HOSTKEYS_PROVE)?;
    let known_keys = app_db::list_host_key_rows(db_path, host_id)?
        .into_iter()
        .map(|(key_type, fingerprint, first, last)| {
            let mut key = view(key_type, fingerprint, first, last);
            key.learned = was_learned(&learned, host_id, &key);
            key
        })
        .collect();
    let refused = LAST_REFUSED.lock().ok().and_then(|last| last.get(host_id).cloned());
    let pasted = pasted.map(str::trim).filter(|p| !p.is_empty());
    let reason = match &refused {
        None => Some("FireSend has not seen a refused key for this host since it started. Connect again to see the key the server shows.".to_string()),
        Some((key_type, sha256, _)) => trust_refusal(host_id, &load_pins(db_path, host_id)?, Some(key_type), sha256),
    };
    Ok(HostKeyDetails {
        can_trust: reason.is_none(),
        reason,
        host: host_id.to_string(),
        known_keys,
        received_notice: refused.as_ref().and_then(|(key_type, _, _)| weak_key_notice(key_type)),
        pasted_matches: refused.as_ref().zip(pasted).map(|((_, sha256, _), pasted)| fingerprint_matches(pasted, sha256)),
        received: refused.map(|(key_type, sha256, at)| view(Some(key_type), sha256, None, Some(at))),
        trust_replaces: TRUST_REPLACES,
    })
}

/// OpenSSH's legacy MD5 fingerprint of a public key blob, lower-case hex (OpenSSL, already linked for ssh2).
pub fn md5_hex(blob: &[u8]) -> Option<String> {
    let mut out = [0u8; 16];
    let mut len: u32 = 0;
    // SAFETY: a fresh context, freed on every path; `out` holds the 16 bytes MD5 writes.
    let ok = unsafe {
        let ctx = openssl_sys::EVP_MD_CTX_new();
        if ctx.is_null() {
            return None;
        }
        let ok = openssl_sys::EVP_DigestInit_ex(ctx, openssl_sys::EVP_md5(), std::ptr::null_mut()) == 1
            && openssl_sys::EVP_DigestUpdate(ctx, blob.as_ptr().cast(), blob.len()) == 1
            && openssl_sys::EVP_DigestFinal_ex(ctx, out.as_mut_ptr(), &mut len) == 1;
        openssl_sys::EVP_MD_CTX_free(ctx);
        ok
    };
    (ok && len == 16).then(|| hex::encode(out))
}

pub fn ssh2_key_type(kind: ssh2::HostKeyType) -> &'static str {
    match kind {
        ssh2::HostKeyType::Rsa => "ssh-rsa",
        ssh2::HostKeyType::Dss => "ssh-dss",
        ssh2::HostKeyType::Ecdsa256 => "ecdsa-sha2-nistp256",
        ssh2::HostKeyType::Ecdsa384 => "ecdsa-sha2-nistp384",
        ssh2::HostKeyType::Ecdsa521 => "ecdsa-sha2-nistp521",
        ssh2::HostKeyType::Ed25519 => "ssh-ed25519",
        ssh2::HostKeyType::Unknown => "unknown",
    }
}

pub fn russh_key_type(key: &russh::keys::PublicKey) -> String {
    use russh::keys::Algorithm;
    match key.algorithm() {
        Algorithm::Rsa { .. } => "ssh-rsa".to_string(),
        Algorithm::Dsa => "ssh-dss".to_string(),
        other => other.as_str().to_string(),
    }
}

/// The russh form of an offer (names russh does not know are left out).
pub fn russh_algorithms(names: &[&str]) -> Vec<russh::keys::Algorithm> {
    names.iter().filter_map(|name| russh::keys::Algorithm::new(name).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(key_type: Option<&str>, fingerprint: &str) -> HostKeyPin {
        HostKeyPin { key_type: key_type.map(str::to_string), fingerprint: fingerprint.into() }
    }

    fn key<'a>(key_type: &'a str, sha256: &'a str, md5: Option<&'a str>) -> ReceivedKey<'a> {
        ReceivedKey { key_type, sha256, md5 }
    }

    #[test]
    fn offer_puts_the_pinned_type_first_and_keeps_the_default_when_it_already_leads() {
        assert_eq!(offered_algorithms(&[], false), DEFAULT_ALGORITHMS.to_vec());
        assert_eq!(offered_algorithms(&[pin(None, "aa")], false), DEFAULT_ALGORITHMS.to_vec(), "legacy: default");
        assert_eq!(offered_algorithms(&[pin(Some("ssh-ed25519"), "aa")], false), DEFAULT_ALGORITHMS.to_vec(), "verbatim");
        assert_eq!(
            offered_algorithms(&[pin(Some("ecdsa-sha2-nistp256"), "aa")], false),
            vec!["ecdsa-sha2-nistp256", "ssh-ed25519", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521", "rsa-sha2-512", "rsa-sha2-256"]
        );
        assert_eq!(
            offered_algorithms(&[pin(Some("ssh-rsa"), "aa")], false),
            vec!["rsa-sha2-512", "rsa-sha2-256", "ssh-ed25519", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521"]
        );
        assert!(!offered_algorithms(&[pin(Some("ssh-rsa"), "aa")], false).contains(&SHA1_RSA), "no SHA-1 by default");
        assert!(offered_algorithms(&[], true).ends_with(&[SHA1_RSA]), "SHA-1 only with the per-host override");
        assert!(DEFAULT_ALGORITHMS.iter().all(|alg| !alg.contains("dss")), "no DSA");
        assert_eq!(attempt_algorithms(&[], false, Some("ecdsa-sha2-nistp384")), vec!["ecdsa-sha2-nistp384"]);
        assert_eq!(attempt_algorithms(&[], false, Some("ssh-rsa")), vec!["rsa-sha2-512", "rsa-sha2-256"]);
    }

    #[test]
    fn check_table() {
        let ed = key("ssh-ed25519", "ED", None);
        let ec = key("ecdsa-sha2-nistp256", "EC", Some("ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec"));
        let ec_md5_unknown = key("ecdsa-sha2-nistp256", "EC", None);
        let mismatch = |expected: &str, retry: bool| Verdict::Mismatch { expected: expected.into(), try_other_types: retry };
        let dsa = key("ssh-dss", "dd", None);
        type Case<'a> = (&'a str, Vec<HostKeyPin>, Option<&'a str>, &'a ReceivedKey<'a>, Verdict);
        let cases: Vec<Case> = vec![
            ("new host", vec![], None, &ed, Verdict::Unknown),
            ("supplied fingerprint matches", vec![], Some("e:d"), &ed, Verdict::Accept),
            ("supplied fingerprint differs", vec![], Some("xx"), &ed, mismatch("xx", true)),
            ("typed pin, same type and key", vec![pin(Some("ssh-ed25519"), "ed")], None, &ed, Verdict::Accept),
            ("typed pin, other type (MITM or dropped type)", vec![pin(Some("ecdsa-sha2-nistp256"), "ec")], None, &ed, mismatch("ec", false)),
            ("typed pin, same type other key", vec![pin(Some("ssh-ed25519"), "old")], None, &ed, mismatch("old", false)),
            ("typed pin wins over a supplied fingerprint", vec![pin(Some("ssh-ed25519"), "old")], Some("ed"), &ed, mismatch("old", false)),
            ("two typed pins, the second type answers", vec![pin(Some("ecdsa-sha2-nistp256"), "ec"), pin(Some("ssh-ed25519"), "ed")], None, &ed, Verdict::Accept),
            ("legacy SHA-256 row matches", vec![pin(None, "ec")], None, &ec, Verdict::AcceptLegacy { legacy_fingerprint: "ec".into() }),
            ("legacy MD5 row matches", vec![pin(None, "EC5EC5EC5EC5EC5EC5EC5EC5EC5EC5EC")], None, &ec, Verdict::AcceptLegacy { legacy_fingerprint: "EC5EC5EC5EC5EC5EC5EC5EC5EC5EC5EC".into() }),
            ("legacy MD5 row, engine without MD5", vec![pin(None, "ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec")], None, &ec_md5_unknown, mismatch("ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec", true)),
            ("legacy row, other key type answered first", vec![pin(None, "ec")], None, &ed, mismatch("ec", true)),
            ("legacy row with a typed pin present: no type hunting", vec![pin(Some("ssh-ed25519"), "x"), pin(None, "y")], None, &ec, mismatch("x", false)),
            ("DSA refused even when pinned", vec![pin(None, "dd")], None, &dsa, Verdict::Refused("HOST_KEY_MISMATCH: DSA host keys are not accepted.".into())),
        ];
        for (name, pins, supplied, received, expected) in cases {
            assert_eq!(check(&pins, supplied, received), expected, "{name}");
        }
    }

    #[test]
    fn trust_stores_the_type_seen_in_the_refusal_and_a_legacy_row_is_upgraded() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("trust.sqlite");
        app_db::init(&db).unwrap();
        let host = app_db::canonical_host_key_id("Example.COM.", 2222);
        assert_eq!(host, "[example.com]:2222");
        remember_unknown(&host, &key("ecdsa-sha2-nistp256", "AB:CD", None));
        trust(&db, &host, "ab:cd").unwrap();
        assert_eq!(load_pins(&db, &host).unwrap(), vec![pin(Some("ecdsa-sha2-nistp256"), "abcd")]);

        let other = app_db::canonical_host_key_id("other.example", 22);
        // D1: no refused connect of this host showed the key, so Trust takes nothing.
        let err = trust(&db, &other, "1234").expect_err("no pending key");
        assert!(err.starts_with("HOST_KEY_TRUST_REFUSED: ") && err.contains("has not seen"), "{err}");
        assert!(load_pins(&db, &other).unwrap().is_empty());
        app_db::save_host_key(&db, &other, "1234").unwrap();
        assert_eq!(load_pins(&db, &other).unwrap(), vec![pin(None, "1234")], "legacy row");
        record(&db, &other, &Verdict::AcceptLegacy { legacy_fingerprint: "1234".into() }, &key("ssh-ed25519", "5678", None)).unwrap();
        assert_eq!(load_pins(&db, &other).unwrap(), vec![pin(Some("ssh-ed25519"), "5678")], "type recorded, SHA-256 stored");
        record(&db, &other, &Verdict::Accept, &key("ssh-ed25519", "9999", None)).unwrap();
        assert_eq!(load_pins(&db, &other).unwrap(), vec![pin(Some("ssh-ed25519"), "5678")], "a plain accept writes nothing");
    }

    #[test]
    fn md5_matches_the_openssh_legacy_fingerprint() {
        assert_eq!(md5_hex(b"").as_deref(), Some("d41d8cd98f00b204e9800998ecf8427e"));
        assert_eq!(md5_hex(b"abc").as_deref(), Some("900150983cd24fb0d6963f7d28e17f72"));
    }

    fn history(db: &Path, host: &str) -> Vec<(String, String, String, String)> {
        let conn = rusqlite::Connection::open(db).unwrap();
        let mut stmt = conn
            .prepare("SELECT key_type, fingerprint, event, source FROM host_key_history WHERE host = ?1 ORDER BY id")
            .unwrap();
        stmt.query_map([host], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect()
    }

    fn row(key_type: &str, fingerprint: &str, event: &str, source: &str) -> (String, String, String, String) {
        (key_type.into(), fingerprint.into(), event.into(), source.into())
    }

    const ED_HEX: &str = "a6b1d1a1b2c84bb7ef4bc4ed4ab64ffc6b1b55c4a4b9a2a4a0e3d3fa2f6fb2c1";

    #[test]
    fn fingerprint_forms_table() {
        let openssh = openssh_sha256(ED_HEX).unwrap();
        assert!(openssh.starts_with("SHA256:") && !openssh.ends_with('='), "{openssh}");
        let cases: Vec<(&str, String, bool)> = vec![
            ("OpenSSH form", openssh.clone(), true),
            ("OpenSSH form with padding", format!("{openssh}="), true),
            ("OpenSSH form, spaces around", format!("  {openssh} "), true),
            ("hex", ED_HEX.to_string(), true),
            ("hex upper case with colons", ED_HEX.to_uppercase().as_bytes().chunks(2).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(":"), true),
            ("other key", openssh_sha256(&"11".repeat(32)).unwrap(), false),
            ("garbage after SHA256:", "SHA256:!!not-base64!!".to_string(), false),
            ("empty", String::new(), false),
            ("lower-case prefix is not OpenSSH's", openssh.replace("SHA256:", "sha256:"), false),
        ];
        for (name, pasted, expected) in cases {
            assert_eq!(fingerprint_matches(&pasted, ED_HEX), expected, "{name}: {pasted}");
        }
        assert_eq!(normalize("MD5:EC:5E:C5"), "ec5ec5", "MD5 form");
        assert_eq!(openssh_sha256("ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec"), None, "an MD5 row has no SHA-256 form");
        // A supplied fingerprint in OpenSSH form is checked like hex (CLI --hostkey, the dialog's field).
        assert_eq!(check(&[], Some(&openssh), &key("ssh-ed25519", ED_HEX, None)), Verdict::Accept);
    }

    #[test]
    fn weak_type_notice_table() {
        for (key_type, weak) in [
            ("ssh-ed25519", false),
            ("ssh-rsa", true),
            ("ecdsa-sha2-nistp256", true),
            ("ecdsa-sha2-nistp384", true),
            ("ecdsa-sha2-nistp521", true),
            ("unknown", false),
        ] {
            let notice = weak_key_notice(key_type);
            assert_eq!(notice.is_some(), weak, "{key_type}");
            if let Some(notice) = notice {
                assert_eq!((notice.code.as_str(), notice.key_type.as_str()), ("HOST_KEY_WEAK_TYPE", key_type));
            }
        }
    }

    #[test]
    fn every_pin_write_has_its_history_row_and_history_never_feeds_a_decision() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("history.sqlite");
        app_db::init(&db).unwrap();
        let host = app_db::canonical_host_key_id("history.example", 22);
        remember_unknown(&host, &key("ssh-ed25519", "aa", None));
        trust(&db, &host, "aa").unwrap();
        // Round 21b: a key of another type is added next to the pin, never in its place.
        remember_unknown(&host, &key("ecdsa-sha2-nistp256", "bb", None));
        trust(&db, &host, "bb").unwrap();
        assert_eq!(load_pins(&db, &host).unwrap().len(), 2);
        assert_eq!(
            history(&db, &host),
            vec![row("ssh-ed25519", "aa", "trusted", SOURCE_DIALOG), row("ecdsa-sha2-nistp256", "bb", "trusted", SOURCE_DIALOG)]
        );

        // Known Hosts removal: one `removed` row, and the removed key is no longer trusted although the history
        // still names it as trusted.
        remove(&db, &host, Some("ssh-ed25519"), "aa").unwrap();
        let pins = load_pins(&db, &host).unwrap();
        assert_eq!(pins, vec![pin(Some("ecdsa-sha2-nistp256"), "bb")]);
        assert_eq!(check(&pins, None, &key("ssh-ed25519", "aa", None)), Verdict::Mismatch { expected: "bb".into(), try_other_types: false });
        remove(&db, &host, Some("ecdsa-sha2-nistp256"), "BB").unwrap();
        let pins = load_pins(&db, &host).unwrap();
        assert!(pins.is_empty());
        for (key_type, fp) in [("ssh-ed25519", "aa"), ("ecdsa-sha2-nistp256", "bb")] {
            assert_eq!(check(&pins, None, &key(key_type, fp, None)), Verdict::Unknown, "removed {key_type}: TOFU again");
        }
        assert_eq!(
            history(&db, &host),
            vec![
                row("ssh-ed25519", "aa", "trusted", SOURCE_DIALOG),
                row("ecdsa-sha2-nistp256", "bb", "trusted", SOURCE_DIALOG),
                row("ssh-ed25519", "aa", "removed", SOURCE_KNOWN_HOSTS),
                row("ecdsa-sha2-nistp256", "bb", "removed", SOURCE_KNOWN_HOSTS),
            ]
        );

        // Append-only: no UPDATE, no DELETE.
        let conn = rusqlite::Connection::open(&db).unwrap();
        for statement in ["UPDATE host_key_history SET fingerprint = 'x'", "DELETE FROM host_key_history"] {
            let err = conn.execute(statement, []).expect_err(statement).to_string();
            assert!(err.contains("append-only"), "{statement}: {err}");
        }
        assert_eq!(history(&db, &host).len(), 4);

        // A legacy row typed on connect: one `typed` row.
        let legacy = app_db::canonical_host_key_id("legacy.example", 22);
        app_db::save_host_key(&db, &legacy, "cc").unwrap();
        record(&db, &legacy, &Verdict::AcceptLegacy { legacy_fingerprint: "cc".into() }, &key("ssh-ed25519", "dd", None)).unwrap();
        assert_eq!(history(&db, &legacy), vec![row("ssh-ed25519", "dd", "typed", "connect")]);

        // Factory reset removes every pin, each with its `removed` row.
        app_db::factory_reset(&db).unwrap();
        assert!(load_pins(&db, &legacy).unwrap().is_empty());
        assert_eq!(history(&db, &legacy).last(), Some(&row("ssh-ed25519", "dd", "removed", "factory-reset")));
    }

    /// Human rules 1-2 (2026-12-11): Trust only adds a key of a type the host has no pin for.
    #[test]
    fn trust_only_adds_a_key_of_a_new_type() {
        let ed = pin(Some("ssh-ed25519"), "aa");
        let legacy = pin(None, "cc");
        type Case<'a> = (&'a str, Vec<HostKeyPin>, Option<&'a str>, &'a str, Option<&'a str>);
        let cases: Vec<Case> = vec![
            ("new host", vec![], Some("ssh-ed25519"), "aa", None),
            ("new host, type not known: legacy row as before", vec![], None, "aa", None),
            ("new type next to a pin", vec![ed.clone()], Some("ecdsa-sha2-nistp256"), "bb", None),
            ("the pinned key itself: nothing to add", vec![ed.clone()], Some("ssh-ed25519"), "AA", None),
            ("same type, other key", vec![ed.clone()], Some("ssh-ed25519"), "dd", Some("already trusts another ssh-ed25519 key")),
            ("type not known next to a pin", vec![ed.clone()], None, "bb", Some("its type is not known")),
            ("a legacy row could be any type", vec![legacy.clone()], Some("ecdsa-sha2-nistp256"), "bb", Some("without its key type")),
            ("DSA", vec![], Some("ssh-dss"), "ee", Some("DSA host keys are not accepted")),
        ];
        for (name, pins, key_type, fingerprint, refused) in cases {
            let got = trust_refusal("h", &pins, key_type, fingerprint);
            match refused {
                None => assert_eq!(got, None, "{name}"),
                Some(text) => assert!(got.as_deref().is_some_and(|r| r.contains(text) && r.contains("Nothing was changed")), "{name}: {got:?}"),
            }
        }

        // The DB write refuses the same cases on its own (a pin added meanwhile): one per type, legacy blocks all.
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("add.sqlite");
        app_db::init(&db).unwrap();
        assert!(app_db::add_host_key(&db, "h", "ssh-ed25519", "aa", SOURCE_DIALOG, false).unwrap());
        assert!(!app_db::add_host_key(&db, "h", "ssh-ed25519", "dd", SOURCE_DIALOG, false).unwrap(), "same type");
        assert!(!app_db::add_host_key(&db, "h", "", "dd", SOURCE_DIALOG, false).unwrap(), "untyped next to a pin");
        assert!(!app_db::add_host_key(&db, "h", "ecdsa-sha2-nistp256", "bb", SOURCE_CLI_ACCEPT_NEW, true).unwrap(), "CLI: pinned host");
        assert!(app_db::add_host_key(&db, "h", "ecdsa-sha2-nistp256", "bb", SOURCE_DIALOG, false).unwrap(), "new type");
        app_db::save_host_key(&db, "l", "cc").unwrap();
        assert!(!app_db::add_host_key(&db, "l", "ssh-ed25519", "aa", SOURCE_DIALOG, false).unwrap(), "legacy row");
        assert_eq!(load_pins(&db, "h").unwrap(), vec![pin(Some("ecdsa-sha2-nistp256"), "bb"), pin(Some("ssh-ed25519"), "aa")]);

        // The Trust step itself: a same-type change is refused with its code and nothing is written.
        let host = app_db::canonical_host_key_id("rotated.example", 22);
        remember_unknown(&host, &key("ssh-ed25519", "11", None));
        trust(&db, &host, "11").unwrap();
        remember_unknown(&host, &key("ssh-ed25519", "22", None));
        let err = trust(&db, &host, "22").expect_err("same-type change");
        assert!(err.starts_with("HOST_KEY_TRUST_REFUSED: ") && err.contains("Known Hosts"), "{err}");
        assert_eq!(load_pins(&db, &host).unwrap(), vec![pin(Some("ssh-ed25519"), "11")]);
        assert_eq!(history(&db, &host).len(), 1);
        assert!(!details(&db, &host, None).unwrap().can_trust);
        // D1: the host now presents "22", so a dialog showing "11" is stale and changes nothing.
        let err = trust(&db, &host, "11").expect_err("stale");
        assert!(err.contains("not the key you confirmed"), "{err}");
        assert_eq!(history(&db, &host).len(), 1, "a refused Trust writes nothing");
    }

    /// Human rule 3: Known Hosts removes one pin named by host, key type and the exact fingerprint; anything else is
    /// refused and nothing is written.
    #[test]
    fn known_hosts_lists_pins_and_removes_only_the_confirmed_one() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("known.sqlite");
        app_db::init(&db).unwrap();
        let host = app_db::canonical_host_key_id("known.example", 2222);
        app_db::add_host_key(&db, &host, "ssh-ed25519", ED_HEX, SOURCE_DIALOG, false).unwrap();
        app_db::add_host_key(&db, &host, "ecdsa-sha2-nistp256", "bb", SOURCE_DIALOG, false).unwrap();
        let legacy = app_db::canonical_host_key_id("legacy.example", 22);
        app_db::save_host_key(&db, &legacy, "cc").unwrap();
        let listed = known_hosts(&db).unwrap();
        assert_eq!(listed.iter().map(|h| (h.host.as_str(), h.keys.len())).collect::<Vec<_>>(), vec![("[known.example]:2222", 2), ("legacy.example", 1)]);
        let ed = listed[0].keys.iter().find(|k| k.key_type.as_deref() == Some("ssh-ed25519")).unwrap();
        assert_eq!(ed.fingerprint_sha256, openssh_sha256(ED_HEX));
        assert!(ed.first_trusted_at.is_some());

        for (key_type, fp, text) in [
            (Some("ssh-ed25519"), "bb", "not the key you confirmed"),
            (Some("ssh-ed25519"), "", "not the key you confirmed"),
            (Some("ecdsa-sha2-nistp384"), "bb", "has no trusted ecdsa-sha2-nistp384 key"),
            (None, ED_HEX, "has no trusted untyped key"),
        ] {
            let err = remove(&db, &host, key_type, fp).expect_err(text);
            assert!(err.starts_with("HOST_KEY_REMOVE_REFUSED: ") && err.contains(text), "{err}");
        }
        assert_eq!(load_pins(&db, &host).unwrap().len(), 2, "a refused removal removes nothing");
        assert_eq!(history(&db, &host).len(), 2);

        remove(&db, &host, Some("ssh-ed25519"), &openssh_sha256(ED_HEX).unwrap()).unwrap();
        remove(&db, &legacy, None, "CC").unwrap();
        assert_eq!(load_pins(&db, &host).unwrap(), vec![pin(Some("ecdsa-sha2-nistp256"), "bb")]);
        assert_eq!(history(&db, &host).last(), Some(&row("ssh-ed25519", ED_HEX, "removed", SOURCE_KNOWN_HOSTS)));
        assert_eq!(history(&db, &legacy), vec![row("", "cc", "removed", SOURCE_KNOWN_HOSTS)]);
        assert_eq!(known_hosts(&db).unwrap().len(), 1);
    }

    #[test]
    fn add_new_is_add_only() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("add.sqlite");
        app_db::init(&db).unwrap();
        let host = app_db::canonical_host_key_id("new.example", 2200);
        add_new(&db, &host, &key("ssh-ed25519", "AA:BB", None), SOURCE_CLI_ACCEPT_NEW).unwrap();
        assert_eq!(load_pins(&db, &host).unwrap(), vec![pin(Some("ssh-ed25519"), "aabb")]);
        // A pinned host: another key, another type or the same key is never added, never replaces the pin.
        for (key_type, fp) in [("ssh-ed25519", "ff"), ("ecdsa-sha2-nistp256", "ee"), ("ssh-ed25519", "aabb")] {
            let err = add_new(&db, &host, &key(key_type, fp, None), SOURCE_CLI_ACCEPT_NEW).expect_err(fp);
            assert!(err.contains("already has a trusted host key"), "{err}");
        }
        assert_eq!(load_pins(&db, &host).unwrap(), vec![pin(Some("ssh-ed25519"), "aabb")]);
        let legacy = app_db::canonical_host_key_id("legacy-add.example", 22);
        app_db::save_host_key(&db, &legacy, "11").unwrap();
        add_new(&db, &legacy, &key("ssh-ed25519", "22", None), SOURCE_CLI_ACCEPT_NEW).expect_err("a legacy row is a pin");
        let dsa = app_db::canonical_host_key_id("dsa.example", 22);
        add_new(&db, &dsa, &key("ssh-dss", "33", None), SOURCE_CLI_ACCEPT_NEW).expect_err("DSA");
        assert!(load_pins(&db, &dsa).unwrap().is_empty());
        assert_eq!(history(&db, &host), vec![row("ssh-ed25519", "aabb", "trusted", SOURCE_CLI_ACCEPT_NEW)]);
    }

    #[test]
    fn learnable_asks_only_for_new_key_types_of_a_typed_host() {
        let ann = |list: &[(&str, &str)]| list.iter().map(|(t, f)| (t.to_string(), f.to_string())).collect::<Vec<_>>();
        let ed = pin(Some("ssh-ed25519"), "aa");
        let announced = ann(&[
            ("ssh-ed25519", "aa"),         // the pinned key
            ("ssh-ed25519", "bb"),         // another key of a pinned type
            ("ecdsa-sha2-nistp256", "cc"), // new type
            ("ecdsa-sha2-nistp256", "dd"), // second key of that new type: one per type
            ("ssh-dss", "ee"),             // never DSA
            ("sk-ssh-ed25519@openssh.com", "ff"), // not a type FireSend pins
            ("ssh-rsa", "11"),             // new type
        ]);
        assert_eq!(learnable("h", &[ed.clone()], &announced), vec![2, 6]);
        let ecdsa_pinned = pin(Some("ecdsa-sha2-nistp256"), "99");
        assert_eq!(learnable("h", &[ed.clone(), ecdsa_pinned], &announced), vec![6], "a changed key of a pinned type is never asked for");
        assert!(learnable("h", &[ed, pin(None, "77")], &announced).is_empty(), "an untyped row could be any type");
    }

    #[test]
    fn learn_adds_a_proven_key_of_a_new_type_next_to_the_matched_pin_only() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("learn.sqlite");
        app_db::init(&db).unwrap();
        let host = app_db::canonical_host_key_id("learn.example", 2200);
        let anchor = ("ssh-ed25519", "aa");
        assert!(!learn(&db, &host, anchor, "ecdsa-sha2-nistp256", "CC").unwrap(), "no pin: nothing to learn next to");
        assert!(app_db::add_host_key(&db, &host, "ssh-ed25519", "aa", SOURCE_DIALOG, false).unwrap());
        assert!(!learn(&db, &host, ("ssh-ed25519", "ab"), "ecdsa-sha2-nistp256", "cc").unwrap(), "the matched pin is not stored (removed or changed)");
        assert!(!learn(&db, &host, anchor, "ssh-dss", "dd").unwrap(), "never DSA");
        assert!(!learn(&db, &host, anchor, "ssh-ed25519", "bb").unwrap(), "a pinned type is never replaced");
        assert!(learn(&db, &host, anchor, "ecdsa-sha2-nistp256", "CC").unwrap());
        assert!(!learn(&db, &host, anchor, "ecdsa-sha2-nistp256", "ee").unwrap(), "learned once, never replaced");
        let other = app_db::canonical_host_key_id("learn.example", 22);
        assert!(!learn(&db, &other, anchor, "ssh-rsa", "ff").unwrap(), "never for another host id");
        let pins = load_pins(&db, &host).unwrap();
        assert_eq!(pins, vec![pin(Some("ssh-ed25519"), "aa"), pin(Some("ecdsa-sha2-nistp256"), "cc")], "the matched pin stays first");
        assert_eq!(offered_algorithms(&pins, false)[0], "ssh-ed25519");
        assert_eq!(
            history(&db, &host),
            vec![row("ssh-ed25519", "aa", "trusted", SOURCE_DIALOG), row("ecdsa-sha2-nistp256", "cc", "learned", SOURCE_HOSTKEYS_PROVE)]
        );
        let legacy = app_db::canonical_host_key_id("legacy-learn.example", 22);
        assert!(app_db::add_host_key(&db, &legacy, "ssh-ed25519", "aa", SOURCE_DIALOG, false).unwrap());
        app_db::save_host_key(&db, &legacy, "77").unwrap();
        assert!(!learn(&db, &legacy, anchor, "ssh-rsa", "ff").unwrap(), "an untyped row blocks every add");
    }

    /// e2: Known Hosts and the mismatch screen's stored keys mark a key the server proved (round 36) as learned; a key
    /// trusted in the dialog is not, nor a learned key that was removed and then trusted again.
    #[test]
    fn known_hosts_mark_keys_learned_with_the_servers_proof() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("provenance.sqlite");
        app_db::init(&db).unwrap();
        let host = app_db::canonical_host_key_id("learned.example", 2200);
        let other = app_db::canonical_host_key_id("other.example", 22);
        assert!(app_db::add_host_key(&db, &host, "ssh-ed25519", "aa", SOURCE_DIALOG, false).unwrap());
        assert!(app_db::add_host_key(&db, &other, "ssh-ed25519", "bb", SOURCE_DIALOG, false).unwrap());
        assert!(learn(&db, &host, ("ssh-ed25519", "aa"), "ecdsa-sha2-nistp256", "CC").unwrap());
        let flags = |host: &str| {
            let listed = known_hosts(&db).unwrap();
            let known = listed.iter().find(|k| k.host == host).unwrap();
            let mut flags: Vec<(String, bool)> =
                known.keys.iter().map(|k| (k.key_type.clone().unwrap_or_default(), k.learned)).collect();
            flags.sort();
            flags
        };
        let ecdsa = || "ecdsa-sha2-nistp256".to_string();
        let ed = || "ssh-ed25519".to_string();
        assert_eq!(flags(&host), vec![(ecdsa(), true), (ed(), false)]);
        assert_eq!(flags(&other), vec![(ed(), false)]);
        let json = serde_json::to_value(known_hosts(&db).unwrap()).unwrap();
        let keys = json.as_array().unwrap().iter().find(|h| h["host"] == host.as_str()).unwrap()["keys"].clone();
        assert!(keys.as_array().unwrap().iter().any(|k| k["keyType"] == "ecdsa-sha2-nistp256" && k["learned"] == true), "{keys}");
        let shown = details(&db, &host, None).unwrap();
        assert!(shown.known_keys.iter().any(|k| k.key_type.as_deref() == Some("ecdsa-sha2-nistp256") && k.learned));
        assert!(shown.known_keys.iter().any(|k| k.key_type.as_deref() == Some("ssh-ed25519") && !k.learned));

        // Removed in Known Hosts, then trusted again in the dialog: no longer "learned".
        remove(&db, &host, Some("ecdsa-sha2-nistp256"), "cc").unwrap();
        assert!(app_db::add_host_key(&db, &host, "ecdsa-sha2-nistp256", "cc", SOURCE_DIALOG, false).unwrap());
        assert_eq!(flags(&host), vec![(ecdsa(), false), (ed(), false)]);
    }

    #[test]
    fn details_show_pins_with_dates_the_refused_key_and_the_paste_check() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("details.sqlite");
        app_db::init(&db).unwrap();
        let host = app_db::canonical_host_key_id("details.example", 22);
        let new_hex = "22".repeat(32);
        let none = details(&db, &host, None).unwrap();
        assert!(none.known_keys.is_empty() && none.received.is_none() && none.pasted_matches.is_none());
        assert!(!none.trust_replaces, "Trust only adds (round 21b)");
        assert!(!none.can_trust && none.reason.is_some(), "no refused key: nothing to trust");

        remember_unknown(&host, &key("ssh-ed25519", ED_HEX, None));
        trust(&db, &host, ED_HEX).unwrap();
        let pins = load_pins(&db, &host).unwrap();
        let seen = key("ssh-ed25519", ED_HEX, None);
        record(&db, &host, &check(&pins, None, &seen), &seen).unwrap();
        // The server now shows an ECDSA key: refused, remembered for the screen.
        let changed = key("ecdsa-sha2-nistp256", &new_hex, None);
        assert!(matches!(check(&pins, None, &changed), Verdict::Mismatch { .. }));
        remember_unknown(&host, &changed);

        let shown = details(&db, &host, Some(&openssh_sha256(&new_hex).unwrap())).unwrap();
        assert_eq!(shown.known_keys.len(), 1);
        let old = &shown.known_keys[0];
        assert_eq!((old.key_type.as_deref(), old.fingerprint.as_str()), (Some("ssh-ed25519"), ED_HEX));
        assert_eq!(old.fingerprint_sha256, openssh_sha256(ED_HEX));
        assert!(old.first_trusted_at.is_some() && old.last_seen_at.is_some(), "{old:?}");
        let received = shown.received.clone().unwrap();
        assert_eq!((received.key_type.as_deref(), received.fingerprint.as_str()), (Some("ecdsa-sha2-nistp256"), new_hex.as_str()));
        assert_eq!(received.fingerprint_sha256, openssh_sha256(&new_hex));
        assert_eq!(shown.received_notice.map(|n| n.key_type), Some("ecdsa-sha2-nistp256".into()));
        assert_eq!(shown.pasted_matches, Some(true));
        assert!(shown.can_trust && shown.reason.is_none(), "an ECDSA key next to an Ed25519 pin can be added");
        assert_eq!(details(&db, &host, Some(ED_HEX)).unwrap().pasted_matches, Some(false), "the old key is not the new one");
        assert_eq!(load_pins(&db, &host).unwrap(), pins, "details change nothing");
    }

    /// MCP can never add, replace or remove a pin: no MCP source names a pin writer or the Known Hosts removal (the
    /// engines' `record` only types a legacy row or sets "last seen").
    #[test]
    fn mcp_has_no_pin_writer() {
        let sources = [
            include_str!("mcp/mod.rs"),
            include_str!("mcp/tools.rs"),
            include_str!("mcp/resources.rs"),
            include_str!("mcp/http.rs"),
            include_str!("mcp/security.rs"),
            include_str!("mcp/beneath.rs"),
            include_str!("mcp/unix_socket.rs"),
            include_str!("mcp/windows_pipe_security.rs"),
        ];
        for writer in [
            "trust_host_key",
            "known_host_trust",
            "host_key_policy",
            "known_host_remove",
            "known_hosts_list",
            "add_host_key",
            "learn_host_key",
            "remove_host_key",
            "list_all_host_key_rows",
            "factory_reset",
            "save_host_key",
            "host_key_preflight",
            "host_keys",
        ] {
            assert!(sources.iter().all(|src| !src.contains(writer)), "MCP source names {writer}");
        }
    }

    fn rows_of(pins: &[(Option<&str>, &str)]) -> Vec<HostKeyRow> {
        pins.iter().map(|(key_type, fp)| (key_type.map(str::to_string), fp.to_string(), Some(10), Some(20))).collect()
    }

    /// D1: one constructor, a camelCase payload that survives a JSON round trip, and the plain text (Display) exactly
    /// as the engine passed it; a same-type change has no Trust, a key of a new type may be added.
    #[test]
    fn mismatch_payload_round_trip_display_and_trust_allowed() {
        let ec_hex = "33".repeat(32);
        let text = format!("HOST_KEY_MISMATCH: Host key changed before authentication. Expected {ED_HEX}, got {ec_hex} (ssh-ed25519)");
        let rows = rows_of(&[(Some("ssh-ed25519"), ED_HEX)]);
        let same_type = key("ssh-ed25519", &ec_hex, None);
        let payload = mismatch("[h.example]:2222", &rows, &same_type, text.clone());
        assert_eq!(payload.to_string(), text, "Display is the plain text, unchanged");
        assert_eq!((payload.host.as_str(), payload.port), ("[h.example]:2222", 2222));
        assert_eq!(payload.key_type_presented, "ssh-ed25519");
        assert_eq!(payload.presented_fingerprint, openssh_sha256(&ec_hex).unwrap());
        assert_eq!((payload.received_fingerprint.as_str(), payload.known_fingerprint.as_str()), (ec_hex.as_str(), ED_HEX));
        assert_eq!(payload.stored.len(), 1);
        let stored = &payload.stored[0];
        assert_eq!((stored.key_type.as_deref(), stored.fingerprint.clone(), stored.first_trusted, stored.last_seen), (Some("ssh-ed25519"), openssh_sha256(ED_HEX).unwrap(), Some(10), Some(20)));
        assert!(!payload.trust_allowed, "same-type conflict: no Trust");
        assert!(payload.trust_refused_reason.as_deref().is_some_and(|r| r.contains("already trusts another ssh-ed25519 key")), "{payload:?}");

        let json = mismatch_error("[h.example]:2222", &rows, &same_type, text.clone());
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let mut keys: Vec<&str> = value.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["code", "error", "host", "keyTypePresented", "knownFingerprint", "port", "presentedFingerprint", "receivedFingerprint", "stored", "trustAllowed", "trustRefusedReason"]
        );
        assert_eq!(value["code"], "HOST_KEY_MISMATCH");
        assert_eq!(value["stored"][0].as_object().unwrap().keys().cloned().collect::<Vec<_>>(), vec!["fingerprint", "firstTrusted", "keyType", "lastSeen"]);
        assert_eq!(parse_mismatch(&json), Some(payload.clone()), "round trip");
        assert_eq!(plain_error(json.clone()), text);
        assert_eq!(plain_error(format!("Failed to connect: {json}")), format!("Failed to connect: {text}"), "after a context prefix");
        assert_eq!(plain_error("Connection refused".into()), "Connection refused");
        let unknown = crate::ssh::host_key_unknown_error("h", "aa");
        assert_eq!(plain_error(unknown.clone()), unknown, "HOST_KEY_UNKNOWN stays as it was");
        assert_eq!(parse_mismatch(&unknown), None);

        let new_type = key("ecdsa-sha2-nistp256", &ec_hex, None);
        let added = mismatch("h", &rows, &new_type, "t".into());
        assert!(added.trust_allowed && added.trust_refused_reason.is_none(), "a key of a new type may be added");
        assert_eq!(added.port, 22);
        let legacy = mismatch("h", &rows_of(&[(None, "ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec")]), &new_type, "t".into());
        assert_eq!(legacy.stored[0].fingerprint, "ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec", "an MD5 row keeps its hex");
        assert!(!legacy.trust_allowed);
        let dsa = mismatch("h", &[], &key("ssh-dss", "dd", None), "HOST_KEY_MISMATCH: DSA host keys are not accepted.".into());
        assert!(!dsa.trust_allowed && dsa.stored.is_empty() && dsa.known_fingerprint.is_empty());
    }

    /// D1: Trust takes exactly the key this host id presents now: a stale dialog, another host's key, a key it no
    /// longer presents, or no refusal at all are refused and nothing is written.
    #[test]
    fn trust_takes_only_the_key_the_host_presents_now() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("pending.sqlite");
        app_db::init(&db).unwrap();
        let a = app_db::canonical_host_key_id("pending-a.example", 2201);
        let b = app_db::canonical_host_key_id("pending-b.example", 2202);
        let (k1, k2, kb) = ("a1".repeat(32), "a2".repeat(32), "b1".repeat(32));
        remember_unknown(&a, &key("ecdsa-sha2-nistp256", &k1, None));
        remember_unknown(&b, &key("ssh-ed25519", &kb, None));
        remember_unknown(&a, &key("ecdsa-sha2-nistp256", &k2, None));
        for (host, fp, text) in [(&a, &k1, "not the key you confirmed"), (&a, &kb, "not the key you confirmed"), (&b, &k2, "not the key you confirmed")] {
            let err = trust(&db, host, fp).expect_err(text);
            assert!(err.starts_with("HOST_KEY_TRUST_REFUSED: ") && err.contains(text) && err.contains("Nothing was changed"), "{err}");
        }
        assert!(load_pins(&db, &a).unwrap().is_empty() && load_pins(&db, &b).unwrap().is_empty());
        trust(&db, &a, &openssh_sha256(&k2).unwrap()).unwrap();
        assert_eq!(load_pins(&db, &a).unwrap(), vec![pin(Some("ecdsa-sha2-nistp256"), &k2)]);
        trust(&db, &b, &kb).unwrap();
        assert_eq!(load_pins(&db, &b).unwrap(), vec![pin(Some("ssh-ed25519"), &kb)]);

        // The host later presents an accepted key: the key it refused before is no longer pending.
        let c = app_db::canonical_host_key_id("pending-c.example", 2203);
        app_db::add_host_key(&db, &c, "ssh-ed25519", ED_HEX, SOURCE_DIALOG, false).unwrap();
        let mitm = "c1".repeat(32);
        remember_unknown(&c, &key("ecdsa-sha2-nistp256", &mitm, None));
        let seen = key("ssh-ed25519", ED_HEX, None);
        record(&db, &c, &check(&load_pins(&db, &c).unwrap(), None, &seen), &seen).unwrap();
        let err = trust(&db, &c, &mitm).expect_err("no longer presented");
        assert!(err.contains("has not seen"), "{err}");
        assert_eq!(load_pins(&db, &c).unwrap().len(), 1);
    }

    #[test]
    fn sha1_override_is_per_host() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db = dir.path().join("sha1.sqlite");
        app_db::init(&db).unwrap();
        assert!(!allow_sha1(&db, "old.example"));
        app_db::set_setting_json(&db, SSH_RSA_HOSTS_SETTING, r#"["old.example"]"#).unwrap();
        assert!(allow_sha1(&db, "old.example"));
        assert!(!allow_sha1(&db, "[old.example]:2222"));
    }
}
