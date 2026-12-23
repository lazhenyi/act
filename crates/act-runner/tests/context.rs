//! Ports of the non-container tests in `pkg/runner/run_context_test.go` at
//! `9ae6f10`.
//!
//! `TestRunContext_GetBindsAndMounts` is deferred to the container/mount step
//! (see `docs/porting/mapping.md`). The Go helpers `updateTestIfWorkflow`
//! write `.github/workflows/test-if.yml` as a side effect; those file writes
//! are intentionally not ported.

use std::collections::BTreeMap;

use act_core::config::host_platform::is_host_platform;
use act_expr::{DefaultStatusCheck, Value};
use act_runner::{
    Config, RunContext, RuntimeEnvironment, create_container_name, eval_bool, merge_maps,
    parse_unverified_claims, set_action_runtime_vars, trim_to_len, validate_authorization_token,
};
use act_workflow::RawValue;
use act_workflow::model::{Run, StepResult, StepStatus};
use act_workflow::workflow::{Job, Strategy, Workflow};

fn job_with(
    runs_on: RawValue,
    if_condition: RawValue,
    needs: RawValue,
    uses: &str,
    result: &str,
    container: RawValue,
) -> Job {
    Job {
        raw_runs_on: runs_on,
        if_condition,
        raw_needs: needs,
        uses: uses.to_owned(),
        result: result.to_owned(),
        raw_container: container,
        ..Job::default()
    }
}

fn string_value(text: &str) -> RawValue {
    RawValue::String(text.to_owned())
}

fn create_if_test_run_context(jobs: BTreeMap<String, Job>) -> RunContext {
    let mut rc = RunContext {
        config: Config {
            workdir: ".".to_owned(),
            platforms: BTreeMap::from([("ubuntu-latest".to_owned(), "ubuntu-latest".to_owned())]),
            ..Config::default()
        },
        env: Some(BTreeMap::new()),
        run: Some(Run {
            job_id: "job1".to_owned(),
            workflow: Workflow {
                name: "test-workflow".to_owned(),
                jobs,
                ..Workflow::default()
            },
        }),
        ..RunContext::default()
    };
    rc.init_expression_evaluator();
    rc
}

#[test]
fn go_test_run_context_eval_bool() {
    let dir = tempfile::tempdir().unwrap();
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
    let rc = RunContext {
        config: Config {
            workdir: dir.path().to_string_lossy().into_owned(),
            ..Config::default()
        },
        env: Some(BTreeMap::from([
            ("SOMETHING_TRUE".to_owned(), "true".to_owned()),
            ("SOMETHING_FALSE".to_owned(), "false".to_owned()),
            ("SOME_TEXT".to_owned(), "text".to_owned()),
        ])),
        run: Some(Run {
            job_id: "job1".to_owned(),
            workflow: Workflow {
                name: "test-workflow".to_owned(),
                jobs: BTreeMap::from([(
                    "job1".to_owned(),
                    Job {
                        strategy: Some(Strategy {
                            raw_matrix,
                            ..Strategy::default()
                        }),
                        ..Job::default()
                    },
                )]),
                ..Workflow::default()
            },
        }),
        matrix: BTreeMap::from([
            ("os".to_owned(), Value::String("Linux".to_owned())),
            ("foo".to_owned(), Value::String("bar".to_owned())),
        ]),
        step_results: BTreeMap::from([(
            "id1".to_owned(),
            StepResult {
                conclusion: StepStatus::Success,
                outcome: StepStatus::Failure,
                outputs: BTreeMap::from([("foo".to_owned(), "bar".to_owned())]),
            },
        )]),
        ..RunContext::default()
    };
    let mut rc = rc;
    let evaluator = rc.new_expression_evaluator();

    let cases: Vec<(&str, bool, bool)> = vec![
        // (input, expected, want_err)
        ("failure()", false, false),
        ("success()", true, false),
        ("cancelled()", false, false),
        ("always()", true, false),
        ("true", true, false),
        ("false", false, false),
        ("1 != 0", true, false),
        ("1 != 1", false, false),
        ("${{ 1 != 0 }}", true, false),
        ("${{ 1 != 1 }}", false, false),
        ("1 == 0", false, false),
        ("1 == 1", true, false),
        ("1 > 2", false, false),
        ("1 < 2", true, false),
        ("true && false", false, false),
        ("true && 1 < 2", true, false),
        ("false || 1 < 2", true, false),
        ("false || false", false, false),
        ("env.UNKNOWN == 'true'", false, false),
        ("env.UNKNOWN", false, false),
        ("env.SOME_TEXT", true, false),
        ("env.SOME_TEXT == 'text'", true, false),
        ("env.SOMETHING_TRUE == 'true'", true, false),
        ("env.SOMETHING_FALSE == 'true'", false, false),
        ("env.SOMETHING_TRUE", true, false),
        ("env.SOMETHING_FALSE", true, false),
        ("${{ !env.SOMETHING_TRUE }}", false, false),
        ("${{ !env.SOMETHING_FALSE }}", false, false),
        ("${{ ! env.SOMETHING_TRUE }}", false, false),
        ("${{ ! env.SOMETHING_FALSE }}", false, false),
        ("${{ env.SOMETHING_TRUE }}", true, false),
        ("${{ env.SOMETHING_FALSE }}", true, false),
        ("${{ !env.SOMETHING_TRUE }}", false, false),
        ("${{ !env.SOMETHING_FALSE }}", false, false),
        ("${{ !env.SOMETHING_TRUE && true }}", false, false),
        ("${{ !env.SOMETHING_FALSE && true }}", false, false),
        ("${{ !env.SOMETHING_TRUE || true }}", true, false),
        ("${{ !env.SOMETHING_FALSE || false }}", false, false),
        ("${{ env.SOMETHING_TRUE && true }}", true, false),
        ("${{ env.SOMETHING_FALSE || true }}", true, false),
        ("${{ env.SOMETHING_FALSE || false }}", true, false),
        ("${{ env.SOMETHING_TRUE == 'true'}}", true, false),
        ("${{ env.SOMETHING_FALSE == 'true'}}", false, false),
        ("${{ env.SOMETHING_FALSE == 'false'}}", true, false),
        (
            "${{ env.SOMETHING_FALSE }} && ${{ env.SOMETHING_TRUE }}",
            true,
            false,
        ),
        ("false || env.SOMETHING_TRUE == 'true'", true, false),
        ("true || env.SOMETHING_FALSE == 'true'", true, false),
        ("true && env.SOMETHING_TRUE == 'true'", true, false),
        ("false && env.SOMETHING_TRUE == 'true'", false, false),
        (
            "env.SOMETHING_FALSE == 'true' && env.SOMETHING_TRUE == 'true'",
            false,
            false,
        ),
        ("env.SOMETHING_FALSE == 'true' && true", false, false),
        ("${{ env.SOMETHING_FALSE == 'true' }} && true", true, false),
        ("true && ${{ env.SOMETHING_FALSE == 'true' }}", true, false),
        ("github.actor == 'nektos/act'", true, false),
        ("github.actor == 'unknown'", false, false),
        ("github.job == 'job1'", true, false),
        ("${{ env.ACT }}", true, false),
        ("${{ !env.ACT }}", false, false),
        ("INVALID_EXPRESSION", false, true),
    ];

    for (input, expected, want_err) in cases {
        let result = eval_bool(&evaluator, input, DefaultStatusCheck::Success);
        if want_err {
            assert!(result.is_err(), "expected error for {input}");
        } else {
            let value = result.unwrap_or_else(|err| panic!("{input}: {err}"));
            assert_eq!(value, expected, "case: {input}");
        }
    }
}

#[test]
fn go_test_run_context_runs_on_platform_names() {
    let cases: Vec<(RawValue, Vec<&str>)> = vec![
        (string_value("ubuntu-latest"), vec!["ubuntu-latest"]),
        (
            string_value("${{ 'ubuntu-latest' }}"),
            vec!["ubuntu-latest"],
        ),
        (
            RawValue::Sequence(vec![string_value("self-hosted"), string_value("my-runner")]),
            vec!["self-hosted", "my-runner"],
        ),
        (
            RawValue::Sequence(vec![
                string_value("self-hosted"),
                string_value("${{ 'my-runner' }}"),
            ]),
            vec!["self-hosted", "my-runner"],
        ),
        (
            string_value("${{ fromJSON('[\"ubuntu-latest\"]') }}"),
            vec!["ubuntu-latest"],
        ),
        (RawValue::Null, vec![]),
        (
            RawValue::Mapping(vec![("mapping".to_owned(), string_value("value"))]),
            vec![],
        ),
        (string_value("${{ invalid expression }}"), vec![]),
    ];
    for (runs_on, expected) in cases {
        let rc = create_if_test_run_context(BTreeMap::from([(
            "job1".to_owned(),
            job_with(
                runs_on.clone(),
                RawValue::Null,
                RawValue::Null,
                "",
                "",
                RawValue::Null,
            ),
        )]));
        assert_eq!(
            rc.runs_on_platform_names(),
            expected,
            "runs-on: {runs_on:?}"
        );
    }
}

#[test]
fn go_test_run_context_is_enabled() {
    let ok = |job: Job| -> BTreeMap<String, Job> { BTreeMap::from([("job1".to_owned(), job)]) };
    let ubuntu = || string_value("ubuntu-latest");
    let needs_job1 = || RawValue::Sequence(vec![RawValue::String("job1".to_owned())]);

    let mut rc = create_if_test_run_context(ok(job_with(
        ubuntu(),
        string_value("success()"),
        RawValue::Null,
        "",
        "",
        RawValue::Null,
    )));
    assert!(rc.is_enabled().unwrap());

    let build_job2 = |job2: Job, result1: &str| {
        let jobs = BTreeMap::from([
            (
                "job1".to_owned(),
                job_with(
                    ubuntu(),
                    RawValue::Null,
                    RawValue::Null,
                    "",
                    result1,
                    RawValue::Null,
                ),
            ),
            ("job2".to_owned(), job2),
        ]);
        let mut rc = create_if_test_run_context(jobs);
        rc.run.as_mut().unwrap().job_id = "job2".to_owned();
        // Go's evaluator holds a pointer to the mutable `Run`; this port
        // snapshots job results at build time, so rebuild after switching the
        // active job id.
        rc.init_expression_evaluator();
        rc
    };

    rc = build_job2(
        job_with(
            ubuntu(),
            string_value("success()"),
            needs_job1(),
            "",
            "",
            RawValue::Null,
        ),
        "failure",
    );
    assert!(!rc.is_enabled().unwrap());

    rc = build_job2(
        job_with(
            ubuntu(),
            string_value("success()"),
            needs_job1(),
            "",
            "",
            RawValue::Null,
        ),
        "success",
    );
    assert!(rc.is_enabled().unwrap());

    rc = build_job2(
        job_with(
            ubuntu(),
            string_value("success()"),
            RawValue::Null,
            "",
            "",
            RawValue::Null,
        ),
        "failure",
    );
    assert!(rc.is_enabled().unwrap());

    rc = create_if_test_run_context(ok(job_with(
        ubuntu(),
        string_value("failure()"),
        RawValue::Null,
        "",
        "",
        RawValue::Null,
    )));
    assert!(!rc.is_enabled().unwrap());

    rc = build_job2(
        job_with(
            ubuntu(),
            string_value("failure()"),
            needs_job1(),
            "",
            "",
            RawValue::Null,
        ),
        "failure",
    );
    assert!(rc.is_enabled().unwrap());

    rc = build_job2(
        job_with(
            ubuntu(),
            string_value("failure()"),
            needs_job1(),
            "",
            "",
            RawValue::Null,
        ),
        "success",
    );
    assert!(!rc.is_enabled().unwrap());

    rc = build_job2(
        job_with(
            ubuntu(),
            string_value("failure()"),
            RawValue::Null,
            "",
            "",
            RawValue::Null,
        ),
        "failure",
    );
    assert!(!rc.is_enabled().unwrap());

    rc = create_if_test_run_context(ok(job_with(
        ubuntu(),
        string_value("always()"),
        RawValue::Null,
        "",
        "",
        RawValue::Null,
    )));
    assert!(rc.is_enabled().unwrap());

    rc = build_job2(
        job_with(
            ubuntu(),
            string_value("always()"),
            needs_job1(),
            "",
            "",
            RawValue::Null,
        ),
        "failure",
    );
    assert!(rc.is_enabled().unwrap());

    rc = build_job2(
        job_with(
            ubuntu(),
            string_value("always()"),
            needs_job1(),
            "",
            "",
            RawValue::Null,
        ),
        "success",
    );
    assert!(rc.is_enabled().unwrap());

    rc = build_job2(
        job_with(
            ubuntu(),
            string_value("always()"),
            RawValue::Null,
            "",
            "",
            RawValue::Null,
        ),
        "success",
    );
    assert!(rc.is_enabled().unwrap());

    rc = create_if_test_run_context(ok(job_with(
        RawValue::Null,
        RawValue::Null,
        RawValue::Null,
        "./.github/workflows/reusable.yml",
        "",
        RawValue::Null,
    )));
    assert!(rc.is_enabled().unwrap());

    rc = create_if_test_run_context(ok(job_with(
        RawValue::Null,
        RawValue::Bool(false),
        RawValue::Null,
        "./.github/workflows/reusable.yml",
        "",
        RawValue::Null,
    )));
    assert!(!rc.is_enabled().unwrap());
}

#[test]
fn go_test_run_context_get_env() {
    let first_jobs = BTreeMap::from([(
        "test".to_owned(),
        Job {
            name: "test".to_owned(),
            ..Job::default()
        },
    )]);
    let mut rc = RunContext {
        config: Config {
            env: BTreeMap::from([("OVERWRITTEN".to_owned(), "true".to_owned())]),
            ..Config::default()
        },
        run: Some(Run {
            job_id: "test".to_owned(),
            workflow: Workflow {
                jobs: first_jobs.clone(),
                env: BTreeMap::from([("OVERWRITTEN".to_owned(), "false".to_owned())]),
                ..Workflow::default()
            },
        }),
        ..RunContext::default()
    };
    let env = rc.get_env();
    assert_eq!(
        env.get("OVERWRITTEN").map(String::as_str),
        Some("true"),
        "Env from Config should overwrite"
    );
    assert_eq!(env.get("ACT").map(String::as_str), Some("true"));

    let mut rc = RunContext {
        config: Config {
            env: BTreeMap::from([("SOME_OTHER_VAR".to_owned(), "true".to_owned())]),
            ..Config::default()
        },
        run: Some(Run {
            job_id: "test".to_owned(),
            workflow: Workflow {
                jobs: first_jobs,
                env: BTreeMap::from([("OVERWRITTEN".to_owned(), "false".to_owned())]),
                ..Workflow::default()
            },
        }),
        ..RunContext::default()
    };
    let env = rc.get_env();
    assert_eq!(
        env.get("OVERWRITTEN").map(String::as_str),
        Some("false"),
        "No overwrite occurs"
    );
}

#[test]
fn go_test_set_runtime_variables() {
    let rc = RunContext {
        config: Config {
            artifact_server_addr: "myhost".to_owned(),
            artifact_server_port: "8000".to_owned(),
            artifact_server_auth_key: b"artifact server auth key".to_vec(),
            ..Config::default()
        },
        ..RunContext::default()
    };
    let runtime = RuntimeEnvironment {
        actions_runtime_url: None,
        actions_runtime_token: None,
        now_unix: 1_700_000_000,
    };
    let mut env = BTreeMap::new();
    set_action_runtime_vars(&rc, &mut env, &runtime);

    assert_eq!(env["ACTIONS_RESULTS_URL"], "http://myhost:8000/");
    assert_eq!(env["ACTIONS_RUNTIME_URL"], "http://myhost:8000/");
    let runtime_token = env["ACTIONS_RUNTIME_TOKEN"].clone();
    assert!(!runtime_token.is_empty());

    let got_run_id = validate_authorization_token(
        b"artifact server auth key",
        &format!("Bearer {runtime_token}"),
        runtime.now_unix,
    )
    .unwrap();
    assert_eq!(got_run_id, 1);
    assert!(
        validate_authorization_token(
            b"another key",
            &format!("Bearer {runtime_token}"),
            runtime.now_unix
        )
        .is_err()
    );
    let claims = parse_unverified_claims(&runtime_token).unwrap();
    assert_eq!(claims["scp"], "Actions.Results:1:1");
}

#[test]
fn go_test_set_runtime_variables_with_run_id() {
    let rc = RunContext {
        config: Config {
            artifact_server_addr: "myhost".to_owned(),
            artifact_server_port: "8000".to_owned(),
            artifact_server_auth_key: b"artifact server auth key".to_vec(),
            env: BTreeMap::from([("GITHUB_RUN_ID".to_owned(), "45".to_owned())]),
            ..Config::default()
        },
        ..RunContext::default()
    };
    let runtime = RuntimeEnvironment {
        actions_runtime_url: None,
        actions_runtime_token: None,
        now_unix: 1_700_000_000,
    };
    let mut env = BTreeMap::new();
    set_action_runtime_vars(&rc, &mut env, &runtime);

    assert_eq!(env["ACTIONS_RESULTS_URL"], "http://myhost:8000/");
    assert_eq!(env["ACTIONS_RUNTIME_URL"], "http://myhost:8000/");
    let runtime_token = env["ACTIONS_RUNTIME_TOKEN"].clone();
    assert!(!runtime_token.is_empty());

    let claims = parse_unverified_claims(&runtime_token).unwrap();
    assert_eq!(claims["scp"], "Actions.Results:45:45");
    let got_run_id = validate_authorization_token(
        b"artifact server auth key",
        &format!("Bearer {runtime_token}"),
        runtime.now_unix,
    )
    .unwrap();
    assert_eq!(got_run_id, 45);
}

#[test]
fn runtime_variables_honor_runtime_environment_overrides() {
    let rc = RunContext {
        config: Config {
            artifact_server_addr: "myhost".to_owned(),
            artifact_server_port: "8000".to_owned(),
            artifact_server_auth_key: b"key".to_vec(),
            ..Config::default()
        },
        ..RunContext::default()
    };
    let runtime = RuntimeEnvironment {
        actions_runtime_url: Some("http://override/".to_owned()),
        actions_runtime_token: Some("static-token".to_owned()),
        now_unix: 123,
    };
    let mut env = BTreeMap::new();
    set_action_runtime_vars(&rc, &mut env, &runtime);
    assert_eq!(env["ACTIONS_RUNTIME_URL"], "http://override/");
    assert_eq!(env["ACTIONS_RUNTIME_TOKEN"], "static-token");
}

#[test]
fn go_test_is_host_env_uses_shared_platform_check() {
    struct Case {
        name: &'static str,
        image: &'static str,
        container: &'static str,
        want: bool,
    }
    let cases = [
        Case {
            name: "canonical",
            image: "-self-hosted",
            container: "",
            want: true,
        },
        Case {
            name: "upper",
            image: "-SELF-HOSTED",
            container: "",
            want: true,
        },
        Case {
            name: "mixed",
            image: "-Self-Hosted",
            container: "",
            want: true,
        },
        Case {
            name: "long s",
            image: "-\u{017f}elf-hosted",
            container: "",
            want: true,
        },
        Case {
            name: "padded",
            image: " \t-SELF-HOSTED \n",
            container: "",
            want: true,
        },
        Case {
            name: "nbsp",
            image: "\u{00a0}-Self-Hosted\u{00a0}",
            container: "",
            want: true,
        },
        Case {
            name: "docker image",
            image: "node:16-buster-slim",
            container: "",
            want: false,
        },
        Case {
            name: "label without hyphen",
            image: "self-hosted",
            container: "",
            want: false,
        },
        Case {
            name: "suffix",
            image: "-self-hosted-extra",
            container: "",
            want: false,
        },
        Case {
            name: "fullwidth",
            image: "-\u{ff53}elf-hosted",
            container: "",
            want: false,
        },
        Case {
            name: "container overrides host platform",
            image: "-SELF-HOSTED",
            container: "ubuntu:22.04",
            want: false,
        },
    ];
    for case in cases {
        let container = if case.container.is_empty() {
            RawValue::Null
        } else {
            string_value(case.container)
        };
        let mut rc = create_if_test_run_context(BTreeMap::from([(
            "job1".to_owned(),
            job_with(
                string_value("ubuntu-latest"),
                RawValue::Null,
                RawValue::Null,
                "",
                "",
                container,
            ),
        )]));
        rc.config.platforms = BTreeMap::from([("ubuntu-latest".to_owned(), case.image.to_owned())]);
        assert_eq!(rc.is_host_env(), case.want, "case {}", case.name);
        if case.container.is_empty() {
            assert_eq!(
                is_host_platform(case.image),
                case.want,
                "case {}",
                case.name
            );
        } else {
            assert!(is_host_platform(case.image), "case {}", case.name);
        }
    }
}

#[test]
fn go_test_get_github_context() {
    let dir = tempfile::tempdir().unwrap();
    let rc = RunContext {
        config: Config {
            event_name: "push".to_owned(),
            workdir: dir.path().to_string_lossy().into_owned(),
            ..Config::default()
        },
        run: Some(Run {
            job_id: "job1".to_owned(),
            workflow: Workflow {
                name: "GitHubContextTest".to_owned(),
                ..Workflow::default()
            },
        }),
        name: "GitHubContextTest".to_owned(),
        current_step: "step".to_owned(),
        matrix: BTreeMap::new(),
        env: Some(BTreeMap::new()),
        extra_path: Vec::new(),
        step_results: BTreeMap::new(),
        ..RunContext::default()
    };
    let ghc = rc.get_github_context();
    let expected_token = rc
        .config
        .secrets
        .get("GITHUB_TOKEN")
        .cloned()
        .unwrap_or_default();
    assert_eq!(ghc.run_id, "1");
    assert_eq!(ghc.run_number, "1");
    assert_eq!(ghc.retention_days, "0");
    assert_eq!(ghc.actor, "nektos/act");
    assert_eq!(ghc.repository, "nektos/act");
    assert_eq!(ghc.repository_owner, "nektos");
    assert_eq!(ghc.runner_perflog, "/dev/null");
    assert_eq!(ghc.token, expected_token);
    assert_eq!(ghc.job, "job1");
    assert_eq!(ghc.workflow, "GitHubContextTest");
    assert_eq!(ghc.action, "step");
    assert_eq!(ghc.event_name, "push");
    assert_eq!(ghc.run_attempt, "1");
}

#[test]
fn go_test_get_github_context_ref() {
    let cases: Vec<(&str, &str, &str)> = vec![
        (
            "push",
            r#"{"ref":"0000000000000000000000000000000000000000"}"#,
            "0000000000000000000000000000000000000000",
        ),
        (
            "create",
            r#"{"ref":"0000000000000000000000000000000000000000"}"#,
            "0000000000000000000000000000000000000000",
        ),
        (
            "workflow_dispatch",
            r#"{"ref":"0000000000000000000000000000000000000000"}"#,
            "0000000000000000000000000000000000000000",
        ),
        (
            "delete",
            r#"{"repository":{"default_branch": "main"}}"#,
            "refs/heads/main",
        ),
        ("pull_request", r#"{"number":123}"#, "refs/pull/123/merge"),
        (
            "pull_request_review",
            r#"{"number":123}"#,
            "refs/pull/123/merge",
        ),
        (
            "pull_request_review_comment",
            r#"{"number":123}"#,
            "refs/pull/123/merge",
        ),
        (
            "pull_request_target",
            r#"{"pull_request":{"base":{"ref": "main"}}}"#,
            "refs/heads/main",
        ),
        (
            "deployment",
            r#"{"deployment": {"ref": "tag-name"}}"#,
            "tag-name",
        ),
        (
            "deployment_status",
            r#"{"deployment": {"ref": "tag-name"}}"#,
            "tag-name",
        ),
        (
            "release",
            r#"{"release": {"tag_name": "tag-name"}}"#,
            "refs/tags/tag-name",
        ),
    ];
    for (event_name, event_json, expected_ref) in cases {
        let rc = RunContext {
            event_json: event_json.to_owned(),
            config: Config {
                event_name: event_name.to_owned(),
                workdir: String::new(),
                ..Config::default()
            },
            run: Some(Run {
                job_id: String::new(),
                workflow: Workflow {
                    name: "GitHubContextTest".to_owned(),
                    ..Workflow::default()
                },
            }),
            ..RunContext::default()
        };
        let ghc = rc.get_github_context();
        assert_eq!(ghc.git_ref, expected_ref, "event {event_name}");
    }
}

#[test]
fn with_github_env_sets_github_vars_and_image_os() {
    let runtime = RuntimeEnvironment {
        actions_runtime_url: None,
        actions_runtime_token: None,
        now_unix: 1_000,
    };
    let mut rc = create_if_test_run_context(BTreeMap::from([(
        "job1".to_owned(),
        job_with(
            string_value("ubuntu-latest"),
            RawValue::Null,
            RawValue::Null,
            "",
            "",
            RawValue::Null,
        ),
    )]));
    rc.config.event_name = "push".to_owned();
    rc.config.actor = "octocat".to_owned();
    rc.config.github_instance = "github.com".to_owned();
    rc.current_step = "build".to_owned();
    let github = rc.get_github_context();
    let mut env = BTreeMap::new();
    rc.with_github_env(&github, &mut env, &runtime);
    assert_eq!(env["CI"], "true");
    assert_eq!(env["GITHUB_ACTIONS"], "true");
    assert_eq!(env["GITHUB_WORKFLOW"], "test-workflow");
    assert_eq!(env["GITHUB_ACTOR"], "octocat");
    assert_eq!(env["GITHUB_EVENT_NAME"], "push");
    assert_eq!(env["GITHUB_JOB"], "job1");
    assert_eq!(env["GITHUB_ACTION"], "build");
    assert_eq!(env["GITHUB_REF"], github.git_ref);
    assert_eq!(env["GITHUB_SHA"], github.sha);
    assert_eq!(env["GITHUB_SERVER_URL"], "https://github.com");
    assert_eq!(env["GITHUB_API_URL"], "https://api.github.com");
    assert_eq!(env["GITHUB_GRAPHQL_URL"], "https://api.github.com/graphql");
    assert_eq!(env["ImageOS"], "ubuntu20");

    // Non-`ubuntu-latest` platforms drop the first `-` and everything from the
    // first `.` onward.
    let mut rc = create_if_test_run_context(BTreeMap::from([(
        "job1".to_owned(),
        job_with(
            string_value("ubuntu-22.04"),
            RawValue::Null,
            RawValue::Null,
            "",
            "",
            RawValue::Null,
        ),
    )]));
    rc.config
        .platforms
        .insert("ubuntu-22.04".to_owned(), "image".to_owned());
    let github = rc.get_github_context();
    let mut env = BTreeMap::new();
    rc.with_github_env(&github, &mut env, &runtime);
    assert_eq!(env["ImageOS"], "ubuntu22");

    // A configured artifact server path enables runtime URL/token variables.
    let mut rc = create_if_test_run_context(BTreeMap::from([("job1".to_owned(), Job::default())]));
    rc.config.artifact_server_path = "/tmp/artifacts".to_owned();
    rc.config.artifact_server_addr = "127.0.0.1".to_owned();
    rc.config.artifact_server_port = "9000".to_owned();
    rc.config.artifact_server_auth_key = b"key".to_vec();
    let github = rc.get_github_context();
    let mut env = BTreeMap::new();
    rc.with_github_env(&github, &mut env, &runtime);
    assert_eq!(env["ACTIONS_RUNTIME_URL"], "http://127.0.0.1:9000/");
    assert!(!env["ACTIONS_RUNTIME_TOKEN"].is_empty());
}

#[test]
fn job_steps_matrix_and_result_context() {
    let mut jobs = BTreeMap::new();
    jobs.insert(
        "job1".to_owned(),
        Job {
            name: "job one".to_owned(),
            steps: vec![act_workflow::workflow::Step {
                id: "s1".to_owned(),
                ..act_workflow::workflow::Step::default()
            }],
            ..Job::default()
        },
    );
    let mut rc = RunContext {
        run: Some(Run {
            job_id: "job1".to_owned(),
            workflow: Workflow {
                name: "wf".to_owned(),
                jobs,
                ..Workflow::default()
            },
        }),
        matrix: BTreeMap::from([("os".to_owned(), Value::String("Linux".to_owned()))]),
        step_results: BTreeMap::from([(
            "s1".to_owned(),
            StepResult {
                conclusion: StepStatus::Success,
                outcome: StepStatus::Success,
                outputs: BTreeMap::new(),
            },
        )]),
        ..RunContext::default()
    };
    assert_eq!(rc.matrix()["os"], Value::String("Linux".to_owned()));
    assert_eq!(rc.steps().len(), 1);
    assert_eq!(rc.get_steps_context()["s1"].conclusion, StepStatus::Success);
    assert_eq!(rc.get_job_context().status, "success");
    rc.step_results.get_mut("s1").unwrap().conclusion = StepStatus::Failure;
    assert_eq!(rc.get_job_context().status, "failure");
    rc.cancelled = true;
    assert_eq!(rc.get_job_context().status, "cancelled");
    rc.result("skipped");
    assert_eq!(
        rc.run
            .as_ref()
            .unwrap()
            .workflow
            .jobs
            .get("job1")
            .unwrap()
            .result,
        "skipped"
    );
    assert_eq!(rc.to_string(), "wf/");
    rc.name = "name".to_owned();
    assert_eq!(rc.to_string(), "wf/name");
}

#[test]
fn helper_functions_match_go_semantics() {
    let a = BTreeMap::from([
        ("a".to_owned(), "1".to_owned()),
        ("shared".to_owned(), "left".to_owned()),
    ]);
    let b = BTreeMap::from([
        ("b".to_owned(), "2".to_owned()),
        ("shared".to_owned(), "right".to_owned()),
    ]);
    let merged = merge_maps(&[&a, &b]);
    assert_eq!(merged.len(), 3);
    assert_eq!(merged["shared"], "right");
    assert_eq!(merged["a"], "1");
    assert_eq!(merged["b"], "2");

    assert_eq!(trim_to_len("abcdef", 3), "abc");
    assert_eq!(trim_to_len("abc", 10), "abc");
    assert_eq!(trim_to_len("abc", -1), "");

    // Deterministic container name; mirrors Go createContainerName sanitization
    // and 63-byte trim plus full SHA-256 suffix.
    let name = create_container_name(&["act", "TestWorkflowName/TestRCName"]);
    assert!(name.starts_with("act-TestWorkflowName-TestRCName-"));
    let suffix = name.rsplit('-').next().unwrap();
    assert_eq!(suffix.len(), 64);
    assert!(suffix.chars().all(|ch| ch.is_ascii_hexdigit()));
    assert!(name.len() <= 63 + 1 + 64);
    let long = create_container_name(&["x".repeat(100).as_str()]);
    assert!(long.starts_with(&"x".repeat(63)));
    assert_eq!(long.len(), 63 + 1 + 64);
}
