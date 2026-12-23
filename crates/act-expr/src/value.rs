//! Runtime values for the expression engine.
//!
//! GitHub Actions expressions are not JSON values: integers and floats are
//! distinct (`1` formats as `1`, while floats format with Go's `%.15G`),
//! `Infinity` and `NaN` exist as variables, and Go's evaluator distinguishes
//! map lookups (missing key yields `null`) from struct lookups (missing field
//! yields the empty string). A dedicated enum keeps those rules explicit
//! instead of bending `serde_json::Value` to match Go's reflection-based
//! interpreter (`pkg/exprparser/interpreter.go` @9ae6f10).

use std::collections::BTreeMap;

/// A value produced or consumed by expression evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `null` (Go `nil` / reflect.Invalid).
    Null,
    /// Boolean value.
    Bool(bool),
    /// Integer value (Go `int`); literals are parsed in the int32 range.
    Int(i64),
    /// Floating-point value (Go `float64`), including infinities and NaN.
    Float(f64),
    /// String value.
    String(String),
    /// Ordered list (Go `[]interface{}`).
    Array(Vec<Value>),
    /// String-keyed map (Go `map[string]interface{}` / `map[string]string`).
    /// Entries are sorted by key so evaluation and JSON output are
    /// deterministic where Go's map iteration order is unspecified.
    Object(BTreeMap<String, Value>),
    /// Struct-like record with ordered fields, mirroring a Go struct value.
    /// Missing fields evaluate to `Value::String("")` like Go
    /// `getPropertyValue`, and `type_name` is the Go `reflect.Type.String()`
    /// used by reflect's `.String()` (for example `model.StepResult`).
    Struct {
        /// Go type name without a leading `*` (e.g. `model.StepResult`).
        type_name: String,
        /// Ordered `(field, value)` pairs.
        fields: Vec<(String, Value)>,
    },
    /// Go pointer value, or a typed nil pointer when `target` is `None`.
    ///
    /// Carries the pointer type name so Go's `coerceToString` fallback
    /// (`reflect.Value.String()` → `<T Value>`) and Go's pointer truthiness
    /// (pointers are falsy) match the interpreter. Property access
    /// dereferences the target like `getPropertyValue`'s `reflect.Ptr` case,
    /// and JSON encoding serializes the pointee (or `null` for a nil pointer).
    Pointer {
        /// Go type name including the leading `*` (e.g. `*model.GithubContext`).
        type_name: String,
        /// Pointed-to value; `None` is a typed nil pointer.
        target: Option<Box<Value>>,
    },
}

impl Value {
    /// Truthiness rules of Go `IsTruthy` (`interpreter.go:531-556`
    /// @9ae6f10): booleans use their value, strings are truthy when
    /// non-empty, integers when non-zero, floats when non-NaN and non-zero,
    /// and maps/slices are always truthy. Structs and pointers fall through
    /// Go's `default` branch and are `false`.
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

    /// Go `reflect.Kind` name used in error messages such as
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
    /// and `format` (`coerceToString` in `interpreter.go:456-491` @9ae6f10).
    ///
    /// Integers render in decimal, floats with Go's `%.15G` (or
    /// `Infinity`/`-Infinity`), arrays as `Array`, and objects as `Object`.
    /// Structs and pointers take Go's `default` branch, which returns the
    /// `reflect.Value` itself; callers then call `.String()`, producing
    /// `"<Type Value>"` (for example `<*model.GithubContext Value>` or
    /// `<exprparser.Needs Value>`). `type_name` reproduces that Go type name.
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

    /// Property access matching Go `getPropertyValue`
    /// (`interpreter.go:248-317` @9ae6f10).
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

    /// Property access after `.*`, matching Go `getPropertyValueDereferenced`
    /// (`interpreter.go:319-345` @9ae6f10).
    ///
    /// A map dereference only descends into struct- and pointer-typed values,
    /// mirroring Go's reflection where `map[string]interface{}` values have
    /// Kind Interface and `getPropertyValue` ignores that kind (yielding
    /// `null`), while `map[string]Needs` values are structs and resolve
    /// normally. A pointer receiver follows Go's `reflect.Ptr` case and calls
    /// `getPropertyValue` rather than dereferencing as a collection.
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

    /// Applies Go `getSafeValue` (`interpreter.go:567-579` @9ae6f10): float
    /// zero becomes integer zero, which is why `true && 0.0` evaluates to
    /// integer `0` and not `0.0`.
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

/// Go `strings.ToLower` approximation used by case-insensitive comparisons
/// and `contains`/`startsWith`/`endsWith`. `U+0130` is mapped to `i` like Go's
/// simple `unicode.ToLower` instead of Rust's two-character lowercase.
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

/// Case-insensitive key comparison approximating Go `strings.EqualFold`
/// (simple Unicode case folding, including U+017F long s as in
/// `pkg/common/host_platform.go:19` @9ae6f10).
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

/// Formats a float like Go `fmt.Sprintf("%.15G", f)`.
///
/// Go's `%G` with precision 15 uses scientific notation when the decimal
/// exponent is below `-4` or at least 15, trims trailing zeros, and prints
/// exponents with at least two digits (`1E-05`, `1E+19`).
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
        // Go IsTruthy has no struct or pointer cases; both hit `default: false`.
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
