//! Secret and mask redaction for log text.

use std::collections::HashSet;

/// Replaces every occurrence of a secret or registered mask with `***`.
///
/// Values are deduplicated across both slices, empty strings are skipped,
/// longer values are preferred over shorter ones (equal lengths fall back to
/// lexicographic order), and the message is scanned once so a short value
/// nested inside a longer one cannot be replaced first.
pub fn mask_values(message: &str, secrets: &[String], masks: &[String]) -> String {
    let mut values: Vec<&str> = Vec::with_capacity(secrets.len() + masks.len());
    let mut seen: HashSet<&str> = HashSet::with_capacity(secrets.len() + masks.len());
    for group in [secrets, masks] {
        for value in group {
            if value.is_empty() {
                continue;
            }
            if seen.insert(value.as_str()) {
                values.push(value.as_str());
            }
        }
    }
    values.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    if values.is_empty() {
        return message.to_owned();
    }
    let mut out = String::with_capacity(message.len());
    let mut index = 0;
    while index < message.len() {
        let rest = &message[index..];
        if let Some(value) = values.iter().find(|value| rest.starts_with(**value)) {
            out.push_str("***");
            index += value.len();
        } else {
            let Some(ch) = rest.chars().next() else {
                break;
            };
            out.push(ch);
            index += ch.len_utf8();
        }
    }
    out
}

/// Recursively replaces secrets and masks in every string inside `value`.
///
/// Object keys are treated as structural and left unchanged; string values in
/// objects and arrays are masked with [`mask_values`].
pub fn mask_json_value(value: &mut serde_json::Value, secrets: &[String], masks: &[String]) {
    match value {
        serde_json::Value::String(text) => *text = mask_values(text, secrets, masks),
        serde_json::Value::Array(items) => {
            for item in items {
                mask_json_value(item, secrets, masks);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                mask_json_value(item, secrets, masks);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{mask_json_value, mask_values};

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| (*v).to_owned()).collect()
    }

    #[test]
    fn prefers_longer_values_over_nested_shorter_ones() {
        let secrets = strings(&["abc", "abcdef"]);
        assert_eq!(mask_values("abcdef and abc", &secrets, &[]), "*** and ***");
    }

    #[test]
    fn replaces_with_triple_stars() {
        assert_eq!(
            mask_values("token=supersecret!", &strings(&["supersecret"]), &[]),
            "token=***!"
        );
    }

    #[test]
    fn skips_empty_values() {
        let secrets = strings(&["", "x"]);
        assert_eq!(mask_values("axb", &secrets, &[]), "a***b");
        assert_eq!(mask_values("plain", &strings(&[""]), &[]), "plain");
    }

    #[test]
    fn deduplicates_secrets_and_masks() {
        let secrets = strings(&["dup", "dup"]);
        let masks = strings(&["dup", "other"]);
        assert_eq!(mask_values("dup-other", &secrets, &masks), "***-***");
    }

    #[test]
    fn equal_length_values_use_lexicographic_order() {
        // "ab" sorts before "bc", so at position 0 it wins and "***" is
        // emitted without rescanning the replaced text.
        let values = strings(&["bc", "ab"]);
        assert_eq!(mask_values("abc", &values, &[]), "***c");
    }

    #[test]
    fn merges_masks_with_secrets() {
        let secrets = strings(&["s3cr3t"]);
        let masks = strings(&["::add-mask::"]);
        assert_eq!(
            mask_values("s3cr3t ::add-mask::x", &secrets, &masks),
            "*** ***x"
        );
    }

    #[test]
    fn replacement_output_is_not_rescanned() {
        let secrets = strings(&["abc", "***"]);
        assert_eq!(mask_values("abc", &secrets, &[]), "***");
    }

    #[test]
    fn leaves_unicode_text_intact() {
        let secrets = strings(&["秘密"]);
        assert_eq!(mask_values("值:秘密!", &secrets, &[]), "值:***!");
    }

    #[test]
    fn masks_nested_json_string_values() {
        let secrets = strings(&["s3cr3t"]);
        let mut value = serde_json::json!({
            "text": "token s3cr3t",
            "nested": ["s3cr3t", 1, true],
            "object": {"k": "s3cr3t!"},
        });
        mask_json_value(&mut value, &secrets, &[]);
        assert_eq!(value["text"], "token ***");
        assert_eq!(value["nested"][0], "***");
        assert_eq!(value["object"]["k"], "***!");
    }
}
