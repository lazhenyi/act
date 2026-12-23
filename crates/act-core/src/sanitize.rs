//! Terminal control-sequence filtering for user-visible log text.
//!
//! Mirrors `sanitizeTerminal` and its helpers in
//! `pkg/runner/log_sanitize.go @9ae6f10`: step output and job names are
//! sanitized before terminal rendering so OSC (titles, hyperlinks, clipboard
//! writes), DCS, APC, PM, SOS, cursor/erase CSI sequences, and other C0/C1
//! controls cannot drive the terminal. SGR color sequences, tab, newline, and
//! carriage return are preserved.

/// Removes terminal control sequences while keeping SGR colors and tabs,
/// newlines, and carriage returns.
///
/// Mirrors `sanitizeTerminal` (`pkg/runner/log_sanitize.go:12-46 @9ae6f10`).
#[must_use]
pub fn sanitize_terminal(input: &str) -> String {
    if !needs_sanitize(input) {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == 0x1b {
            index = skip_escape(bytes, index, &mut out);
        } else if matches!(byte, b'\t' | b'\n' | b'\r') {
            out.push(byte);
            index += 1;
        } else if byte < 0x20 || byte == 0x7f {
            index += 1;
        } else if byte < 0x80 {
            out.push(byte);
            index += 1;
        } else {
            let (rune, size) = decode_rune(bytes, index);
            if matches!(rune, 0x9b | 0x9d | 0x90 | 0x9e | 0x9f | 0x98) {
                index = skip_c1_string(bytes, index + size, rune == 0x9b);
                continue;
            }
            if (0x80..=0x9f).contains(&rune) {
                index += size;
                continue;
            }
            out.extend_from_slice(&bytes[index..index + size]);
            index += size;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn needs_sanitize(input: &str) -> bool {
    input.bytes().any(|byte| {
        (byte < 0x20 && !matches!(byte, b'\t' | b'\n' | b'\r')) || byte == 0x7f || byte == 0xc2
    })
}

/// Decodes one UTF-8 scalar at `index`, returning the code point and width.
///
/// Invalid or truncated sequences yield `(U+FFFD, 1)` like Go's
/// `utf8.DecodeRuneInString`.
fn decode_rune(bytes: &[u8], index: usize) -> (u32, usize) {
    let first = bytes[index];
    if first < 0x80 {
        return (u32::from(first), 1);
    }
    let (width, initial) = match first {
        0xc2..=0xdf => (2usize, u32::from(first & 0x1f)),
        0xe0..=0xef => (3usize, u32::from(first & 0x0f)),
        0xf0..=0xf4 => (4usize, u32::from(first & 0x07)),
        _ => return (0xfffd, 1),
    };
    if index + width > bytes.len() {
        return (0xfffd, 1);
    }
    let mut value = initial;
    for offset in 1..width {
        let byte = bytes[index + offset];
        if byte & 0xc0 != 0x80 {
            return (0xfffd, 1);
        }
        value = (value << 6) | u32::from(byte & 0x3f);
    }
    let valid = match width {
        2 => value >= 0x80,
        3 => value >= 0x800 && !(0xd800..=0xdfff).contains(&value),
        4 => (0x10000..=0x10ffff).contains(&value),
        _ => false,
    };
    if valid { (value, width) } else { (0xfffd, 1) }
}

/// Skips the escape sequence starting at `bytes[index]`, copying SGR CSI
/// sequences to `out`, and returns the index after it.
fn skip_escape(bytes: &[u8], index: usize, out: &mut Vec<u8>) -> usize {
    if index + 1 >= bytes.len() {
        return bytes.len();
    }
    match bytes[index + 1] {
        b'[' => {
            let (end, final_byte) = scan_csi(bytes, index + 2);
            if final_byte == Some(b'm')
                && is_sgr_params(&bytes[index + 2..end.saturating_sub(1).max(index + 2)])
            {
                out.extend_from_slice(&bytes[index..end]);
            }
            end
        }
        b']' | b'P' | b'_' | b'^' | b'X' => skip_string(bytes, index + 2),
        _ => index + 2,
    }
}

/// Returns the index after a CSI sequence whose parameters start at `index`,
/// and its final byte when the sequence is terminated.
fn scan_csi(bytes: &[u8], mut index: usize) -> (usize, Option<u8>) {
    while index < bytes.len() {
        let byte = bytes[index];
        if (0x40..=0x7e).contains(&byte) {
            return (index + 1, Some(byte));
        }
        if !(0x20..=0x7e).contains(&byte) {
            return (index, None);
        }
        index += 1;
    }
    (bytes.len(), None)
}

fn is_sgr_params(params: &[u8]) -> bool {
    params
        .iter()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b';' | b':'))
}

/// Skips a control string up to BEL or ST (`ESC \` or U+009C).
fn skip_string(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() {
        if bytes[index] == 0x07 {
            return index + 1;
        }
        if bytes[index] == 0x1b && index + 1 < bytes.len() && bytes[index + 1] == b'\\' {
            return index + 2;
        }
        if bytes[index] == 0xc2 && index + 1 < bytes.len() && bytes[index + 1] == 0x9c {
            return index + 2;
        }
        index += 1;
    }
    bytes.len()
}

fn skip_c1_string(bytes: &[u8], index: usize, csi: bool) -> usize {
    if csi {
        scan_csi(bytes, index).0
    } else {
        skip_string(bytes, index)
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize_terminal;

    // Mirrors TestSanitizeTerminal (pkg/runner/log_sanitize_test.go:11-38
    // @9ae6f10).
    #[test]
    fn sanitizes_control_sequences_like_go() {
        let cases: &[(&str, &str)] = &[
            ("plain text", "plain text"),
            ("tab\there\r", "tab\there\r"),
            (
                "unicode \u{2713} \u{e9} \u{a3}",
                "unicode \u{2713} \u{e9} \u{a3}",
            ),
            ("\u{1b}[31mred\u{1b}[0m", "\u{1b}[31mred\u{1b}[0m"),
            (
                "\u{1b}[1;38;5;208mbold\u{1b}[m",
                "\u{1b}[1;38;5;208mbold\u{1b}[m",
            ),
            ("\u{1b}]0;pwned title\u{7}after", "after"),
            (
                "\u{1b}]8;;https://evil.test\u{1b}\\link\u{1b}]8;;\u{1b}\\",
                "link",
            ),
            ("\u{1b}]52;c;ZXZpbA==\u{7}clip", "clip"),
            ("\u{1b}P+q544e\u{1b}\\dcs", "dcs"),
            ("\u{1b}_apc\u{1b}\\x", "x"),
            ("\u{1b}[2J\u{1b}[Hcleared", "cleared"),
            ("\u{1b}[1Aup", "up"),
            ("\u{1b}[?1049hsecret", "secret"),
            ("bell\u{7} bs\u{8} nul\u{0}", "bell bs nul"),
            ("\u{1b}creset", "reset"),
            ("\u{9b}2Jc1", "c1"),
            ("\u{9d}0;title\u{9c}after", "after"),
            ("\u{85}nel", "nel"),
            ("trailing\u{1b}", "trailing"),
            ("\u{1b}[31", ""),
            ("\u{1b}]0;unterminated", ""),
            ("del\u{7f}", "del"),
        ];
        for (input, want) in cases {
            assert_eq!(sanitize_terminal(input), *want, "{input:?}");
        }
    }
}
