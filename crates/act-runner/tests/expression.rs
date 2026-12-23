//! Ports of `pkg/runner/expression_test.go` at `9ae6f10`.
//!
//! The Go test also writes `.github/workflows/test-expressions.yml` as an
//! integration fixture side effect (`updateTestExpressionWorkflow`); that file
//! write is intentionally not ported.

use std::collections::BTreeMap;
use std::path::Path;

use act_expr::{DefaultStatusCheck, Value};
use act_runner::{Config, RunContext, eval_bool, rewrite_sub_expression};
use act_workflow::RawValue;
use act_workflow::model::{Run, StepResult, StepStatus};
use act_workflow::workflow::{Job, Strategy, Workflow};

fn create_run_context(workdir: &Path) -> RunContext {
    let raw_matrix = RawValue::Mapping(vec![
        (
            "os".to_owned(),
            RawValue::Sequence(vec![
                RawValue::String("Linux".to_owned()),
                RawValue::String("Windows".to_owned()),
            ]),
        ),
        (
            "foo".to_owned(),
            RawValue::Sequence(vec![
                RawValue::String("bar".to_owned()),
                RawValue::String("baz".to_owned()),
            ]),
        ),
    ]);
    let jobs = BTreeMap::from([(
        "job1".to_owned(),
        Job {
            strategy: Some(Strategy {
                raw_matrix,
                ..Strategy::default()
            }),
            ..Job::default()
        },
    )]);
    let step_results = BTreeMap::from([
        (
            "idwithnothing".to_owned(),
            StepResult {
                conclusion: StepStatus::Success,
                outcome: StepStatus::Failure,
                outputs: BTreeMap::from([(
                    "foowithnothing".to_owned(),
                    "barwithnothing".to_owned(),
                )]),
            },
        ),
        (
            "id-with-hyphens".to_owned(),
            StepResult {
                conclusion: StepStatus::Success,
                outcome: StepStatus::Failure,
                outputs: BTreeMap::from([(
                    "foo-with-hyphens".to_owned(),
                    "bar-with-hyphens".to_owned(),
                )]),
            },
        ),
        (
            "id_with_underscores".to_owned(),
            StepResult {
                conclusion: StepStatus::Success,
                outcome: StepStatus::Failure,
                outputs: BTreeMap::from([(
                    "foo_with_underscores".to_owned(),
                    "bar_with_underscores".to_owned(),
                )]),
            },
        ),
    ]);
    RunContext {
        config: Config {
            workdir: workdir.to_string_lossy().into_owned(),
            secrets: BTreeMap::from([("CASE_INSENSITIVE_SECRET".to_owned(), "value".to_owned())]),
            vars: BTreeMap::from([("CASE_INSENSITIVE_VAR".to_owned(), "value".to_owned())]),
            ..Config::default()
        },
        env: Some(BTreeMap::from([("key".to_owned(), "value".to_owned())])),
        run: Some(Run {
            job_id: "job1".to_owned(),
            workflow: Workflow {
                name: "test-workflow".to_owned(),
                jobs,
                ..Workflow::default()
            },
        }),
        matrix: BTreeMap::from([
            ("os".to_owned(), Value::String("Linux".to_owned())),
            ("foo".to_owned(), Value::String("bar".to_owned())),
        ]),
        step_results,
        ..RunContext::default()
    }
}

fn string(value: &str) -> Value {
    Value::String(value.to_owned())
}

#[test]
fn go_test_evaluate_run_context() {
    let dir = tempfile::tempdir().unwrap();
    let mut rc = create_run_context(dir.path());
    let evaluator = rc.new_expression_evaluator();

    let cases: Vec<(&str, Value)> = vec![
        (" 1 ", Value::Int(1)),
        ("'my text'", string("my text")),
        ("contains('my text', 'te')", Value::Bool(true)),
        ("contains('my TEXT', 'te')", Value::Bool(true)),
        (
            "contains(fromJSON('[\"my text\"]'), 'te')",
            Value::Bool(false),
        ),
        (
            "contains(fromJSON('[\"foo\",\"bar\"]'), 'bar')",
            Value::Bool(true),
        ),
        ("startsWith('hello world', 'He')", Value::Bool(true)),
        ("endsWith('hello world', 'ld')", Value::Bool(true)),
        (
            "format('0:{0} 2:{2} 1:{1}', 'zero', 'one', 'two')",
            string("0:zero 2:two 1:one"),
        ),
        ("join(fromJSON('[\"hello\"]'),'octocat')", string("hello")),
        (
            "join(fromJSON('[\"hello\",\"mona\",\"the\"]'),'octocat')",
            string("hellooctocatmonaoctocatthe"),
        ),
        ("join('hello','mona')", string("hello")),
        (
            "toJSON(env)",
            string("{\n  \"ACT\": \"true\",\n  \"key\": \"value\"\n}"),
        ),
        (
            "toJson(env)",
            string("{\n  \"ACT\": \"true\",\n  \"key\": \"value\"\n}"),
        ),
        ("(fromJSON('{\"foo\":\"bar\"}')).foo", string("bar")),
        ("(fromJson('{\"foo\":\"bar\"}')).foo", string("bar")),
        ("(fromJson('[\"foo\",\"bar\"]'))[1]", string("bar")),
        ("hashFiles('**/non-extant-files')", string("")),
        (
            "hashFiles('**/non-extant-files', '**/more-non-extant-files')",
            string(""),
        ),
        ("hashFiles('**/non.extant.files')", string("")),
        ("hashFiles('**/non''extant''files')", string("")),
        ("success()", Value::Bool(true)),
        ("failure()", Value::Bool(false)),
        ("always()", Value::Bool(true)),
        ("cancelled()", Value::Bool(false)),
        ("github.workflow", string("test-workflow")),
        ("github.actor", string("nektos/act")),
        ("github.run_id", string("1")),
        ("github.run_number", string("1")),
        ("job.status", string("success")),
        ("matrix.os", string("Linux")),
        ("matrix.foo", string("bar")),
        ("env.key", string("value")),
        ("secrets.CASE_INSENSITIVE_SECRET", string("value")),
        ("secrets.case_insensitive_secret", string("value")),
        ("vars.CASE_INSENSITIVE_VAR", string("value")),
        ("vars.case_insensitive_var", string("value")),
        ("format('{{0}}', 'test')", string("{0}")),
        ("format('{{{0}}}', 'test')", string("{test}")),
        ("format('}}')", string("}")),
        (
            "format('echo Hello {0} ${{Test}}', 'World')",
            string("echo Hello World ${Test}"),
        ),
        (
            "format('echo Hello {0} ${{Test}}', github.undefined_property)",
            string("echo Hello  ${Test}"),
        ),
        (
            "format('echo Hello {0}{1} ${{Te{0}st}}', github.undefined_property, 'World')",
            string("echo Hello World ${Test}"),
        ),
        ("format('{0}', '{1}', 'World')", string("{1}")),
        ("format('{{{0}', '{1}', 'World')", string("{{1}")),
    ];

    for (input, expected) in cases {
        let out = evaluator
            .evaluate(input, DefaultStatusCheck::None)
            .unwrap_or_else(|err| panic!("{input}: {err}"));
        assert_eq!(out, expected, "case: {input}");
    }
}

#[test]
fn go_test_evaluate_step() {
    let dir = tempfile::tempdir().unwrap();
    let mut rc = create_run_context(dir.path());
    let step_env = BTreeMap::new();
    let evaluator = rc.new_step_expression_evaluator(&step_env);

    let cases: Vec<(&str, &str)> = vec![
        ("steps.idwithnothing.conclusion", "success"),
        ("steps.idwithnothing.outcome", "failure"),
        (
            "steps.idwithnothing.outputs.foowithnothing",
            "barwithnothing",
        ),
        ("steps.id-with-hyphens.conclusion", "success"),
        ("steps.id-with-hyphens.outcome", "failure"),
        (
            "steps.id-with-hyphens.outputs.foo-with-hyphens",
            "bar-with-hyphens",
        ),
        ("steps.id_with_underscores.conclusion", "success"),
        ("steps.id_with_underscores.outcome", "failure"),
        (
            "steps.id_with_underscores.outputs.foo_with_underscores",
            "bar_with_underscores",
        ),
    ];

    for (input, expected) in cases {
        let out = evaluator
            .evaluate(input, DefaultStatusCheck::None)
            .unwrap_or_else(|err| panic!("{input}: {err}"));
        assert_eq!(out, string(expected), "case: {input}");
    }
}

#[test]
fn go_test_interpolate() {
    let dir = tempfile::tempdir().unwrap();
    let mut rc = RunContext {
        config: Config {
            workdir: dir.path().to_string_lossy().into_owned(),
            secrets: BTreeMap::from([("CASE_INSENSITIVE_SECRET".to_owned(), "value".to_owned())]),
            vars: BTreeMap::from([("CASE_INSENSITIVE_VAR".to_owned(), "value".to_owned())]),
            ..Config::default()
        },
        env: Some(BTreeMap::from([
            ("KEYWITHNOTHING".to_owned(), "valuewithnothing".to_owned()),
            (
                "KEY-WITH-HYPHENS".to_owned(),
                "value-with-hyphens".to_owned(),
            ),
            (
                "KEY_WITH_UNDERSCORES".to_owned(),
                "value_with_underscores".to_owned(),
            ),
            ("SOMETHING_TRUE".to_owned(), "true".to_owned()),
            ("SOMETHING_FALSE".to_owned(), "false".to_owned()),
        ])),
        run: Some(Run {
            job_id: "job1".to_owned(),
            workflow: Workflow {
                name: "test-workflow".to_owned(),
                jobs: BTreeMap::from([("job1".to_owned(), Job::default())]),
                ..Workflow::default()
            },
        }),
        ..RunContext::default()
    };
    let evaluator = rc.new_expression_evaluator();
    let cases: Vec<(&str, &str)> = vec![
        (" text ", " text "),
        (" $text ", " $text "),
        (" ${text} ", " ${text} "),
        (
            " ${{          1                         }} to ${{2}} ",
            " 1 to 2 ",
        ),
        (" ${{  (true || false)  }} to ${{2}} ", " true to 2 "),
        (" ${{  (false   ||  '}}'  )    }} to ${{2}} ", " }} to 2 "),
        (" ${{ env.KEYWITHNOTHING }} ", " valuewithnothing "),
        (" ${{ env.KEY-WITH-HYPHENS }} ", " value-with-hyphens "),
        (
            " ${{ env.KEY_WITH_UNDERSCORES }} ",
            " value_with_underscores ",
        ),
        ("${{ secrets.CASE_INSENSITIVE_SECRET }}", "value"),
        ("${{ secrets.case_insensitive_secret }}", "value"),
        ("${{ vars.CASE_INSENSITIVE_VAR }}", "value"),
        ("${{ vars.case_insensitive_var }}", "value"),
        ("${{ env.UNKNOWN }}", ""),
        ("${{ env.SOMETHING_TRUE }}", "true"),
        ("${{ env.SOMETHING_FALSE }}", "false"),
        ("${{ !env.SOMETHING_TRUE }}", "false"),
        ("${{ !env.SOMETHING_FALSE }}", "false"),
        ("${{ !env.SOMETHING_TRUE && true }}", "false"),
        ("${{ !env.SOMETHING_FALSE && true }}", "false"),
        ("${{ env.SOMETHING_TRUE && true }}", "true"),
        ("${{ env.SOMETHING_FALSE && true }}", "true"),
        ("${{ !env.SOMETHING_TRUE || true }}", "true"),
        ("${{ !env.SOMETHING_FALSE || true }}", "true"),
        ("${{ !env.SOMETHING_TRUE && false }}", "false"),
        ("${{ !env.SOMETHING_FALSE && false }}", "false"),
        ("${{ !env.SOMETHING_TRUE || false }}", "false"),
        ("${{ !env.SOMETHING_FALSE || false }}", "false"),
        ("${{ env.SOMETHING_TRUE || false }}", "true"),
        ("${{ env.SOMETHING_FALSE || false }}", "false"),
        (
            "${{ env.SOMETHING_FALSE }} && ${{ env.SOMETHING_TRUE }}",
            "false && true",
        ),
        ("${{ fromJSON('{}') < 2 }}", "false"),
    ];
    for (input, expected) in cases {
        assert_eq!(evaluator.interpolate(input), expected, "case: {input}");
    }
}

#[test]
fn go_test_rewrite_sub_expression() {
    let cases = [
        ("Hello World", "Hello World"),
        ("${{ true }}", "${{ true }}"),
        ("${{ true }} ${{ true }}", "format('{0} {1}', true, true)"),
        (
            "${{ true || false }} ${{ true && true }}",
            "format('{0} {1}', true || false, true && true)",
        ),
        ("${{ '}}' }}", "${{ '}}' }}"),
        ("${{ '''}}''' }}", "${{ '''}}''' }}"),
        ("${{ '''' }}", "${{ '''' }}"),
        (r#"${{ fromJSON('"}}"') }}"#, r#"${{ fromJSON('"}}"') }}"#),
        (
            r#"${{ fromJSON('"\"}}\""') }}"#,
            r#"${{ fromJSON('"\"}}\""') }}"#,
        ),
        (
            r#"${{ fromJSON('"''}}"') }}"#,
            r#"${{ fromJSON('"''}}"') }}"#,
        ),
        ("Hello ${{ 'World' }}", "format('Hello {0}', 'World')"),
    ];
    for (input, expected) in cases {
        let out = rewrite_sub_expression(input, false).unwrap();
        assert_eq!(out, expected, "case: {input}");
    }
}

#[test]
fn go_test_rewrite_sub_expression_force_format() {
    let cases = [
        ("Hello World", "Hello World"),
        ("${{ true }}", "format('{0}', true)"),
        ("${{ '}}' }}", "format('{0}', '}}')"),
        (
            r#"${{ fromJSON('"}}"') }}"#,
            r#"format('{0}', fromJSON('"}}"'))"#,
        ),
        ("Hello ${{ 'World' }}", "format('Hello {0}', 'World')"),
    ];
    for (input, expected) in cases {
        let out = rewrite_sub_expression(input, true).unwrap();
        assert_eq!(out, expected, "case: {input}");
    }
}

#[test]
fn rewrite_reports_unclosed_string_and_expression() {
    assert!(matches!(
        rewrite_sub_expression("${{ 'unclosed }}", false),
        Err(act_runner::RunnerError::UnclosedString)
    ));
    // Both `${{` and `}}` must be present to enter the scanner; the `}}`
    // before the expression leaves the expression open at end of input.
    assert!(matches!(
        rewrite_sub_expression("}} ${{ true", true),
        Err(act_runner::RunnerError::UnclosedExpression)
    ));
}

#[test]
fn eval_bool_handles_rewrite_and_truthiness() {
    let dir = tempfile::tempdir().unwrap();
    let mut rc = create_run_context(dir.path());
    let evaluator = rc.new_expression_evaluator();
    assert!(eval_bool(&evaluator, "true", DefaultStatusCheck::Success).unwrap());
    assert!(!eval_bool(&evaluator, "false", DefaultStatusCheck::Success).unwrap());
    assert!(
        eval_bool(
            &evaluator,
            "${{ env.key }} && true",
            DefaultStatusCheck::Success
        )
        .unwrap()
    );
    assert!(
        eval_bool(
            &evaluator,
            "INVALID_EXPRESSION",
            DefaultStatusCheck::Success
        )
        .is_err()
    );
}

#[test]
fn yaml_node_evaluation_handles_scalar_mapping_sequence_insert_and_merge() {
    let dir = tempfile::tempdir().unwrap();
    let mut rc = create_run_context(dir.path());
    let evaluator = rc.new_expression_evaluator();

    // Scalar expression decoded according to its result kind.
    let mut scalar = RawValue::String("${{ fromJSON('[\"a\",\"b\"]') }}".to_owned());
    evaluator.evaluate_yaml_node(&mut scalar).unwrap();
    assert_eq!(
        scalar,
        RawValue::Sequence(vec![
            RawValue::String("a".to_owned()),
            RawValue::String("b".to_owned())
        ])
    );

    // Plain scalar without expression stays untouched.
    let mut plain = RawValue::String("plain".to_owned());
    evaluator.evaluate_yaml_node(&mut plain).unwrap();
    assert_eq!(plain, RawValue::String("plain".to_owned()));

    // Mapping values and keys are evaluated; ${{ insert }} merges entries.
    let mut mapping = RawValue::Mapping(vec![
        (
            "key-${{ 'name' }}".to_owned(),
            RawValue::String("${{ 'value' }}".to_owned()),
        ),
        (
            "${{ insert }}".to_owned(),
            RawValue::String("${{ fromJSON('{\"merged\":\"yes\"}') }}".to_owned()),
        ),
        ("keep".to_owned(), RawValue::String("same".to_owned())),
    ]);
    evaluator.evaluate_yaml_node(&mut mapping).unwrap();
    assert_eq!(
        mapping,
        RawValue::Mapping(vec![
            ("key-name".to_owned(), RawValue::String("value".to_owned())),
            ("merged".to_owned(), RawValue::String("yes".to_owned())),
            ("keep".to_owned(), RawValue::String("same".to_owned())),
        ])
    );

    // Sequence merge: evaluated sequence into a non-sequence item is flattened.
    let mut sequence = RawValue::Sequence(vec![
        RawValue::String("first".to_owned()),
        RawValue::String("${{ fromJSON('[\"x\",\"y\"]') }}".to_owned()),
        RawValue::String("${{ 'last' }}".to_owned()),
    ]);
    evaluator.evaluate_yaml_node(&mut sequence).unwrap();
    assert_eq!(
        sequence,
        RawValue::Sequence(vec![
            RawValue::String("first".to_owned()),
            RawValue::String("x".to_owned()),
            RawValue::String("y".to_owned()),
            RawValue::String("last".to_owned()),
        ])
    );

    // Nested sequence already present is preserved rather than flattened.
    let mut nested = RawValue::Sequence(vec![RawValue::Sequence(vec![RawValue::String(
        "${{ 'inner' }}".to_owned(),
    )])]);
    evaluator.evaluate_yaml_node(&mut nested).unwrap();
    assert_eq!(
        nested,
        RawValue::Sequence(vec![RawValue::Sequence(vec![RawValue::String(
            "inner".to_owned()
        )])])
    );

    // Insert directive with a non-mapping value reports an error.
    let mut bad_insert = RawValue::Mapping(vec![(
        "${{ insert }}".to_owned(),
        RawValue::String("${{ 'scalar' }}".to_owned()),
    )]);
    assert!(evaluator.evaluate_yaml_node(&mut bad_insert).is_err());
}

#[test]
fn hash_files_uses_real_filesystem_adapter_in_walk_order() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("b.txt"), "B").unwrap();
    std::fs::write(dir.path().join("a.txt"), "A").unwrap();
    std::fs::write(dir.path().join("ignored.log"), "x").unwrap();

    let mut rc = create_run_context(dir.path());
    let evaluator = rc.new_expression_evaluator();
    // Walk order is a.txt then b.txt (bytewise), so the digest is SHA-256("AB").
    let value = evaluator
        .evaluate("hashFiles('**/*.txt')", DefaultStatusCheck::None)
        .unwrap();
    assert_eq!(
        value,
        Value::String(
            "38164fbd17603d73f696b8b4d72664d735bb6a7c88577687fd2ae33fd6964153".to_owned()
        )
    );
}

#[test]
fn workflow_dispatch_inputs_and_context_assembly() {
    let dir = tempfile::tempdir().unwrap();
    let input = |input_type: &str, default: &str| {
        RawValue::Mapping(vec![
            ("type".to_owned(), RawValue::String(input_type.to_owned())),
            ("default".to_owned(), RawValue::String(default.to_owned())),
        ])
    };
    let raw_on = RawValue::Mapping(vec![(
        "workflow_dispatch".to_owned(),
        RawValue::Mapping(vec![(
            "inputs".to_owned(),
            RawValue::Mapping(vec![
                ("name".to_owned(), input("string", "world")),
                ("flag".to_owned(), input("boolean", "true")),
                ("disabled".to_owned(), input("boolean", "false")),
            ]),
        )]),
    )]);
    let workflow = Workflow {
        name: "dispatch".to_owned(),
        raw_on,
        jobs: BTreeMap::from([(
            "job1".to_owned(),
            Job {
                outputs: BTreeMap::from([("out".to_owned(), "value".to_owned())]),
                ..Job::default()
            },
        )]),
        ..Workflow::default()
    };
    let mut rc = RunContext {
        config: Config {
            workdir: dir.path().to_string_lossy().into_owned(),
            event_name: "workflow_dispatch".to_owned(),
            secrets: BTreeMap::from([("S".to_owned(), "secret".to_owned())]),
            vars: BTreeMap::from([("V".to_owned(), "variable".to_owned())]),
            ..Config::default()
        },
        env: Some(BTreeMap::from([(
            "INPUT_FOO_BAR".to_owned(),
            "baz".to_owned(),
        )])),
        event_json: r#"{"inputs":{"name":"alice"}}"#.to_owned(),
        run: Some(Run {
            job_id: "job1".to_owned(),
            workflow,
        }),
        runner: BTreeMap::from([("os".to_owned(), Value::String("Linux".to_owned()))]),
        ..RunContext::default()
    };
    let github = rc.get_github_context();
    let inputs = act_runner::get_evaluator_inputs(&mut rc, None, &github);
    assert_eq!(inputs["foo_bar"], Value::String("baz".to_owned()));
    assert_eq!(inputs["name"], Value::String("alice".to_owned()));
    assert_eq!(inputs["flag"], Value::Bool(true));
    assert_eq!(inputs["disabled"], Value::Bool(false));
    assert_eq!(
        act_runner::get_workflow_vars(&rc)["V"],
        "variable",
        "vars context comes from Config.Vars"
    );

    let evaluator = rc.new_expression_evaluator();
    assert_eq!(
        evaluator
            .evaluate("inputs.name", DefaultStatusCheck::None)
            .unwrap(),
        Value::String("alice".to_owned())
    );
    assert_eq!(
        evaluator
            .evaluate("secrets.S", DefaultStatusCheck::None)
            .unwrap(),
        Value::String("secret".to_owned())
    );
    assert_eq!(
        evaluator
            .evaluate("runner.os", DefaultStatusCheck::None)
            .unwrap(),
        Value::String("Linux".to_owned())
    );
    assert_eq!(
        evaluator
            .evaluate("jobs.job1.outputs.out", DefaultStatusCheck::None)
            .unwrap(),
        Value::Null,
        "jobs map is only populated for reusable-workflow calls, mirroring Go"
    );

    let step_env = BTreeMap::new();
    let step_evaluator = rc.new_step_expression_evaluator(&step_env);
    assert!(
        step_evaluator
            .evaluate("jobs", DefaultStatusCheck::None)
            .is_err(),
        "jobs context is unavailable in step evaluators"
    );
}

#[test]
fn workflow_call_inputs_and_secrets_use_caller() {
    let dir = tempfile::tempdir().unwrap();
    let workflow_call = RawValue::Mapping(vec![(
        "workflow_call".to_owned(),
        RawValue::Mapping(vec![(
            "inputs".to_owned(),
            RawValue::Mapping(vec![
                (
                    "greeting".to_owned(),
                    RawValue::Mapping(vec![
                        ("type".to_owned(), RawValue::String("string".to_owned())),
                        ("default".to_owned(), RawValue::String("hi".to_owned())),
                    ]),
                ),
                (
                    "enabled".to_owned(),
                    RawValue::Mapping(vec![
                        ("type".to_owned(), RawValue::String("boolean".to_owned())),
                        ("default".to_owned(), RawValue::String("true".to_owned())),
                    ]),
                ),
            ]),
        )]),
    )]);
    let mut caller = RunContext {
        config: Config {
            workdir: dir.path().to_string_lossy().into_owned(),
            secrets: BTreeMap::from([("INHERITED".to_owned(), "yes".to_owned())]),
            ..Config::default()
        },
        env: Some(BTreeMap::new()),
        run: Some(Run {
            job_id: "caller-job".to_owned(),
            workflow: Workflow {
                name: "caller".to_owned(),
                jobs: BTreeMap::from([(
                    "caller-job".to_owned(),
                    Job {
                        with: BTreeMap::from([(
                            "greeting".to_owned(),
                            RawValue::String("${{ 'hello' }}".to_owned()),
                        )]),
                        raw_secrets: RawValue::Mapping(vec![(
                            "DYNAMIC".to_owned(),
                            RawValue::String("${{ 'computed' }}".to_owned()),
                        )]),
                        ..Job::default()
                    },
                )]),
                ..Workflow::default()
            },
        }),
        ..RunContext::default()
    };
    caller.init_expression_evaluator();

    let called_workflow = Workflow {
        name: "called".to_owned(),
        raw_on: workflow_call,
        ..Workflow::default()
    };
    let mut called = RunContext {
        config: Config {
            workdir: dir.path().to_string_lossy().into_owned(),
            secrets: BTreeMap::from([("CALLED".to_owned(), "own".to_owned())]),
            ..Config::default()
        },
        env: Some(BTreeMap::new()),
        run: Some(Run {
            job_id: "called-job".to_owned(),
            workflow: called_workflow,
        }),
        caller: Some(Box::new(caller)),
        ..RunContext::default()
    };
    let mut inputs = BTreeMap::new();
    act_runner::setup_workflow_inputs(&called, &mut inputs);
    assert_eq!(inputs["greeting"], Value::String("hello".to_owned()));
    assert_eq!(
        inputs["enabled"],
        Value::String("true".to_owned()),
        "setup_workflow_inputs decodes raw YAML defaults without type coercion"
    );

    called.config.event_name = "workflow_call".to_owned();
    let github = called.get_github_context();
    let evaluated_inputs = act_runner::get_evaluator_inputs(&mut called, None, &github);
    assert_eq!(evaluated_inputs["enabled"], Value::Bool(true));
    assert_eq!(
        evaluated_inputs["greeting"],
        Value::String("hi".to_owned()),
        "the workflow_call input loop overwrites with the decoded default when event inputs are absent, mirroring Go"
    );

    let secrets = act_runner::get_workflow_secrets(&called);
    assert_eq!(secrets["DYNAMIC"], "computed");
    assert!(!secrets.contains_key("CALLED"));

    // `secrets: inherit` forwards the caller's config secrets.
    called
        .caller
        .as_mut()
        .unwrap()
        .run
        .as_mut()
        .unwrap()
        .workflow
        .jobs
        .get_mut("caller-job")
        .unwrap()
        .raw_secrets = RawValue::String("inherit".to_owned());
    let inherited = act_runner::get_workflow_secrets(&called);
    assert_eq!(inherited["INHERITED"], "yes");
}
