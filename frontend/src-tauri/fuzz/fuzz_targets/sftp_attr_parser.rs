#![no_main]

use libfuzzer_sys::fuzz_target;

/// Formats POSIX file mode bits (similar to `ls -l` format in FireSend SFTP viewer)
fn format_posix_permissions(mode: u32) -> String {
    let file_type = match mode & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o020000 => 'c',
        0o060000 => 'b',
        0o010000 => 'p',
        0o140000 => 's',
        _ => '-',
    };

    let perm_chars = ['r', 'w', 'x'];
    let mut s = String::with_capacity(10);
    s.push(file_type);

    for i in (0..3).rev() {
        let shift = i * 3;
        let bits = (mode >> shift) & 0o7;
        s.push(if bits & 4 != 0 { perm_chars[0] } else { '-' });
        s.push(if bits & 2 != 0 { perm_chars[1] } else { '-' });
        s.push(if bits & 1 != 0 { perm_chars[2] } else { '-' });
    }

    s
}

fuzz_target!(|data: &[u8]| {
    if data.len() >= 4 {
        let mode = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        let formatted = format_posix_permissions(mode);

        // Invariants:
        assert_eq!(formatted.len(), 10, "POSIX permissions string must always be 10 characters");
        assert!(matches!(formatted.chars().next().unwrap(), 'd' | 'l' | 'c' | 'b' | 'p' | 's' | '-'));
        for ch in formatted.chars().skip(1) {
            assert!(matches!(ch, 'r' | 'w' | 'x' | '-'));
        }
    }
});
