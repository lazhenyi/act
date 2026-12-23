//! Query-string parsing, URL escaping, and Go-compatible time formatting.

use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDateTime, TimeZone, Timelike, Utc};

/// Parses a URL query string like Go's `url.ParseQuery`, preserving pair
/// order and skipping malformed percent escapes.
pub(crate) fn parse_query(raw: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    if raw.is_empty() {
        return pairs;
    }
    for part in raw.split('&') {
        if part.is_empty() {
            continue;
        }
        let (key, value) = match part.split_once('=') {
            Some((key, value)) => (key, value),
            None => (part, ""),
        };
        let (Some(key), Some(value)) = (decode_component(key), decode_component(value)) else {
            continue;
        };
        pairs.push((key, value));
    }
    pairs
}

/// Returns the first value for `key`, mirroring `url.Values.Get`.
pub(crate) fn query_get(pairs: &[(String, String)], key: &str) -> String {
    pairs
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

/// Returns the first value of `key` from a URI query string.
pub(crate) fn uri_query_get(uri: &axum::http::Uri, key: &str) -> String {
    let pairs = parse_query(uri.query().unwrap_or(""));
    query_get(&pairs, key)
}

fn decode_component(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' => {
                let high = hex_value(*bytes.get(index + 1)?)?;
                let low = hex_value(*bytes.get(index + 2)?)?;
                out.push((high << 4) | low);
                index += 3;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Escapes `input` like Go's `url.QueryEscape`.
pub(crate) fn query_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Formats `now` with Go layout `"2006-01-02 15:04:05.999999999 -0700 MST"`.
///
/// Mirrors `buildArtifactURL` (`pkg/artifacts/artifacts_v4.go:252-257
/// @9ae6f10`): the expiry is emitted in the local timezone with trimmed
/// fractional seconds and offset. The zone abbreviation is omitted when the
/// host library does not expose one.
pub(crate) fn format_go_expiry(now: DateTime<Local>) -> String {
    let offset_seconds = now.offset().local_minus_utc();
    let sign = if offset_seconds < 0 { '-' } else { '+' };
    let absolute = offset_seconds.abs();
    let hours = absolute / 3600;
    let minutes = (absolute % 3600) / 60;
    let nanos = now.timestamp_subsec_nanos();
    let fraction = if nanos == 0 {
        String::new()
    } else {
        let raw = format!("{nanos:09}");
        format!(".{}", raw.trim_end_matches('0'))
    };
    let zone = now.format("%Z").to_string();
    let zone = if zone.trim().is_empty() {
        String::new()
    } else {
        format!(" {}", zone.trim())
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}{} {}{:02}{:02}{}",
        now.year(),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        fraction,
        sign,
        hours,
        minutes,
        zone
    )
}

/// Parses the expiry string emitted by [`format_go_expiry`].
///
/// Returns `None` for malformed values so signature verification fails
/// closed.
pub(crate) fn parse_go_expiry(input: &str) -> Option<DateTime<Utc>> {
    let mut parts = input.split_whitespace();
    let date = parts.next()?;
    let time = parts.next()?;
    let offset = parts.next()?;
    let naive =
        NaiveDateTime::parse_from_str(&format!("{date} {time}"), "%Y-%m-%d %H:%M:%S%.f").ok()?;
    let (sign, rest) = match offset.as_bytes().first()? {
        b'+' => (1, &offset[1..]),
        b'-' => (-1, &offset[1..]),
        _ => return None,
    };
    if rest.len() != 4 || !rest.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = rest[0..2].parse().ok()?;
    let minutes: i32 = rest[2..4].parse().ok()?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    let offset = FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))?;
    let fixed = offset.from_local_datetime(&naive).single()?;
    Some(fixed.with_timezone(&Utc))
}

/// Trims a single trailing `/`, mirroring Go's `strings.TrimSuffix(value, "/")`.
pub(crate) fn trim_one_trailing_slash(value: &str) -> &str {
    value.strip_suffix('/').unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_escape_matches_go_rules() {
        assert_eq!(query_escape("a b"), "a+b");
        assert_eq!(query_escape("a/b=c"), "a%2Fb%3Dc");
        assert_eq!(query_escape("-_.~"), "-_.~");
    }

    #[test]
    fn parse_query_decodes_plus_and_percent() {
        let pairs = parse_query("itemPath=art%2Ffile+name&x=1&bare");
        assert_eq!(query_get(&pairs, "itemPath"), "art/file name");
        assert_eq!(query_get(&pairs, "x"), "1");
        assert_eq!(query_get(&pairs, "bare"), "");
        assert_eq!(query_get(&pairs, "missing"), "");
    }

    #[test]
    fn go_expiry_round_trips() {
        let now = Local::now();
        let formatted = format_go_expiry(now);
        let parsed = parse_go_expiry(&formatted).expect("parse expiry");
        assert_eq!(parsed.timestamp(), now.timestamp());
    }

    #[test]
    fn go_expiry_parses_non_utc_offsets() {
        let parsed = parse_go_expiry("2024-01-23 21:48:37.20833956 +0100 CET").expect("parse");
        assert_eq!(parsed.timestamp(), 1_706_042_917);
    }
}
