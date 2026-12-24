//! YAML parsing primitives shared by workflow and action decoding.
//!
//! This module wraps `saphyr-parser` (YAML 1.2 events) with anchor and
//! merge-key semantics, while keeping values in an owned [`RawValue`] tree. It
//! performs no file or network I/O.

mod anchors;
pub(crate) mod ast;
mod parser;
mod value;

pub(crate) use anchors::resolve_aliases;
pub(crate) use parser::parse_ast;
pub use value::RawValue;
pub(crate) use value::value_from_ast;

/// Parses a YAML document into an owned [`RawValue`] tree.
///
/// An empty document yields [`RawValue::Null`]. Anchors, aliases, and merge
/// keys are resolved before the value is returned.
///
/// # Errors
///
/// Returns [`YamlError`] when the YAML is malformed, aliases fail to resolve,
/// or nesting exceeds the supported depth.
pub fn parse_yaml_value(input: &str) -> Result<RawValue, YamlError> {
    let (ast, root) = match parse_ast(input) {
        Ok(parsed) => parsed,
        Err(YamlError::EmptyDocument) => return Ok(RawValue::Null),
        Err(error) => return Err(error),
    };
    resolve_aliases(&ast, root)?;
    value_from_ast(&ast, root)
}

/// Parses a YAML mapping of scalar values into a string map.
///
/// An empty document yields an empty map, keys keep their scalar text, scalar
/// values convert to their source text, and non-mapping roots or nested
/// collections are rejected.
///
/// # Errors
///
/// Returns [`YamlError`] when the YAML is malformed, aliases fail to resolve,
/// or the document is not a string map.
pub fn parse_string_map_yaml(
    input: &str,
) -> Result<std::collections::BTreeMap<String, String>, YamlError> {
    let (ast, root) = match parse_ast(input) {
        Ok(parsed) => parsed,
        Err(YamlError::EmptyDocument) => return Ok(std::collections::BTreeMap::new()),
        Err(error) => return Err(error),
    };
    resolve_aliases(&ast, root)?;
    let value = value_from_ast(&ast, root)?;
    match value {
        RawValue::Null => Ok(std::collections::BTreeMap::new()),
        RawValue::Mapping(entries) => {
            let mut out = std::collections::BTreeMap::new();
            for (key, value) in entries {
                let text = match value {
                    RawValue::String(text) | RawValue::Number(text) => text,
                    RawValue::Bool(flag) => flag.to_string(),
                    RawValue::Null => String::new(),
                    RawValue::Sequence(_) | RawValue::Mapping(_) => {
                        return Err(YamlError::Syntax(
                            "cannot unmarshal collection into string".to_owned(),
                        ));
                    }
                };
                out.insert(key, text);
            }
            Ok(out)
        }
        _ => Err(YamlError::Syntax(
            "cannot unmarshal non-mapping into string map".to_owned(),
        )),
    }
}

/// Errors raised while parsing YAML syntax, aliases, or raw values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum YamlError {
    /// The input is not syntactically valid YAML.
    #[error("failed to parse YAML: {0}")]
    Syntax(String),
    /// The input contains no YAML document (for example an empty file).
    #[error("EOF")]
    EmptyDocument,
    /// An alias expansion loops back onto itself.
    #[error("circular alias")]
    CircularAlias,
    /// An alias node has no anchored target.
    #[error("unresolved alias node")]
    UnresolvedAlias,
    /// The document or alias graph exceeds the supported nesting depth.
    #[error("YAML nesting exceeds the supported depth")]
    DepthExceeded,
    /// A `<<` merge key holds something other than a mapping or sequence of mappings.
    #[error("map merge requires a mapping or a sequence of mappings")]
    InvalidMerge,
    /// The same explicit key appears twice in one mapping.
    #[error("duplicate mapping key `{0}`")]
    DuplicateKey(String),
    /// A mapping used a non-scalar key.
    #[error("mapping keys must be scalars")]
    NonScalarKey,
}
