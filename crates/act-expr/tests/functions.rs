//! Ports of Go `pkg/exprparser/functions_test.go` @9ae6f10.
//!
//! Every Go table case is reproduced. `hashFiles` runs against a test
//! `HashFilesSource` adapter over `tests/fixtures/go/pkg/exprparser/testdata`,
//! which contains the same fixture files as the Go testdata directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use act_expr::{
    Config, DefaultStatusCheck, EvalEnvironment, EvalError, Evaluator, HashFilesSource, Needs,
    Value,
};

fn evaluate(env: &EvalEnvironment, input: &str) -> Result<Value, EvalError> {
    let config = Config::default();
    Evaluator::new(env, &config).evaluate(input, DefaultStatusCheck::None)
}

fn assert_value_eq(actual: &Value, expected: &Value, case: &str) {
    assert_eq!(actual, expected, "case {case}");
}

fn expect_string(env: &EvalEnvironment, input: &str, case: &str) -> String {
    match evaluate(env, input).unwrap_or_else(|err| panic!("case {case}: unexpected error {err}")) {
        Value::String(text) => text,
        other => panic!("case {case}: expected string, got {other:?}"),
    }
}

fn expect_bool(env: &EvalEnvironment, input: &str, case: &str) -> bool {
    match evaluate(env, input).unwrap_or_else(|err| panic!("case {case}: unexpected error {err}")) {
        Value::Bool(flag) => flag,
        other => panic!("case {case}: expected bool, got {other:?}"),
    }
}

#[test]
fn test_function_contains() {
    let env = EvalEnvironment::default();
    let cases: &[(&str, bool, &str)] = &[
        ("contains('search', 'item') }}", false, "contains-str-str"),
        ("cOnTaInS('Hello', 'll') }}", true, "contains-str-casing"),
        ("contains('HELLO', 'll') }}", true, "contains-str-casing"),
        ("contains('3.141592', 3.14) }}", true, "contains-str-number"),
        ("contains(3.141592, '3.14') }}", true, "contains-number-str"),
        (
            "contains(3.141592, 3.14) }}",
            true,
            "contains-number-number",
        ),
        ("contains(true, 'u') }}", true, "contains-bool-str"),
        ("contains(null, '') }}", true, "contains-null-str"),
        (
            "contains(fromJSON('[\"first\",\"second\"]'), 'first') }}",
            true,
            "contains-item",
        ),
        (
            "contains(fromJSON('[null,\"second\"]'), '') }}",
            true,
            "contains-item-null-empty-str",
        ),
        (
            "contains(fromJSON('[\"\",\"second\"]'), null) }}",
            true,
            "contains-item-empty-str-null",
        ),
        (
            "contains(fromJSON('[true,\"second\"]'), 'true') }}",
            false,
            "contains-item-bool-arr",
        ),
        (
            "contains(fromJSON('[\"true\",\"second\"]'), true) }}",
            false,
            "contains-item-str-bool",
        ),
        (
            "contains(fromJSON('[3.14,\"second\"]'), '3.14') }}",
            true,
            "contains-item-number-str",
        ),
        (
            "contains(fromJSON('[3.14,\"second\"]'), 3.14) }}",
            true,
            "contains-item-number-number",
        ),
        (
            "contains(fromJSON('[\"\",\"second\"]'), fromJSON('[]')) }}",
            false,
            "contains-item-str-arr",
        ),
        (
            "contains(fromJSON('[\"\",\"second\"]'), fromJSON('{}')) }}",
            false,
            "contains-item-str-obj",
        ),
        (
            "contains(fromJSON('[{ \"first\": { \"result\": \"success\" }},{ \"second\": { \"result\": \"success\" }}]').first.result, 'success') }}",
            true,
            "multiple-contains-item",
        ),
        (
            "contains(fromJSON('[{ \"result\": \"success\" },{ \"result\": \"failure\" }]').*.result, 'failure') }}",
            true,
            "multiple-contains-dereferenced-failure-item",
        ),
        (
            "contains(fromJSON('[{ \"result\": \"failure\" },{ \"result\": \"success\" }]').*.result, 'success') }}",
            true,
            "multiple-contains-dereferenced-success-item",
        ),
        (
            "contains(fromJSON('[{ \"result\": \"failure\" },{ \"result\": \"success\" }]').*.result, 'notthere') }}",
            false,
            "multiple-contains-dereferenced-missing-item",
        ),
        (
            "contains(fromJSON('[{ \"result\": \"failure\", \"outputs\": { \"key\": \"val1\" } },{ \"result\": \"success\", \"outputs\": { \"key\": \"val2\" } }]').*.outputs.key, 'val1') }}",
            true,
            "multiple-contains-dereferenced-output-item",
        ),
        (
            "contains(fromJSON('[{ \"result\": \"failure\", \"outputs\": { \"key\": \"val1\" } },{ \"result\": \"success\", \"outputs\": { \"key\": \"val2\" } }]').*.outputs.key, 'val2') }}",
            true,
            "multiple-contains-dereferenced-output-item-2",
        ),
        (
            "contains(fromJSON('[{ \"result\": \"failure\", \"outputs\": { \"key\": \"val1\" } },{ \"result\": \"success\", \"outputs\": { \"key\": \"val2\" } }]').*.outputs.key, 'missing') }}",
            false,
            "multiple-contains-dereferenced-output-misssing-item",
        ),
    ];
    for (input, expected, case) in cases {
        assert_eq!(expect_bool(&env, input, case), *expected, "case {case}");
    }
}

#[test]
fn test_function_starts_with() {
    let env = EvalEnvironment::default();
    let cases: &[(&str, bool, &str)] = &[
        ("startsWith('search', 'se') }}", true, "startswith-string"),
        ("startsWith('search', 'sa') }}", false, "startswith-string"),
        (
            "startsWith('123search', '123s') }}",
            true,
            "startswith-string",
        ),
        ("startsWith(123, 's') }}", false, "startswith-string"),
        ("startsWith(123, '12') }}", true, "startswith-string"),
        ("startsWith('123', 12) }}", true, "startswith-string"),
        ("startsWith(null, '42') }}", false, "startswith-string"),
        ("startsWith('null', null) }}", true, "startswith-string"),
        ("startsWith('null', '') }}", true, "startswith-string"),
    ];
    for (input, expected, case) in cases {
        assert_eq!(expect_bool(&env, input, case), *expected, "case {case}");
    }
}

#[test]
fn test_function_ends_with() {
    let env = EvalEnvironment::default();
    let cases: &[(&str, bool, &str)] = &[
        ("endsWith('search', 'ch') }}", true, "endsWith-string"),
        ("endsWith('search', 'sa') }}", false, "endsWith-string"),
        ("endsWith('search123s', '123s') }}", true, "endsWith-string"),
        ("endsWith(123, 's') }}", false, "endsWith-string"),
        ("endsWith(123, '23') }}", true, "endsWith-string"),
        ("endsWith('123', 23) }}", true, "endsWith-string"),
        ("endsWith(null, '42') }}", false, "endsWith-string"),
        ("endsWith('null', null) }}", true, "endsWith-string"),
        ("endsWith('null', '') }}", true, "endsWith-string"),
    ];
    for (input, expected, case) in cases {
        assert_eq!(expect_bool(&env, input, case), *expected, "case {case}");
    }
}

#[test]
fn test_function_join() {
    let env = EvalEnvironment::default();
    let cases: &[(&str, &str, &str)] = &[
        ("join(fromJSON('[\"a\", \"b\"]'), ',')", "a,b", "join-arr"),
        ("join('string', ',')", "string", "join-str"),
        ("join(1, ',')", "1", "join-number"),
        ("join(null, ',')", "", "join-number"),
        (
            "join(fromJSON('[\"a\", \"b\", null]'), null)",
            "ab",
            "join-number",
        ),
        ("join(fromJSON('[\"a\", \"b\"]'))", "a,b", "join-number"),
        (
            "join(fromJSON('[\"a\", \"b\", null]'), 1)",
            "a1b1",
            "join-number",
        ),
    ];
    for (input, expected, case) in cases {
        let output = expect_string(&env, input, case);
        assert_eq!(output, *expected, "case {case}");
    }
}

#[test]
fn test_function_to_json() {
    let env = EvalEnvironment {
        env: BTreeMap::from([("key".to_string(), "value".to_string())]),
        ..Default::default()
    };
    let cases: &[(&str, &str, &str)] = &[
        ("toJSON(env) }}", "{\n  \"key\": \"value\"\n}", "toJSON"),
        ("toJSON(null)", "null", "toJSON-null"),
    ];
    for (input, expected, case) in cases {
        let output = expect_string(&env, input, case);
        assert_eq!(output, *expected, "case {case}");
    }
}

#[test]
fn test_function_from_json() {
    let env = EvalEnvironment::default();
    let input = r#"fromJSON('{"foo":"bar"}') }}"#;
    let output = evaluate(&env, input).unwrap();
    let expected = Value::Object(BTreeMap::from([("foo".to_string(), Value::from("bar"))]));
    assert_value_eq(&output, &expected, "fromJSON");
}

#[test]
fn test_function_hash_files() {
    struct FixtureTree;

    impl HashFilesSource for FixtureTree {
        fn walk(&self, root: &str, visit: &mut dyn FnMut(&str, bool)) -> Result<(), String> {
            fn walk_dir(
                dir: &Path,
                relative: &str,
                visit: &mut dyn FnMut(&str, bool),
            ) -> Result<(), String> {
                let mut entries: Vec<_> = std::fs::read_dir(dir)
                    .map_err(|err| err.to_string())?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|err| err.to_string())?;
                entries.sort_by_key(|entry| entry.file_name());
                for entry in entries {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let path = if relative.is_empty() {
                        name
                    } else {
                        format!("{relative}/{name}")
                    };
                    let file_type = entry.file_type().map_err(|err| err.to_string())?;
                    visit(&path, file_type.is_dir());
                    if file_type.is_dir() {
                        walk_dir(&entry.path(), &path, visit)?;
                    }
                }
                Ok(())
            }
            walk_dir(Path::new(root), "", visit)
        }

        fn read(&self, root: &str, relative_path: &str) -> Result<Vec<u8>, String> {
            std::fs::read(Path::new(root).join(relative_path)).map_err(|err| err.to_string())
        }
    }

    fn fixture_root() -> String {
        let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/go/pkg/exprparser/testdata");
        path.canonicalize()
            .expect("fixture testdata directory exists")
            .to_string_lossy()
            .into_owned()
    }

    let env = EvalEnvironment::default();
    let config = Config {
        working_dir: fixture_root(),
        hash_files: Some(Box::new(FixtureTree)),
        ..Default::default()
    };
    let cases: &[(&str, &str, &str)] = &[
        (
            "hashFiles('**/non-extant-files') }}",
            "",
            "hash-non-existing-file",
        ),
        (
            "hashFiles('**/non-extant-files', '**/more-non-extant-files') }}",
            "",
            "hash-multiple-non-existing-files",
        ),
        (
            "hashFiles('./for-hashing-1.txt') }}",
            "66a045b452102c59d840ec097d59d9467e13a3f34f6494e539ffd32c1bb35f18",
            "hash-single-file",
        ),
        (
            "hashFiles('./for-hashing-*.txt') }}",
            "8e5935e7e13368cd9688fe8f48a0955293676a021562582c7e848dafe13fb046",
            "hash-multiple-files",
        ),
        (
            "hashFiles('./for-hashing-*.txt', '!./for-hashing-2.txt') }}",
            "66a045b452102c59d840ec097d59d9467e13a3f34f6494e539ffd32c1bb35f18",
            "hash-negative-pattern",
        ),
        (
            "hashFiles('./for-hashing-**') }}",
            "c418ba693753c84115ced0da77f876cddc662b9054f4b129b90f822597ee2f94",
            "hash-multiple-files-and-directories",
        ),
        (
            "hashFiles('./for-hashing-3/**') }}",
            "6f5696b546a7a9d6d42a449dc9a56bef244aaa826601ef27466168846139d2c2",
            "hash-nested-directories",
        ),
        (
            "hashFiles('./for-hashing-3/**/nested-data.txt') }}",
            "8ecadfb49f7f978d0a9f3a957e9c8da6cc9ab871f5203b5d9f9d1dc87d8af18c",
            "hash-nested-directories-2",
        ),
    ];
    for (input, expected, case) in cases {
        let output = Evaluator::new(&env, &config)
            .evaluate(input, DefaultStatusCheck::None)
            .unwrap_or_else(|err| panic!("case {case}: unexpected error {err}"));
        let Value::String(text) = output else {
            panic!("case {case}: expected string, got {output:?}");
        };
        assert_eq!(text, *expected, "case {case}");
    }
}

#[test]
fn test_function_format() {
    let env = EvalEnvironment {
        github: Some(act_expr::GithubContext::default()),
        ..Default::default()
    };
    let cases: &[(&str, &str, Value, Option<&str>)] = &[
        (
            "format('text')",
            "format-plain-string",
            Value::from("text"),
            None,
        ),
        (
            "format('Hello {0} {1} {2}!', 'Mona', 'the', 'Octocat')",
            "format-with-placeholders",
            Value::from("Hello Mona the Octocat!"),
            None,
        ),
        (
            "format('{{Hello {0} {1} {2}!}}', 'Mona', 'the', 'Octocat')",
            "format-with-escaped-braces",
            Value::from("{Hello Mona the Octocat!}"),
            None,
        ),
        (
            "format('{{0}}', 'test')",
            "format-with-escaped-braces",
            Value::from("{0}"),
            None,
        ),
        (
            "format('{{{0}}}', 'test')",
            "format-with-escaped-braces-and-value",
            Value::from("{test}"),
            None,
        ),
        (
            "format('}}')",
            "format-output-closing-brace",
            Value::from("}"),
            None,
        ),
        (
            "format('Hello \"{0}\" {1} {2} {3} {4}', null, true, -3.14, NaN, Infinity)",
            "format-with-primitives",
            Value::from("Hello \"\" true -3.14 NaN Infinity"),
            None,
        ),
        (
            "format('Hello \"{0}\" {1} {2}', fromJSON('[0, true, \"abc\"]'), fromJSON('[{\"a\":1}]'), fromJSON('{\"a\":{\"b\":1}}'))",
            "format-with-complex-types",
            Value::from("Hello \"Array\" Array Object"),
            None,
        ),
        (
            "format(true)",
            "format-with-primitive-args",
            Value::from("true"),
            None,
        ),
        (
            "format('echo Hello {0} ${{Test}}', github.undefined_property)",
            "format-with-undefined-value",
            Value::from("echo Hello  ${Test}"),
            None,
        ),
        (
            "format('{0}}', '{1}', 'World')",
            "format-invalid-format-string",
            Value::Null,
            Some(
                "Closing bracket without opening one. The following format string is invalid: '{0}}'",
            ),
        ),
        (
            "format('{0', '{1}', 'World')",
            "format-invalid-format-string",
            Value::Null,
            Some("Unclosed brackets. The following format string is invalid: '{0'"),
        ),
        (
            "format('{2}', '{1}', 'World')",
            "format-invalid-replacement-reference",
            Value::from(""),
            Some("The following format string references more arguments than were supplied: '{2}'"),
        ),
        (
            "format('{2147483648}')",
            "format-invalid-replacement-reference",
            Value::from(""),
            Some("The following format string is invalid: '{2147483648}'"),
        ),
        (
            "format('{0} {1} {2} {3}', 1.0, 1.1, 1234567890.0, 12345678901234567890.0)",
            "format-floats",
            Value::from("1 1.1 1234567890 1.23456789012346E+19"),
            None,
        ),
    ];
    for (input, case, expected, error) in cases {
        let result = evaluate(&env, input);
        match error {
            Some(message) => {
                let err = result.expect_err("expected an error");
                assert_eq!(err.to_string(), *message, "case {case}");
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
fn test_map_contains() {
    let env = EvalEnvironment {
        needs: BTreeMap::from([
            (
                "first-job".to_string(),
                Needs {
                    outputs: BTreeMap::new(),
                    result: "success".to_string(),
                },
            ),
            (
                "second-job".to_string(),
                Needs {
                    outputs: BTreeMap::new(),
                    result: "failure".to_string(),
                },
            ),
        ]),
        ..Default::default()
    };
    let output = evaluate(&env, "contains(needs.*.result, 'failure')").unwrap();
    assert_value_eq(&output, &Value::Bool(true), "map-contains");
}
