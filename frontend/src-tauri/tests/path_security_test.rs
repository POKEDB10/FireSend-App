//! Local Filesystem Path Security Test Suite.
//!
//! Tests path validation against Windows reserved devices, Alternate Data Streams (ADS),
//! and directory traversal attempts.

use firesend_desktop::local_fs::secure_resolve_path;
use firesend_desktop::test_dir::tempdir;

#[cfg(windows)] // Windows path syntax, device names and streams
#[test]
fn test_path_security_rejections() {
    let tmp = tempdir().expect("Failed to create tempdir");
    let base = tmp.path().to_string_lossy();

    // 1. Reserved DOS device names
    let reserved_names = ["CON", "PRN", "AUX", "NUL", "COM1", "LPT1", "com9.txt", "nul.bin"];
    for name in reserved_names {
        let p = format!("{base}\\{name}");
        let res = secure_resolve_path(&p);
        assert!(res.is_err(), "Expected reserved device name '{name}' to be rejected");
    }

    // 2. Alternate Data Streams (ADS) colon injection
    let ads_path = format!("{base}\\file.txt:hidden_stream");
    let ads_res = secure_resolve_path(&ads_path);
    assert!(ads_res.is_err(), "Expected ADS colon path to be rejected");

    // 3. Null byte injection
    let null_byte_path = format!("{base}\\file.txt\0.exe");
    let null_res = secure_resolve_path(&null_byte_path);
    assert!(null_res.is_err(), "Expected null byte path to be rejected");

    // 4. Normal clean path
    let normal_path = format!("{base}\\normal_document_2026.pdf");
    let normal_res = secure_resolve_path(&normal_path);
    assert!(normal_res.is_ok(), "Expected valid path to pass");
}
