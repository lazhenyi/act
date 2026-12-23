//! Additional behavior tests beyond the ported Go tables: Go-compatible JSON
//! output, `fromJSON` diagnostics, function edge cases, default status-check
//! injection, job-level status functions, and the `hashFiles` I/O port.

use std::collections::BTreeMap;

use act_expr::{
    Config, DefaultStatusCheck, EvalEnvironment, EvalError, Evaluator, GithubContext,
    HashFilesSource, JobContainer, JobContext, JobRunStatus, JobService, Needs, StepResult,
    StepStatus, Value, WorkflowCallResult, is_truthy,
};

fn evaluate(env: &EvalEnvironment, input: &str) -> Result<Value, EvalError> {
    let config = Config::default();
    Evaluator::new(env, &config).evaluate(input, DefaultStatusCheck::None)
}

fn evaluate_in(
    env: &EvalEnvironment,
    config: &Config,
    input: &str,
    check: DefaultStatusCheck,
) -> Result<Value, EvalError> {
    Evaluator::new(env, config).evaluate(input, check)
}

fn string_value(env: &EvalEnvironment, input: &str) -> String {
    match evaluate(env, input) {
        Ok(Value::String(text)) => text,
        other => panic!("expected string for {input:?}, got {other:?}"),
    }
}

fn error_message(env: &EvalEnvironment, input: &str) -> String {
    match evaluate(env, input) {
        Err(err) => err.to_string(),
        Ok(value) => panic!("expected error for {input:?}, got {value:?}"),
    }
}

fn root_object(entries: Vec<(&str, Vec<u8>)>, extra_dirs: &[&str]) -> MemorySource {
    let mut files = BTreeMap::new();
    for (name, contents) in entries {
        files.insert(name.to_string(), contents);
    }
    let mut entries = Vec::new();
    for name in files.keys() {
        entries.push((name.clone(), false));
    }
    for dir in extra_dirs {
        entries.push(((*dir).to_string(), true));
    }
    MemorySource {
        entries,
        files,
        walk_error: None,
        read_error: None,
    }
}

#[derive(Default)]
struct MemorySource {
    entries: Vec<(String, bool)>,
    files: BTreeMap<String, Vec<u8>>,
    walk_error: Option<String>,
    read_error: Option<String>,
}

impl HashFilesSource for MemorySource {
    fn walk(&self, _root: &str, visit: &mut dyn FnMut(&str, bool)) -> Result<(), String> {
        if let Some(error) = &self.walk_error {
            return Err(error.clone());
        }
        for (path, is_dir) in &self.entries {
            visit(path, *is_dir);
        }
        Ok(())
    }

    fn read(&self, _root: &str, relative_path: &str) -> Result<Vec<u8>, String> {
        if let Some(error) = &self.read_error {
            return Err(error.clone());
        }
        self.files
            .get(relative_path)
            .cloned()
            .ok_or_else(|| format!("open {relative_path}: not found"))
    }
}

#[test]
fn to_json_matches_go_marshal_indent() {
    let env = EvalEnvironment::default();

    let nested_input =
        r#"toJSON(fromJSON('{"z":[1,2.5,{"k":null}],"a":{},"b":[],"s":"tab\t\u0001\\\""}'))"#;
    let expected = concat!(
        "{\n",
        "  \"a\": {},\n",
        "  \"b\": [],\n",
        "  \"s\": \"tab\\t\\u0001\\\\\\\"\",\n",
        "  \"z\": [\n",
        "    1,\n",
        "    2.5,\n",
        "    {\n",
        "      \"k\": null\n",
        "    }\n",
        "  ]\n",
        "}"
    );
    assert_eq!(string_value(&env, nested_input), expected);

    let numbers_input = "toJSON(fromJSON('[1e-7,1e-6,1e21,1.5e21,1e20,12345678901234567890]'))";
    let expected_numbers = concat!(
        "[\n",
        "  1e-7,\n",
        "  0.000001,\n",
        "  1e+21,\n",
        "  1.5e+21,\n",
        "  100000000000000000000,\n",
        "  12345678901234567000\n",
        "]"
    );
    assert_eq!(string_value(&env, numbers_input), expected_numbers);

    let separator_input = r#"toJSON(fromJSON('{"\u2028":"\u2029"}'))"#;
    assert_eq!(
        string_value(&env, separator_input),
        "{\n  \"\\u2028\": \"\\u2029\"\n}"
    );

    // Scalars and integers keep their distinct formatting.
    assert_eq!(string_value(&env, "toJSON(1)"), "1");
    assert_eq!(string_value(&env, "toJSON(1.5)"), "1.5");
    assert_eq!(string_value(&env, "toJSON(true)"), "true");
    assert_eq!(string_value(&env, "toJSON('a<b')"), "\"a\\u003cb\"");
    assert_eq!(
        error_message(&env, "toJSON(Infinity)"),
        "Cannot convert value to JSON. Cause: json: unsupported value: +Inf"
    );
    assert_eq!(
        error_message(&env, "toJSON(NaN)"),
        "Cannot convert value to JSON. Cause: json: unsupported value: NaN"
    );
    assert_eq!(
        error_message(&env, "toJSON(-Infinity)"),
        "Failed to parse: got unexpected character 'I' while lexing integer part of number, expecting '0'..'9'"
    );

    // Non-finite value reached through the environment reports -Inf too.
    let mut neg_env = EvalEnvironment::default();
    neg_env
        .matrix
        .insert("x".to_string(), Value::Float(f64::NEG_INFINITY));
    assert_eq!(
        error_message(&neg_env, "toJSON(matrix.x)"),
        "Cannot convert value to JSON. Cause: json: unsupported value: -Inf"
    );
}

#[test]
fn to_json_serializes_context_structs_like_go() {
    let mut steps = BTreeMap::new();
    steps.insert(
        "step".to_string(),
        StepResult {
            outputs: BTreeMap::from([("a".to_string(), "b".to_string())]),
            conclusion: StepStatus::Success,
            outcome: StepStatus::Failure,
        },
    );
    let env = EvalEnvironment {
        steps,
        job: Some(JobContext {
            status: "success".to_string(),
            container: JobContainer {
                id: "cid".to_string(),
                network: "net".to_string(),
            },
            services: BTreeMap::from([(
                "db".to_string(),
                JobService {
                    id: "sid".to_string(),
                },
            )]),
        }),
        needs: BTreeMap::from([(
            "job".to_string(),
            Needs {
                outputs: BTreeMap::from([("o".to_string(), "v".to_string())]),
                result: "success".to_string(),
            },
        )]),
        jobs: Some(BTreeMap::from([(
            "call".to_string(),
            WorkflowCallResult {
                outputs: BTreeMap::from([("out".to_string(), "val".to_string())]),
            },
        )])),
        ..Default::default()
    };

    assert_eq!(
        string_value(&env, "toJSON(steps)"),
        concat!(
            "{\n",
            "  \"step\": {\n",
            "    \"outputs\": {\n",
            "      \"a\": \"b\"\n",
            "    },\n",
            "    \"conclusion\": \"success\",\n",
            "    \"outcome\": \"failure\"\n",
            "  }\n",
            "}"
        )
    );
    assert_eq!(
        string_value(&env, "toJSON(job)"),
        concat!(
            "{\n",
            "  \"status\": \"success\",\n",
            "  \"container\": {\n",
            "    \"id\": \"cid\",\n",
            "    \"network\": \"net\"\n",
            "  },\n",
            "  \"services\": {\n",
            "    \"db\": {\n",
            "      \"id\": \"sid\"\n",
            "    }\n",
            "  }\n",
            "}"
        )
    );
    assert_eq!(
        string_value(&env, "toJSON(needs)"),
        concat!(
            "{\n",
            "  \"job\": {\n",
            "    \"outputs\": {\n",
            "      \"o\": \"v\"\n",
            "    },\n",
            "    \"result\": \"success\"\n",
            "  }\n",
            "}"
        )
    );
    // Go's WorkflowCallResult has no json tags, so the field is `Outputs`.
    assert_eq!(
        string_value(&env, "toJSON(jobs)"),
        concat!(
            "{\n",
            "  \"call\": {\n",
            "    \"Outputs\": {\n",
            "      \"out\": \"val\"\n",
            "    }\n",
            "  }\n",
            "}"
        )
    );
    assert_eq!(
        evaluate(&env, "jobs.call.outputs.out").unwrap(),
        Value::from("val")
    );
}

#[test]
fn from_json_values_and_errors() {
    let env = EvalEnvironment {
        job: Some(JobContext::default()),
        ..Default::default()
    };

    let value = evaluate(&env, r#"fromJSON('{"a":[1,true,null,"x"]}')"#).unwrap();
    let expected = Value::Object(BTreeMap::from([(
        "a".to_string(),
        Value::Array(vec![
            Value::Float(1.0),
            Value::Bool(true),
            Value::Null,
            Value::String("x".to_string()),
        ]),
    )]));
    assert_eq!(value, expected);

    // Non-string arguments report Go's reflect.Kind names.
    assert_eq!(
        error_message(&env, "fromJSON(123)"),
        "Cannot parse non-string type int as JSON"
    );
    assert_eq!(
        error_message(&env, "fromJSON(null)"),
        "Cannot parse non-string type invalid as JSON"
    );
    assert_eq!(
        error_message(&env, "fromJSON(true)"),
        "Cannot parse non-string type bool as JSON"
    );
    assert_eq!(
        error_message(&env, "fromJSON(fromJSON('[]'))"),
        "Cannot parse non-string type slice as JSON"
    );
    assert_eq!(
        error_message(&env, "fromJSON(fromJSON('{}'))"),
        "Cannot parse non-string type map as JSON"
    );
    // `job` is a `*model.JobContext` pointer in Go (reflect.Kind "ptr").
    assert_eq!(
        error_message(&env, "fromJSON(job)"),
        "Cannot parse non-string type ptr as JSON"
    );

    // Malformed JSON diagnostics mirror Go's encoding/json wording.
    for input in [
        "fromJSON('')",
        "fromJSON('  ')",
        "fromJSON('{')",
        "fromJSON('[1,')",
    ] {
        assert_eq!(
            error_message(&env, input),
            "Invalid JSON: unexpected end of JSON input",
            "{input}"
        );
    }
    assert_eq!(
        error_message(&env, "fromJSON('[1,]')"),
        "Invalid JSON: invalid character ']' looking for beginning of value"
    );
    assert_eq!(
        error_message(&env, "fromJSON('{\"a\":1} x')"),
        "Invalid JSON: invalid character 'x' after top-level value"
    );
    assert_eq!(
        error_message(&env, "fromJSON('{\"a\" 1}')"),
        "Invalid JSON: invalid character '1' after object key"
    );
    assert_eq!(
        error_message(&env, "fromJSON('{\"a\":}')"),
        "Invalid JSON: invalid character '}' looking for beginning of value"
    );
    assert_eq!(
        error_message(&env, "fromJSON('tru')"),
        "Invalid JSON: unexpected end of JSON input"
    );
    assert_eq!(
        error_message(&env, "fromJSON('1e400')"),
        "Invalid JSON: json: cannot unmarshal number 1e400 into Go value of type float64"
    );
}

#[test]
fn function_edge_cases_and_errors() {
    let env = EvalEnvironment {
        github: Some(GithubContext::default()),
        matrix: BTreeMap::from([(
            "obj".to_string(),
            Value::Object(BTreeMap::from([(
                "a".to_string(),
                Value::Object(BTreeMap::new()),
            )])),
        )]),
        ..Default::default()
    };

    assert_eq!(
        error_message(&env, "unknown()"),
        "TODO: 'unknown' not implemented"
    );
    assert_eq!(
        error_message(&env, "Contains(1)"),
        "Function 'Contains' requires at least 2 argument(s), got 1"
    );
    assert_eq!(
        error_message(&env, "format()"),
        "Function 'format' requires at least 1 argument(s), got 0"
    );
    // Go evaluates every argument and ignores extras beyond what it indexes.
    assert_eq!(
        evaluate(&env, "contains('abc', 'B', 'ignored')").unwrap(),
        Value::Bool(true)
    );
    assert_eq!(evaluate(&env, "always(1, 2)").unwrap(), Value::Bool(true));
    assert_eq!(
        evaluate(&env, "fromJSON('1', 'extra')").unwrap(),
        Value::Float(1.0)
    );

    // Map/struct search values are not contained.
    assert_eq!(
        evaluate(&env, "contains(fromJSON('{\"a\":1}'), 'a')").unwrap(),
        Value::Bool(false)
    );
    // Structs/pointers fall through Go's coerceToString switch and reach
    // reflect.Value.String(), which renders `<Type Value>`.
    assert_eq!(
        string_value(&env, "format('{0}', github)"),
        "<*model.GithubContext Value>"
    );
    assert_eq!(
        string_value(&env, "format('{0}', fromJSON('{\"a\":1}'))"),
        "Object"
    );

    // format parser corner cases.
    assert_eq!(string_value(&env, "format('{{}}')"), "{}");
    assert_eq!(string_value(&env, "format('{+0}', 'x')"), "x");
    assert_eq!(
        error_message(&env, "format('{ 0}', 'x')"),
        "The following format string is invalid: '{ 0}'"
    );
    assert_eq!(
        error_message(&env, "format('{0:2}', 'x')"),
        "The following format string is invalid: '{0:2}'"
    );
    assert_eq!(
        error_message(&env, "format('{-1}', 'x')"),
        "The following format string references more arguments than were supplied: '{-1}'"
    );
    assert_eq!(
        error_message(&env, "format('a}b{0}', 'x')"),
        "The following format string is invalid: 'a}b{0}'"
    );

    // Go's map dereference only descends into struct values; interface map
    // values yield null like `fromJSON('{...}').*.prop`.
    assert_eq!(
        evaluate(&env, "matrix.*.a").unwrap(),
        Value::Array(vec![Value::Null])
    );
    assert_eq!(
        evaluate(&env, "fromJSON('{\"a\":{\"b\":1},\"c\":{\"b\":2}}').*.b").unwrap(),
        Value::Array(vec![Value::Null, Value::Null])
    );

    // The `is_truthy` free function mirrors Value::is_truthy.
    assert!(is_truthy(&Value::from("x")));
    assert!(!is_truthy(&Value::from(0.0)));
}

#[test]
fn case_insensitive_contexts_and_properties() {
    let env = EvalEnvironment {
        github: Some(GithubContext {
            action: "push".to_string(),
            ..Default::default()
        }),
        env: BTreeMap::from([("Foo".to_string(), "bar".to_string())]),
        steps: BTreeMap::from([(
            "Step-Id".to_string(),
            StepResult {
                outcome: StepStatus::Skipped,
                ..Default::default()
            },
        )]),
        runner: BTreeMap::from([("OS".to_string(), Value::from("Linux"))]),
        ..Default::default()
    };

    assert_eq!(
        evaluate(&env, "GITHUB.ACTION").unwrap(),
        Value::from("push")
    );
    assert_eq!(
        evaluate(&env, "github['ACTION']").unwrap(),
        Value::from("push")
    );
    assert_eq!(
        evaluate(&env, "github.Action").unwrap(),
        Value::from("push")
    );
    assert_eq!(evaluate(&env, "env.foo").unwrap(), Value::from("bar"));
    assert_eq!(evaluate(&env, "env['FOO']").unwrap(), Value::from("bar"));
    assert_eq!(
        evaluate(&env, "steps['step-id'].outcome").unwrap(),
        Value::from("skipped")
    );
    assert_eq!(
        evaluate(&env, "runner['os']").unwrap(),
        Value::from("Linux")
    );
    assert_eq!(evaluate(&env, "runner.Os").unwrap(), Value::from("Linux"));

    // Missing struct field yields "", missing object key yields null.
    assert_eq!(
        evaluate(&env, "github.undefined_property").unwrap(),
        Value::from("")
    );
    assert_eq!(
        evaluate(&env, "steps['step-id'].missing").unwrap(),
        Value::from("")
    );
    assert_eq!(evaluate(&env, "env.missing").unwrap(), Value::Null);
    assert_eq!(evaluate(&env, "github.event.missing").unwrap(), Value::Null);
}

#[test]
fn unavailable_context_errors() {
    let env = EvalEnvironment::default();

    assert_eq!(error_message(&env, "FOO.BAR"), "Unavailable context: foo");
    assert_eq!(
        error_message(&env, "jobs.build"),
        "Unavailable context: jobs"
    );
    // `jobs` is only unavailable when the context is None.
    let with_jobs = EvalEnvironment {
        jobs: Some(BTreeMap::new()),
        ..Default::default()
    };
    assert_eq!(evaluate(&with_jobs, "jobs.build").unwrap(), Value::Null);

    // `github`/`job` are nil pointers in Go and yield null instead of errors.
    assert_eq!(evaluate(&env, "github.action").unwrap(), Value::Null);
    assert_eq!(evaluate(&env, "job.status").unwrap(), Value::Null);
}

#[test]
fn default_status_check_injection() {
    let env_with_status = |status: &str| EvalEnvironment {
        job: Some(JobContext {
            status: status.to_string(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let step_config = Config {
        context: "step".to_string(),
        ..Default::default()
    };

    let success_env = env_with_status("success");
    let failure_env = env_with_status("failure");
    let cancelled_env = env_with_status("cancelled");

    // Wrapping injects `<check>() && <expr>`, which short-circuits on false.
    let result = evaluate_in(
        &success_env,
        &step_config,
        "true",
        DefaultStatusCheck::Success,
    );
    assert_eq!(result.unwrap(), Value::Bool(true));
    let result = evaluate_in(
        &failure_env,
        &step_config,
        "true",
        DefaultStatusCheck::Success,
    );
    assert_eq!(result.unwrap(), Value::Bool(false));

    let result = evaluate_in(
        &failure_env,
        &step_config,
        "true",
        DefaultStatusCheck::Always,
    );
    assert_eq!(result.unwrap(), Value::Bool(true));
    let result = evaluate_in(
        &failure_env,
        &step_config,
        "true",
        DefaultStatusCheck::Failure,
    );
    assert_eq!(result.unwrap(), Value::Bool(true));
    let result = evaluate_in(
        &success_env,
        &step_config,
        "true",
        DefaultStatusCheck::Failure,
    );
    assert_eq!(result.unwrap(), Value::Bool(false));
    let result = evaluate_in(
        &cancelled_env,
        &step_config,
        "true",
        DefaultStatusCheck::Cancelled,
    );
    assert_eq!(result.unwrap(), Value::Bool(true));
    let result = evaluate_in(
        &success_env,
        &step_config,
        "true",
        DefaultStatusCheck::Cancelled,
    );
    assert_eq!(result.unwrap(), Value::Bool(false));

    // Empty input becomes success() when a default check is requested.
    let result = evaluate_in(&success_env, &step_config, "", DefaultStatusCheck::Success);
    assert_eq!(result.unwrap(), Value::Bool(true));
    let result = evaluate_in(&failure_env, &step_config, "", DefaultStatusCheck::Success);
    assert_eq!(result.unwrap(), Value::Bool(false));
    let result = evaluate_in(
        &success_env,
        &step_config,
        "${{",
        DefaultStatusCheck::Success,
    );
    assert_eq!(result.unwrap(), Value::Bool(true));
    let empty_error = evaluate_in(&success_env, &step_config, "", DefaultStatusCheck::None)
        .unwrap_err()
        .to_string();
    assert!(empty_error.starts_with("Failed to parse: unexpected end of input while parsing"));

    // Expressions already containing a status function are not wrapped.
    let result = evaluate_in(
        &success_env,
        &step_config,
        "success()",
        DefaultStatusCheck::Failure,
    );
    assert_eq!(result.unwrap(), Value::Bool(true));
    let result = evaluate_in(
        &failure_env,
        &step_config,
        "false || success()",
        DefaultStatusCheck::Failure,
    );
    assert_eq!(result.unwrap(), Value::Bool(false));

    // Short-circuiting proves the wrapper runs before the user expression.
    let result = evaluate_in(
        &failure_env,
        &step_config,
        "unknown()",
        DefaultStatusCheck::Success,
    );
    assert_eq!(result.unwrap(), Value::Bool(false));
    // Without wrapping the unknown call is an error.
    let err = evaluate_in(
        &failure_env,
        &step_config,
        "unknown()",
        DefaultStatusCheck::None,
    );
    assert_eq!(
        err.unwrap_err().to_string(),
        "TODO: 'unknown' not implemented"
    );

    // Only a single `${{` prefix is stripped; a second one is a lex error
    // exactly as in Go's `trim prefix then parse`.
    let double_prefix = evaluate_in(
        &success_env,
        &step_config,
        "${{${{github.action}}",
        DefaultStatusCheck::None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        double_prefix
            .starts_with("Failed to parse: got unexpected character '$' while lexing expression"),
        "{double_prefix}"
    );

    // `true || success()` short-circuits before checking the status context,
    // so an invalid context does not error.
    let no_context = Config::default();
    let result = evaluate_in(
        &success_env,
        &no_context,
        "true || success()",
        DefaultStatusCheck::None,
    );
    assert_eq!(result.unwrap(), Value::Bool(true));

    // An invalid context errors only when the status call is reached.
    let err = evaluate_in(
        &success_env,
        &no_context,
        "true",
        DefaultStatusCheck::Success,
    );
    assert_eq!(
        err.unwrap_err().to_string(),
        "Context '' must be one of 'job' or 'step'"
    );
    let other_context = Config {
        context: "other".to_string(),
        ..Default::default()
    };
    let err = evaluate_in(
        &success_env,
        &other_context,
        "failure()",
        DefaultStatusCheck::None,
    );
    assert_eq!(
        err.unwrap_err().to_string(),
        "Context 'other' must be one of 'job' or 'step'"
    );
}

#[test]
fn status_functions_in_step_and_job_contexts() {
    // Step context reads job.status.
    let step_config = Config {
        context: "step".to_string(),
        ..Default::default()
    };
    for (status, success, failure, cancelled) in [
        ("success", true, false, false),
        ("failure", false, true, false),
        ("cancelled", false, false, true),
    ] {
        let env = EvalEnvironment {
            job: Some(JobContext {
                status: status.to_string(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            evaluate_in(&env, &step_config, "success()", DefaultStatusCheck::None).unwrap(),
            Value::Bool(success),
            "success() {status}"
        );
        assert_eq!(
            evaluate_in(&env, &step_config, "failure()", DefaultStatusCheck::None).unwrap(),
            Value::Bool(failure),
            "failure() {status}"
        );
        assert_eq!(
            evaluate_in(&env, &step_config, "cancelled()", DefaultStatusCheck::None).unwrap(),
            Value::Bool(cancelled),
            "cancelled() {status}"
        );
        assert_eq!(
            evaluate_in(&env, &step_config, "always()", DefaultStatusCheck::None).unwrap(),
            Value::Bool(true)
        );
    }

    // Missing job context behaves like a non-matching status instead of the
    // Go nil-pointer panic.
    let empty_env = EvalEnvironment::default();
    assert_eq!(
        evaluate_in(
            &empty_env,
            &step_config,
            "success()",
            DefaultStatusCheck::None
        )
        .unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        evaluate_in(
            &empty_env,
            &step_config,
            "cancelled()",
            DefaultStatusCheck::None
        )
        .unwrap(),
        Value::Bool(false)
    );

    // Job context reads transitive needs results, not job.status.
    let job_config = |run: JobRunStatus| Config {
        context: "job".to_string(),
        run: Some(run),
        ..Default::default()
    };

    let failing_run = JobRunStatus {
        results: BTreeMap::from([
            ("build".to_string(), "success".to_string()),
            ("test".to_string(), "failure".to_string()),
        ]),
        current_job_needs: vec!["build".to_string()],
        needs: BTreeMap::from([("build".to_string(), vec!["test".to_string()])]),
    };
    let env = EvalEnvironment {
        job: Some(JobContext {
            status: "cancelled".to_string(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let config = job_config(failing_run);
    assert_eq!(
        evaluate_in(&env, &config, "success()", DefaultStatusCheck::None).unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        evaluate_in(&env, &config, "failure()", DefaultStatusCheck::None).unwrap(),
        Value::Bool(true)
    );
    // cancelled() always reads job.status.
    assert_eq!(
        evaluate_in(&env, &config, "cancelled()", DefaultStatusCheck::None).unwrap(),
        Value::Bool(true)
    );

    let passing_run = JobRunStatus {
        results: BTreeMap::from([("build".to_string(), "success".to_string())]),
        current_job_needs: vec!["build".to_string()],
        needs: BTreeMap::new(),
    };
    let config = job_config(passing_run);
    assert_eq!(
        evaluate_in(&empty_env, &config, "success()", DefaultStatusCheck::None).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        evaluate_in(&empty_env, &config, "failure()", DefaultStatusCheck::None).unwrap(),
        Value::Bool(false)
    );

    // Missing results count as not successful and not failed; cycles do not
    // loop forever.
    let cyclic = JobRunStatus {
        results: BTreeMap::from([("a".to_string(), "success".to_string())]),
        current_job_needs: vec!["a".to_string()],
        needs: BTreeMap::from([
            ("a".to_string(), vec!["b".to_string()]),
            ("b".to_string(), vec!["a".to_string()]),
        ]),
    };
    let config = job_config(cyclic);
    assert_eq!(
        evaluate_in(&empty_env, &config, "success()", DefaultStatusCheck::None).unwrap(),
        Value::Bool(false)
    );

    // Job context without Config.run errors instead of panicking.
    let missing_run = Config {
        context: "job".to_string(),
        ..Default::default()
    };
    assert_eq!(
        evaluate_in(
            &empty_env,
            &missing_run,
            "success()",
            DefaultStatusCheck::None
        )
        .unwrap_err()
        .to_string(),
        "Job run status is required for job-level status checks"
    );
}

#[test]
fn struct_and_pointer_semantics_match_go_probe() {
    let github_context = GithubContext {
        action: "push".to_string(),
        ..Default::default()
    };
    let job_context = JobContext {
        status: "success".to_string(),
        container: JobContainer {
            id: "cid".to_string(),
            network: "net".to_string(),
        },
        services: BTreeMap::from([(
            "db".to_string(),
            JobService {
                id: "sid".to_string(),
            },
        )]),
    };
    let env = EvalEnvironment {
        github: Some(github_context.clone()),
        job: Some(job_context.clone()),
        jobs: Some(BTreeMap::from([(
            "call".to_string(),
            WorkflowCallResult {
                outputs: BTreeMap::from([("out".to_string(), "val".to_string())]),
            },
        )])),
        steps: BTreeMap::from([(
            "s".to_string(),
            StepResult {
                outputs: BTreeMap::from([("name".to_string(), "value".to_string())]),
                ..Default::default()
            },
        )]),
        needs: BTreeMap::from([(
            "n".to_string(),
            Needs {
                outputs: BTreeMap::from([("o".to_string(), "v".to_string())]),
                result: "success".to_string(),
            },
        )]),
        matrix: BTreeMap::from([("x".to_string(), Value::Int(1))]),
        secrets: BTreeMap::from([("k".to_string(), "v".to_string())]),
        env: BTreeMap::from([("k".to_string(), "v".to_string())]),
        ..Default::default()
    };

    // Go IsTruthy has no struct or pointer branch, so they are falsy; the
    // `jobs` context is a pointer to a map and is therefore falsy too, while
    // maps (`steps`, `needs`, `matrix`, `secrets`, `env`, `github.event`)
    // stay truthy.
    for input in [
        "!github",
        "!job",
        "!steps.s",
        "!needs.n",
        "!jobs.call",
        "!jobs",
    ] {
        assert_eq!(evaluate(&env, input).unwrap(), Value::Bool(true), "{input}");
    }
    for input in [
        "!steps",
        "!needs",
        "!github.event",
        "!matrix",
        "!secrets",
        "!env",
    ] {
        assert_eq!(
            evaluate(&env, input).unwrap(),
            Value::Bool(false),
            "{input}"
        );
    }

    // `&&` returns the falsy left operand (the struct/pointer itself) without
    // evaluating the right side; `||` evaluates and returns 'right'.
    let github_value = evaluate(&env, "github").unwrap();
    assert_eq!(github_value, Value::from(&github_context));
    assert_eq!(evaluate(&env, "github && 'right'").unwrap(), github_value);
    assert_eq!(
        evaluate(&env, "github || 'right'").unwrap(),
        Value::from("right")
    );
    assert_eq!(evaluate(&env, "github && true").unwrap(), github_value);
    assert_eq!(
        evaluate(&env, "github || false").unwrap(),
        Value::Bool(false)
    );

    let job_value = evaluate(&env, "job").unwrap();
    assert_eq!(job_value, Value::from(&job_context));
    assert_eq!(evaluate(&env, "job && 'right'").unwrap(), job_value);
    assert_eq!(
        evaluate(&env, "job || 'right'").unwrap(),
        Value::from("right")
    );

    for expr in ["steps.s", "needs.n", "jobs.call", "jobs"] {
        let value = evaluate(&env, expr).unwrap();
        let and_expr = format!("{expr} && 'right'");
        let or_expr = format!("{expr} || 'right'");
        assert_eq!(evaluate(&env, &and_expr).unwrap(), value, "{and_expr}");
        assert_eq!(
            evaluate(&env, &or_expr).unwrap(),
            Value::from("right"),
            "{or_expr}"
        );
    }

    // Go coerceToString + reflect.Value.String() spellings captured by the
    // oracle probe (including anonymous struct tags for container/service).
    let container_text =
        r#"<struct { ID string "json:\"id\""; Network string "json:\"network\"" } Value>"#;
    let service_text = r#"<struct { ID string "json:\"id\"" } Value>"#;
    let expectations = [
        ("github", "<*model.GithubContext Value>"),
        ("job", "<*model.JobContext Value>"),
        ("steps.s", "<model.StepResult Value>"),
        ("needs.n", "<exprparser.Needs Value>"),
        ("jobs.call", "<model.WorkflowCallResult Value>"),
        ("job.container", container_text),
        ("job.services.db", service_text),
        ("steps", "Object"),
        ("needs", "Object"),
        ("jobs", "<*map[string]*model.WorkflowCallResult Value>"),
    ];
    for (expr, expected) in expectations {
        let format_expr = format!("format('{{0}}', {expr})");
        assert_eq!(string_value(&env, &format_expr), expected, "{format_expr}");
        let join_expr = format!("join({expr}, ',')");
        assert_eq!(string_value(&env, &join_expr), expected, "{join_expr}");
    }
    assert_eq!(string_value(&env, "format('{0}', github.action)"), "push");
    assert_eq!(string_value(&env, "format('{0}', github.event)"), "Object");
    assert_eq!(
        evaluate(&env, "startsWith(github, '<*model')").unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        evaluate(&env, "contains(github, 'GithubContext')").unwrap(),
        Value::Bool(false)
    );

    // Go reflect.Kind names in fromJSON errors.
    for (input, kind) in [
        ("fromJSON(job)", "ptr"),
        ("fromJSON(github)", "ptr"),
        ("fromJSON(steps.s)", "struct"),
        ("fromJSON(needs.n)", "struct"),
        ("fromJSON(jobs.call)", "struct"),
        ("fromJSON(steps)", "map"),
        ("fromJSON(jobs)", "ptr"),
        ("fromJSON(env)", "map"),
    ] {
        assert_eq!(
            error_message(&env, input),
            format!("Cannot parse non-string type {kind} as JSON"),
            "{input}"
        );
    }

    // Nil `github`/`job` are typed nil pointers in Go: falsy, stringify as
    // `<*T Value>`, property access yields null, JSON is null, and pointer
    // comparisons keep Go's Kind rules.
    let empty = EvalEnvironment::default();
    assert_eq!(
        string_value(&empty, "format('{0}', github)"),
        "<*model.GithubContext Value>"
    );
    assert_eq!(
        string_value(&empty, "format('{0}', job)"),
        "<*model.JobContext Value>"
    );
    assert_eq!(evaluate(&empty, "!github").unwrap(), Value::Bool(true));
    assert_eq!(evaluate(&empty, "!job").unwrap(), Value::Bool(true));
    let nil_github = evaluate(&empty, "github").unwrap();
    assert_eq!(evaluate(&empty, "github && 'right'").unwrap(), nil_github);
    assert_eq!(
        evaluate(&empty, "github || 'right'").unwrap(),
        Value::from("right")
    );
    assert_eq!(evaluate(&empty, "github.action").unwrap(), Value::Null);
    assert_eq!(string_value(&empty, "toJSON(github)"), "null");
    assert_eq!(
        evaluate(&empty, "fromJSON(github)")
            .unwrap_err()
            .to_string(),
        "Cannot parse non-string type ptr as JSON"
    );
    assert_eq!(
        evaluate(&empty, "github == null").unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        evaluate(&empty, "null == github").unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        error_message(&empty, "github == github"),
        "Compare not implemented for types: left: ptr, right: ptr"
    );
    assert_eq!(
        evaluate(&empty, "github != env").unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn hash_files_port_semantics_and_errors() {
    let source = root_object(
        vec![
            ("a.txt", b"hello".to_vec()),
            ("b.txt", b"world".to_vec()),
            ("dir/c.txt", b"abc".to_vec()),
        ],
        &["dir"],
    );
    let env = EvalEnvironment::default();
    let config = |source: MemorySource| Config {
        working_dir: "root".to_string(),
        hash_files: Some(Box::new(source)),
        ..Default::default()
    };

    // Files are hashed in walk order: a.txt, b.txt, dir/c.txt.
    let cfg = config(source);
    assert_eq!(
        evaluate_in(&env, &cfg, "hashFiles('./*.txt')", DefaultStatusCheck::None).unwrap(),
        Value::from("6aae6aa41dbc61019dc21b1bb95ac404210630a4589387c0c27db34a1fc109d6")
    );
    assert_eq!(
        evaluate_in(&env, &cfg, "hashFiles('a.txt')", DefaultStatusCheck::None).unwrap(),
        Value::from("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
    );
    // `!./...` negation prefix and `./` prefix cleanup.
    assert_eq!(
        evaluate_in(
            &env,
            &cfg,
            "hashFiles('./*.txt', '!./b.txt')",
            DefaultStatusCheck::None
        )
        .unwrap(),
        Value::from("f6c9737012d25c41df35f6d5d03d8d84912795326ffd5d429ce73977526c67c6")
    );
    // Zero arguments matches nothing and hashes nothing.
    assert_eq!(
        evaluate_in(&env, &cfg, "hashFiles()", DefaultStatusCheck::None).unwrap(),
        Value::from("")
    );
    // Directories reported by the walk are never read.
    assert_eq!(
        evaluate_in(&env, &cfg, "hashFiles('*.md')", DefaultStatusCheck::None).unwrap(),
        Value::from("")
    );

    // Walk order determines the digest; a reversed adapter yields a different
    // hash for the same files.
    let reversed = MemorySource {
        entries: vec![("b.txt".to_string(), false), ("a.txt".to_string(), false)],
        files: BTreeMap::from([
            ("a.txt".to_string(), b"hello".to_vec()),
            ("b.txt".to_string(), b"world".to_vec()),
        ]),
        walk_error: None,
        read_error: None,
    };
    let reversed_cfg = config(reversed);
    assert_eq!(
        evaluate_in(
            &env,
            &reversed_cfg,
            "hashFiles('*.txt')",
            DefaultStatusCheck::None
        )
        .unwrap(),
        Value::from("8376118fc0230e6054e782fb31ae52ebcfd551342d8d026c209997e0127b6f74")
    );

    // Non-string paths are rejected before touching the source.
    let cfg = config(root_object(vec![], &[]));
    assert_eq!(
        evaluate_in(&env, &cfg, "hashFiles(123)", DefaultStatusCheck::None)
            .unwrap_err()
            .to_string(),
        "Non-string path passed to hashFiles"
    );
    assert_eq!(
        evaluate_in(&env, &cfg, "hashFiles('a', null)", DefaultStatusCheck::None)
            .unwrap_err()
            .to_string(),
        "Non-string path passed to hashFiles"
    );

    // Missing source.
    let no_source = Config::default();
    assert_eq!(
        evaluate_in(&env, &no_source, "hashFiles('a')", DefaultStatusCheck::None)
            .unwrap_err()
            .to_string(),
        "hashFiles requires a HashFilesSource in Config"
    );

    // Walk and read failures wrap messages with Go's prefixes.
    let walk_failure = MemorySource {
        walk_error: Some("permission denied".to_string()),
        ..Default::default()
    };
    let cfg = config(walk_failure);
    assert_eq!(
        evaluate_in(&env, &cfg, "hashFiles('a')", DefaultStatusCheck::None)
            .unwrap_err()
            .to_string(),
        "Unable to filepath.Walk: permission denied"
    );

    let read_failure = MemorySource {
        entries: vec![("a.txt".to_string(), false)],
        files: BTreeMap::new(),
        walk_error: None,
        read_error: Some("denied".to_string()),
    };
    let cfg = config(read_failure);
    assert_eq!(
        evaluate_in(&env, &cfg, "hashFiles('a.txt')", DefaultStatusCheck::None)
            .unwrap_err()
            .to_string(),
        "Unable to os.Open: denied"
    );

    let missing_read = MemorySource {
        entries: vec![("a.txt".to_string(), false)],
        files: BTreeMap::new(),
        walk_error: None,
        read_error: None,
    };
    let cfg = config(missing_read);
    assert_eq!(
        evaluate_in(&env, &cfg, "hashFiles('a.txt')", DefaultStatusCheck::None)
            .unwrap_err()
            .to_string(),
        "Unable to os.Open: open a.txt: not found"
    );
}
