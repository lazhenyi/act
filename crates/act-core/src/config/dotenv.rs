//! Dotenv parser matching `github.com/joho/godotenv` v1.5.1 `Read`.
//!
//! Mirrors `parser.go:parseBytes` in godotenv v1.5.1 (the version pinned by
//! the Go reference's `go.mod`): `KEY=VALUE` and YAML-style `KEY: VALUE`
//! assignments, `export` prefixes, full-line comments, trailing ` #`
//! comments on unquoted values, single/double quoted values, escape handling,
//! and `$VAR`/`${VAR}` expansion against values parsed earlier in the same
//! file. It is pure: no filesystem, environment, or clock access.

use std::collections::BTreeMap;
use std::fmt;

/// Error raised while parsing a dotenv file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DotenvError {
    /// A line ended with no key and no remaining input (Go `zero length string`).
    ZeroLength,
    /// A character outside `[A-Za-z0-9_.]` appeared in a variable name.
    UnexpectedCharacter {
        /// Rejected character.
        character: char,
        /// Remaining source near the error.
        near: String,
    },
    /// A quoted value was never closed.
    UnterminatedQuoted {
        /// Text from the opening quote to the end of the line.
        line: String,
    },
}

impl fmt::Display for DotenvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroLength => f.write_str("zero length string"),
            Self::UnexpectedCharacter { character, near } => write!(
                f,
                "unexpected character {:?} in variable name near {:?}",
                character.to_string(),
                near
            ),
            Self::UnterminatedQuoted { line } => {
                write!(f, "unterminated quoted value {line}")
            }
        }
    }
}

impl std::error::Error for DotenvError {}

/// Parses a dotenv document into key/value pairs.
///
/// Mirrors `godotenv.Parse` (`godotenv.go:30-38`, `parser.go:21-45` v1.5.1):
/// later entries overwrite earlier ones and variable references resolve only
/// against keys defined earlier in the same document.
///
/// # Errors
///
/// Returns [`DotenvError`] for an invalid variable name or an unterminated
/// quoted value.
pub fn parse_dotenv(input: &str) -> Result<BTreeMap<String, String>, DotenvError> {
    let normalized = input.replace("\r\n", "\n");
    let chars: Vec<char> = normalized.chars().collect();
    let mut out = BTreeMap::new();
    let mut cutset: &[char] = &chars;
    loop {
        cutset = statement_start(cutset);
        if cutset.is_empty() {
            break;
        }
        let (key, left) = locate_key_name(cutset)?;
        let (value, rest) = extract_var_value(left, &out)?;
        out.insert(key, value);
        cutset = rest;
    }
    Ok(out)
}

fn is_dotenv_space(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{0085}' | '\u{00A0}'
    )
}

fn trim_left_space(chars: &[char]) -> &[char] {
    let mut start = 0;
    while start < chars.len() && is_dotenv_space(chars[start]) {
        start += 1;
    }
    &chars[start..]
}

fn statement_start(src: &[char]) -> &[char] {
    let Some(pos) = src.iter().position(|ch| !ch.is_whitespace()) else {
        return &[];
    };
    let rest = &src[pos..];
    if rest[0] != '#' {
        return rest;
    }
    match rest.iter().position(|ch| *ch == '\n') {
        Some(index) => statement_start(&rest[index..]),
        None => &[],
    }
}

fn locate_key_name(src: &[char]) -> Result<(String, &[char]), DotenvError> {
    if src.is_empty() {
        return Err(DotenvError::ZeroLength);
    }
    let mut src = trim_left_space(src);
    if src.len() >= "export".len() && src[.."export".len()].iter().collect::<String>() == "export" {
        let trimmed = &src["export".len()..];
        if trimmed.first().is_some_and(|ch| is_dotenv_space(*ch)) {
            src = trim_left_space(trimmed);
        }
    }

    let mut key = String::new();
    let mut offset = 0;
    let mut found = false;
    for (index, ch) in src.iter().enumerate() {
        if is_dotenv_space(*ch) {
            continue;
        }
        match ch {
            '=' | ':' => {
                key = src[..index].iter().collect();
                offset = index + 1;
                found = true;
                break;
            }
            '_' => {}
            _ => {
                if ch.is_alphabetic() || ch.is_numeric() || *ch == '.' {
                    continue;
                }
                return Err(DotenvError::UnexpectedCharacter {
                    character: *ch,
                    near: src.iter().collect(),
                });
            }
        }
    }
    let key = key.trim_end_matches(char::is_whitespace).to_owned();
    let start = if found { offset } else { 0 };
    Ok((key, trim_left_space(&src[start..])))
}

fn extract_var_value<'a>(
    src: &'a [char],
    vars: &BTreeMap<String, String>,
) -> Result<(String, &'a [char]), DotenvError> {
    if src.is_empty() {
        return Ok((String::new(), src));
    }
    let quote = src[0];
    if quote == '"' || quote == '\'' {
        if let Some(close) = src
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(index, ch)| (*ch == quote && src[index - 1] != '\\').then_some(index))
        {
            let raw: String = src[..close].iter().collect();
            let mut value = raw
                .trim_start_matches(quote)
                .trim_end_matches(quote)
                .to_owned();
            if quote == '"' {
                value = expand_variables(&expand_escapes(&value), vars);
            }
            return Ok((value, &src[close + 1..]));
        }
        let end = src.iter().position(|ch| *ch == '\n').unwrap_or(src.len());
        return Err(DotenvError::UnterminatedQuoted {
            line: src[..end].iter().collect(),
        });
    }

    let end_of_line = src
        .iter()
        .position(|ch| *ch == '\n' || *ch == '\r')
        .unwrap_or(src.len());
    if end_of_line == 0 {
        return Ok((String::new(), &src[end_of_line..]));
    }
    let line = &src[..end_of_line];
    let mut end_of_var = line.len();
    for index in (0..line.len()).rev() {
        if line[index] == '#' && index > 0 && is_dotenv_space(line[index - 1]) {
            end_of_var = index;
            break;
        }
    }
    let trimmed: String = line[..end_of_var].iter().collect::<String>();
    let trimmed = trimmed.trim_matches(is_dotenv_space).to_owned();
    Ok((expand_variables(&trimmed, vars), &src[end_of_line..]))
}

fn expand_escapes(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut first = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\\' && index + 1 < chars.len() {
            match chars[index + 1] {
                'n' => {
                    first.push('\n');
                    index += 2;
                    continue;
                }
                'r' => {
                    first.push('\r');
                    index += 2;
                    continue;
                }
                next => {
                    first.push('\\');
                    first.push(next);
                    index += 2;
                    continue;
                }
            }
        }
        first.push(chars[index]);
        index += 1;
    }
    let second_chars: Vec<char> = first.chars().collect();
    let mut second = String::new();
    let mut index = 0;
    while index < second_chars.len() {
        if second_chars[index] == '\\'
            && index + 1 < second_chars.len()
            && second_chars[index + 1] != '$'
        {
            second.push(second_chars[index + 1]);
            index += 2;
        } else {
            second.push(second_chars[index]);
            index += 1;
        }
    }
    second
}

// Mirrors expandVariables in godotenv parser.go v1.5.1: a `\\$` escape or
// `$(` form drops the leading character, `${NAME}` and `$NAME` expand from
// keys parsed earlier in the same file, and a bare `$` stays unchanged.
fn expand_variables(input: &str, vars: &BTreeMap<String, String>) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\\' && chars.get(index + 1) == Some(&'$') {
            let start = index;
            let mut cursor = index + 2;
            if chars.get(cursor) == Some(&'(') {
                cursor += 1;
            }
            if chars.get(cursor) == Some(&'{') {
                cursor += 1;
            }
            let name_start = cursor;
            while chars.get(cursor).is_some_and(|ch| is_var_char(*ch)) {
                cursor += 1;
            }
            let _ = &chars[name_start..cursor];
            if chars.get(cursor) == Some(&'}') {
                cursor += 1;
            }
            out.extend(&chars[start + 1..cursor]);
            index = cursor;
            continue;
        }
        if chars[index] == '$' {
            let start = index;
            let mut cursor = index + 1;
            let has_paren = chars.get(cursor) == Some(&'(');
            if has_paren {
                cursor += 1;
            }
            if chars.get(cursor) == Some(&'{') {
                cursor += 1;
            }
            let name_start = cursor;
            while chars.get(cursor).is_some_and(|ch| is_var_char(*ch)) {
                cursor += 1;
            }
            let name: String = chars[name_start..cursor].iter().collect();
            if chars.get(cursor) == Some(&'}') {
                cursor += 1;
            }
            if has_paren {
                out.extend(&chars[start + 1..cursor]);
            } else if name.is_empty() {
                out.extend(&chars[start..cursor]);
            } else if let Some(value) = vars.get(&name) {
                out.push_str(value);
            }
            index = cursor;
            continue;
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn is_var_char(ch: char) -> bool {
    ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_'
}

#[cfg(test)]
mod tests {
    use super::parse_dotenv;

    #[test]
    fn parses_assignments_comments_export_and_overrides() {
        let parsed = parse_dotenv(
            "# comment\n\
             FOO=bar\n\
             export BAZ = hello world \n\
             QUX: yaml-style\n\
             FOO=last\n\
             EMPTY=\n\
             TRAILING=value # trailing comment\n",
        )
        .expect("valid dotenv");
        assert_eq!(parsed.get("FOO").map(String::as_str), Some("last"));
        assert_eq!(parsed.get("BAZ").map(String::as_str), Some("hello world"));
        assert_eq!(parsed.get("QUX").map(String::as_str), Some("yaml-style"));
        assert_eq!(parsed.get("EMPTY").map(String::as_str), Some(""));
        assert_eq!(parsed.get("TRAILING").map(String::as_str), Some("value"));
    }

    #[test]
    fn quotes_and_escapes_match_godotenv() {
        let parsed = parse_dotenv(
            "SINGLE='no $FOO expansion'\n\
             DOUBLE=\"line1\\nline2\"\n\
             ESCAPED=\"say \\\"hi\\\"!\"\n\
             HASH=\"a # b\"\n",
        )
        .expect("valid quoted dotenv");
        assert_eq!(
            parsed.get("SINGLE").map(String::as_str),
            Some("no $FOO expansion")
        );
        assert_eq!(
            parsed.get("DOUBLE").map(String::as_str),
            Some("line1\nline2")
        );
        assert_eq!(
            parsed.get("ESCAPED").map(String::as_str),
            Some("say \"hi\"!")
        );
        assert_eq!(parsed.get("HASH").map(String::as_str), Some("a # b"));
    }

    #[test]
    fn expands_variables_from_earlier_keys_in_same_file() {
        let parsed = parse_dotenv(
            "HOST=example.com\n\
             URL=https://${HOST}/path\n\
             PREFIXED=prefix/${HOST}/suffix\n\
             UNQUOTED=$HOST/x\n\
             UNDEFINED=${MISSING}\n\
             ESCAPED=\\$HOST\n",
        )
        .expect("valid expansion");
        assert_eq!(
            parsed.get("URL").map(String::as_str),
            Some("https://example.com/path")
        );
        assert_eq!(
            parsed.get("PREFIXED").map(String::as_str),
            Some("prefix/example.com/suffix")
        );
        assert_eq!(
            parsed.get("UNQUOTED").map(String::as_str),
            Some("example.com/x")
        );
        // godotenv looks only at the output map, so unknown names expand to "".
        assert_eq!(parsed.get("UNDEFINED").map(String::as_str), Some(""));
        assert_eq!(parsed.get("ESCAPED").map(String::as_str), Some("$HOST"));
    }

    #[test]
    fn handles_crlf_and_unterminated_quotes() {
        let parsed = parse_dotenv("A=1\r\nB=\"x\"\r\n").expect("crlf");
        assert_eq!(parsed.get("A").map(String::as_str), Some("1"));
        assert_eq!(parsed.get("B").map(String::as_str), Some("x"));

        let error = parse_dotenv("A=\"unterminated\nB=1\n").expect_err("must fail");
        assert_eq!(
            error.to_string(),
            "unterminated quoted value \"unterminated"
        );
    }
}
