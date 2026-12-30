#![no_main]

use libfuzzer_sys::fuzz_target;
use firesend_desktop::ssh::shell_quote_posix;

fuzz_target!(|data: &[u8]| {
    if let Ok(s) = std::str::from_utf8(data) {
        let quoted = shell_quote_posix(s);

        // Invariants:
        assert!(quoted.starts_with('\''), "Quoted output must start with single quote");
        assert!(quoted.ends_with('\''), "Quoted output must end with single quote");

        // Verify that unescaping the single-quote encoding returns the exact input string
        let inner = &quoted[1..quoted.len() - 1];
        let unescaped = inner.replace(r"'\''", "'");
        assert_eq!(unescaped, s, "Roundtrip must preserve content identically");
    }
});
