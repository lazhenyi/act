//! GitHub Actions YAML schema definitions and validator.
//!
//! Mirrors `pkg/schema/schema.go @9ae6f10` and embeds the upstream
//! `workflow_schema.json` and `action_schema.json` assets (`assets/`, copied
//! byte-for-byte from the Go repository at commit `9ae6f10`). Validation runs
//! on the YAML arena AST in [`crate::yaml`] and reuses `act-expr` for
//! actionlint-compatible expression parsing. Everything here is pure: it
//! performs no filesystem, clock, or network access.

use crate::yaml::YamlError;
use crate::yaml::ast::{Ast, Node, NodeId, NodeKind};
use crate::yaml::{parse_ast, resolve_aliases};
use act_expr::{Expr, parse_expression_prefix};
use saphyr_parser::ScalarStyle;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt;

const WORKFLOW_SCHEMA: &str = include_str!("../../assets/workflow_schema.json");
const ACTION_SCHEMA: &str = include_str!("../../assets/action_schema.json");

const MAX_ALIAS_HOPS: usize = 256;

/// Failure raised while validating YAML against an embedded Actions schema.
///
/// The message matches the Go validator's joined error text, including
/// `Line: X Column Y: ` prefixes and nested `Failed to match <definition>: `
/// wrappers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaError {
    message: String,
}

impl SchemaError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// Returns the joined validation error text.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SchemaError {}

impl From<YamlError> for SchemaError {
    fn from(error: YamlError) -> Self {
        Self::new(error.to_string())
    }
}

/// Parsed schema definition table for workflows or action metadata.
#[derive(Debug, Clone)]
pub struct Schema {
    definitions: BTreeMap<String, Definition>,
    builtins: BTreeMap<&'static str, Definition>,
    empty: Definition,
}

impl Schema {
    /// Loads the embedded workflow schema definitions.
    ///
    /// # Errors
    ///
    /// Returns [`SchemaError`] if the embedded JSON asset cannot be decoded.
    pub fn workflow() -> Result<Self, SchemaError> {
        Self::load(WORKFLOW_SCHEMA)
    }

    /// Loads the embedded action metadata schema definitions.
    ///
    /// # Errors
    ///
    /// Returns [`SchemaError`] if the embedded JSON asset cannot be decoded.
    pub fn action() -> Result<Self, SchemaError> {
        Self::load(ACTION_SCHEMA)
    }

    /// Validates workflow YAML text against `workflow-root` (or
    /// `workflow-root-strict` when `strict` is true).
    ///
    /// # Errors
    ///
    /// Returns [`SchemaError`] when the YAML syntax/aliases are invalid or the
    /// document violates the selected root definition.
    pub fn validate_workflow(&self, input: &str, strict: bool) -> Result<(), SchemaError> {
        let (ast, root) = parse_ast(input)?;
        resolve_aliases(&ast, root)?;
        self.validate_workflow_ast(&ast, root, strict)
    }

    /// Validates action metadata YAML text against `action-root`.
    ///
    /// Mirrors Go `Action.UnmarshalYAML @9ae6f10`: aliases are not resolved
    /// before schema validation.
    ///
    /// # Errors
    ///
    /// Returns [`SchemaError`] when the YAML syntax is invalid or the document
    /// violates `action-root`.
    pub fn validate_action(&self, input: &str) -> Result<(), SchemaError> {
        let (ast, root) = parse_ast(input)?;
        self.validate_action_ast(&ast, root)
    }

    fn load(source: &str) -> Result<Self, SchemaError> {
        let raw: RawSchema = serde_json::from_str(source)
            .map_err(|error| SchemaError::new(format!("invalid embedded schema: {error}")))?;
        let mut builtins = BTreeMap::new();
        // Mirrors pkg/schema/schema.go:29-50 @9ae6f10: built-in fallback
        // definitions used when the JSON table has no entry for a name.
        builtins.insert(
            "any",
            Definition {
                one_of: Some(
                    vec!["sequence", "mapping", "number", "boolean", "string", "null"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                ),
                ..Definition::default()
            },
        );
        builtins.insert(
            "sequence",
            Definition {
                sequence: Some(SequenceDefinition {
                    item_type: "any".to_owned(),
                }),
                ..Definition::default()
            },
        );
        builtins.insert(
            "mapping",
            Definition {
                mapping: Some(MappingDefinition {
                    properties: BTreeMap::new(),
                    loose_key_type: "any".to_owned(),
                    loose_value_type: "any".to_owned(),
                }),
                ..Definition::default()
            },
        );
        builtins.insert(
            "number",
            Definition {
                number: Some(NumberDefinition {}),
                ..Definition::default()
            },
        );
        builtins.insert(
            "string",
            Definition {
                string: Some(StringDefinition::default()),
                ..Definition::default()
            },
        );
        builtins.insert(
            "boolean",
            Definition {
                boolean: Some(BooleanDefinition {}),
                ..Definition::default()
            },
        );
        builtins.insert(
            "null",
            Definition {
                null: Some(NullDefinition {}),
                ..Definition::default()
            },
        );
        Ok(Self {
            definitions: raw.definitions,
            builtins,
            empty: Definition::default(),
        })
    }

    // Mirrors pkg/schema/schema.go:29-50 @9ae6f10: unknown names fall back to
    // the built-in definitions, then to a zero definition whose validation
    // ends in `unsupported operation`.
    fn definition(&self, name: &str) -> &Definition {
        if let Some(definition) = self.definitions.get(name) {
            return definition;
        }
        if let Some(definition) = self.builtins.get(name) {
            return definition;
        }
        &self.empty
    }

    pub(crate) fn validate_workflow_ast(
        &self,
        ast: &Ast,
        root: NodeId,
        strict: bool,
    ) -> Result<(), SchemaError> {
        let definition = if strict {
            "workflow-root-strict"
        } else {
            "workflow-root"
        };
        self.validate_root(ast, root, definition, true)
    }

    pub(crate) fn validate_action_ast(&self, ast: &Ast, root: NodeId) -> Result<(), SchemaError> {
        self.validate_root(ast, root, "action-root", false)
    }

    fn validate_root(
        &self,
        ast: &Ast,
        root: NodeId,
        definition: &str,
        follow_aliases: bool,
    ) -> Result<(), SchemaError> {
        let validator = Validator {
            schema: self,
            ast,
            follow_aliases,
        };
        let context = self.definition(definition).context.clone();
        validator
            .validate(root, definition, &context)
            .map_err(SchemaError::new)
    }
}

#[derive(Debug, Deserialize)]
struct RawSchema {
    definitions: BTreeMap<String, Definition>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Definition {
    #[serde(default)]
    context: Vec<String>,
    #[serde(default)]
    mapping: Option<MappingDefinition>,
    #[serde(default)]
    sequence: Option<SequenceDefinition>,
    #[serde(rename = "one-of", default)]
    one_of: Option<Vec<String>>,
    #[serde(rename = "allowed-values", default)]
    allowed_values: Option<Vec<String>>,
    #[serde(default)]
    string: Option<StringDefinition>,
    #[serde(default)]
    number: Option<NumberDefinition>,
    #[serde(default)]
    boolean: Option<BooleanDefinition>,
    #[serde(default)]
    null: Option<NullDefinition>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct MappingDefinition {
    #[serde(default)]
    properties: BTreeMap<String, MappingProperty>,
    // Mirrors pkg/schema/schema.go:66 @9ae6f10: Go parses `loose-key-type`
    // but its checkMapping never reads it, so this port keeps the field for
    // schema parity without enforcing it.
    #[allow(dead_code)]
    #[serde(rename = "loose-key-type", default)]
    loose_key_type: String,
    #[serde(rename = "loose-value-type", default)]
    loose_value_type: String,
}

#[derive(Debug, Clone, Default)]
struct MappingProperty {
    ty: String,
    // Mirrors pkg/schema/schema.go:72 @9ae6f10: Go parses `required` but
    // checkMapping never enforces required properties.
    #[allow(dead_code)]
    required: bool,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawMappingProperty {
    Type(String),
    Object(MappingPropertyObject),
}

#[derive(Debug, Deserialize)]
struct MappingPropertyObject {
    #[serde(rename = "type")]
    ty: String,
    #[serde(default)]
    required: bool,
}

// Mirrors pkg/schema/schema.go:75-81 @9ae6f10: a property is either a bare
// definition name or an object with `type` and `required`.
impl<'de> Deserialize<'de> for MappingProperty {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match RawMappingProperty::deserialize(deserializer)? {
            RawMappingProperty::Type(ty) => Ok(Self {
                ty,
                required: false,
            }),
            RawMappingProperty::Object(object) => Ok(Self {
                ty: object.ty,
                required: object.required,
            }),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct SequenceDefinition {
    #[serde(rename = "item-type", default)]
    item_type: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct StringDefinition {
    #[serde(default)]
    constant: String,
    #[serde(rename = "is-expression", default)]
    is_expression: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct NumberDefinition {}

#[derive(Debug, Clone, Default, Deserialize)]
struct BooleanDefinition {}

#[derive(Debug, Clone, Default, Deserialize)]
struct NullDefinition {}

#[derive(Debug, Clone)]
struct FunctionInfo {
    name: String,
    min: i32,
    max: i32,
}

struct Validator<'a> {
    schema: &'a Schema,
    ast: &'a Ast,
    follow_aliases: bool,
}

impl<'a> Validator<'a> {
    fn node(&self, id: NodeId) -> &'a Node {
        self.ast.node(id)
    }

    fn resolved(&self, mut id: NodeId) -> NodeId {
        if !self.follow_aliases {
            return id;
        }
        let mut hops = 0;
        while let NodeKind::Alias(Some(target)) = &self.node(id).kind {
            id = *target;
            hops += 1;
            if hops > MAX_ALIAS_HOPS {
                break;
            }
        }
        id
    }

    fn location(&self, id: NodeId) -> String {
        let node = self.node(id);
        format!("Line: {} Column {}: ", node.line, node.column)
    }

    fn kind_name(node: &Node) -> &'static str {
        match node.kind {
            NodeKind::Mapping(_) => "mapping",
            NodeKind::Sequence(_) => "sequence",
            NodeKind::Scalar { .. } => "scalar",
            NodeKind::Alias(_) => "alias",
        }
    }

    fn node_value(node: &Node) -> &str {
        match &node.kind {
            NodeKind::Scalar { value, .. } => value,
            _ => "",
        }
    }

    fn child_context(&self, parent: &[String], definition: &str) -> Vec<String> {
        let extra = &self.schema.definition(definition).context;
        let mut context = Vec::with_capacity(parent.len() + extra.len());
        context.extend_from_slice(parent);
        context.extend_from_slice(extra);
        context
    }

    // Mirrors pkg/schema/schema.go:237-286 @9ae6f10: expression scan first,
    // then type dispatch in Mapping/Sequence/OneOf/scalar order.
    fn validate(&self, id: NodeId, definition: &str, context: &[String]) -> Result<(), String> {
        let id = self.resolved(id);
        let node = self.node(id);
        let def = self.schema.definition(definition);

        let (had_expr, expr_errors) = self.check_expression(id, context);
        if !expr_errors.is_empty() {
            return Err(expr_errors.join("\n"));
        }
        if had_expr {
            return Ok(());
        }

        if let Some(mapping) = &def.mapping {
            return self.check_mapping(id, mapping, context);
        }
        if let Some(sequence) = &def.sequence {
            return self.check_sequence(id, sequence, context);
        }
        if let Some(one_of) = &def.one_of {
            return self.check_one_of(id, one_of, context);
        }

        if !matches!(node.kind, NodeKind::Scalar { .. }) {
            return Err(format!(
                "{}Expected a scalar got {}",
                self.location(id),
                Self::kind_name(node)
            ));
        }

        if let Some(string) = &def.string {
            return self.check_string(id, string, context);
        }
        if def.number.is_some() {
            return self.check_number(id);
        }
        if def.boolean.is_some() {
            return self.check_boolean(id);
        }
        if let Some(allowed) = &def.allowed_values {
            let value = Self::node_value(node);
            if allowed.iter().any(|candidate| candidate == value) {
                return Ok(());
            }
            return Err(format!(
                "{}Expected one of {} got {}",
                self.location(id),
                allowed.join(","),
                value
            ));
        }
        if def.null.is_some() {
            return self.check_null(id);
        }
        Err("unsupported operation".to_owned())
    }

    // Mirrors pkg/schema/schema.go:202-227 @9ae6f10: every `${{` starts an
    // independent parse; parse failures keep scanning after the opener, while
    // successful parses resume at the lexer offset (after `}}`).
    fn check_expression(&self, id: NodeId, context: &[String]) -> (bool, Vec<String>) {
        let mut value = Self::node_value(self.node(id));
        let mut had_expr = false;
        let mut errors = Vec::new();
        loop {
            let Some(index) = value.find("${{") else {
                return (had_expr, errors);
            };
            value = &value[index + 3..];
            had_expr = true;

            match parse_expression_prefix(value) {
                Ok((expr, consumed)) => {
                    value = &value[consumed..];
                    if let Err(message) = self.check_single_expression(&expr, context) {
                        errors.push(format!("{}{}", self.location(id), message));
                    }
                }
                Err(error) => {
                    errors.push(format!(
                        "{}Failed to parse: {}",
                        self.location(id),
                        error.message()
                    ));
                }
            }
        }
    }

    // Mirrors pkg/schema/schema.go:125-165 @9ae6f10.
    fn check_single_expression(&self, expr: &Expr, context: &[String]) -> Result<(), String> {
        if context.is_empty() {
            return match expr.literal_kind() {
                Some(_) => Ok(()),
                None => Err("expressions are not allowed here".to_owned()),
            };
        }

        let functions = self.get_functions(context);
        let mut errors = Vec::new();
        expr.visit(&mut |node, entering| {
            if !entering {
                return;
            }
            match node {
                Expr::FuncCall { callee, args, .. } => {
                    for function in &functions {
                        if callee.eq_ignore_ascii_case(&function.name) {
                            if function.min > args.len() as i32 {
                                errors.push(format!(
                                    "Missing parameters for {} expected >= {} got {}",
                                    callee,
                                    function.min,
                                    args.len()
                                ));
                            }
                            if function.max < args.len() as i32 {
                                errors.push(format!(
                                    "Too many parameters for {} expected <= {} got {}",
                                    callee,
                                    function.max,
                                    args.len()
                                ));
                            }
                            return;
                        }
                    }
                    errors.push(format!("Unknown Function Call {callee}"));
                }
                Expr::Variable { name, .. } => {
                    if context.iter().any(|entry| entry.eq_ignore_ascii_case(name)) {
                        return;
                    }
                    errors.push(format!("Unknown Variable Access {name}"));
                }
                _ => {}
            }
        });
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }

    // Mirrors pkg/schema/schema.go:167-200 @9ae6f10.
    fn get_functions(&self, context: &[String]) -> Vec<FunctionInfo> {
        let mut functions = vec![
            FunctionInfo {
                name: "contains".to_owned(),
                min: 2,
                max: 2,
            },
            FunctionInfo {
                name: "endsWith".to_owned(),
                min: 2,
                max: 2,
            },
            FunctionInfo {
                name: "format".to_owned(),
                min: 1,
                max: 255,
            },
            FunctionInfo {
                name: "join".to_owned(),
                min: 1,
                max: 2,
            },
            FunctionInfo {
                name: "startsWith".to_owned(),
                min: 2,
                max: 2,
            },
            FunctionInfo {
                name: "toJson".to_owned(),
                min: 1,
                max: 1,
            },
            FunctionInfo {
                name: "fromJson".to_owned(),
                min: 1,
                max: 1,
            },
        ];
        for entry in context {
            if let Some(function) = parse_context_function(entry) {
                functions.push(function);
            }
        }
        functions
    }

    // Mirrors pkg/schema/schema.go:288-306 @9ae6f10.
    fn check_string(
        &self,
        id: NodeId,
        definition: &StringDefinition,
        context: &[String],
    ) -> Result<(), String> {
        let node = self.node(id);
        let value = Self::node_value(node);
        if !definition.constant.is_empty() && definition.constant != value {
            return Err(format!(
                "{}Expected {} got {}",
                self.location(id),
                definition.constant,
                value
            ));
        }
        if definition.is_expression {
            let mut source = String::with_capacity(value.len() + 2);
            source.push_str(value);
            source.push_str("}}");
            match parse_expression_prefix(&source) {
                Err(error) => {
                    return Err(format!(
                        "{}Failed to parse: {}",
                        self.location(id),
                        error.message()
                    ));
                }
                Ok((expr, _)) => {
                    if let Err(message) = self.check_single_expression(&expr, context) {
                        return Err(format!("{}{}", self.location(id), message));
                    }
                }
            }
        }
        Ok(())
    }

    // Mirrors pkg/schema/schema.go:308-324 @9ae6f10.
    fn check_one_of(
        &self,
        id: NodeId,
        one_of: &[String],
        context: &[String],
    ) -> Result<(), String> {
        let mut errors = Vec::new();
        for branch in one_of {
            let child_context = self.child_context(context, branch);
            match self.validate(id, branch, &child_context) {
                Ok(()) => return Ok(()),
                Err(error) => errors.push(format!(
                    "{}Failed to match {}: {}",
                    self.location(id),
                    branch,
                    error
                )),
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }

    // Mirrors pkg/schema/schema.go:343-356 @9ae6f10.
    fn check_sequence(
        &self,
        id: NodeId,
        definition: &SequenceDefinition,
        context: &[String],
    ) -> Result<(), String> {
        let node = self.node(id);
        let NodeKind::Sequence(items) = &node.kind else {
            return Err(format!(
                "{}Expected a sequence got {}",
                self.location(id),
                Self::kind_name(node)
            ));
        };
        let child_context = self.child_context(context, &definition.item_type);
        let mut errors = Vec::new();
        for &item in items {
            if let Err(error) = self.validate(item, &definition.item_type, &child_context) {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }

    // Mirrors pkg/schema/schema.go:362-405 @9ae6f10.
    fn check_mapping(
        &self,
        id: NodeId,
        definition: &MappingDefinition,
        context: &[String],
    ) -> Result<(), String> {
        let node = self.node(id);
        let NodeKind::Mapping(pairs) = &node.kind else {
            return Err(format!(
                "{}Expected a mapping got {}",
                self.location(id),
                Self::kind_name(node)
            ));
        };
        let mut errors = Vec::new();
        for &(key_id, value_id) in pairs {
            let key_id = self.resolved(key_id);
            let key_node = self.node(key_id);
            let key_value = Self::node_value(key_node);
            if has_insert_directive(key_value) {
                if context.is_empty() {
                    errors.push(format!(
                        "{}insert is not allowed here",
                        self.location(key_id)
                    ));
                }
                continue;
            }

            let (had_expr, key_errors) = self.check_expression(key_id, context);
            if !key_errors.is_empty() {
                errors.push(key_errors.join("\n"));
                continue;
            }
            if had_expr {
                continue;
            }

            let value_definition = match definition.properties.get(key_value) {
                Some(property) => property.ty.as_str(),
                None => {
                    if definition.loose_value_type.is_empty() {
                        errors.push(format!(
                            "{}Unknown Property {}",
                            self.location(key_id),
                            key_value
                        ));
                        continue;
                    }
                    definition.loose_value_type.as_str()
                }
            };

            let child_context = self.child_context(context, value_definition);
            if let Err(error) = self.validate(value_id, value_definition, &child_context) {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }

    fn check_number(&self, id: NodeId) -> Result<(), String> {
        let node = self.node(id);
        match self.resolve_scalar(node)? {
            ResolvedScalar::Null
            | ResolvedScalar::Int(_)
            | ResolvedScalar::Uint(_)
            | ResolvedScalar::Float(_) => Ok(()),
            _ => Err(self.decode_error(node, "float64")),
        }
    }

    fn check_boolean(&self, id: NodeId) -> Result<(), String> {
        let node = self.node(id);
        let resolved = self.resolve_scalar(node)?;
        let value = Self::node_value(node);
        match resolved {
            ResolvedScalar::Null | ResolvedScalar::Bool => Ok(()),
            ResolvedScalar::Str if is_yaml11_bool(value) => Ok(()),
            _ => Err(self.decode_error(node, "bool")),
        }
    }

    fn check_null(&self, id: NodeId) -> Result<(), String> {
        let node = self.node(id);
        match self.resolve_scalar(node)? {
            ResolvedScalar::Null => Ok(()),
            ResolvedScalar::Int(value) if (0..=255).contains(&value) => Ok(()),
            ResolvedScalar::Uint(value) if value <= 255 => Ok(()),
            ResolvedScalar::Float(value) if uint8_accepts_float(value) => Ok(()),
            _ => Err(self.decode_error(node, "uint8")),
        }
    }

    // Mirrors go-yaml v3 `resolve.go`: explicit tags resolve the scalar first
    // and then reject mismatched tags with `yaml: cannot decode ...`.
    fn resolve_scalar(&self, node: &Node) -> Result<ResolvedScalar, String> {
        let NodeKind::Scalar { value, style } = &node.kind else {
            return Ok(ResolvedScalar::Str);
        };
        let explicit = node.tag.as_deref();
        if explicit == Some("!!str") || (explicit.is_none() && *style != ScalarStyle::Plain) {
            return Ok(ResolvedScalar::Str);
        }
        let Some(tag) = explicit else {
            return Ok(resolve_implicit_scalar(value, true));
        };
        if !matches!(
            tag,
            "!!bool" | "!!int" | "!!float" | "!!null" | "!!timestamp"
        ) {
            return Ok(ResolvedScalar::Str);
        }
        let resolved = resolve_implicit_scalar(value, tag == "!!timestamp");
        match tag {
            "!!bool" | "!!int" | "!!null" | "!!timestamp" => {
                if resolved.tag() == tag {
                    Ok(resolved)
                } else {
                    Err(cannot_decode_scalar(&resolved, value, tag))
                }
            }
            "!!float" => match resolved {
                ResolvedScalar::Float(_) => Ok(resolved),
                // go-yaml's resolve defer converts only signed int/int64 to
                // float64; uint64 values are rejected as `!!int` mismatches.
                ResolvedScalar::Int(number) => Ok(ResolvedScalar::Float(number as f64)),
                _ => Err(cannot_decode_scalar(&resolved, value, tag)),
            },
            _ => Ok(resolved),
        }
    }

    fn scalar_tag(&self, node: &Node) -> String {
        if let Some(tag) = node.tag.as_deref() {
            return tag.to_owned();
        }
        let NodeKind::Scalar { value, style } = &node.kind else {
            return "!!null".to_owned();
        };
        if *style != ScalarStyle::Plain {
            return "!!str".to_owned();
        }
        resolve_implicit_scalar(value, true).tag().to_owned()
    }

    // Mirrors go-yaml v3 `decoder.terror` wording for scalar decode failures
    // that Go returns from `node.Decode` in pkg/schema/schema.go:268-283.
    fn decode_error(&self, node: &Node, target: &str) -> String {
        let value = Self::node_value(node);
        let shown = if value.len() > 10 {
            format!(" `{}...`", String::from_utf8_lossy(&value.as_bytes()[..7]))
        } else {
            format!(" `{value}`")
        };
        format!(
            "yaml: unmarshal errors:\n  line {}: cannot unmarshal {}{} into {}",
            node.line,
            self.scalar_tag(node),
            shown,
            target
        )
    }
}

#[derive(Debug, Clone, Copy)]
enum ResolvedScalar {
    Null,
    Bool,
    Int(i128),
    Uint(u64),
    Float(f64),
    Str,
    Timestamp,
    Merge,
}

impl ResolvedScalar {
    fn tag(self) -> &'static str {
        match self {
            Self::Null => "!!null",
            Self::Bool => "!!bool",
            Self::Int(_) | Self::Uint(_) => "!!int",
            Self::Float(_) => "!!float",
            Self::Str => "!!str",
            Self::Timestamp => "!!timestamp",
            Self::Merge => "!!merge",
        }
    }
}

fn cannot_decode_scalar(resolved: &ResolvedScalar, value: &str, tag: &str) -> String {
    format!(
        "yaml: cannot decode {} `{}` as a {}",
        resolved.tag(),
        value,
        tag
    )
}

fn is_yaml11_bool(value: &str) -> bool {
    matches!(
        value,
        "y" | "Y"
            | "yes"
            | "Yes"
            | "YES"
            | "on"
            | "On"
            | "ON"
            | "n"
            | "N"
            | "no"
            | "No"
            | "NO"
            | "off"
            | "Off"
            | "OFF"
    )
}

// Mirrors Go's `reflect.Value.OverflowUint(uint64(f))` / range checks for the
// `*byte` target used by the schema `null` definition. Negative fractions
// truncate to zero and pass (`-0.5` -> 0), while `<= -1` and `>= 256` fail.
fn uint8_accepts_float(value: f64) -> bool {
    value.is_finite() && {
        let truncated = value.trunc();
        (0.0..=255.0).contains(&truncated)
    }
}

fn resolve_implicit_scalar(value: &str, allow_timestamp: bool) -> ResolvedScalar {
    match value {
        "" | "~" | "null" | "Null" | "NULL" => ResolvedScalar::Null,
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE" => ResolvedScalar::Bool,
        ".nan" | ".NaN" | ".NAN" => ResolvedScalar::Float(f64::NAN),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => {
            ResolvedScalar::Float(f64::INFINITY)
        }
        "-.inf" | "-.Inf" | "-.INF" => ResolvedScalar::Float(f64::NEG_INFINITY),
        "<<" => ResolvedScalar::Merge,
        _ => resolve_plain_non_map(value, allow_timestamp),
    }
}

fn resolve_plain_non_map(value: &str, allow_timestamp: bool) -> ResolvedScalar {
    let Some(first) = value.as_bytes().first().copied() else {
        return ResolvedScalar::Str;
    };
    let hint = match first {
        b'+' | b'-' => b'S',
        b'0'..=b'9' => b'D',
        b'y' | b'Y' | b'n' | b'N' | b't' | b'T' | b'f' | b'F' | b'o' | b'O' | b'~' => b'M',
        b'.' => b'.',
        _ => return ResolvedScalar::Str,
    };
    match hint {
        b'M' => ResolvedScalar::Str,
        b'.' => match value.parse::<f64>() {
            Ok(number) => ResolvedScalar::Float(number),
            Err(_) => ResolvedScalar::Str,
        },
        b'D' | b'S' => {
            if allow_timestamp && is_valid_timestamp(value) {
                return ResolvedScalar::Timestamp;
            }
            let plain = value.replace('_', "");
            if let Some(number) = parse_go_int(&plain) {
                return match number {
                    ParsedInteger::Signed(value) => ResolvedScalar::Int(value),
                    ParsedInteger::Unsigned(value) => ResolvedScalar::Uint(value),
                };
            }
            if is_yaml_style_float(&plain)
                && let Ok(number) = plain.parse::<f64>()
            {
                return ResolvedScalar::Float(number);
            }
            ResolvedScalar::Str
        }
        _ => ResolvedScalar::Str,
    }
}

#[derive(Debug, Clone, Copy)]
enum ParsedInteger {
    Signed(i128),
    Unsigned(u64),
}

// Mirrors Go `strconv.ParseInt(plain, 0, 64)` / `ParseUint(plain, 0, 64)`
// acceptance in go-yaml v3 `resolve.go` for the common integer spellings.
fn parse_go_int(value: &str) -> Option<ParsedInteger> {
    let (negative, body) = match value.as_bytes().first() {
        Some(b'-') => (true, &value[1..]),
        Some(b'+') => (false, &value[1..]),
        _ => (false, value),
    };
    if body.is_empty() {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    let (radix, digits) = if let Some(rest) = lower.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = lower.strip_prefix("0b") {
        (2, rest)
    } else if let Some(rest) = lower.strip_prefix("0o") {
        (8, rest)
    } else if body.len() > 1 && body.starts_with('0') {
        (8, &body[1..])
    } else {
        (10, body)
    };
    if digits.is_empty() {
        // "0" itself was split into an empty legacy-octal body.
        return if body == "0" {
            Some(ParsedInteger::Signed(0))
        } else {
            None
        };
    }
    if !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let magnitude = u128::from_str_radix(digits, radix).ok()?;
    if negative {
        if magnitude > i128::from(i64::MAX) as u128 + 1 {
            return None;
        }
        Some(ParsedInteger::Signed(-(magnitude as i128)))
    } else if magnitude <= i128::from(i64::MAX) as u128 {
        Some(ParsedInteger::Signed(magnitude as i128))
    } else if magnitude <= u64::MAX as u128 {
        Some(ParsedInteger::Unsigned(magnitude as u64))
    } else {
        None
    }
}

// Mirrors `yamlStyleFloat` in go-yaml v3 `resolve.go`.
fn is_yaml_style_float(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        index += 1;
    }
    let integer_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    let integer_digits = index - integer_start;
    let mut fraction_digits = 0;
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        let fraction_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        fraction_digits = index - fraction_start;
    }
    if integer_digits == 0 && fraction_digits == 0 {
        return false;
    }
    if index < bytes.len() && matches!(bytes[index], b'e' | b'E') {
        index += 1;
        if index < bytes.len() && matches!(bytes[index], b'+' | b'-') {
            index += 1;
        }
        let exponent_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == exponent_start {
            return false;
        }
    }
    index == bytes.len()
}

// Mirrors go-yaml v3 `parseTimestamp` (`resolve.go:306-326`) with Go's four
// `allowedTimestampFormats` layouts:
// `2006-1-2T15:4:5.999999999Z07:00`, lowercase `t`, `2006-1-2 15:4:5.999999999`,
// and `2006-1-2`.
fn is_valid_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    let Some(year) = read_fixed_digits(bytes, &mut index, 4) else {
        return false;
    };
    if !consume_byte(bytes, &mut index, b'-') {
        return false;
    }
    let Some(month) = read_variable_digits(bytes, &mut index) else {
        return false;
    };
    if !consume_byte(bytes, &mut index, b'-') {
        return false;
    }
    let Some(day) = read_variable_digits(bytes, &mut index) else {
        return false;
    };
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return false;
    }
    if index == bytes.len() {
        return true;
    }
    let separator = bytes[index];
    if !matches!(separator, b'T' | b't' | b' ') {
        return false;
    }
    index += 1;
    let Some(hour) = read_variable_digits(bytes, &mut index) else {
        return false;
    };
    if !consume_byte(bytes, &mut index, b':') {
        return false;
    }
    let Some(minute) = read_variable_digits(bytes, &mut index) else {
        return false;
    };
    if !consume_byte(bytes, &mut index, b':') {
        return false;
    }
    let Some(second) = read_variable_digits(bytes, &mut index) else {
        return false;
    };
    if hour > 23 || minute > 59 || second > 59 {
        return false;
    }
    if index < bytes.len() && matches!(bytes[index], b'.' | b',') {
        index += 1;
        let fraction_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == fraction_start {
            return false;
        }
    }
    if separator == b' ' {
        return index == bytes.len();
    }
    if index == bytes.len() {
        return false;
    }
    match bytes[index] {
        b'Z' => index + 1 == bytes.len(),
        b'+' | b'-' => {
            index += 1;
            let Some(zone_hour) = read_fixed_digits(bytes, &mut index, 2) else {
                return false;
            };
            if !consume_byte(bytes, &mut index, b':') {
                return false;
            }
            let Some(zone_minute) = read_fixed_digits(bytes, &mut index, 2) else {
                return false;
            };
            // Go time.Parse checks hour and minute bounds separately.
            if zone_hour > 24 || zone_minute > 60 {
                return false;
            }
            index == bytes.len()
        }
        _ => false,
    }
}

fn read_fixed_digits(bytes: &[u8], index: &mut usize, count: usize) -> Option<u32> {
    let end = index.checked_add(count)?;
    let slice = bytes.get(*index..end)?;
    if !slice.iter().all(u8::is_ascii_digit) {
        return None;
    }
    *index = end;
    let mut value = 0u32;
    for &digit in slice {
        value = value * 10 + u32::from(digit - b'0');
    }
    Some(value)
}

fn read_variable_digits(bytes: &[u8], index: &mut usize) -> Option<u32> {
    let start = *index;
    let mut value = 0u32;
    while *index < bytes.len() && *index - start < 2 && bytes[*index].is_ascii_digit() {
        value = value * 10 + u32::from(bytes[*index] - b'0');
        *index += 1;
    }
    if *index == start { None } else { Some(value) }
}

fn consume_byte(bytes: &[u8], index: &mut usize, expected: u8) -> bool {
    if bytes.get(*index) == Some(&expected) {
        *index += 1;
        true
    } else {
        false
    }
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

fn has_insert_directive(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut offset = 0;
    while let Some(index) = value[offset..].find("${{") {
        let mut cursor = offset + index + 3;
        while cursor < bytes.len() && is_go_regex_space(bytes[cursor]) {
            cursor += 1;
        }
        if value[cursor..].starts_with("insert") {
            cursor += "insert".len();
            while cursor < bytes.len() && is_go_regex_space(bytes[cursor]) {
                cursor += 1;
            }
            if value[cursor..].starts_with("}}") {
                return true;
            }
        }
        offset += index + 1;
    }
    false
}

fn is_go_regex_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

// Mirrors pkg/schema/schema.go:23 @9ae6f10:
// `^([a-zA-Z0-9_]+)\(([0-9]+),([0-9]+|MAX)\)$`.
fn parse_context_function(spec: &str) -> Option<FunctionInfo> {
    let open = spec.find('(')?;
    let name = &spec[..open];
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    let rest = spec[open + 1..].strip_suffix(')')?;
    let (min_raw, max_raw) = rest.split_once(',')?;
    if min_raw.is_empty() || !min_raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if !(max_raw == "MAX"
        || (!max_raw.is_empty() && max_raw.bytes().all(|byte| byte.is_ascii_digit())))
    {
        return None;
    }
    let min = min_raw.parse::<i32>().unwrap_or(0);
    let max = if max_raw.eq_ignore_ascii_case("MAX") {
        i32::MAX
    } else {
        max_raw.parse::<i32>().unwrap_or(0)
    };
    Some(FunctionInfo {
        name: name.to_owned(),
        min,
        max,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::parse_ast;

    fn validate_definition(schema: &Schema, input: &str, definition: &str) -> Result<(), String> {
        let (ast, root) = parse_ast(input).expect("valid YAML");
        let context = schema.definition(definition).context.clone();
        let validator = Validator {
            schema,
            ast: &ast,
            follow_aliases: false,
        };
        validator.validate(root, definition, &context)
    }

    #[test]
    fn builtin_definitions_and_unsupported_fallback() {
        let schema = Schema::workflow().expect("workflow schema");
        assert_eq!(validate_definition(&schema, "hello", "string"), Ok(()));
        assert_eq!(validate_definition(&schema, "true", "boolean"), Ok(()));
        assert_eq!(validate_definition(&schema, "42", "number"), Ok(()));
        assert_eq!(validate_definition(&schema, "~", "null"), Ok(()));
        assert_eq!(validate_definition(&schema, "[a, 1]", "sequence"), Ok(()));
        assert_eq!(validate_definition(&schema, "{a: 1}", "mapping"), Ok(()));
        assert_eq!(validate_definition(&schema, "hello", "any"), Ok(()));
        assert_eq!(validate_definition(&schema, "hello", "any"), Ok(()));
        assert_eq!(validate_definition(&schema, "true", "any"), Ok(()));
        assert_eq!(validate_definition(&schema, "null", "any"), Ok(()));
        assert_eq!(
            validate_definition(&schema, "hello", "not-a-definition"),
            Err("unsupported operation".to_owned())
        );
    }

    #[test]
    fn allowed_values_and_unknown_definition_kind_check() {
        let schema = Schema::workflow().expect("workflow schema");
        assert_eq!(
            validate_definition(&schema, "opened", "watch-activity-type"),
            Err("Line: 1 Column 1: Expected one of started got opened".to_owned())
        );
        assert_eq!(
            validate_definition(&schema, "started", "watch-activity-type"),
            Ok(())
        );
    }

    #[test]
    fn context_function_parser_matches_go_regex() {
        let zero = parse_context_function("always(0,0)").expect("always");
        assert_eq!(zero.name, "always");
        assert_eq!((zero.min, zero.max), (0, 0));
        let max = parse_context_function("failure(0,MAX)").expect("failure");
        assert_eq!(max.name, "failure");
        assert_eq!((max.min, max.max), (0, i32::MAX));
        let range = parse_context_function("format(1,255)").expect("format");
        assert_eq!((range.min, range.max), (1, 255));
        assert!(parse_context_function("name").is_none());
        assert!(parse_context_function("name(1)").is_none());
        assert!(parse_context_function("name(1,2,3)").is_none());
        assert!(parse_context_function("name(x,2)").is_none());
        assert!(parse_context_function("name(1,max)").is_none());
        assert!(parse_context_function("bad name(1,2)").is_none());
        assert!(parse_context_function("(1,2)").is_none());
        assert!(parse_context_function("name(1,2)extra").is_none());
    }

    #[test]
    fn null_definition_uint8_decode_matches_go() {
        let schema = Schema::workflow().expect("workflow schema");
        for accepted in [
            "-0.5",
            "0.5",
            "1.9",
            "255",
            "~",
            "null",
            "+1",
            "0x10",
            "0",
            "-0",
            "0.0",
            "-0.0",
            "254.999",
            "255.999",
            "1e2",
            "!!float -0.5",
            "!!int 12",
        ] {
            assert_eq!(
                validate_definition(&schema, accepted, "create"),
                Ok(()),
                "expected accepted: {accepted}"
            );
        }
        for (rejected, needle) in [
            ("256", "cannot unmarshal !!int `256` into uint8"),
            ("300", "cannot unmarshal !!int `300` into uint8"),
            ("-1", "cannot unmarshal !!int `-1` into uint8"),
            ("true", "cannot unmarshal !!bool `true` into uint8"),
            ("false", "cannot unmarshal !!bool `false` into uint8"),
            ("\"x\"", "cannot unmarshal !!str `x` into uint8"),
            ("\"255\"", "cannot unmarshal !!str `255` into uint8"),
            ("-1.0", "cannot unmarshal !!float `-1.0` into uint8"),
            ("-255.5", "cannot unmarshal !!float `-255.5` into uint8"),
            ("256.0", "cannot unmarshal !!float `256.0` into uint8"),
            ("1e300", "cannot unmarshal !!float `1e300` into uint8"),
            ("-1e300", "cannot unmarshal !!float `-1e300` into uint8"),
            (".nan", "cannot unmarshal !!float `.nan` into uint8"),
            (".inf", "cannot unmarshal !!float `.inf` into uint8"),
            ("-.inf", "cannot unmarshal !!float `-.inf` into uint8"),
            ("!!str x", "cannot unmarshal !!str `x` into uint8"),
            ("!!bool true", "cannot unmarshal !!bool `true` into uint8"),
        ] {
            let error = validate_definition(&schema, rejected, "create")
                .expect_err(&format!("expected rejected: {rejected}"));
            assert!(
                error.contains(needle),
                "value={rejected}: expected {needle:?} in {error:?}"
            );
        }
    }

    #[test]
    fn insert_directive_matcher_matches_go_regex() {
        for accepted in [
            "${{ insert }}",
            "${{insert}}",
            "${{\tinsert\n}}",
            "prefix ${{  insert  }} suffix",
        ] {
            assert!(
                has_insert_directive(accepted),
                "expected match: {accepted:?}"
            );
        }
        for rejected in [
            "insert",
            "${{ insertx }}",
            "${{ inserts }}",
            "${{ insert} }}",
            "${{ ins ert }}",
        ] {
            assert!(
                !has_insert_directive(rejected),
                "unexpected match: {rejected:?}"
            );
        }
    }
}
