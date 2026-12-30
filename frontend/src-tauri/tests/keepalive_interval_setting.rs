//! "SSH Keepalive Interval" (`keepaliveIntervalSecs`) reaches the session pool, whose interval drives the russh
//! keepalive (`russh_client.rs`) and the ssh2 pool maintenance. No server: `create_session_pool` does not connect.

use firesend_desktop::{
    models::{ProfileRecord, TransferSettings},
    ssh::create_session_pool,
};

fn pool_keepalive(profile_value: Option<i64>, app_value: Option<i64>) -> u32 {
    let profile = ProfileRecord {
        id: "keepalive".into(),
        transfer_settings: TransferSettings { keepalive_interval_secs: profile_value, ..TransferSettings::default() },
        ..ProfileRecord::default()
    };
    let defaults = TransferSettings { keepalive_interval_secs: app_value, ..TransferSettings::default() };
    create_session_pool(std::env::temp_dir().join("unused.sqlite"), profile, None, None, None, &defaults)
        .keepalive_interval_secs
}

#[test]
fn keepalive_interval_uses_the_app_setting_unless_the_connection_sets_one() {
    assert_eq!(pool_keepalive(None, Some(45)), 45, "app setting when the connection has none");
    assert_eq!(pool_keepalive(Some(7), Some(45)), 7, "the connection's own value wins");
    assert_eq!(pool_keepalive(None, None), 20, "built-in default with neither");
    assert_eq!(pool_keepalive(None, Some(0)), 2, "0 does not disable: the floor is 2 s");
}
