//! Programmatic SSH/SFTP Test Fixtures for FireSend Desktop Integration Tests.
//!
//! Provides three formal test fixture configurations:
//! 1. `OpenSshExecEnabled`: standard OpenSSH server with shell exec enabled (exercises A-1 cat fast path).
//! 2. `OpenSshExecDisabled`: ForceCommand internal-sftp (exercises A-1 parallel-segment SFTP fallback).
//! 3. `OpenSshRestrictedShell`: rbash / restricted environment (exercises L-2 injection resistance).

use std::env;

#[derive(Debug, Clone)]
pub struct SshFixtureConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub exec_enabled: bool,
    pub restricted_shell: bool,
}

impl SshFixtureConfig {
    /// Resolves the fixture configuration for standard exec-enabled SSH server.
    pub fn exec_enabled() -> Self {
        let port: u16 = env::var("FIRESEND_TEST_SSH_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(2240);
        let host = env::var("FIRESEND_TEST_SSH_HOST").unwrap_or_else(|_| "127.0.0.1".into());
        let username = env::var("FIRESEND_TEST_SSH_USER").unwrap_or_else(|_| "testuser".into());
        let password = env::var("FIRESEND_TEST_SSH_PASS").ok().or_else(|| Some("testpass".into()));

        Self {
            host,
            port,
            username,
            password,
            exec_enabled: true,
            restricted_shell: false,
        }
    }

    /// Resolves the fixture configuration for exec-disabled / internal-sftp only server.
    pub fn exec_disabled() -> Self {
        let port: u16 = env::var("FIRESEND_TEST_SFTP_ONLY_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(2241);
        let host = env::var("FIRESEND_TEST_SFTP_ONLY_HOST").unwrap_or_else(|_| "127.0.0.1".into());
        let username = env::var("FIRESEND_TEST_SFTP_ONLY_USER").unwrap_or_else(|_| "testuser".into());
        let password = env::var("FIRESEND_TEST_SFTP_ONLY_PASS").ok().or_else(|| Some("testpass".into()));

        Self {
            host,
            port,
            username,
            password,
            exec_enabled: false,
            restricted_shell: false,
        }
    }

    /// Resolves the fixture configuration for restricted-shell adversarial testing.
    pub fn restricted_shell() -> Self {
        let port: u16 = env::var("FIRESEND_TEST_RESTRICTED_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(2242);
        let host = env::var("FIRESEND_TEST_RESTRICTED_HOST").unwrap_or_else(|_| "127.0.0.1".into());
        let username = env::var("FIRESEND_TEST_RESTRICTED_USER").unwrap_or_else(|_| "testuser".into());
        let password = env::var("FIRESEND_TEST_RESTRICTED_PASS").ok().or_else(|| Some("testpass".into()));

        Self {
            host,
            port,
            username,
            password,
            exec_enabled: true,
            restricted_shell: true,
        }
    }
}
