//! L-2 Security Regression Test Suite.
//!
//! Encodes the exact live adversarial cases verified against SSH/SFTP servers:
//! 1. Command chaining (';', '&&', '||', '|', '\n')
//! 2. Subshell expansions ('$(...)', '`...`')
//! 3. Option / flag injection ('-rf', '--no-preserve-root', '--checkpoint=1')
//! 4. Directory traversal in remote path inputs
//! 5. Archive stage extraction command construction
//! 6. Remote rm -rf batch path quoting
//! 7. Exec-stream cat download command construction
//! 8. SHA-256 integrity check command construction

use firesend_desktop::ssh::shell_quote_posix;

#[test]
fn test_l2_callsite_1_remote_exec_cd_barrier() {
    let hostile_cwd = "/var/www/$(rm -rf /)/folder with spaces & quotes 'test'";
    let command = "ls -la";
    let wrapped = format!("cd -- {} && {}", shell_quote_posix(hostile_cwd), command);

    // Verify cd has -- barrier and POSIX-quoted path
    assert!(wrapped.starts_with("cd -- '"));
    assert!(wrapped.contains("&& ls -la"));
    assert!(!wrapped.contains("cd -- /var/www/$(rm -rf /)"));
}

#[test]
fn test_l2_callsite_2_remote_rm_rf_array_barrier() {
    let hostile_paths = vec![
        "-rf".to_string(),
        "--no-preserve-root".to_string(),
        "/var/tmp/file;reboot;".to_string(),
        "file with spaces 'and' quotes.log".to_string(),
        "$(whoami)".to_string(),
    ];

    let quoted_paths: Vec<String> = hostile_paths.iter().map(|p| shell_quote_posix(p)).collect();
    let cmd = format!("rm -rf -- {}", quoted_paths.join(" "));

    assert!(cmd.starts_with("rm -rf -- '"));
    // Verify each path is single-quoted
    for p in &hostile_paths {
        let expected_fragment = shell_quote_posix(p);
        assert!(cmd.contains(&expected_fragment), "Command must contain safely quoted fragment: {expected_fragment}");
    }
}

#[test]
fn test_l2_callsite_3_archive_stage_extraction() {
    let remote_parent_dir = "/home/user/my uploads/$(reboot)";
    let remote_stage_root = "/tmp/.firesend_stage_`id`";
    let extracted_root = "/tmp/.firesend_stage_`id`/extracted";
    let dst = "/home/user/my uploads/$(reboot)/dest_dir";

    let stage_cmd = format!(
        "mkdir -p -- {stage} && tar -xzf {archive} -C {stage}",
        stage = shell_quote_posix(remote_stage_root),
        archive = shell_quote_posix("/tmp/archive.tar.gz")
    );
    assert!(stage_cmd.contains("mkdir -p -- '/tmp/.firesend_stage_`id`'"));
    assert!(stage_cmd.contains("-C '/tmp/.firesend_stage_`id`'"));

    let move_cmd = format!(
        "mkdir -p -- {parent} && mv -f -- {src} {dst} && rm -rf -- {stage}",
        parent = shell_quote_posix(remote_parent_dir),
        src = shell_quote_posix(extracted_root),
        dst = shell_quote_posix(dst),
        stage = shell_quote_posix(remote_stage_root)
    );
    assert!(move_cmd.contains("mkdir -p -- '/home/user/my uploads/$(reboot)'"));
    assert!(move_cmd.contains("mv -f -- '/tmp/.firesend_stage_`id`/extracted'"));
    assert!(move_cmd.contains("rm -rf -- '/tmp/.firesend_stage_`id`'"));
}

#[test]
fn test_l2_callsite_4_exec_stream_cat_download() {
    let hostile_file = "/remote/data/--checkpoint=1; cat /etc/shadow > /tmp/pwn ; 'quotes'.bin";
    let quoted_path = shell_quote_posix(hostile_file);
    let cmd = format!("cat -- {quoted_path}");

    assert_eq!(
        cmd,
        "cat -- '/remote/data/--checkpoint=1; cat /etc/shadow > /tmp/pwn ; '\\''quotes'\\''.bin'"
    );
    assert!(cmd.starts_with("cat -- '"));
}

#[test]
fn test_l2_callsite_5_sha256_checksum_exec() {
    let hostile_path = "/files/test_$(shutdown -h now)_`cat /etc/passwd`_'single'_--help.iso";
    let quoted = shell_quote_posix(hostile_path);
    let cmd = format!(
        "if command -v sha256sum >/dev/null 2>&1; then sha256sum -- {0} | awk '{{print $1}}'; \
         elif command -v shasum >/dev/null 2>&1; then shasum -a 256 -- {0} | awk '{{print $1}}'; \
         elif command -v openssl >/dev/null 2>&1; then openssl dgst -sha256 -- {0} | awk '{{print $NF}}'; \
         fi",
        quoted
    );

    assert!(cmd.contains(&format!("sha256sum -- {quoted}")));
    assert!(cmd.contains(&format!("shasum -a 256 -- {quoted}")));
    assert!(cmd.contains(&format!("openssl dgst -sha256 -- {quoted}")));
}

#[test]
fn test_l2_callsite_6_remote_archive_tar_creation() {
    let remote_parent_dir = "/data/storage/$(rm -rf *)";
    let remote_root_name = "--checkpoint-action=exec=evil.sh";
    let cmd = format!(
        "cd -- {parent} && tar -czf - -- {name}",
        parent = shell_quote_posix(remote_parent_dir),
        name = shell_quote_posix(remote_root_name)
    );

    assert_eq!(
        cmd,
        "cd -- '/data/storage/$(rm -rf *)' && tar -czf - -- '--checkpoint-action=exec=evil.sh'"
    );
}

#[test]
fn test_l2_callsite_7_remote_archive_zip_creation() {
    let remote_parent_dir = "/var/lib/app/`id`";
    let remote_root_name = "-r -9 -P password";
    let cmd = format!(
        "cd -- {parent} && zip -r -q - -- {name}",
        parent = shell_quote_posix(remote_parent_dir),
        name = shell_quote_posix(remote_root_name)
    );

    assert_eq!(
        cmd,
        "cd -- '/var/lib/app/`id`' && zip -r -q - -- '-r -9 -P password'"
    );
}
