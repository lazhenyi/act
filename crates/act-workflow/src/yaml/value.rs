//! Owned YAML value representation preserved on the model raw fields.

use super::YamlError;
use super::ast::{Ast, NodeId, NodeKind};
use saphyr_parser::ScalarStyle;

const MAX_VALUE_DEPTH: usize = 256;

/// Owned YAML value that keeps scalar kinds, ordering, and nested shapes.
///
/// Raw fields such as `on`, `if`, `env`, `matrix`, and `secrets` keep this
/// representation so expression strings (`${{ ... }}`) and non-string scalars
/// are not flattened or coerced before later stages inspect them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RawValue {
    /// YAML null (including missing nodes).
    #[default]
    Null,
    /// YAML boolean scalar.
    Bool(bool),
    /// YAML numeric scalar keeping its source lexeme (for example `5.4`).
    Number(String),
    /// YAML string scalar.
    String(String),
    /// YAML sequence preserving item order.
    Sequence(Vec<RawValue>),
    /// YAML mapping preserving key order; duplicate keys are rejected on parse.
    Mapping(Vec<(String, RawValue)>),
}

impl RawValue {
    /// Looks up a mapping entry by key; non-mappings return `None`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&RawValue> {
        match self {
            Self::Mapping(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Returns true when the value is YAML null.
    #[must_use]
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

/// Converts a parsed arena node into an owned value, dereferencing aliases.
pub(crate) fn value_from_ast(ast: &Ast, root: NodeId) -> Result<RawValue, YamlError> {
    convert(ast, root, 0)
}

fn convert(ast: &Ast, id: NodeId, depth: usize) -> Result<RawValue, YamlError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(YamlError::DepthExceeded);
    }
    let node = ast.node(id);
    match &node.kind {
        NodeKind::Alias(Some(target)) => convert(ast, *target, depth + 1),
        NodeKind::Alias(None) => Err(YamlError::UnresolvedAlias),
        NodeKind::Scalar { value, style } => {
            Ok(classify_scalar(value, *style, node.tag.as_deref()))
        }
        NodeKind::Sequence(items) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(convert(ast, *item, depth + 1)?);
            }
            Ok(RawValue::Sequence(values))
        }
        NodeKind::Mapping(pairs) => convert_mapping(ast, pairs, depth),
    }
}

fn convert_mapping(
    ast: &Ast,
    pairs: &[(NodeId, NodeId)],
    depth: usize,
) -> Result<RawValue, YamlError> {
    let mut merged: Vec<(String, RawValue)> = Vec::new();
    let mut explicit: Vec<(String, RawValue)> = Vec::new();

    for (key_id, value_id) in pairs {
        let key_node = ast.node(*key_id);
        let is_merge = key_node.tag.as_deref() == Some("!!merge")
            || matches!(
                &key_node.kind,
                NodeKind::Scalar { value, style }
                    if *style == ScalarStyle::Plain && value == "<<"
            );
        let value = convert(ast, *value_id, depth + 1)?;
        if is_merge {
            merge_into(&mut merged, value)?;
        } else {
            let key = key_string(ast, *key_id, depth + 1)?;
            if explicit.iter().any(|(existing, _)| *existing == key) {
                return Err(YamlError::DuplicateKey(key));
            }
            explicit.push((key, value));
        }
    }

    for (key, value) in explicit {
        if let Some(existing) = merged.iter_mut().find(|(candidate, _)| *candidate == key) {
            existing.1 = value;
        } else {
            merged.push((key, value));
        }
    }
    Ok(RawValue::Mapping(merged))
}

// YAML 1.2 merge-key semantics: sequence sources merge left to right (earlier
// wins) and explicit keys override every merged entry.
fn merge_into(target: &mut Vec<(String, RawValue)>, value: RawValue) -> Result<(), YamlError> {
    match value {
        RawValue::Mapping(entries) => {
            merge_entries(target, entries);
            Ok(())
        }
        RawValue::Sequence(items) => {
            for item in items {
                match item {
                    RawValue::Mapping(entries) => merge_entries(target, entries),
                    _ => return Err(YamlError::InvalidMerge),
                }
            }
            Ok(())
        }
        _ => Err(YamlError::InvalidMerge),
    }
}

fn merge_entries(target: &mut Vec<(String, RawValue)>, source: Vec<(String, RawValue)>) {
    // Earlier merge sources win, and explicit keys are overlaid later.
    for (key, value) in source {
        if !target.iter().any(|(existing, _)| *existing == key) {
            target.push((key, value));
        }
    }
}

fn key_string(ast: &Ast, id: NodeId, depth: usize) -> Result<String, YamlError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(YamlError::DepthExceeded);
    }
    let node = ast.node(id);
    match &node.kind {
        NodeKind::Scalar { value, style } => {
            match classify_scalar(value, *style, node.tag.as_deref()) {
                RawValue::Null => Ok(String::new()),
                RawValue::Bool(flag) => Ok(flag.to_string()),
                RawValue::Number(number) => Ok(number),
                RawValue::String(text) => Ok(text),
                RawValue::Sequence(_) | RawValue::Mapping(_) => Err(YamlError::NonScalarKey),
            }
        }
        NodeKind::Alias(Some(target)) => key_string(ast, *target, depth + 1),
        NodeKind::Alias(None) => Err(YamlError::UnresolvedAlias),
        NodeKind::Sequence(_) | NodeKind::Mapping(_) => Err(YamlError::NonScalarKey),
    }
}

fn classify_scalar(value: &str, style: ScalarStyle, tag: Option<&str>) -> RawValue {
    if let Some(tag) = tag {
        return match tag {
            "!!str" | "!!merge" => RawValue::String(value.to_string()),
            "!!null" => RawValue::Null,
            "!!bool" => match value {
                "true" | "True" | "TRUE" => RawValue::Bool(true),
                _ => RawValue::Bool(false),
            },
            "!!int" | "!!float" => RawValue::Number(value.to_string()),
            _ => RawValue::String(value.to_string()),
        };
    }
    if style != ScalarStyle::Plain {
        return RawValue::String(value.to_string());
    }
    match value {
        "" | "~" | "null" | "Null" | "NULL" => RawValue::Null,
        "true" | "True" | "TRUE" => RawValue::Bool(true),
        "false" | "False" | "FALSE" => RawValue::Bool(false),
        other if is_yaml_number(other) => RawValue::Number(other.to_string()),
        other => RawValue::String(other.to_string()),
    }
}

fn is_yaml_number(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if matches!(lower.as_str(), ".inf" | "+.inf" | "-.inf" | ".nan") {
        return true;
    }
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    if let Some(hex) = unsigned
        .strip_prefix("0x")
        .or_else(|| unsigned.strip_prefix("0X"))
    {
        return !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit() || c == '_');
    }
    if let Some(octal) = unsigned
        .strip_prefix("0o")
        .or_else(|| unsigned.strip_prefix("0O"))
    {
        return !octal.is_empty() && octal.chars().all(|c| matches!(c, '0'..='7' | '_'));
    }
    if unsigned.is_empty()
        || !unsigned
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-' | '_'))
        || !unsigned.chars().any(|c| c.is_ascii_digit())
    {
        return false;
    }
    let cleaned: String = unsigned.chars().filter(|&c| c != '_').collect();
    cleaned.parse::<i64>().is_ok() || cleaned.parse::<f64>().is_ok()
}
