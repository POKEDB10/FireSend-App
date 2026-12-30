//! A full disk on the server, and what the library may print.
use super::stall_watchdog::tests::live::{live, pinned};
use std::time::Duration;

#[test]
fn a_full_server_disk_is_named_at_once_and_leaves_nothing_behind() {
    let _pin = pinned("russh");
    let l = live(&["--disk-bytes", "300000"], true, Duration::from_secs(60));
    std::fs::write(l.local.join("f.bin"), vec![7u8; 1_000_000]).unwrap();
    let row = l.settle(&l.start("up"));
    assert_eq!((row.status.as_str(), row.attempts), ("permanently_failed", 0), "{:?}", row.error);
    let error = row.error.unwrap();
    assert!(error.starts_with("Not enough space on the server: 0.3 MB free, "), "{error}");
    let left: Vec<_> = std::fs::read_dir(&l.server_root).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(left.iter().all(|name| !name.to_string_lossy().contains(".firesend-")), "{left:?}");
}

/// Standard output belongs to the answers: `--json` could not be read once an engine had noted its fallback there.
#[test]
fn the_library_prints_notes_to_standard_error_only() {
    fn scan(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().unwrap() != "bin" {
                    scan(&path, found);
                }
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                let code = text.lines().take_while(|l| !(l.starts_with("mod ") && l.ends_with("tests {")));
                found.extend(code.filter(|l| l.trim_start().starts_with("println!")).map(|l| format!("{}: {}", path.display(), l.trim())));
            }
        }
    }
    let mut found = Vec::new();
    scan(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
    assert!(found.is_empty(), "{found:#?}");
}
