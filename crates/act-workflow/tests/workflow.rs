//! Workflow parser integration tests ported from pkg/model/workflow_test.go.

use act_workflow::RawValue;
use act_workflow::workflow::{JobType, Permissions, Step, StepType, parse_workflow};
use std::collections::BTreeMap;
use std::path::Path;

fn fixture(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/go/pkg/model/testdata")
        .join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

// Mirrors pkg/model/workflow_test.go:12 @9ae6f10 TestReadWorkflow_StringEvent
#[test]
fn read_workflow_string_event() {
    let yaml = r"
name: local-action-docker-url
on: push

jobs:
  test:
    runs-on: ubuntu-latest
    steps:
    - uses: ./actions/docker-url
";
    let workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    let events = workflow.on();
    assert_eq!(events.len(), 1);
    assert!(events.contains(&"push".to_owned()));
}

// Mirrors pkg/model/workflow_test.go:31 @9ae6f10 TestReadWorkflow_ListEvent
#[test]
fn read_workflow_list_event() {
    let yaml = r"
name: local-action-docker-url
on: [push, pull_request]

jobs:
  test:
    runs-on: ubuntu-latest
    steps:
    - uses: ./actions/docker-url
";
    let workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    let events = workflow.on();
    assert_eq!(events.len(), 2);
    assert!(events.contains(&"push".to_owned()));
    assert!(events.contains(&"pull_request".to_owned()));
}

// Mirrors pkg/model/workflow_test.go:51 @9ae6f10 TestReadWorkflow_MapEvent
#[test]
fn read_workflow_map_event() {
    let yaml = r"
name: local-action-docker-url
on:
  push:
    branches:
    - master
  pull_request:
    branches:
    - master

jobs:
  test:
    runs-on: ubuntu-latest
    steps:
    - uses: ./actions/docker-url
";
    let workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    let events = workflow.on();
    assert_eq!(events.len(), 2);
    assert!(events.contains(&"push".to_owned()));
    assert!(events.contains(&"pull_request".to_owned()));
}

// Mirrors pkg/model/workflow_test.go:76 @9ae6f10 TestReadWorkflow_RunsOnLabels
#[test]
fn read_workflow_runs_on_labels() {
    let yaml = r"
name: local-action-docker-url

jobs:
  test:
    container: nginx:latest
    runs-on:
      labels: ubuntu-latest
    steps:
    - uses: ./actions/docker-url";
    let workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    assert_eq!(
        workflow.jobs["test"].runs_on(),
        vec!["ubuntu-latest".to_owned()]
    );
}

// Mirrors pkg/model/workflow_test.go:93 @9ae6f10 TestReadWorkflow_RunsOnLabelsWithGroup
#[test]
fn read_workflow_runs_on_labels_with_group() {
    let yaml = r"
name: local-action-docker-url

jobs:
  test:
    container: nginx:latest
    runs-on:
      labels: [ubuntu-latest]
      group: linux
    steps:
    - uses: ./actions/docker-url";
    let workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    assert_eq!(
        workflow.jobs["test"].runs_on(),
        vec!["ubuntu-latest".to_owned(), "linux".to_owned()]
    );
}

// Mirrors pkg/model/workflow_test.go:111 @9ae6f10 TestReadWorkflow_StringContainer
#[test]
fn read_workflow_string_container() {
    let yaml = r"
name: local-action-docker-url

jobs:
  test:
    container: nginx:latest
    runs-on: ubuntu-latest
    steps:
    - uses: ./actions/docker-url
  test2:
    container:
      image: nginx:latest
      env:
        foo: bar
    runs-on: ubuntu-latest
    steps:
    - uses: ./actions/docker-url
";
    let workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    assert_eq!(workflow.jobs.len(), 2);
    let first = workflow.jobs["test"].container().expect("container");
    assert!(first.image.contains("nginx:latest"));
    let second = workflow.jobs["test2"].container().expect("container");
    assert!(second.image.contains("nginx:latest"));
    assert!(second.env["foo"].contains("bar"));
}

// Mirrors pkg/model/workflow_test.go:139 @9ae6f10 TestReadWorkflow_ObjectContainer
#[test]
fn read_workflow_object_container() {
    let yaml = r"
name: local-action-docker-url

jobs:
  test:
    container:
      image: r.example.org/something:latest
      credentials:
        username: registry-username
        password: registry-password
      env:
        HOME: /home/user
      volumes:
        - my_docker_volume:/volume_mount
        - /data/my_data
        - /source/directory:/destination/directory
    runs-on: ubuntu-latest
    steps:
    - uses: ./actions/docker-url
";
    let mut workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    assert_eq!(workflow.jobs.len(), 1);
    let container = workflow
        .get_job("test")
        .expect("job")
        .container()
        .expect("container");
    assert!(container.image.contains("r.example.org/something:latest"));
    assert_eq!(container.env["HOME"], "/home/user");
    assert_eq!(container.credentials["username"], "registry-username");
    assert_eq!(container.credentials["password"], "registry-password");
    let mut expected = vec![
        "my_docker_volume:/volume_mount".to_owned(),
        "/data/my_data".to_owned(),
        "/source/directory:/destination/directory".to_owned(),
    ];
    let mut actual = container.volumes.clone();
    expected.sort();
    actual.sort();
    assert_eq!(actual, expected);
}

// Mirrors pkg/model/workflow_test.go:178 @9ae6f10 TestReadWorkflow_JobTypes
#[test]
fn read_workflow_job_types() {
    let yaml = r"
name: invalid job definition

jobs:
  default-job:
    runs-on: ubuntu-latest
    steps:
      - run: echo
  remote-reusable-workflow-yml:
    uses: remote/repo/some/path/to/workflow.yml@main
  remote-reusable-workflow-yaml:
    uses: remote/repo/some/path/to/workflow.yaml@main
  remote-reusable-workflow-custom-path:
    uses: remote/repo/path/to/workflow.yml@main
  local-reusable-workflow-yml:
    uses: ./some/path/to/workflow.yml
  local-reusable-workflow-yaml:
    uses: ./some/path/to/workflow.yaml
";
    let workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    assert_eq!(workflow.jobs.len(), 6);
    assert_eq!(
        workflow.jobs["default-job"].job_type(),
        Ok(JobType::Default)
    );
    assert_eq!(
        workflow.jobs["remote-reusable-workflow-yml"].job_type(),
        Ok(JobType::ReusableWorkflowRemote)
    );
    assert_eq!(
        workflow.jobs["remote-reusable-workflow-yaml"].job_type(),
        Ok(JobType::ReusableWorkflowRemote)
    );
    assert_eq!(
        workflow.jobs["remote-reusable-workflow-custom-path"].job_type(),
        Ok(JobType::ReusableWorkflowRemote)
    );
    assert_eq!(
        workflow.jobs["local-reusable-workflow-yml"].job_type(),
        Ok(JobType::ReusableWorkflowLocal)
    );
    assert_eq!(
        workflow.jobs["local-reusable-workflow-yaml"].job_type(),
        Ok(JobType::ReusableWorkflowLocal)
    );
}

// Mirrors pkg/model/workflow_test.go:228 @9ae6f10 TestReadWorkflow_JobTypes_InvalidPath
#[test]
fn read_workflow_job_types_invalid_path() {
    let yaml = r"
name: invalid job definition

jobs:
  remote-reusable-workflow-missing-version:
    uses: remote/repo/some/path/to/workflow.yml
  remote-reusable-workflow-bad-extension:
    uses: remote/repo/some/path/to/workflow.json
  local-reusable-workflow-bad-extension:
    uses: ./some/path/to/workflow.json
  local-reusable-workflow-bad-path:
    uses: some/path/to/workflow.yaml
";
    let workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    assert_eq!(workflow.jobs.len(), 4);
    for id in [
        "remote-reusable-workflow-missing-version",
        "remote-reusable-workflow-bad-extension",
        "local-reusable-workflow-bad-extension",
        "local-reusable-workflow-bad-path",
    ] {
        let result = workflow.jobs[id].job_type();
        assert!(result.is_err(), "{id} should be invalid");
        assert_eq!(
            result.unwrap_err().to_string(),
            format!(
                "`uses` key references invalid workflow path '{}'. Must start with './' if it's a local workflow, or must start with '<org>/<repo>/' and include an '@' if it's a remote workflow",
                workflow.jobs[id].uses
            )
        );
    }
}

// Mirrors pkg/model/workflow_test.go:264 @9ae6f10 TestReadWorkflow_StepsTypes
#[test]
fn read_workflow_steps_types() {
    let yaml = r"
name: invalid step definition

jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - name: test1
        uses: actions/checkout@v2
        run: echo
      - name: test2
        run: echo
      - name: test3
        uses: actions/checkout@v2
      - name: test4
        uses: docker://nginx:latest
      - name: test5
        uses: ./local-action
";
    assert!(parse_workflow(yaml, false).is_err());
}

// Mirrors pkg/model/workflow_test.go:290 @9ae6f10 TestReadWorkflow_JobOutputs
#[test]
fn read_workflow_job_outputs() {
    let yaml = r#"
name: job outputs definition

jobs:
  test1:
    runs-on: ubuntu-latest
    steps:
      - id: test1_1
        run: |
          echo "::set-output name=a_key::some-a_value"
          echo "::set-output name=b-key::some-b-value"
    outputs:
      some_a_key: ${{ steps.test1_1.outputs.a_key }}
      some-b-key: ${{ steps.test1_1.outputs.b-key }}

  test2:
    runs-on: ubuntu-latest
    needs:
      - test1
    steps:
      - name: test2_1
        run: |
          echo "${{ needs.test1.outputs.some_a_key }}"
          echo "${{ needs.test1.outputs.some-b-key }}"
"#;
    let workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    assert_eq!(workflow.jobs.len(), 2);
    assert_eq!(workflow.jobs["test1"].steps.len(), 1);
    assert_eq!(workflow.jobs["test1"].steps[0].step_type(), StepType::Run);
    assert_eq!(workflow.jobs["test1"].steps[0].id, "test1_1");
    assert_eq!(workflow.jobs["test1"].outputs.len(), 2);
    assert_eq!(
        workflow.jobs["test1"].outputs["some_a_key"],
        "${{ steps.test1_1.outputs.a_key }}"
    );
    assert_eq!(
        workflow.jobs["test1"].outputs["some-b-key"],
        "${{ steps.test1_1.outputs.b-key }}"
    );
}

// Mirrors pkg/model/workflow_test.go:331 @9ae6f10 TestReadWorkflow_Strategy
#[test]
fn read_workflow_strategy() {
    let yaml = fixture("strategy/push.yml");
    let mut workflow = parse_workflow(&yaml, false).expect("strategy fixture should parse");

    let job = workflow
        .jobs
        .get_mut("strategy-only-max-parallel")
        .expect("job");
    let matrixes = job.matrixes().expect("matrixes");
    assert_eq!(matrixes, vec![BTreeMap::new()]);
    assert!(job.matrix().is_none());
    let strategy = job.strategy.as_ref().expect("strategy");
    assert_eq!(strategy.max_parallel, 2);
    assert!(strategy.fail_fast);

    let job = workflow
        .jobs
        .get_mut("strategy-only-fail-fast")
        .expect("job");
    let matrixes = job.matrixes().expect("matrixes");
    assert_eq!(matrixes, vec![BTreeMap::new()]);
    assert!(job.matrix().is_none());
    let strategy = job.strategy.as_ref().expect("strategy");
    assert_eq!(strategy.max_parallel, 4);
    assert!(!strategy.fail_fast);

    let job = workflow.jobs.get_mut("strategy-no-matrix").expect("job");
    let matrixes = job.matrixes().expect("matrixes");
    assert_eq!(matrixes, vec![BTreeMap::new()]);
    assert!(job.matrix().is_none());
    let strategy = job.strategy.as_ref().expect("strategy");
    assert_eq!(strategy.max_parallel, 2);
    assert!(!strategy.fail_fast);

    let job = workflow.jobs.get_mut("strategy-all").expect("job");
    let matrixes = job.matrixes().expect("matrixes");
    let summary: Vec<(String, String, String, Option<String>)> = matrixes
        .iter()
        .map(|entry| {
            (
                scalar(entry, "datacenter"),
                scalar(entry, "node-version"),
                scalar(entry, "site"),
                entry.get("php-version").map(|v| match v {
                    RawValue::Number(n) => n.clone(),
                    other => panic!("php-version should be numeric: {other:?}"),
                }),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "site-c".into(),
                "14.x".into(),
                "staging".into(),
                Some("5.4".into())
            ),
            (
                "site-c".into(),
                "16.x".into(),
                "staging".into(),
                Some("5.4".into())
            ),
            (
                "site-d".into(),
                "16.x".into(),
                "staging".into(),
                Some("5.4".into())
            ),
            ("site-a".into(), "10.x".into(), "prod".into(), None),
            ("site-b".into(), "12.x".into(), "dev".into(), None),
        ]
    );
    let matrix = job.matrix().expect("raw matrix");
    assert_eq!(matrix["datacenter"].len(), 2);
    assert_eq!(matrix["node-version"].len(), 2);
    assert_eq!(matrix["site"].len(), 1);
    assert_eq!(matrix["exclude"].len(), 1);
    assert_eq!(matrix["include"].len(), 3);
    let strategy = job.strategy.as_ref().expect("strategy");
    assert_eq!(strategy.max_parallel, 2);
    assert!(!strategy.fail_fast);
}

fn scalar(entry: &BTreeMap<String, RawValue>, key: &str) -> String {
    match entry.get(key) {
        Some(RawValue::String(text)) => text.clone(),
        other => panic!("missing or non-string {key}: {other:?}"),
    }
}

// Mirrors pkg/model/workflow_test.go:398 @9ae6f10 TestMatrixOnlyIncludes
#[test]
fn matrix_only_includes() {
    let yaml = r"
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    strategy:
      matrix:
        include:
          - a: '1'
            b: '2'
          - a: '3'
            b: '4'
    steps:
      - run: echo
";
    let mut workflow = parse_workflow(yaml, false).expect("workflow should parse");
    let job = workflow.jobs.get_mut("a").expect("job");
    let matrix = job.matrix().expect("matrix");
    assert_eq!(matrix.len(), 1);
    assert_eq!(matrix["include"].len(), 2);
    let matrixes = job.matrixes().expect("matrixes");
    assert_eq!(matrixes.len(), 2);
    assert_eq!(matrixes[0]["a"], RawValue::String("1".into()));
    assert_eq!(matrixes[0]["b"], RawValue::String("2".into()));
    assert_eq!(matrixes[1]["a"], RawValue::String("3".into()));
    assert_eq!(matrixes[1]["b"], RawValue::String("4".into()));
}

// Mirrors pkg/model/workflow_test.go:424 @9ae6f10 TestStep_ShellCommand
#[test]
fn step_shell_command() {
    let tests = [
        ("pwsh -v '. {0}'", "", "pwsh -v '. {0}'"),
        ("pwsh", "", "pwsh -command . '{0}'"),
        ("powershell", "", "powershell -command . '{0}'"),
        ("bash", "", "bash -e {0}"),
        ("bash", "bash", "bash --noprofile --norc -e -o pipefail {0}"),
    ];
    for (shell, workflow_shell, want) in tests {
        let step = Step {
            shell: shell.to_owned(),
            workflow_shell: workflow_shell.to_owned(),
            ..Step::default()
        };
        assert_eq!(step.shell_command(), want, "shell={shell}");
    }
}

// Mirrors pkg/model/workflow_test.go:444 @9ae6f10 TestReadWorkflow_WorkflowDispatchConfig
#[test]
fn read_workflow_workflow_dispatch_config() {
    let yaml = "name: local-action-docker-url";
    let workflow = parse_workflow(yaml, false).expect("read workflow");
    assert!(workflow.workflow_dispatch_config().is_none());

    let yaml = "name: local-action-docker-url\non: push";
    let workflow = parse_workflow(yaml, false).expect("read workflow");
    assert!(workflow.workflow_dispatch_config().is_none());

    let yaml = "name: local-action-docker-url\non: workflow_dispatch";
    let workflow = parse_workflow(yaml, false).expect("read workflow");
    let dispatch = workflow.workflow_dispatch_config().expect("dispatch");
    assert!(dispatch.inputs.is_empty());

    let yaml = "name: local-action-docker-url\non: [push, pull_request]";
    let workflow = parse_workflow(yaml, false).expect("read workflow");
    assert!(workflow.workflow_dispatch_config().is_none());

    let yaml = "name: local-action-docker-url\non: [push, workflow_dispatch]";
    let workflow = parse_workflow(yaml, false).expect("read workflow");
    let dispatch = workflow.workflow_dispatch_config().expect("dispatch");
    assert!(dispatch.inputs.is_empty());

    let yaml = "name: local-action-docker-url\non:\n    - push\n    - workflow_dispatch";
    let workflow = parse_workflow(yaml, false).expect("read workflow");
    let dispatch = workflow.workflow_dispatch_config().expect("dispatch");
    assert!(dispatch.inputs.is_empty());

    let yaml = "name: local-action-docker-url\non:\n    push:\n    pull_request:";
    let workflow = parse_workflow(yaml, false).expect("read workflow");
    assert!(workflow.workflow_dispatch_config().is_none());

    let yaml = r"
    name: local-action-docker-url
    on:
        push:
        pull_request:
        workflow_dispatch:
            inputs:
                logLevel:
                    description: 'Log level'
                    required: true
                    default: 'warning'
                    type: choice
                    options:
                    - info
                    - warning
                    - debug
    ";
    let workflow = parse_workflow(yaml, false).expect("read workflow");
    let dispatch = workflow.workflow_dispatch_config().expect("dispatch");
    let input = &dispatch.inputs["logLevel"];
    assert_eq!(input.default, "warning");
    assert_eq!(input.description, "Log level");
    assert_eq!(
        input.options,
        vec!["info".to_owned(), "warning".to_owned(), "debug".to_owned()]
    );
    assert!(input.required);
    assert_eq!(input.input_type, "choice");
}

// Mirrors pkg/model/workflow_test.go:548 @9ae6f10 TestReadWorkflow_InvalidStringEvent
#[test]
fn read_workflow_invalid_string_event() {
    let yaml = r"
name: local-action-docker-url
on: push2

jobs:
  test:
    runs-on: ubuntu-latest
    steps:
    - uses: ./actions/docker-url
";
    assert!(parse_workflow(yaml, true).is_err());
    assert!(parse_workflow(yaml, false).is_ok());
}

// Mirrors pkg/model/workflow_test.go:564 @9ae6f10 TestReadWorkflow_AnchorStrict
#[test]
fn read_workflow_anchor_strict() {
    let yaml = r"
on: push

jobs:
  test:
    runs-on: &runner ubuntu-latest
    steps:
    - uses: &checkout actions/checkout@v5
  test2:
    runs-on: *runner
    steps:
    - uses: *checkout
";
    let workflow = parse_workflow(yaml, true).expect("read workflow should succeed");
    for job in workflow.jobs.values() {
        assert_eq!(job.runs_on(), vec!["ubuntu-latest".to_owned()]);
        assert_eq!(job.steps[0].uses, "actions/checkout@v5");
    }
}

// Mirrors pkg/model/workflow_test.go:588 @9ae6f10 TestReadWorkflow_Anchor
#[test]
fn read_workflow_anchor() {
    let yaml = r"

jobs:
  test:
    runs-on: &runner ubuntu-latest
    steps:
    - uses: &checkout actions/checkout@v5
  test2: &job
    runs-on: *runner
    steps:
    - uses: *checkout
    - run: echo $TRIGGER
      env:
        TRIGGER: &trigger push
  test3: *job
on: push #*trigger
";
    let workflow = parse_workflow(yaml, false).expect("read workflow should succeed");
    for job in workflow.jobs.values() {
        assert_eq!(job.runs_on(), vec!["ubuntu-latest".to_owned()]);
        assert_eq!(job.steps[0].uses, "actions/checkout@v5");
    }
    assert_eq!(workflow.jobs.len(), 3);
    assert_eq!(workflow.jobs["test2"].steps[1].env_map()["TRIGGER"], "push");
}

#[test]
fn unknown_fields_fail_schema_in_both_modes() {
    let root_unknown = r"
name: x
on: push
extra: value
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
";
    assert_eq!(
        parse_workflow(root_unknown, false).unwrap_err().to_string(),
        "Line: 4 Column 1: Unknown Property extra\nActions YAML Schema Validation Error detected:\nFor more information, see: https://nektosact.com/usage/schema.html"
    );
    assert_eq!(
        parse_workflow(root_unknown, true).unwrap_err().to_string(),
        "Line: 4 Column 1: Unknown Property extra\nActions YAML Strict Schema Validation Error detected:\nFor more information, see: https://nektosact.com/usage/schema.html"
    );

    let job_unknown = r"
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    extra: value
    steps:
      - run: echo
";
    for strict in [false, true] {
        let error = parse_workflow(job_unknown, strict).unwrap_err().to_string();
        assert!(error.starts_with(
            "Line: 5 Column 5: Failed to match job-factory: Line: 6 Column 5: Unknown Property extra\nLine: 5 Column 5: Failed to match workflow-job: Line: 5 Column 5: Unknown Property runs-on\nLine: 6 Column 5: Unknown Property extra\nLine: 7 Column 5: Unknown Property steps\n"
        ));
    }

    let step_unknown = r"
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
        extra: value
";
    for strict in [false, true] {
        let error = parse_workflow(step_unknown, strict)
            .unwrap_err()
            .to_string();
        assert!(error.starts_with(
            "Line: 5 Column 5: Failed to match job-factory: Line: 7 Column 9: Failed to match run-step: Line: 8 Column 9: Unknown Property extra\nLine: 7 Column 9: Failed to match regular-step: Line: 7 Column 9: Unknown Property run\nLine: 8 Column 9: Unknown Property extra\nLine: 5 Column 5: Failed to match workflow-job: Line: 5 Column 5: Unknown Property runs-on\nLine: 6 Column 5: Unknown Property steps\n"
        ));
    }
}

// Mirrors the layering of pkg/model/planner_test.go:17 @9ae6f10 TestPlanner:
// ReadWorkflow parses these fixtures, and the planner-facing
// Workflow::validate_job_names reproduces validateJobName's errors.
#[test]
fn fixture_job_id_validation_is_planner_facing() {
    let invalid_one = fixture("invalid-job-name/invalid-1.yml");
    let workflow = parse_workflow(&invalid_one, false).expect("ReadWorkflow accepts invalid-1");
    let error = workflow
        .validate_job_names()
        .expect_err("invalid-1 must fail planner validation");
    assert_eq!(
        error.to_string(),
        "workflow is not valid. 'invalid-job-name-1': Job name 'invalid-JOB-Name-v1.2.3-docker_hub' is invalid. Names must start with a letter or '_' and contain only alphanumeric characters, '-', or '_'"
    );

    let invalid_two = fixture("invalid-job-name/invalid-2.yml");
    let workflow = parse_workflow(&invalid_two, false).expect("ReadWorkflow accepts invalid-2");
    let error = workflow
        .validate_job_names()
        .expect_err("invalid-2 must fail planner validation");
    assert_eq!(
        error.to_string(),
        "workflow is not valid. 'invalid-job-name-2': Job name '1234invalid-JOB-Name-v123-docker_hub' is invalid. Names must start with a letter or '_' and contain only alphanumeric characters, '-', or '_'"
    );

    for valid in [
        "invalid-job-name/valid-1.yml",
        "invalid-job-name/valid-2.yml",
    ] {
        let yaml = fixture(valid);
        let workflow = parse_workflow(&yaml, false).unwrap_or_else(|e| panic!("{valid}: {e}"));
        assert_eq!(workflow.jobs.len(), 1);
        workflow
            .validate_job_names()
            .unwrap_or_else(|e| panic!("{valid}: {e}"));
    }
}

// Mirrors pkg/model/workflow.go:726 @9ae6f10 GetJob: explicit `if: null` has
// yaml.Node.Value "null" and must not receive the missing-if `success()`
// default, while the Rust RawValue stays `Null`.
#[test]
fn job_if_presence_distinguishes_missing_and_explicit_null() {
    let missing_yaml =
        "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let missing = parse_workflow(missing_yaml, false).expect("missing if parses");
    let job = &missing.jobs["j"];
    assert_eq!(job.if_condition, RawValue::Null);
    assert!(!job.if_condition_explicit);
    assert_eq!(job.if_value(), "");

    let explicit_yaml = "on: push\njobs:\n  j:\n    if: null\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let mut workflow = parse_workflow(explicit_yaml, false).expect("explicit null parses");
    let job = &workflow.jobs["j"];
    assert_eq!(job.if_condition, RawValue::Null);
    assert!(job.if_condition_explicit);
    assert_eq!(job.if_value(), "null");

    let job = workflow.get_job("j").expect("job");
    assert_eq!(job.if_condition, RawValue::Null);
    assert_eq!(job.if_value(), "null");

    let mut missing_workflow = parse_workflow(missing_yaml, false).expect("missing parses");
    let job = missing_workflow.get_job("j").expect("job");
    assert_eq!(job.if_condition, RawValue::String("success()".to_owned()));
    assert_eq!(job.if_value(), "success()");
}

#[test]
fn fixture_empty_and_success_cases_match_go_expectations() {
    assert!(parse_workflow(&fixture("empty-workflow/push.yml"), false).is_err());
    assert!(parse_workflow(&fixture("nested/workflows/fail.yml"), false).is_err());
    let success = parse_workflow(&fixture("nested/success.yml"), false).expect("nested success");
    assert_eq!(success.jobs.len(), 1);
    assert_eq!(success.jobs["hello-world"].name, "Hello World Job");

    let volumes = parse_workflow(&fixture("container-volumes/push.yml"), false)
        .expect("container volumes fixture");
    let container = volumes.jobs["with-volumes"].container().expect("container");
    assert_eq!(container.image, "node:24-bookworm-slim");
    assert_eq!(container.volumes.len(), 3);

    let strategy = parse_workflow(&fixture("strategy/push.yml"), false).expect("strategy fixture");
    assert_eq!(strategy.jobs.len(), 4);
    assert_eq!(strategy.on(), vec!["push".to_owned()]);
}

#[test]
fn merge_keys_fail_workflow_schema_like_go() {
    let yaml = r"
on: push
env: &base_env
  A: '1'
  B: '2'
jobs:
  base: &base_job
    runs-on: ubuntu-latest
    steps:
      - run: echo base
  merged:
    <<: *base_job
    name: merged
  merged_env:
    runs-on: ubuntu-latest
    env:
      <<: *base_env
      B: '3'
    steps:
      - run: echo merged
";
    for strict in [false, true] {
        let error = parse_workflow(yaml, strict).unwrap_err().to_string();
        assert!(error.starts_with(
            "Line: 12 Column 5: Failed to match job-factory: Line: 12 Column 5: Unknown Property <<\nLine: 12 Column 5: Failed to match workflow-job: Line: 12 Column 5: Unknown Property <<\nLine: 15 Column 5: Failed to match job-factory: Line: 3 Column 6: Expected a scalar got mapping\nLine: 15 Column 5: Failed to match workflow-job: Line: 15 Column 5: Unknown Property runs-on\nLine: 16 Column 5: Unknown Property env\nLine: 19 Column 5: Unknown Property steps\n"
        ));
    }

    let sequence_merge = r"
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    env:
      <<: [{A: '1', B: '2'}, {B: '9', C: '3'}]
    steps:
      - run: echo
";
    assert!(parse_workflow(sequence_merge, false).is_err());
}

#[test]
fn workflow_extended_fields_and_workflow_call_config() {
    let yaml = r"
name: Extended
run-name: Run ${{ github.ref }}
on:
  workflow_call:
    inputs:
      who:
        description: Who
        required: true
        type: string
        default: world
      count:
        type: number
        default: 5
    outputs:
      result:
        description: Result
        value: ${{ jobs.a.outputs.o }}
  push:
env:
  WF_NUM: 1
  WF_BOOL: true
permissions: write-all
concurrency:
  group: wf-group
  cancel-in-progress: true
defaults:
  run:
    shell: bash
    working-directory: wf-dir
jobs:
  a:
    name: Job A
    runs-on:
      group: linux
      labels: [ubuntu-latest]
    if: ${{ github.ref == 'refs/heads/main' }}
    timeout-minutes: 5
    permissions:
      contents: read
    concurrency: job-group
    environment:
      name: prod
      url: https://example.test
    continue-on-error: true
    env:
      JOB_ENV: value
    defaults:
      run:
        shell: pwsh
    outputs:
      o: ${{ steps.s.outputs.o }}
    container:
      image: node:24
      env:
        C: y
      ports: [8080]
      volumes: [/a:/b]
      options: --cpus 1
      credentials:
        username: u
        password: p
    services:
      redis:
        image: redis:7
      db:
        image: postgres:16
        env:
          POSTGRES_PASSWORD: x
    strategy:
      fail-fast: false
      max-parallel: 2
      matrix:
        os: [ubuntu, windows]
    steps:
      - id: s
        name: step
        uses: actions/checkout@v4
        with:
          fetch-depth: 0
        env:
          E: 1
        continue-on-error: true
      - id: s2
        run: echo hi
        shell: bash
        working-directory: sub
        timeout-minutes: 2
        env:
          E2: 2
        continue-on-error: true
  b:
    uses: ./.github/workflows/other.yml
    with:
      flag: true
      count: 3
      text: hello
    secrets: inherit
";
    let workflow = parse_workflow(yaml, true).expect("extended workflow should parse");
    assert_eq!(workflow.name, "Extended");
    assert_eq!(workflow.run_name, "Run ${{ github.ref }}");
    assert_eq!(workflow.env["WF_NUM"], "1");
    assert_eq!(workflow.env["WF_BOOL"], "true");
    assert_eq!(
        workflow.permissions,
        Some(Permissions::Shorthand("write-all".to_owned()))
    );
    let concurrency = workflow.concurrency.as_ref().expect("concurrency");
    assert_eq!(concurrency.group, "wf-group");
    assert_eq!(concurrency.cancel_in_progress, Some(RawValue::Bool(true)));
    assert_eq!(workflow.defaults.run.shell, "bash");
    assert_eq!(workflow.defaults.run.working_directory, "wf-dir");

    let call = workflow.workflow_call_config();
    assert_eq!(call.inputs["who"].default, RawValue::String("world".into()));
    assert!(call.inputs["who"].required);
    assert_eq!(call.inputs["count"].default, RawValue::Number("5".into()));
    assert_eq!(call.outputs["result"].value, "${{ jobs.a.outputs.o }}");

    let job = &workflow.jobs["a"];
    assert_eq!(job.name, "Job A");
    assert_eq!(
        job.runs_on(),
        vec!["ubuntu-latest".to_owned(), "linux".to_owned()]
    );
    assert_eq!(job.timeout_minutes, "5");
    assert_eq!(
        job.permissions,
        Some(Permissions::Scopes(BTreeMap::from([(
            "contents".to_owned(),
            "read".to_owned()
        )])))
    );
    assert_eq!(
        job.concurrency.as_ref().expect("concurrency").group,
        "job-group"
    );
    let environment = job.environment.as_ref().expect("environment");
    assert_eq!(environment.name, "prod");
    assert_eq!(environment.url.as_deref(), Some("https://example.test"));
    assert_eq!(job.continue_on_error, Some(RawValue::Bool(true)));
    assert_eq!(job.env_map()["JOB_ENV"], "value");
    assert_eq!(job.defaults.run.shell, "pwsh");
    assert_eq!(job.outputs["o"], "${{ steps.s.outputs.o }}");
    let container = job.container().expect("container");
    assert_eq!(container.image, "node:24");
    assert_eq!(container.env["C"], "y");
    assert_eq!(container.ports, vec!["8080".to_owned()]);
    assert_eq!(container.volumes, vec!["/a:/b".to_owned()]);
    assert_eq!(container.options, "--cpus 1");
    assert_eq!(container.credentials["username"], "u");
    assert_eq!(job.services["redis"].image, "redis:7");
    assert_eq!(job.services["db"].image, "postgres:16");
    assert_eq!(job.services["db"].env["POSTGRES_PASSWORD"], "x");
    assert!(
        job.strategy
            .as_ref()
            .expect("strategy")
            .raw_matrix
            .get("os")
            .is_some()
    );
    let step = &job.steps[0];
    assert_eq!(step.id, "s");
    assert_eq!(step.uses, "actions/checkout@v4");
    assert_eq!(step.with["fetch-depth"], "0");
    assert_eq!(step.env_map()["E"], "1");
    assert_eq!(step.raw_continue_on_error, "true");
    assert_eq!(step.get_env()["INPUT_FETCH-DEPTH"], "0");
    let run_step = &job.steps[1];
    assert_eq!(run_step.id, "s2");
    assert_eq!(run_step.run, "echo hi");
    assert_eq!(run_step.shell, "bash");
    assert_eq!(run_step.working_directory, "sub");
    assert_eq!(run_step.env_map()["E2"], "2");
    assert_eq!(run_step.raw_continue_on_error, "true");
    assert_eq!(run_step.timeout_minutes, "2");

    let reusable = &workflow.jobs["b"];
    assert_eq!(reusable.job_type(), Ok(JobType::ReusableWorkflowLocal));
    assert!(reusable.inherit_secrets());
    assert_eq!(reusable.with["flag"], RawValue::Bool(true));
    assert_eq!(reusable.with["count"], RawValue::Number("3".to_owned()));
    assert_eq!(reusable.with["text"], RawValue::String("hello".into()));
}

#[test]
fn workflow_call_secrets_schema_and_explicit_job_secrets() {
    let yaml = r#"
name: Called
on:
  workflow_call:
    secrets:
      TOKEN:
        description: API token
        required: true
      OPTIONAL:
jobs:
  call:
    uses: ./.github/workflows/other.yml
    secrets:
      TOKEN: ${{ secrets.SOURCE_TOKEN }}
"#;
    let workflow = parse_workflow(yaml, true).expect("workflow_call secrets validate");
    // Go's model does not decode workflow_call.secrets; schema validation is
    // the only consumer, matching WorkflowCall in pkg/model/workflow.go.
    assert!(workflow.workflow_call_config().inputs.is_empty());
    assert!(workflow.workflow_call_config().outputs.is_empty());
    let call = &workflow.jobs["call"];
    assert!(!call.inherit_secrets());
    assert_eq!(
        call.secrets(),
        Some(BTreeMap::from([(
            "TOKEN".to_owned(),
            "${{ secrets.SOURCE_TOKEN }}".to_owned()
        )]))
    );

    let invalid = r#"
name: Bad
on:
  workflow_call:
    secrets:
      TOKEN: true
jobs:
  call:
    uses: ./.github/workflows/other.yml
"#;
    let error = parse_workflow(invalid, true).expect_err("boolean secret definition rejected");
    assert!(error.to_string().contains("Schema Validation"), "{error}");
}
