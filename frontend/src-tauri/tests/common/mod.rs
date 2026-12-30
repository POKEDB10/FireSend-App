//! Shared helpers for live tests.

use firesend_desktop::{app_db, models::HostKeyTrustInput, ssh};
use std::path::Path;

/// Trusts a fixture server's host key the way the UI does: a connect to an unknown host is
/// refused with HOST_KEY_UNKNOWN (carrying the fingerprint), then ssh::trust_host_key stores it.
/// Nothing trusts a host on its own, so every live test calls this before its first connect.
pub fn trust_test_server(db_path: &Path, host: &str, port: u16) {
    let refused = ssh::open_session_raw_verified(host, port as i64, "probe", None, None, None, None)
        .err()
        .expect("a connect to an untrusted host must be refused");
    let details: serde_json::Value = serde_json::from_str(&refused).unwrap_or_else(|_| panic!("not HOST_KEY_UNKNOWN: {refused}"));
    assert_eq!(details["code"], "HOST_KEY_UNKNOWN", "{refused}");
    // A server of an earlier test may have had this port: tests can share one database.
    let id = app_db::canonical_host_key_id(host, port);
    for pin in app_db::list_host_keys(db_path, &id).unwrap() {
        app_db::remove_host_key(db_path, &id, pin.key_type.as_deref().unwrap_or(""), &pin.fingerprint, "test").unwrap();
    }
    // The UI sends back exactly the host and fingerprint the error carried.
    let trusted = ssh::trust_host_key(
        db_path,
        &HostKeyTrustInput {
            host: details["host"].as_str().expect("host").to_string(),
            fingerprint: details["receivedFingerprint"].as_str().expect("receivedFingerprint").to_string(),
        },
    );
    assert!(trusted.ok, "trust_host_key failed: {:?}", trusted.error);
}
