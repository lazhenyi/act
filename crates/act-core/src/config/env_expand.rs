//! Environment-variable expansion with Go `os.ExpandEnv` semantics.

/// Expands `$VAR` and `${VAR}` references in `input` through `lookup`.
///
/// Undefined variables expand to the empty string. Malformed references
/// (`${` without a closing brace, or `${}`) are consumed without output, while
/// a `$` not followed by a variable name is kept verbatim.
///
/// Mirrors Go's `os.Expand` / `os.ExpandEnv` (`os/env.go`) @9ae6f10: shell
/// special variables such as `$1` consume one character, and plain names are
/// ASCII alphanumerics plus underscore.
pub fn expand_env<F>(input: &str, lookup: &F) -> String
where
    F: Fn(&str) -> Option<String> + ?Sized,
{
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len().saturating_add(16));
    let mut segment_start = 0;
    let mut j = 0;
    while j < bytes.len() {
        if bytes[j] == b'$' && j + 1 < bytes.len() {
            out.push_str(&input[segment_start..j]);
            let (name, consumed) = shell_name(&bytes[j + 1..]);
            if name.is_empty() && consumed > 0 {
                // Invalid syntax: consume the characters without output.
            } else if name.is_empty() {
                out.push('$');
            } else {
                out.push_str(&lookup(name).unwrap_or_default());
            }
            j += consumed;
            segment_start = j + 1;
        }
        j += 1;
    }
    out.push_str(&input[segment_start..]);
    out
}

fn shell_name(s: &[u8]) -> (&str, usize) {
    if s.is_empty() {
        return ("", 0);
    }
    if s[0] == b'{' {
        if s.len() > 2 && is_shell_special_var(s[1]) && s[2] == b'}' {
            return (ascii_str(&s[1..2]), 3);
        }
        for (index, byte) in s.iter().enumerate().skip(1) {
            if *byte == b'}' {
                if index == 1 {
                    // Bad syntax: eat "${}".
                    return ("", 2);
                }
                // Both delimiters are ASCII, so the slice is valid UTF-8.
                return (std::str::from_utf8(&s[1..index]).unwrap_or(""), index + 1);
            }
        }
        // Bad syntax: eat "${".
        return ("", 1);
    }
    if is_shell_special_var(s[0]) {
        return (ascii_str(&s[0..1]), 1);
    }
    let mut end = 0;
    while end < s.len() && is_alpha_num(s[end]) {
        end += 1;
    }
    (ascii_str(&s[..end]), end)
}

fn ascii_str(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap_or("")
}

fn is_shell_special_var(byte: u8) -> bool {
    matches!(
        byte,
        b'*' | b'#' | b'$' | b'@' | b'!' | b'?' | b'-' | b'0'..=b'9'
    )
}

fn is_alpha_num(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphanumeric()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::expand_env;

    fn expand(input: &str, pairs: &[(&str, &str)]) -> String {
        let env: HashMap<&str, &str> = pairs.iter().copied().collect();
        expand_env(input, &|name| env.get(name).map(|v| (*v).to_owned()))
    }

    #[test]
    fn expands_braced_and_unbraced_names() {
        assert_eq!(
            expand("--env FOO=prefix/${FOO}/suffix", &[("FOO", "foo")]),
            "--env FOO=prefix/foo/suffix"
        );
        assert_eq!(
            expand("$FAKEPWD/.artifacts", &[("FAKEPWD", "/fake/test/pwd")]),
            "/fake/test/pwd/.artifacts"
        );
        assert_eq!(
            expand("$FOO_BAR-${BAZ}", &[("FOO_BAR", "a"), ("BAZ", "b")]),
            "a-b"
        );
    }

    #[test]
    fn undefined_variables_expand_to_empty() {
        assert_eq!(expand("a${MISSING}b$ALSO_MISSING", &[]), "ab");
    }

    #[test]
    fn leaves_plain_dollar_and_eats_malformed_braces() {
        assert_eq!(expand("price $ 5", &[]), "price $ 5");
        assert_eq!(expand("cost $", &[]), "cost $");
        assert_eq!(expand("x${}y", &[]), "xy");
        // Go eats the "${" pair and leaves the unterminated name behind.
        assert_eq!(expand("x${FOO", &[]), "xFOO");
        assert_eq!(expand("x${", &[]), "x");
        assert_eq!(expand("x$$y", &[("$", "d")]), "xdy");
    }

    #[test]
    fn consumes_single_character_special_variables() {
        assert_eq!(expand("$1-$?", &[("1", "one"), ("?", "q")]), "one-q");
        assert_eq!(expand("${1}x", &[("1", "one")]), "onex");
    }
}
