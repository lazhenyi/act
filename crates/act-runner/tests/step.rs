//! Go `pkg/runner/step_test.go` and host run-step tests.

use std::collections::BTreeMap;
use std::path::PathBuf;

use act_runner::{
    Config, HostEnvironment, RunContext, RunLogger, StepStage, is_continue_on_error,
    is_step_enabled, merge_into_map_case_insensitive, merge_into_map_case_sensitive, run_step,
    setup_env,
};
use act_workflow::RawValue;
use act_workflow::model::{Run, StepResult, StepStatus};
use act_workflow::workflow::{Job, Step, Workflow};
use tokio_util::sync::CancellationToken;

type EnvMap = BTreeMap<String, String>;

// Mirrors TestMergeIntoMap (pkg/runner/step_test.go:15-72 @9ae6f10).
#[test]
fn go_test_merge_into_map() {
    let cases: Vec<(EnvMap, Vec<EnvMap>, EnvMap)> = vec![
        (BTreeMap::new(), vec![], BTreeMap::new()),
        (
            BTreeMap::new(),
            vec![
                BTreeMap::from([
                    ("key1".to_owned(), "value1".to_owned()),
                    ("key2".to_owned(), "value2".to_owned()),
                ]),
                BTreeMap::from([
                    ("key2".to_owned(), "overridden".to_owned()),
                    ("key3".to_owned(), "value3".to_owned()),
                ]),
            ],
            BTreeMap::from([
                ("key1".to_owned(), "value1".to_owned()),
                ("key2".to_owned(), "overridden".to_owned()),
                ("key3".to_owned(), "value3".to_owned()),
            ]),
        ),
        (
            BTreeMap::from([
                ("key1".to_owned(), "value1".to_owned()),
                ("key2".to_owned(), "value2".to_owned()),
            ]),
            vec![BTreeMap::from([(
                "key1".to_owned(),
                "overridden".to_owned(),
            )])],
            BTreeMap::from([
                ("key1".to_owned(), "overridden".to_owned()),
                ("key2".to_owned(), "value2".to_owned()),
            ]),
        ),
    ];
    for (mut target, maps, expected) in cases {
        let refs: Vec<&BTreeMap<String, String>> = maps.iter().collect();
        merge_into_map_case_sensitive(&mut target, &refs);
        assert_eq!(target, expected);
        merge_into_map_case_insensitive(&mut target, &refs);
        assert_eq!(target, expected);
    }
}

// Mirrors TestSetupEnv (pkg/runner/step_test.go:114-195 @9ae6f10) using the
// host act path layout from a synthetic container-style HostEnvironment.
#[test]
fn go_test_setup_env() {
    let host = HostEnvironment {
        root: PathBuf::from("/var/run/act"),
        path: PathBuf::from("/var/run/act"),
        act_path: PathBuf::from("/var/run/act"),
        tmp_dir: PathBuf::from("/tmp"),
        tool_cache: PathBuf::from("/opt/hostedtoolcache"),
        workdir: String::new(),
    };
    let job = Job {
        steps: vec![Step {
            uses: "./".to_owned(),
            with: BTreeMap::from([("STEP_WITH".to_owned(), "with-value".to_owned())]),
            ..Step::default()
        }],
        ..Job::default()
    };
    let mut rc = RunContext {
        config: Config {
            env: BTreeMap::from([("GITHUB_RUN_ID".to_owned(), "runId".to_owned())]),
            ..Config::default()
        },
        run: Some(Run {
            job_id: "1".to_owned(),
            workflow: Workflow {
                jobs: BTreeMap::from([("1".to_owned(), job)]),
                ..Workflow::default()
            },
        }),
        env: Some(BTreeMap::from([(
            "RC_KEY".to_owned(),
            "rcvalue".to_owned(),
        )])),
        host_env: Some(host),
        ..RunContext::default()
    };
    let step = Step {
        uses: "./".to_owned(),
        with: BTreeMap::from([("STEP_WITH".to_owned(), "with-value".to_owned())]),
        ..Step::default()
    };
    let mut env = BTreeMap::new();
    setup_env(&mut rc, &step, &mut env).expect("setup env");
    for key in [
        "GITHUB_REF",
        "GITHUB_REF_NAME",
        "GITHUB_REF_TYPE",
        "GITHUB_SHA",
        "GITHUB_WORKSPACE",
        "GITHUB_REPOSITORY",
        "GITHUB_REPOSITORY_OWNER",
        "GITHUB_ACTOR",
    ] {
        env.remove(key);
    }
    let expected = BTreeMap::from([
        ("ACT", "true"),
        ("CI", "true"),
        ("GITHUB_ACTION", ""),
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_ACTION_PATH", ""),
        ("GITHUB_ACTION_REF", ""),
        ("GITHUB_ACTION_REPOSITORY", ""),
        ("GITHUB_API_URL", "https:///api/v3"),
        ("GITHUB_BASE_REF", ""),
        ("GITHUB_EVENT_NAME", ""),
        ("GITHUB_EVENT_PATH", "/var/run/act/workflow/event.json"),
        ("GITHUB_GRAPHQL_URL", "https:///api/graphql"),
        ("GITHUB_HEAD_REF", ""),
        ("GITHUB_JOB", "1"),
        ("GITHUB_RETENTION_DAYS", "0"),
        ("GITHUB_RUN_ID", "runId"),
        ("GITHUB_RUN_NUMBER", "1"),
        ("GITHUB_RUN_ATTEMPT", "1"),
        ("GITHUB_SERVER_URL", "https://"),
        ("GITHUB_WORKFLOW", ""),
        ("INPUT_STEP_WITH", "with-value"),
        ("RC_KEY", "rcvalue"),
        ("RUNNER_PERFLOG", "/dev/null"),
        ("RUNNER_TRACKING_ID", ""),
    ]);
    let expected: BTreeMap<String, String> = expected
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    assert_eq!(env, expected);
}

fn step_context() -> RunContext {
    let job = Job {
        raw_runs_on: RawValue::String("ubuntu-latest".to_owned()),
        ..Job::default()
    };
    RunContext {
        config: Config {
            workdir: ".".to_owned(),
            platforms: BTreeMap::from([("ubuntu-latest".to_owned(), "ubuntu-latest".to_owned())]),
            ..Config::default()
        },
        run: Some(Run {
            job_id: "job1".to_owned(),
            workflow: Workflow {
                name: "workflow1".to_owned(),
                jobs: BTreeMap::from([("job1".to_owned(), job)]),
                ..Workflow::default()
            },
        }),
        env: Some(BTreeMap::new()),
        ..RunContext::default()
    }
}

fn set_if(rc: &mut RunContext, key: &str, status: StepStatus) {
    rc.step_results.insert(
        key.to_owned(),
        StepResult {
            outputs: BTreeMap::new(),
            conclusion: status,
            outcome: status,
        },
    );
}

// Mirrors TestIsStepEnabled (pkg/runner/step_test.go:197-277 @9ae6f10).
#[test]
fn go_test_is_step_enabled() {
    let empty = BTreeMap::new();
    let mut rc = step_context();
    assert!(is_step_enabled(&mut rc, &empty, "success()", StepStage::Main).unwrap());
    let mut rc = step_context();
    set_if(&mut rc, "a", StepStatus::Success);
    assert!(is_step_enabled(&mut rc, &empty, "success()", StepStage::Main).unwrap());
    let mut rc = step_context();
    set_if(&mut rc, "a", StepStatus::Failure);
    assert!(!is_step_enabled(&mut rc, &empty, "success()", StepStage::Main).unwrap());

    let mut rc = step_context();
    assert!(!is_step_enabled(&mut rc, &empty, "failure()", StepStage::Main).unwrap());
    let mut rc = step_context();
    set_if(&mut rc, "a", StepStatus::Success);
    assert!(!is_step_enabled(&mut rc, &empty, "failure()", StepStage::Main).unwrap());
    let mut rc = step_context();
    set_if(&mut rc, "a", StepStatus::Failure);
    assert!(is_step_enabled(&mut rc, &empty, "failure()", StepStage::Main).unwrap());

    let mut rc = step_context();
    assert!(is_step_enabled(&mut rc, &empty, "always()", StepStage::Main).unwrap());
    let mut rc = step_context();
    set_if(&mut rc, "a", StepStatus::Success);
    assert!(is_step_enabled(&mut rc, &empty, "always()", StepStage::Main).unwrap());
    let mut rc = step_context();
    set_if(&mut rc, "a", StepStatus::Failure);
    assert!(is_step_enabled(&mut rc, &empty, "always()", StepStage::Main).unwrap());
}

// Mirrors TestIsContinueOnError (pkg/runner/step_test.go:279-347 @9ae6f10).
#[test]
fn go_test_is_continue_on_error() {
    let empty = BTreeMap::new();
    let mut rc = step_context();
    assert!(!is_continue_on_error(&mut rc, &empty, "").unwrap());
    assert!(is_continue_on_error(&mut rc, &empty, "true").unwrap());
    assert!(!is_continue_on_error(&mut rc, &empty, "false").unwrap());
    assert!(is_continue_on_error(&mut rc, &empty, "${{ 'test' == 'test' }}").unwrap());
    assert!(!is_continue_on_error(&mut rc, &empty, "${{ 'test' != 'test' }}").unwrap());
    assert!(is_continue_on_error(&mut rc, &empty, "${{ 'test' != test }}").is_err());
}

// Mirrors the non-container scenarios of step_test.go around the step state
// machine: skipped steps, unsupported uses steps with continue-on-error, and
// missing run/uses handling.
#[tokio::test]
async fn run_step_skip_and_continue_on_error_states() {
    let dir = tempfile::tempdir().expect("tempdir");
    let host =
        HostEnvironment::create(&dir.path().to_string_lossy(), &dir.path().to_string_lossy())
            .expect("host env");
    let job = Job {
        raw_runs_on: RawValue::String("ubuntu-latest".to_owned()),
        steps: vec![],
        ..Job::default()
    };
    let mut rc = RunContext {
        config: Config {
            workdir: dir.path().to_string_lossy().into_owned(),
            platforms: BTreeMap::from([("ubuntu-latest".to_owned(), "-self-hosted".to_owned())]),
            ..Config::default()
        },
        run: Some(Run {
            job_id: "job1".to_owned(),
            workflow: Workflow {
                name: "workflow1".to_owned(),
                jobs: BTreeMap::from([("job1".to_owned(), job)]),
                ..Workflow::default()
            },
        }),
        host_env: Some(host),
        ..RunContext::default()
    };
    rc.init_expression_evaluator();
    let logger = RunLogger::new(None);
    let token = CancellationToken::new();

    let mut skipped = Step {
        id: "skip".to_owned(),
        run: "echo skipped".to_owned(),
        if_condition: RawValue::String("false".to_owned()),
        ..Step::default()
    };
    run_step(&mut rc, &mut skipped, StepStage::Main, &logger, &token)
        .await
        .expect("skip ok");
    let result = &rc.step_results["skip"];
    assert_eq!(result.outcome, StepStatus::Skipped);
    assert_eq!(result.conclusion, StepStatus::Skipped);

    let mut continued = Step {
        id: "action".to_owned(),
        uses: "actions/hello@v1".to_owned(),
        raw_continue_on_error: "true".to_owned(),
        ..Step::default()
    };
    run_step(&mut rc, &mut continued, StepStage::Main, &logger, &token)
        .await
        .expect("continue on error ok");
    let result = &rc.step_results["action"];
    assert_eq!(result.outcome, StepStatus::Failure);
    assert_eq!(result.conclusion, StepStatus::Success);

    let mut failing = Step {
        id: "failing".to_owned(),
        run: "echo fail".to_owned(),
        uses: "actions/hello@v1".to_owned(),
        ..Step::default()
    };
    assert!(
        run_step(&mut rc, &mut failing, StepStage::Main, &logger, &token)
            .await
            .is_err()
    );
    let result = &rc.step_results["failing"];
    assert_eq!(result.outcome, StepStatus::Failure);
    assert_eq!(result.conclusion, StepStatus::Failure);

    let mut pre = Step {
        id: "pre".to_owned(),
        run: "echo pre".to_owned(),
        ..Step::default()
    };
    run_step(&mut rc, &mut pre, StepStage::Pre, &logger, &token)
        .await
        .expect("pre no-op");
    assert!(!rc.step_results.contains_key("pre"));
}
