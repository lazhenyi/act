//! JSON encoding and decoding compatible with Go's `encoding/json` where the
//! expression functions `toJSON` and `fromJSON` expose it.
//!
//! Encoding is hand-written because Go's `json.MarshalIndent(value, "", "  ")`
//! differs from `serde_json::to_string_pretty` in three observable ways:
//! map keys are sorted, HTML characters `<`, `>`, `&` (and U+2028/U+2029) are
//! escaped, and floats use Go's shortest `strconv` form with `e` notation only
//! below `1e-6` or at/above `1e21`. Decoding uses `serde_json` and translates
//! its diagnostics to Go's `encoding/json` wording for the common cases.

use std::collections::BTreeMap;

use crate::value::Value;

/// Serializes `value` like Go `json.MarshalIndent(value, "", "  ")`.
///
/// # Errors
/// Returns the Go error text (`json: unsupported value: NaN` and similar) for
/// non-finite floats, which `encoding/json` also rejects.
pub(crate) fn to_json_indent(value: &Value) -> Result<String, String> {
    let mut out = String::new();
    write_value(value, 0, &mut out)?;
    Ok(out)
}

fn push_indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn write_value(value: &Value, depth: usize, out: &mut String) -> Result<(), String> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Int(int) => out.push_str(&int.to_string()),
        Value::Float(float) => out.push_str(&format_json_float(*float)?),
        Value::String(string) => write_json_string(string, out),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return Ok(());
            }
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                push_indent(out, depth + 1);
                write_value(item, depth + 1, out)?;
                if index + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, depth);
            out.push(']');
        }
        Value::Object(entries) => {
            write_entries(entries.iter(), depth, out)?;
        }
        Value::Struct { fields, .. } => {
            write_entries(fields.iter().map(|(k, v)| (k, v)), depth, out)?;
        }
        // Go's encoding/json dereferences pointers and encodes a nil pointer
        // as `null`.
        Value::Pointer {
            target: Some(target),
            ..
        } => write_value(target, depth, out)?,
        Value::Pointer { target: None, .. } => out.push_str("null"),
    }
    Ok(())
}

fn write_entries<'a>(
    entries: impl ExactSizeIterator<Item = (&'a String, &'a Value)> + Clone,
    depth: usize,
    out: &mut String,
) -> Result<(), String> {
    if entries.len() == 0 {
        out.push_str("{}");
        return Ok(());
    }
    out.push_str("{\n");
    let len = entries.len();
    for (index, (key, value)) in entries.enumerate() {
        push_indent(out, depth + 1);
        write_json_string(key, out);
        out.push_str(": ");
        write_value(value, depth + 1, out)?;
        if index + 1 < len {
            out.push(',');
        }
        out.push('\n');
    }
    push_indent(out, depth);
    out.push('}');
    Ok(())
}

/// Escapes a JSON string the way Go's `encoding/json` does with HTML escaping
/// enabled: control characters use Go's short forms or `\u00xx`, and `<`, `>`,
/// `&`, U+2028, U+2029 are escaped.
fn write_json_string(string: &str, out: &mut String) {
    out.push('"');
    for ch in string.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            ch if (ch as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

/// Formats a float the way Go's `encoding/json` does (see `floatEncoder` in
/// `encoding/json/encode.go`): shortest round-trip digits, `f` notation for
/// magnitudes in `[1e-6, 1e21)`, `e` notation outside with a signed exponent
/// and no leading zero on negative exponents shorter than three digits.
fn format_json_float(f: f64) -> Result<String, String> {
    if f.is_nan() {
        return Err("json: unsupported value: NaN".to_string());
    }
    if f.is_infinite() {
        return Err(format!(
            "json: unsupported value: {}",
            if f > 0.0 { "+Inf" } else { "-Inf" }
        ));
    }
    let abs = f.abs();
    if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
        // Rust's `{:e}` prints the shortest round-trip digits, e.g. `1e-7`,
        // `1.5e21`. Go prints `1e-7` (after stripping the zero of `e-07`) and
        // `1e+21`, so only the exponent sign needs to be supplied.
        let rendered = format!("{f:e}");
        if let Some((mantissa, exponent)) = rendered.split_once('e') {
            let value: i32 = exponent.parse().unwrap_or(0);
            let sign = if value < 0 { '-' } else { '+' };
            return Ok(format!("{mantissa}e{sign}{}", value.unsigned_abs()));
        }
        return Ok(rendered);
    }
    Ok(format!("{f}"))
}

/// Parses JSON the way `fromJSON` does: numbers become [`Value::Float`]
/// because Go unmarshals into `interface{}` and therefore `float64`.
///
/// # Errors
/// Returns a Go-style `encoding/json` diagnostic (without the `Invalid JSON: `
/// prefix that `fromJSON` adds).
pub(crate) fn parse_json(input: &str) -> Result<Value, String> {
    match serde_json::from_str::<serde_json::Value>(input) {
        Ok(value) => Ok(convert_serde_value(value)),
        Err(err) => Err(go_json_error(input, &err)),
    }
}

fn convert_serde_value(value: serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(flag) => Value::Bool(flag),
        serde_json::Value::Number(number) => Value::Float(number.as_f64().unwrap_or(f64::NAN)),
        serde_json::Value::String(string) => Value::String(string),
        serde_json::Value::Array(items) => {
            Value::Array(items.into_iter().map(convert_serde_value).collect())
        }
        serde_json::Value::Object(entries) => {
            let mut map = BTreeMap::new();
            for (key, item) in entries {
                map.insert(key, convert_serde_value(item));
            }
            Value::Object(map)
        }
    }
}

/// Translates the common `serde_json` syntax errors into the text Go's
/// `encoding/json` produces. Exotic diagnostics fall back to serde's message
/// without the position suffix so callers still get a stable `Invalid JSON: `
/// error.
fn go_json_error(input: &str, err: &serde_json::Error) -> String {
    let message = err.to_string();
    let suffix_start = message.rfind(" at line ").unwrap_or(message.len());
    let base = &message[..suffix_start];

    if base.starts_with("EOF while parsing") {
        return "unexpected end of JSON input".to_string();
    }

    if base.starts_with("number out of range") {
        let token: String = input
            .trim()
            .chars()
            .take_while(|ch| matches!(ch, '0'..='9' | '-' | '+' | '.' | 'e' | 'E'))
            .collect();
        return format!("json: cannot unmarshal number {token} into Go value of type float64");
    }

    let position_char = char_at(input, err.line(), err.column());

    if base.starts_with("trailing characters")
        && let Some(ch) = position_char
    {
        return format!(
            "invalid character '{}' after top-level value",
            escape_go_char(ch)
        );
    }

    if base.starts_with("expected value") || base.starts_with("trailing comma") {
        if let Some(ch) = position_char {
            if base.starts_with("trailing comma") && ch == '}' {
                return format!(
                    "invalid character '{}' looking for beginning of object key string",
                    escape_go_char(ch)
                );
            }
            return format!(
                "invalid character '{}' looking for beginning of value",
                escape_go_char(ch)
            );
        }
        if base.starts_with("trailing comma") {
            return "unexpected end of JSON input".to_string();
        }
    }

    if base.starts_with("key must be a string")
        && let Some(ch) = position_char
    {
        return format!(
            "invalid character '{}' looking for beginning of object key string",
            escape_go_char(ch)
        );
    }

    if base.starts_with("expected `:`")
        && let Some(ch) = position_char
    {
        return format!(
            "invalid character '{}' after object key",
            escape_go_char(ch)
        );
    }

    if base.starts_with("expected ident") {
        // Go treats a truncated literal at end of input as unexpected end.
        if position_char.is_none() {
            return "unexpected end of JSON input".to_string();
        }
    }

    base.to_string()
}

fn char_at(input: &str, line: usize, column: usize) -> Option<char> {
    let line_text = input.split('\n').nth(line.saturating_sub(1))?;
    // serde_json columns are 1-based counts of bytes/chars within the line.
    line_text.chars().nth(column.checked_sub(1)?)
}

fn escape_go_char(ch: char) -> String {
    match ch {
        '\n' => "\\n".to_string(),
        '\r' => "\\r".to_string(),
        '\t' => "\\t".to_string(),
        '\'' => "\\'".to_string(),
        '\\' => "\\\\".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_rendering_matches_go_json() {
        assert_eq!(format_json_float(1.5).unwrap(), "1.5");
        assert_eq!(format_json_float(0.000001).unwrap(), "0.000001");
        assert_eq!(format_json_float(1e-7).unwrap(), "1e-7");
        assert_eq!(format_json_float(1e20).unwrap(), "100000000000000000000");
        assert_eq!(format_json_float(1e21).unwrap(), "1e+21");
        assert_eq!(format_json_float(1.5e21).unwrap(), "1.5e+21");
        assert_eq!(
            format_json_float(12345678901234567890.0).unwrap(),
            "12345678901234567000"
        );
        assert_eq!(format_json_float(-0.0).unwrap(), "-0");
        assert_eq!(
            format_json_float(f64::NAN).unwrap_err(),
            "json: unsupported value: NaN"
        );
        assert_eq!(
            format_json_float(f64::INFINITY).unwrap_err(),
            "json: unsupported value: +Inf"
        );
    }

    #[test]
    fn string_escaping_matches_go_json() {
        let mut out = String::new();
        write_json_string("a<b>&\t\u{0001}\"\\\u{2028}", &mut out);
        assert_eq!(out, "\"a\\u003cb\\u003e\\u0026\\t\\u0001\\\"\\\\\\u2028\"");
    }
}
