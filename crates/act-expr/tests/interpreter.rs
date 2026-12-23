//! Ports of Go `pkg/exprparser/interpreter_test.go` @9ae6f10.
//!
//! Each Go test table is reproduced case-for-case; case counts match the Go
//! source (see the S04 delivery report for the mapping table).

#![allow(clippy::approx_constant)]

use std::collections::BTreeMap;

use act_expr::{
    Config, DefaultStatusCheck, EvalEnvironment, EvalError, Evaluator, GithubContext, JobContext,
    Needs, StepResult, StepStatus, Value,
};

fn evaluate(env: &EvalEnvironment, input: &str) -> Result<Value, EvalError> {
    let config = Config::default();
    Evaluator::new(env, &config).evaluate(input, DefaultStatusCheck::None)
}

fn assert_value_eq(actual: &Value, expected: &Value, case: &str) {
    let equal = match (actual, expected) {
        (Value::Float(left), Value::Float(right)) if left.is_nan() && right.is_nan() => true,
        _ => actual == expected,
    };
    assert!(equal, "case {case}: expected {expected:?}, got {actual:?}");
}

fn default_github_push() -> GithubContext {
    GithubContext {
        action: "push".to_string(),
        ..Default::default()
    }
}

#[test]
fn test_literals() {
    let env = EvalEnvironment::default();
    let cases: &[(&str, Value, &str)] = &[
        ("true", Value::Bool(true), "true"),
        ("false", Value::Bool(false), "false"),
        ("null", Value::Null, "null"),
        ("123", Value::Int(123), "integer"),
        ("-9.7", Value::Float(-9.7), "float"),
        ("0xff", Value::Int(255), "hex"),
        ("-2.99e-2", Value::Float(-2.99e-2), "exponential"),
        ("'foo'", Value::from("foo"), "string"),
        ("'it''s foo'", Value::from("it's foo"), "string"),
    ];
    for (input, expected, case) in cases {
        let output = evaluate(&env, input).unwrap();
        assert_value_eq(&output, expected, case);
    }
}

#[test]
fn test_operators() {
    fn object(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
        Value::Object(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    }
    fn commit(username: &str) -> Value {
        object([("author", object([("username", Value::from(username))]))])
    }
    let event = BTreeMap::from([(
        "commits".to_string(),
        Value::Array(vec![commit("someone"), commit("someone-else")]),
    )]);
    let env = EvalEnvironment {
        github: Some(GithubContext {
            action: "push".to_string(),
            event,
            ..Default::default()
        }),
        ..Default::default()
    };
    let cases: &[(&str, &str, Value, Option<&str>)] = &[
        (
            "(false || (false || true))",
            "logical-grouping",
            Value::Bool(true),
            None,
        ),
        (
            "github.action",
            "property-dereference",
            Value::from("push"),
            None,
        ),
        (
            "github['action']",
            "property-index",
            Value::from("push"),
            None,
        ),
        ("github.action[0]", "string-index", Value::Null, None),
        ("github.action['0']", "string-index", Value::Null, None),
        (
            "fromJSON('[0,1]')[1]",
            "array-index",
            Value::Float(1.0),
            None,
        ),
        ("fromJSON('[0,1]')[1.1]", "array-index", Value::Null, None),
        (
            "(github.event.commits.*.author.username)[0]",
            "array-index-0",
            Value::from("someone"),
            None,
        ),
        (
            "fromJSON('[0,1]')[2]",
            "array-index-out-of-bounds-0",
            Value::Null,
            None,
        ),
        (
            "fromJSON('[0,1]')[34553]",
            "array-index-out-of-bounds-1",
            Value::Null,
            None,
        ),
        (
            "fromJSON('[0,1]')[-1]",
            "array-index-out-of-bounds-2",
            Value::Null,
            None,
        ),
        (
            "fromJSON('[0,1]')[-34553]",
            "array-index-out-of-bounds-3",
            Value::Null,
            None,
        ),
        ("!true", "not", Value::Bool(false), None),
        ("1 < 2", "less-than", Value::Bool(true), None),
        ("'b' <= 'a'", "less-than-or-equal", Value::Bool(false), None),
        ("1 > 2", "greater-than", Value::Bool(false), None),
        (
            "'b' >= 'a'",
            "greater-than-or-equal",
            Value::Bool(true),
            None,
        ),
        ("'a' == 'a'", "equal", Value::Bool(true), None),
        ("'a' != 'a'", "not-equal", Value::Bool(false), None),
        ("true && false", "and", Value::Bool(false), None),
        ("true || false", "or", Value::Bool(true), None),
        (
            "fromJSON('{}') && true",
            "and-boolean-object",
            Value::Bool(true),
            None,
        ),
        (
            "fromJSON('{}') || false",
            "or-boolean-object",
            Value::Object(BTreeMap::new()),
            None,
        ),
        (
            "github.event.commits[0].author.username != github.event.commits[1].author.username",
            "property-comparison1",
            Value::Bool(true),
            None,
        ),
        (
            "github.event.commits[0].author.username1 != github.event.commits[1].author.username",
            "property-comparison2",
            Value::Bool(true),
            None,
        ),
        (
            "github.event.commits[0].author.username != github.event.commits[1].author.username1",
            "property-comparison3",
            Value::Bool(true),
            None,
        ),
        (
            "github.event.commits[0].author.username1 != github.event.commits[1].author.username2",
            "property-comparison4",
            Value::Bool(true),
            None,
        ),
        (
            "secrets != env",
            "property-comparison5",
            Value::Null,
            Some("Compare not implemented for types: left: map, right: map"),
        ),
    ];
    for (input, case, expected, error) in cases {
        let result = evaluate(&env, input);
        match error {
            Some(message) => {
                let err = result.expect_err("expected an error");
                assert_eq!(err.to_string(), *message, "case {case}");
                // Go asserts the output equals the table expectation (nil) even on error.
                let output = Value::Null;
                assert_value_eq(&output, expected, case);
            }
            None => {
                let output =
                    result.unwrap_or_else(|err| panic!("case {case}: unexpected error {err}"));
                assert_value_eq(&output, expected, case);
            }
        }
    }
}

#[test]
fn test_operators_compare() {
    let env = EvalEnvironment {
        github: Some(default_github_push()),
        ..Default::default()
    };
    let cases: &[(&str, Value, &str)] = &[
        ("!null", Value::Bool(true), "not-null"),
        ("!-10", Value::Bool(false), "not-neg-num"),
        ("!0", Value::Bool(true), "not-zero"),
        ("!3.14", Value::Bool(false), "not-pos-float"),
        ("!''", Value::Bool(true), "not-empty-str"),
        ("!'abc'", Value::Bool(false), "not-str"),
        ("!fromJSON('{}')", Value::Bool(false), "not-obj"),
        ("!fromJSON('[]')", Value::Bool(false), "not-arr"),
        ("null == 0 }}", Value::Bool(true), "null-coercion"),
        ("true == 1 }}", Value::Bool(true), "boolean-coercion"),
        ("'' == 0 }}", Value::Bool(true), "string-0-coercion"),
        ("'3' == 3 }}", Value::Bool(true), "string-3-coercion"),
        ("0 == null }}", Value::Bool(true), "null-coercion-alt"),
        ("1 == true }}", Value::Bool(true), "boolean-coercion-alt"),
        ("0 == '' }}", Value::Bool(true), "string-0-coercion-alt"),
        ("3 == '3' }}", Value::Bool(true), "string-3-coercion-alt"),
        ("'TEST' == 'test' }}", Value::Bool(true), "string-casing"),
        ("true > false }}", Value::Bool(true), "bool-greater-than"),
        (
            "true >= false }}",
            Value::Bool(true),
            "bool-greater-than-eq",
        ),
        ("true >= true }}", Value::Bool(true), "bool-greater-than-1"),
        ("true != false }}", Value::Bool(true), "bool-not-equal"),
        (
            "fromJSON('{}') < 2 }}",
            Value::Bool(false),
            "object-with-less",
        ),
        (
            "fromJSON('{}') < fromJSON('[]') }}",
            Value::Bool(false),
            "object/arr-with-lt",
        ),
        (
            "fromJSON('{}') > fromJSON('[]') }}",
            Value::Bool(false),
            "object/arr-with-gt",
        ),
    ];
    for (input, expected, case) in cases {
        let output = evaluate(&env, input)
            .unwrap_or_else(|err| panic!("case {case}: unexpected error {err}"));
        assert_value_eq(&output, expected, case);
    }
}

#[test]
fn test_operators_boolean_evaluation() {
    let env = EvalEnvironment {
        github: Some(default_github_push()),
        ..Default::default()
    };
    let cases: &[(&str, Value, &str)] = &[
        ("true && true", Value::Bool(true), "true-and"),
        ("true && false", Value::Bool(false), "true-and"),
        ("true && null", Value::Null, "true-and"),
        ("true && -10", Value::Int(-10), "true-and"),
        ("true && 0", Value::Int(0), "true-and"),
        ("true && 10", Value::Int(10), "true-and"),
        ("true && 3.14", Value::Float(3.14), "true-and"),
        ("true && 0.0", Value::Int(0), "true-and"),
        ("true && Infinity", Value::Float(f64::INFINITY), "true-and"),
        ("true && NaN", Value::Float(f64::NAN), "true-and"),
        ("true && ''", Value::from(""), "true-and"),
        ("true && 'abc'", Value::from("abc"), "true-and"),
        ("false && true", Value::Bool(false), "false-and"),
        ("false && false", Value::Bool(false), "false-and"),
        ("false && null", Value::Bool(false), "false-and"),
        ("false && -10", Value::Bool(false), "false-and"),
        ("false && 0", Value::Bool(false), "false-and"),
        ("false && 10", Value::Bool(false), "false-and"),
        ("false && 3.14", Value::Bool(false), "false-and"),
        ("false && 0.0", Value::Bool(false), "false-and"),
        ("false && Infinity", Value::Bool(false), "false-and"),
        ("false && NaN", Value::Bool(false), "false-and"),
        ("false && ''", Value::Bool(false), "false-and"),
        ("false && 'abc'", Value::Bool(false), "false-and"),
        ("true || true", Value::Bool(true), "true-or"),
        ("true || false", Value::Bool(true), "true-or"),
        ("true || null", Value::Bool(true), "true-or"),
        ("true || -10", Value::Bool(true), "true-or"),
        ("true || 0", Value::Bool(true), "true-or"),
        ("true || 10", Value::Bool(true), "true-or"),
        ("true || 3.14", Value::Bool(true), "true-or"),
        ("true || 0.0", Value::Bool(true), "true-or"),
        ("true || Infinity", Value::Bool(true), "true-or"),
        ("true || NaN", Value::Bool(true), "true-or"),
        ("true || ''", Value::Bool(true), "true-or"),
        ("true || 'abc'", Value::Bool(true), "true-or"),
        ("false || true", Value::Bool(true), "false-or"),
        ("false || false", Value::Bool(false), "false-or"),
        ("false || null", Value::Null, "false-or"),
        ("false || -10", Value::Int(-10), "false-or"),
        ("false || 0", Value::Int(0), "false-or"),
        ("false || 10", Value::Int(10), "false-or"),
        ("false || 3.14", Value::Float(3.14), "false-or"),
        ("false || 0.0", Value::Int(0), "false-or"),
        ("false || Infinity", Value::Float(f64::INFINITY), "false-or"),
        ("false || NaN", Value::Float(f64::NAN), "false-or"),
        ("false || ''", Value::from(""), "false-or"),
        ("false || 'abc'", Value::from("abc"), "false-or"),
        ("null && true", Value::Null, "null-and"),
        ("null && false", Value::Null, "null-and"),
        ("null && null", Value::Null, "null-and"),
        ("null && -10", Value::Null, "null-and"),
        ("null && 0", Value::Null, "null-and"),
        ("null && 10", Value::Null, "null-and"),
        ("null && 3.14", Value::Null, "null-and"),
        ("null && 0.0", Value::Null, "null-and"),
        ("null && Infinity", Value::Null, "null-and"),
        ("null && NaN", Value::Null, "null-and"),
        ("null && ''", Value::Null, "null-and"),
        ("null && 'abc'", Value::Null, "null-and"),
        ("null || true", Value::Bool(true), "null-or"),
        ("null || false", Value::Bool(false), "null-or"),
        ("null || null", Value::Null, "null-or"),
        ("null || -10", Value::Int(-10), "null-or"),
        ("null || 0", Value::Int(0), "null-or"),
        ("null || 10", Value::Int(10), "null-or"),
        ("null || 3.14", Value::Float(3.14), "null-or"),
        ("null || 0.0", Value::Int(0), "null-or"),
        ("null || Infinity", Value::Float(f64::INFINITY), "null-or"),
        ("null || NaN", Value::Float(f64::NAN), "null-or"),
        ("null || ''", Value::from(""), "null-or"),
        ("null || 'abc'", Value::from("abc"), "null-or"),
        ("-10 && true", Value::Bool(true), "neg-num-and"),
        ("-10 && false", Value::Bool(false), "neg-num-and"),
        ("-10 && null", Value::Null, "neg-num-and"),
        ("-10 && -10", Value::Int(-10), "neg-num-and"),
        ("-10 && 0", Value::Int(0), "neg-num-and"),
        ("-10 && 10", Value::Int(10), "neg-num-and"),
        ("-10 && 3.14", Value::Float(3.14), "neg-num-and"),
        ("-10 && 0.0", Value::Int(0), "neg-num-and"),
        (
            "-10 && Infinity",
            Value::Float(f64::INFINITY),
            "neg-num-and",
        ),
        ("-10 && NaN", Value::Float(f64::NAN), "neg-num-and"),
        ("-10 && ''", Value::from(""), "neg-num-and"),
        ("-10 && 'abc'", Value::from("abc"), "neg-num-and"),
        ("-10 || true", Value::Int(-10), "neg-num-or"),
        ("-10 || false", Value::Int(-10), "neg-num-or"),
        ("-10 || null", Value::Int(-10), "neg-num-or"),
        ("-10 || -10", Value::Int(-10), "neg-num-or"),
        ("-10 || 0", Value::Int(-10), "neg-num-or"),
        ("-10 || 10", Value::Int(-10), "neg-num-or"),
        ("-10 || 3.14", Value::Int(-10), "neg-num-or"),
        ("-10 || 0.0", Value::Int(-10), "neg-num-or"),
        ("-10 || Infinity", Value::Int(-10), "neg-num-or"),
        ("-10 || NaN", Value::Int(-10), "neg-num-or"),
        ("-10 || ''", Value::Int(-10), "neg-num-or"),
        ("-10 || 'abc'", Value::Int(-10), "neg-num-or"),
        ("0 && true", Value::Int(0), "zero-and"),
        ("0 && false", Value::Int(0), "zero-and"),
        ("0 && null", Value::Int(0), "zero-and"),
        ("0 && -10", Value::Int(0), "zero-and"),
        ("0 && 0", Value::Int(0), "zero-and"),
        ("0 && 10", Value::Int(0), "zero-and"),
        ("0 && 3.14", Value::Int(0), "zero-and"),
        ("0 && 0.0", Value::Int(0), "zero-and"),
        ("0 && Infinity", Value::Int(0), "zero-and"),
        ("0 && NaN", Value::Int(0), "zero-and"),
        ("0 && ''", Value::Int(0), "zero-and"),
        ("0 && 'abc'", Value::Int(0), "zero-and"),
        ("0 || true", Value::Bool(true), "zero-or"),
        ("0 || false", Value::Bool(false), "zero-or"),
        ("0 || null", Value::Null, "zero-or"),
        ("0 || -10", Value::Int(-10), "zero-or"),
        ("0 || 0", Value::Int(0), "zero-or"),
        ("0 || 10", Value::Int(10), "zero-or"),
        ("0 || 3.14", Value::Float(3.14), "zero-or"),
        ("0 || 0.0", Value::Int(0), "zero-or"),
        ("0 || Infinity", Value::Float(f64::INFINITY), "zero-or"),
        ("0 || NaN", Value::Float(f64::NAN), "zero-or"),
        ("0 || ''", Value::from(""), "zero-or"),
        ("0 || 'abc'", Value::from("abc"), "zero-or"),
        ("10 && true", Value::Bool(true), "pos-num-and"),
        ("10 && false", Value::Bool(false), "pos-num-and"),
        ("10 && null", Value::Null, "pos-num-and"),
        ("10 && -10", Value::Int(-10), "pos-num-and"),
        ("10 && 0", Value::Int(0), "pos-num-and"),
        ("10 && 10", Value::Int(10), "pos-num-and"),
        ("10 && 3.14", Value::Float(3.14), "pos-num-and"),
        ("10 && 0.0", Value::Int(0), "pos-num-and"),
        ("10 && Infinity", Value::Float(f64::INFINITY), "pos-num-and"),
        ("10 && NaN", Value::Float(f64::NAN), "pos-num-and"),
        ("10 && ''", Value::from(""), "pos-num-and"),
        ("10 && 'abc'", Value::from("abc"), "pos-num-and"),
        ("10 || true", Value::Int(10), "pos-num-or"),
        ("10 || false", Value::Int(10), "pos-num-or"),
        ("10 || null", Value::Int(10), "pos-num-or"),
        ("10 || -10", Value::Int(10), "pos-num-or"),
        ("10 || 0", Value::Int(10), "pos-num-or"),
        ("10 || 10", Value::Int(10), "pos-num-or"),
        ("10 || 3.14", Value::Int(10), "pos-num-or"),
        ("10 || 0.0", Value::Int(10), "pos-num-or"),
        ("10 || Infinity", Value::Int(10), "pos-num-or"),
        ("10 || NaN", Value::Int(10), "pos-num-or"),
        ("10 || ''", Value::Int(10), "pos-num-or"),
        ("10 || 'abc'", Value::Int(10), "pos-num-or"),
        ("3.14 && true", Value::Bool(true), "pos-float-and"),
        ("3.14 && false", Value::Bool(false), "pos-float-and"),
        ("3.14 && null", Value::Null, "pos-float-and"),
        ("3.14 && -10", Value::Int(-10), "pos-float-and"),
        ("3.14 && 0", Value::Int(0), "pos-float-and"),
        ("3.14 && 10", Value::Int(10), "pos-float-and"),
        ("3.14 && 3.14", Value::Float(3.14), "pos-float-and"),
        ("3.14 && 0.0", Value::Int(0), "pos-float-and"),
        (
            "3.14 && Infinity",
            Value::Float(f64::INFINITY),
            "pos-float-and",
        ),
        ("3.14 && NaN", Value::Float(f64::NAN), "pos-float-and"),
        ("3.14 && ''", Value::from(""), "pos-float-and"),
        ("3.14 && 'abc'", Value::from("abc"), "pos-float-and"),
        ("3.14 || true", Value::Float(3.14), "pos-float-or"),
        ("3.14 || false", Value::Float(3.14), "pos-float-or"),
        ("3.14 || null", Value::Float(3.14), "pos-float-or"),
        ("3.14 || -10", Value::Float(3.14), "pos-float-or"),
        ("3.14 || 0", Value::Float(3.14), "pos-float-or"),
        ("3.14 || 10", Value::Float(3.14), "pos-float-or"),
        ("3.14 || 3.14", Value::Float(3.14), "pos-float-or"),
        ("3.14 || 0.0", Value::Float(3.14), "pos-float-or"),
        ("3.14 || Infinity", Value::Float(3.14), "pos-float-or"),
        ("3.14 || NaN", Value::Float(3.14), "pos-float-or"),
        ("3.14 || ''", Value::Float(3.14), "pos-float-or"),
        ("3.14 || 'abc'", Value::Float(3.14), "pos-float-or"),
        ("Infinity && true", Value::Bool(true), "pos-inf-and"),
        ("Infinity && false", Value::Bool(false), "pos-inf-and"),
        ("Infinity && null", Value::Null, "pos-inf-and"),
        ("Infinity && -10", Value::Int(-10), "pos-inf-and"),
        ("Infinity && 0", Value::Int(0), "pos-inf-and"),
        ("Infinity && 10", Value::Int(10), "pos-inf-and"),
        ("Infinity && 3.14", Value::Float(3.14), "pos-inf-and"),
        ("Infinity && 0.0", Value::Int(0), "pos-inf-and"),
        (
            "Infinity && Infinity",
            Value::Float(f64::INFINITY),
            "pos-inf-and",
        ),
        ("Infinity && NaN", Value::Float(f64::NAN), "pos-inf-and"),
        ("Infinity && ''", Value::from(""), "pos-inf-and"),
        ("Infinity && 'abc'", Value::from("abc"), "pos-inf-and"),
        (
            "Infinity || true",
            Value::Float(f64::INFINITY),
            "pos-inf-or",
        ),
        (
            "Infinity || false",
            Value::Float(f64::INFINITY),
            "pos-inf-or",
        ),
        (
            "Infinity || null",
            Value::Float(f64::INFINITY),
            "pos-inf-or",
        ),
        ("Infinity || -10", Value::Float(f64::INFINITY), "pos-inf-or"),
        ("Infinity || 0", Value::Float(f64::INFINITY), "pos-inf-or"),
        ("Infinity || 10", Value::Float(f64::INFINITY), "pos-inf-or"),
        (
            "Infinity || 3.14",
            Value::Float(f64::INFINITY),
            "pos-inf-or",
        ),
        ("Infinity || 0.0", Value::Float(f64::INFINITY), "pos-inf-or"),
        (
            "Infinity || Infinity",
            Value::Float(f64::INFINITY),
            "pos-inf-or",
        ),
        ("Infinity || NaN", Value::Float(f64::INFINITY), "pos-inf-or"),
        ("Infinity || ''", Value::Float(f64::INFINITY), "pos-inf-or"),
        (
            "Infinity || 'abc'",
            Value::Float(f64::INFINITY),
            "pos-inf-or",
        ),
        ("NaN && true", Value::Float(f64::NAN), "nan-and"),
        ("NaN && false", Value::Float(f64::NAN), "nan-and"),
        ("NaN && null", Value::Float(f64::NAN), "nan-and"),
        ("NaN && -10", Value::Float(f64::NAN), "nan-and"),
        ("NaN && 0", Value::Float(f64::NAN), "nan-and"),
        ("NaN && 10", Value::Float(f64::NAN), "nan-and"),
        ("NaN && 3.14", Value::Float(f64::NAN), "nan-and"),
        ("NaN && 0.0", Value::Float(f64::NAN), "nan-and"),
        ("NaN && Infinity", Value::Float(f64::NAN), "nan-and"),
        ("NaN && NaN", Value::Float(f64::NAN), "nan-and"),
        ("NaN && ''", Value::Float(f64::NAN), "nan-and"),
        ("NaN && 'abc'", Value::Float(f64::NAN), "nan-and"),
        ("NaN || true", Value::Bool(true), "nan-or"),
        ("NaN || false", Value::Bool(false), "nan-or"),
        ("NaN || null", Value::Null, "nan-or"),
        ("NaN || -10", Value::Int(-10), "nan-or"),
        ("NaN || 0", Value::Int(0), "nan-or"),
        ("NaN || 10", Value::Int(10), "nan-or"),
        ("NaN || 3.14", Value::Float(3.14), "nan-or"),
        ("NaN || 0.0", Value::Int(0), "nan-or"),
        ("NaN || Infinity", Value::Float(f64::INFINITY), "nan-or"),
        ("NaN || NaN", Value::Float(f64::NAN), "nan-or"),
        ("NaN || ''", Value::from(""), "nan-or"),
        ("NaN || 'abc'", Value::from("abc"), "nan-or"),
        ("'' && true", Value::from(""), "empty-str-and"),
        ("'' && false", Value::from(""), "empty-str-and"),
        ("'' && null", Value::from(""), "empty-str-and"),
        ("'' && -10", Value::from(""), "empty-str-and"),
        ("'' && 0", Value::from(""), "empty-str-and"),
        ("'' && 10", Value::from(""), "empty-str-and"),
        ("'' && 3.14", Value::from(""), "empty-str-and"),
        ("'' && 0.0", Value::from(""), "empty-str-and"),
        ("'' && Infinity", Value::from(""), "empty-str-and"),
        ("'' && NaN", Value::from(""), "empty-str-and"),
        ("'' && ''", Value::from(""), "empty-str-and"),
        ("'' && 'abc'", Value::from(""), "empty-str-and"),
        ("'' || true", Value::Bool(true), "empty-str-or"),
        ("'' || false", Value::Bool(false), "empty-str-or"),
        ("'' || null", Value::Null, "empty-str-or"),
        ("'' || -10", Value::Int(-10), "empty-str-or"),
        ("'' || 0", Value::Int(0), "empty-str-or"),
        ("'' || 10", Value::Int(10), "empty-str-or"),
        ("'' || 3.14", Value::Float(3.14), "empty-str-or"),
        ("'' || 0.0", Value::Int(0), "empty-str-or"),
        (
            "'' || Infinity",
            Value::Float(f64::INFINITY),
            "empty-str-or",
        ),
        ("'' || NaN", Value::Float(f64::NAN), "empty-str-or"),
        ("'' || ''", Value::from(""), "empty-str-or"),
        ("'' || 'abc'", Value::from("abc"), "empty-str-or"),
        ("'abc' && true", Value::Bool(true), "str-and"),
        ("'abc' && false", Value::Bool(false), "str-and"),
        ("'abc' && null", Value::Null, "str-and"),
        ("'abc' && -10", Value::Int(-10), "str-and"),
        ("'abc' && 0", Value::Int(0), "str-and"),
        ("'abc' && 10", Value::Int(10), "str-and"),
        ("'abc' && 3.14", Value::Float(3.14), "str-and"),
        ("'abc' && 0.0", Value::Int(0), "str-and"),
        ("'abc' && Infinity", Value::Float(f64::INFINITY), "str-and"),
        ("'abc' && NaN", Value::Float(f64::NAN), "str-and"),
        ("'abc' && ''", Value::from(""), "str-and"),
        ("'abc' && 'abc'", Value::from("abc"), "str-and"),
        ("'abc' || true", Value::from("abc"), "str-or"),
        ("'abc' || false", Value::from("abc"), "str-or"),
        ("'abc' || null", Value::from("abc"), "str-or"),
        ("'abc' || -10", Value::from("abc"), "str-or"),
        ("'abc' || 0", Value::from("abc"), "str-or"),
        ("'abc' || 10", Value::from("abc"), "str-or"),
        ("'abc' || 3.14", Value::from("abc"), "str-or"),
        ("'abc' || 0.0", Value::from("abc"), "str-or"),
        ("'abc' || Infinity", Value::from("abc"), "str-or"),
        ("'abc' || NaN", Value::from("abc"), "str-or"),
        ("'abc' || ''", Value::from("abc"), "str-or"),
        ("'abc' || 'abc'", Value::from("abc"), "str-or"),
        ("0.0 && true", Value::Int(0), "float-evaluation-0-alt"),
        (
            "-1.5 && true",
            Value::Bool(true),
            "float-evaluation-neg-alt",
        ),
    ];
    for (input, expected, case) in cases {
        let output = evaluate(&env, input)
            .unwrap_or_else(|err| panic!("case {case}: unexpected error {err}"));
        assert_value_eq(&output, expected, case);
    }
}

#[test]
fn test_contexts() {
    let mut steps = BTreeMap::new();
    steps.insert(
        "step-id".to_string(),
        StepResult {
            outputs: BTreeMap::from([("name".to_string(), "value".to_string())]),
            ..Default::default()
        },
    );
    steps.insert(
        "step-id2".to_string(),
        StepResult {
            outcome: StepStatus::Failure,
            conclusion: StepStatus::Skipped,
            ..Default::default()
        },
    );
    let needs_value = Needs {
        outputs: BTreeMap::from([("output-name".to_string(), "value".to_string())]),
        result: "success".to_string(),
    };
    let env = EvalEnvironment {
        github: Some(default_github_push()),
        env: BTreeMap::from([("TEST".to_string(), "value".to_string())]),
        job: Some(JobContext {
            status: "success".to_string(),
            ..Default::default()
        }),
        steps,
        runner: BTreeMap::from([
            ("os".to_string(), Value::from("Linux")),
            ("temp".to_string(), Value::from("/tmp")),
            (
                "tool_cache".to_string(),
                Value::from("/opt/hostedtoolcache"),
            ),
        ]),
        secrets: BTreeMap::from([("name".to_string(), "value".to_string())]),
        vars: BTreeMap::from([("name".to_string(), "value".to_string())]),
        strategy: BTreeMap::from([("fail-fast".to_string(), Value::from(true))]),
        matrix: BTreeMap::from([("os".to_string(), Value::from("Linux"))]),
        needs: BTreeMap::from([
            ("job-id".to_string(), needs_value.clone()),
            ("another-job-id".to_string(), needs_value),
        ]),
        inputs: BTreeMap::from([("name".to_string(), Value::from("value"))]),
        ..Default::default()
    };
    let cases: &[(&str, Value, &str)] = &[
        ("github.action", Value::from("push"), "github-context"),
        (
            "github.event.commits[0].message",
            Value::Null,
            "github-context-noexist-prop",
        ),
        (
            "fromjson('{\"commits\":[]}').commits[0].message",
            Value::Null,
            "github-context-noexist-prop",
        ),
        (
            "github.event.pull_request.labels.*.name",
            Value::Null,
            "github-context-noexist-prop",
        ),
        ("env.TEST", Value::from("value"), "env-context"),
        ("job.status", Value::from("success"), "job-context"),
        (
            "steps.step-id.outputs.name",
            Value::from("value"),
            "steps-context",
        ),
        (
            "steps.step-id.conclusion",
            Value::from("success"),
            "steps-context-conclusion",
        ),
        (
            "steps.step-id.conclusion && true",
            Value::Bool(true),
            "steps-context-conclusion",
        ),
        (
            "steps.step-id2.conclusion",
            Value::from("skipped"),
            "steps-context-conclusion",
        ),
        (
            "steps.step-id2.conclusion && true",
            Value::Bool(true),
            "steps-context-conclusion",
        ),
        (
            "steps.step-id.outcome",
            Value::from("success"),
            "steps-context-outcome",
        ),
        (
            "steps.step-id['outcome']",
            Value::from("success"),
            "steps-context-outcome",
        ),
        (
            "steps.step-id.outcome == 'success'",
            Value::Bool(true),
            "steps-context-outcome",
        ),
        (
            "steps.step-id['outcome'] == 'success'",
            Value::Bool(true),
            "steps-context-outcome",
        ),
        (
            "steps.step-id.outcome && true",
            Value::Bool(true),
            "steps-context-outcome",
        ),
        (
            "steps['step-id']['outcome'] && true",
            Value::Bool(true),
            "steps-context-outcome",
        ),
        (
            "steps.step-id2.outcome",
            Value::from("failure"),
            "steps-context-outcome",
        ),
        (
            "steps.step-id2.outcome && true",
            Value::Bool(true),
            "steps-context-outcome",
        ),
        ("runner.os", Value::from("Linux"), "runner-context"),
        ("secrets.name", Value::from("value"), "secrets-context"),
        ("vars.name", Value::from("value"), "vars-context"),
        ("strategy.fail-fast", Value::Bool(true), "strategy-context"),
        ("matrix.os", Value::from("Linux"), "matrix-context"),
        (
            "needs.job-id.outputs.output-name",
            Value::from("value"),
            "needs-context",
        ),
        (
            "needs.job-id.result",
            Value::from("success"),
            "needs-context",
        ),
        (
            "contains(needs.*.result, 'success')",
            Value::Bool(true),
            "needs-wildcard-context-contains-success",
        ),
        (
            "contains(needs.*.result, 'failure')",
            Value::Bool(false),
            "needs-wildcard-context-contains-failure",
        ),
        ("inputs.name", Value::from("value"), "inputs-context"),
    ];
    for (input, expected, case) in cases {
        let output = evaluate(&env, input)
            .unwrap_or_else(|err| panic!("case {case}: unexpected error {err}"));
        assert_value_eq(&output, expected, case);
    }
}
