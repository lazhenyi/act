//! Runtime values for the expression engine.
//!
//! GitHub Actions expressions are not JSON values: integers and floats are
//! distinct (`1` formats as `1`, while floats use a `%.15G`-style format),
//! `Infinity` and `NaN` exist as variables, and map lookups (missing key
//! yields `null`) are distinguished from struct lookups (missing field yields
//! the empty string). A dedicated enum keeps those rules explicit instead of
//! bending `serde_json::Value` to this model.

use std::collections::BTreeMap;

/// A value produced or consumed by expression evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `null`.
    Null,
    /// Boolean value.
    Bool(bool),
    /// Integer value; literals are parsed in the int32 range.
    Int(i64),
    /// Floating-point value, including infinities and NaN.
    Float(f64),
    /// String value.
    String(String),
    /// Ordered list.
    Array(Vec<Value>),
    /// String-keyed map. Entries are sorted by key so evaluation and JSON
    /// output are deterministic.
    Object(BTreeMap<String, Value>),
    /// Struct-like record with ordered fields.
    /// Missing fields evaluate to `Value::String("")`, and `type_name` is the
    /// rendered type name used in string coercion.
    Struct {
        /// Rendered type name without a leading `*`.
        type_name: String,
        /// Ordered `(field, value)` pairs.
        fields: Vec<(String, Value)>,
    },
    /// Pointer value, or a typed nil pointer when `target` is `None`.
    ///
    /// Carries the pointer type name so string coercion renders `<T Value>`
    /// and pointers are falsy. Property access dereferences the target, and
    /// JSON encoding serializes the pointee (or `null` for a nil pointer).
    Pointer {
        /// Rendered type name including the leading `*`.
        type_name: String,
        /// Pointed-to value; `None` is a typed nil pointer.
        target: Option<Box<Value>>,
    },
}

impl Value {
    /// Truthiness rules: booleans use their value, strings are truthy when
    /// non-empty, integers when non-zero, floats when non-NaN and non-zero,
    /// and maps/slices are always truthy. Structs and pointers are `false`.
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Bool(flag) => *flag,
            Value::String(string) => !string.is_empty(),
            Value::Int(int) => *int != 0,
            Value::Float(float) => !float.is_nan() && *float != 0.0,
            Value::Array(_) | Value::Object(_) => true,
            Value::Null | Value::Struct { .. } | Value::Pointer { .. } => false,
        }
    }

    /// Kind name used in error messages such as
    /// `Compare not implemented for types: left: map, right: map`.
    pub fn kind_name(&self) -> &'static str {
        match self {
            Value::Null => "invalid",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float64",
            Value::String(_) => "string",
            Value::Array(_) => "slice",
            Value::Object(_) => "map",
            Value::Struct { .. } => "struct",
            Value::Pointer { .. } => "ptr",
        }
    }

    /// String coercion used by `contains`, `startsWith`, `endsWith`, `join`,
    /// and `format`.
    ///
    /// Integers render in decimal, floats with a `%.15G`-style format (or
    /// `Infinity`/`-Infinity`), arrays as `Array`, and objects as `Object`.
    /// Structs and pointers render as `"<Type Value>"` using their
    /// `type_name`.
    pub fn coerce_to_string(&self) -> String {
        match self {
            Value::Null => String::new(),
            Value::Bool(true) => "true".to_string(),
            Value::Bool(false) => "false".to_string(),
            Value::String(string) => string.clone(),
            Value::Int(int) => int.to_string(),
            Value::Float(float) => {
                if *float == f64::INFINITY {
                    "Infinity".to_string()
                } else if *float == f64::NEG_INFINITY {
                    "-Infinity".to_string()
                } else {
                    format_g15(*float)
                }
            }
            Value::Array(_) => "Array".to_string(),
            Value::Object(_) => "Object".to_string(),
            Value::Struct { type_name, .. } | Value::Pointer { type_name, .. } => {
                format!("<{type_name} Value>")
            }
        }
    }

    /// Property access on a value.
    ///
    /// * `Struct`: case-insensitive field lookup; a missing field yields `""`.
    /// * `Object`: case-insensitive key lookup; a missing key yields `null`.
    /// * `Pointer`: dereferences the target; a nil pointer yields `null`.
    /// * `Array`: maps the lookup over every element.
    /// * Everything else: `null`.
    pub(crate) fn get_property(&self, property: &str) -> Value {
        match self {
            Value::Struct { fields, .. } => {
                for (name, value) in fields {
                    if fold_eq(name, property) {
                        return value.clone();
                    }
                }
                Value::String(String::new())
            }
            Value::Object(entries) => {
                for (key, value) in entries {
                    if fold_eq(key, property) {
                        return value.clone();
                    }
                }
                Value::Null
            }
            Value::Pointer {
                target: Some(target),
                ..
            } => target.get_property(property),
            Value::Pointer { target: None, .. } => Value::Null,
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| item.get_property(property))
                    .collect(),
            ),
            _ => Value::Null,
        }
    }

    /// Property access after `.*`.
    ///
    /// A map dereference only descends into struct- and pointer-typed values;
    /// other map values yield `null`, while map values that are structs
    /// resolve normally. A pointer receiver delegates to `get_property`
    /// rather than dereferencing as a collection.
    pub(crate) fn get_property_dereferenced(&self, property: &str) -> Value {
        match self {
            Value::Struct { .. } | Value::Pointer { .. } => self.get_property(property),
            Value::Object(entries) => Value::Array(
                entries
                    .values()
                    .map(|value| match value {
                        Value::Struct { .. } | Value::Pointer { .. } => {
                            value.get_property(property)
                        }
                        _ => Value::Null,
                    })
                    .collect(),
            ),
            Value::Array(_) => self.get_property(property),
            _ => Value::Null,
        }
    }

    /// Converts float zero to integer zero, which is why `true && 0.0`
    /// evaluates to integer `0` and not `0.0`.
    pub(crate) fn safe_value(self) -> Value {
        match self {
            Value::Float(float) => {
                if float == 0.0 {
                    Value::Int(0)
                } else {
                    Value::Float(float)
                }
            }
            other => other,
        }
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Value::Bool(value)
    }
}

impl From<i32> for Value {
    fn from(value: i32) -> Self {
        Value::Int(i64::from(value))
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Value::Int(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Value::Float(value)
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Value::String(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Value::String(value.to_string())
    }
}

impl From<Vec<Value>> for Value {
    fn from(value: Vec<Value>) -> Self {
        Value::Array(value)
    }
}

impl From<BTreeMap<String, Value>> for Value {
    fn from(value: BTreeMap<String, Value>) -> Self {
        Value::Object(value)
    }
}

impl From<BTreeMap<String, String>> for Value {
    fn from(value: BTreeMap<String, String>) -> Self {
        Value::Object(
            value
                .into_iter()
                .map(|(key, item)| (key, Value::String(item)))
                .collect(),
        )
    }
}

/// Lowercases a string for case-insensitive comparisons and
/// `contains`/`startsWith`/`endsWith`. `U+0130` is mapped to `i` instead of
/// Rust's two-character lowercase.
pub(crate) fn go_lower(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch == '\u{0130}' {
            out.push('i');
        } else {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

/// Case-insensitive key comparison using simple Unicode case folding,
/// including U+017F long s.
pub(crate) fn fold_eq(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        return left.eq_ignore_ascii_case(right);
    }
    fold_key(left) == fold_key(right)
}

fn fold_key(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\u{017f}' => out.push('s'),
            _ => out.extend(ch.to_lowercase()),
        }
    }
    out
}

/// Formats a float with 15 significant digits (`%.15G` style).
///
/// Scientific notation is used when the decimal exponent is below `-4` or at
/// least 15; trailing zeros are trimmed, and exponents are printed with at
/// least two digits (`1E-05`, `1E+19`).
pub(crate) fn format_g15(float: f64) -> String {
    if float.is_nan() {
        return "NaN".to_string();
    }
    if float == f64::INFINITY {
        return "+Inf".to_string();
    }
    if float == f64::NEG_INFINITY {
        return "-Inf".to_string();
    }
    if float == 0.0 {
        return if float.is_sign_negative() {
            "-0".to_string()
        } else {
            "0".to_string()
        };
    }

    // 14 fractional digits in scientific form gives 15 significant digits.
    let rendered = format!("{float:.14e}");
    let (mantissa, exponent_text) = rendered.split_once('e').unwrap_or((&rendered, "0"));
    let exponent: i32 = exponent_text.parse().unwrap_or(0);
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(|ch| ch.is_ascii_digit()).collect();
    let trimmed = digits.trim_end_matches('0');
    let significand = if trimmed.is_empty() { "0" } else { trimmed };

    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if !(-4..15).contains(&exponent) {
        let mut chars = significand.chars();
        if let Some(first) = chars.next() {
            out.push(first);
        }
        let rest: String = chars.collect();
        if !rest.is_empty() {
            out.push('.');
            out.push_str(&rest);
        }
        out.push('E');
        if exponent < 0 {
            out.push('-');
        } else {
            out.push('+');
        }
        let magnitude = exponent.unsigned_abs();
        if magnitude < 10 {
            out.push('0');
        }
        out.push_str(&magnitude.to_string());
    } else if exponent >= 0 {
        let integer_len = (exponent + 1) as usize;
        if significand.len() > integer_len {
            out.push_str(&significand[..integer_len]);
            out.push('.');
            out.push_str(&significand[integer_len..]);
        } else {
            out.push_str(significand);
            for _ in significand.len()..integer_len {
                out.push('0');
            }
        }
    } else {
        out.push_str("0.");
        for _ in 0..(-exponent - 1) {
            out.push('0');
        }
        out.push_str(significand);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::approx_constant)]
    fn g15_matches_go_format() {
        assert_eq!(format_g15(1.0), "1");
        assert_eq!(format_g15(1.1), "1.1");
        assert_eq!(format_g15(-3.14), "-3.14");
        assert_eq!(format_g15(1234567890.0), "1234567890");
        assert_eq!(format_g15(12345678901234567890.0), "1.23456789012346E+19");
        assert_eq!(format_g15(1e-7), "1E-07");
        assert_eq!(format_g15(1e-5), "1E-05");
        assert_eq!(format_g15(0.0001), "0.0001");
        assert_eq!(format_g15(-0.0), "-0");
        assert_eq!(format_g15(1e20), "1E+20");
        assert_eq!(format_g15(123456789012345.0), "123456789012345");
        assert_eq!(format_g15(1234567890123456.0), "1.23456789012346E+15");
        assert_eq!(format_g15(123456789012345.6), "123456789012346");
        assert_eq!(format_g15(f64::NAN), "NaN");
    }

    #[test]
    fn truthiness_matches_go() {
        assert!(Value::from(true).is_truthy());
        assert!(!Value::from(false).is_truthy());
        assert!(!Value::Null.is_truthy());
        assert!(!Value::from(0).is_truthy());
        assert!(Value::from(-10).is_truthy());
        assert!(!Value::from(0.0).is_truthy());
        assert!(!Value::Float(f64::NAN).is_truthy());
        assert!(Value::Float(f64::INFINITY).is_truthy());
        assert!(Value::from("x").is_truthy());
        assert!(!Value::from("").is_truthy());
        assert!(Value::Array(Vec::new()).is_truthy());
        assert!(Value::Object(BTreeMap::new()).is_truthy());
        // Structs and pointers are always falsy.
        let struct_value = Value::Struct {
            type_name: "model.StepResult".to_string(),
            fields: Vec::new(),
        };
        assert!(!struct_value.is_truthy());
        let pointer_value = Value::Pointer {
            type_name: "*model.StepResult".to_string(),
            target: Some(Box::new(struct_value)),
        };
        assert!(!pointer_value.is_truthy());
        assert!(
            !Value::Pointer {
                type_name: "*model.GithubContext".to_string(),
                target: None,
            }
            .is_truthy()
        );
    }

    #[test]
    fn struct_and_pointer_string_coercion_match_go_reflect() {
        let struct_value = Value::Struct {
            type_name: "exprparser.Needs".to_string(),
            fields: Vec::new(),
        };
        assert_eq!(struct_value.coerce_to_string(), "<exprparser.Needs Value>");
        let pointer_value = Value::Pointer {
            type_name: "*model.GithubContext".to_string(),
            target: Some(Box::new(struct_value)),
        };
        assert_eq!(
            pointer_value.coerce_to_string(),
            "<*model.GithubContext Value>"
        );
        assert_eq!(pointer_value.kind_name(), "ptr");
        assert_eq!(
            Value::Pointer {
                type_name: "*model.JobContext".to_string(),
                target: None,
            }
            .coerce_to_string(),
            "<*model.JobContext Value>"
        );
    }

    #[test]
    #[allow(clippy::approx_constant)]
    fn safe_value_converts_float_zero_only() {
        assert_eq!(Value::Float(0.0).safe_value(), Value::Int(0));
        assert_eq!(Value::Float(-0.0).safe_value(), Value::Int(0));
        assert_eq!(Value::Float(3.14).safe_value(), Value::Float(3.14));
        assert_eq!(Value::Null.safe_value(), Value::Null);
    }

    #[test]
    fn fold_helpers_handle_common_cases() {
        assert!(fold_eq("Os", "OS"));
        assert!(fold_eq("fail-fast", "FAIL-FAST"));
        assert!(!fold_eq("a", "b"));
        assert_eq!(go_lower("TeSt"), "test");
    }
}
