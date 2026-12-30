use firesend_desktop::ssh::shell_quote_posix;
use firesend_desktop::transfer::{
    build_remote_url_exec_command, safe_http_redirect_policy,
    sanitize_remote_url_filename, validate_and_sanitize_remote_url,
};
use proptest::prelude::*;

#[test]
fn test_remote_url_scheme_whitelist() {
    // Whitelisted
    assert!(validate_and_sanitize_remote_url("http://example.com/file.tar.gz").is_ok());
    assert!(validate_and_sanitize_remote_url("https://example.com/file.tar.gz").is_ok());
    assert!(validate_and_sanitize_remote_url("https://192.168.1.100:8080/data.bin").is_ok());

    // Strictly Blocked non-HTTP schemes (SSRF, local file disclosure, protocol smuggling)
    assert!(validate_and_sanitize_remote_url("file:///etc/passwd").is_err());
    assert!(validate_and_sanitize_remote_url("gopher://127.0.0.1:6379/_flushall").is_err());
    assert!(validate_and_sanitize_remote_url("ftp://ftp.example.com/file.txt").is_err());
    assert!(validate_and_sanitize_remote_url("dict://127.0.0.1:11211/").is_err());
    assert!(validate_and_sanitize_remote_url("ldap://127.0.0.1/").is_err());
    assert!(validate_and_sanitize_remote_url("ssh://root@127.0.0.1/").is_err());
    assert!(validate_and_sanitize_remote_url("data:text/plain;base64,SGVsbG8=").is_err());
    assert!(validate_and_sanitize_remote_url("javascript:alert(1)").is_err());
}

#[test]
fn test_remote_url_control_char_rejection() {
    // Newlines and carriage returns (CRLF injection / shell separation)
    assert!(validate_and_sanitize_remote_url("https://example.com/test\n; rm -rf /").is_err());
    assert!(validate_and_sanitize_remote_url("https://example.com/test\r\n").is_err());

    // Null bytes
    assert!(validate_and_sanitize_remote_url("https://example.com/test\0.tar").is_err());

    // Control characters
    assert!(validate_and_sanitize_remote_url("https://example.com/test\x01\x02").is_err());
    assert!(validate_and_sanitize_remote_url("https://example.com/test\x1b[31m").is_err());
}

#[test]
fn test_remote_filename_sanitization_edge_cases() {
    // Directory traversal attacks
    assert_eq!(
        sanitize_remote_url_filename("../../../../etc/shadow"),
        "shadow"
    );
    assert_eq!(
        sanitize_remote_url_filename("..\\..\\..\\Windows\\System32\\calc.exe"),
        "calc.exe"
    );

    // Option / Flag injection attempts (--config, -o, -F, -K)
    assert_eq!(
        sanitize_remote_url_filename("-o /root/.ssh/authorized_keys"),
        "authorized_keys"
    );
    assert_eq!(
        sanitize_remote_url_filename("-o output.txt"),
        "o output.txt"
    );
    assert_eq!(
        sanitize_remote_url_filename("--output=/var/www/html/shell.php"),
        "shell.php"
    );
    assert_eq!(
        sanitize_remote_url_filename("--config /etc/evil.conf"),
        "evil.conf"
    );
    assert_eq!(
        sanitize_remote_url_filename("--config=evil.conf"),
        "config=evil.conf"
    );

    // Shell metacharacters & injection vectors
    assert_eq!(
        sanitize_remote_url_filename("test; rm -rf ;.bin"),
        "test rm -rf .bin"
    );
    assert_eq!(
        sanitize_remote_url_filename("test; rm -rf / ;.bin"),
        "bin"
    );
    assert_eq!(
        sanitize_remote_url_filename("payload$(reboot).tar"),
        "payload(reboot).tar"
    );
    assert_eq!(
        sanitize_remote_url_filename("test`id`file.zip"),
        "testidfile.zip"
    );
    assert_eq!(
        sanitize_remote_url_filename("test&&wget evil.com.sh"),
        "testwget evil.com.sh"
    );

    // Harmless inside the quotes every command puts around the name, and common
    assert_eq!(sanitize_remote_url_filename("report (1).pdf"), "report (1).pdf");

    // Null bytes and control chars
    assert_eq!(
        sanitize_remote_url_filename("archive\0.tar.gz"),
        "archive.tar.gz"
    );

    // Empty or pure dot names fall back safely
    assert_eq!(sanitize_remote_url_filename(""), "downloaded_file.bin");
    assert_eq!(sanitize_remote_url_filename("."), "downloaded_file.bin");
    assert_eq!(sanitize_remote_url_filename(".."), "downloaded_file.bin");
    assert_eq!(sanitize_remote_url_filename("---"), "downloaded_file.bin");
    assert_eq!(sanitize_remote_url_filename("///"), "downloaded_file.bin");
}

#[test]
fn test_curl_wget_command_argument_isolation_and_protocol_lockdown() {
    let raw_url = "https://example.com/files/archive.tar.gz?token=abc123_456&sig=789";
    let raw_dest = "/var/www/uploads/archive.tar.gz";

    let safe_url = validate_and_sanitize_remote_url(raw_url).unwrap();

    let curl_cmd = build_remote_url_exec_command(true, raw_dest, &safe_url, 120);
    let wget_cmd = build_remote_url_exec_command(false, raw_dest, &safe_url, 120);

    // 1. Assert protocol pinning on curl (both initial request and 3xx redirect hops)
    assert!(curl_cmd.contains("--proto =http,https"));
    assert!(curl_cmd.contains("--proto-default https "));
    assert!(curl_cmd.contains("--proto-redir =http,https"));

    // 2. Assert argument barrier -- is present before the positional URL
    assert!(curl_cmd.contains("--output '/var/www/uploads/archive.tar.gz' -- 'https://example.com/files/archive.tar.gz?token=abc123_456&sig=789'"));
    assert!(wget_cmd.contains("--output-document='/var/www/uploads/archive.tar.gz' -- 'https://example.com/files/archive.tar.gz?token=abc123_456&sig=789'"));
    assert!(wget_cmd.contains("--max-redirect=0"));
}

/// Round 33: a source that stops answering or trickles ends the server-side fetch within the data timeout
/// (`statusTimeoutSecs`): curl gives up below 1 KiB/s for that long, wget after that long without a byte.
#[test]
fn server_side_url_fetch_is_bounded_by_the_data_timeout() {
    let url = validate_and_sanitize_remote_url("https://example.com/a.bin").unwrap();
    let curl_cmd = build_remote_url_exec_command(true, "/t/a.bin", &url, 45);
    let wget_cmd = build_remote_url_exec_command(false, "/t/a.bin", &url, 45);
    assert!(curl_cmd.starts_with("curl --connect-timeout 45 --speed-limit 1024 --speed-time 45 --fail -s -L "), "{curl_cmd}");
    assert!(wget_cmd.starts_with("wget --connect-timeout=45 --read-timeout=45 -q "), "{wget_cmd}");
    // The options stay in front of the `--` barrier.
    assert!(curl_cmd.ends_with("--output '/t/a.bin' -- 'https://example.com/a.bin' 2>/dev/null"), "{curl_cmd}");
    assert!(wget_cmd.ends_with("--output-document='/t/a.bin' -- 'https://example.com/a.bin' 2>/dev/null"), "{wget_cmd}");
}

#[test]
fn test_reqwest_client_redirect_policy() {
    let policy = safe_http_redirect_policy();
    // Policy builds and applies cleanly without panics
    let _client = reqwest::blocking::Client::builder()
        .redirect(policy)
        .build()
        .expect("Client with safe redirect policy must build cleanly");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn test_sanitized_filename_never_starts_with_dash(input in "\\PC*") {
        let sanitized = sanitize_remote_url_filename(&input);

        // Invariant 1: Sanitized filename must never be empty
        prop_assert!(!sanitized.is_empty());

        // Invariant 2: Must never start with a dash/hyphen (eliminating CLI option injection)
        prop_assert!(!sanitized.starts_with('-'));

        // Invariant 3: Must never start with a dot
        prop_assert!(!sanitized.starts_with('.'));

        // Invariant 4: Must never contain directory separators or null bytes
        prop_assert!(!sanitized.contains('/'));
        prop_assert!(!sanitized.contains('\\'));
        prop_assert!(!sanitized.contains('\0'));

        // Invariant 5: Must never contain shell command separators
        prop_assert!(!sanitized.contains(';'));
        prop_assert!(!sanitized.contains('&'));
        prop_assert!(!sanitized.contains('`'));
        prop_assert!(!sanitized.contains('$'));
    }

    #[test]
    fn test_validated_url_always_posix_safe(
        host in "[a-z0-9-]{1,20}\\.[a-z]{2,6}",
        path in "[a-zA-Z0-9/_-]{0,30}",
        query in "[a-zA-Z0-9_=&-]{0,30}"
    ) {
        let raw = if query.is_empty() {
            format!("https://{}/{}", host, path)
        } else {
            format!("https://{}/{}?{}", host, path, query)
        };

        if let Ok(safe_url) = validate_and_sanitize_remote_url(&raw) {
            let quoted = shell_quote_posix(&safe_url);
            prop_assert!(quoted.starts_with('\''));
            prop_assert!(quoted.ends_with('\''));
            prop_assert!(!quoted[1..quoted.len() - 1].contains('\''));
        }
    }
}
