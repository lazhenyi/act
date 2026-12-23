//! YAML parsing primitives shared by workflow and action decoding.
//!
//! This module wraps `saphyr-parser` (YAML 1.2 events) with the same anchor
//! and merge-key semantics Go's `yaml.v3` exposes, while keeping values in an
//! owned [`RawValue`] tree. It performs no file or network I/O.

mod anchors;
pub(crate) mod ast;
mod parser;
mod value;

pub(crate) use anchors::resolve_aliases;
pub(crate) use parser::parse_ast;
pub use value::RawValue;
pub(crate) use value::value_from_ast;

/// Errors raised while parsing YAML syntax, aliases, or raw values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum YamlError {
    /// The input is not syntactically valid YAML.
    #[error("failed to parse YAML: {0}")]
    Syntax(String),
    /// The input contains no YAML document (for example an empty file).
    #[error("YAML document is empty")]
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
