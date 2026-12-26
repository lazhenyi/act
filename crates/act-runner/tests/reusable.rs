//! Reusable workflow tests covering workflow-call behavior.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use act_core::logging::{EventSink, LogEvent};
use act_runner::{Config, Runner};
use act_workflow::Plan;
use act_workflow::WorkflowPlanner;
use act_workflow::parse_workflow;

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<LogEvent>>,
}

impl RecordingSink {
    fn events(&self) -> Vec<LogEvent> {
        self.events.lock().expect("lock").clone()
    }

    fn messages(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .map(|event| event.message)
            .collect()
    }

    fn job_names(&self, message: &str) -> Vec<String> {
        self.events()
            .into_iter()
            .filter(|event| event.message.contains(message))
            .filter_map(|event| event.job)
            .map(|job| job.trim_end().to_owned())
            .collect()
    }
}

impl EventSink for RecordingSink {
    fn emit(&self, event: &LogEvent) {
        self.events.lock().expect("lock").push(event.clone());
    }
}

fn write_workflow(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, contents).expect("write workflow");
}

fn make_plan(yaml: &str) -> Plan {
    let workflow = parse_workflow(yaml, false).expect("valid workflow");
    let planner = WorkflowPlanner::new(vec![workflow]);
    let (plan, error) = planner.plan_event("push");
    assert!(error.is_none(), "planner error: {error:?}");
    plan
}

fn config_for(workdir: &str) -> Config {
    Config {
        workdir: workdir.to_owned(),
        event_name: "push".to_owned(),
        github_instance: "github.com".to_owned(),
        platforms: BTreeMap::from([("ubuntu-latest".to_owned(), "-self-hosted".to_owned())]),
        log_output: true,
        no_cache_server: true,
        ..Config::default()
    }
}

fn job_by_id(plan: &Plan, id: &str) -> act_workflow::workflow::Job {
    plan.stages
        .iter()
        .flat_map(|stage| stage.runs.iter())
        .find(|run| run.job_id == id)
        .and_then(|run| run.job().map(std::borrow::Cow::into_owned))
        .expect("job in plan")
}

const CALLED_YAML: &str = r#"
name: called
on:
  workflow_call:
    inputs:
      string_required:
        required: true
        type: string
      string_optional:
        required: false
        type: string
        default: from-default
      bool_required:
        required: true
        type: boolean
      bool_optional:
        required: false
        type: boolean
        default: true
      number_required:
        required: true
        type: number
      number_optional:
        required: false
        type: number
        default: ${{ 1 }}
    outputs:
      out:
        value: ${{ jobs.first.outputs.out }}
      secret_out:
        value: ${{ jobs.first.outputs.secret_out }}
    secrets:
      TOKEN:
        required: false
jobs:
  first:
    runs-on: ubuntu-latest
    outputs:
      out: "${{ inputs.string_required }},${{ inputs.string_optional }},${{ tojson(inputs.bool_required) }},${{ tojson(inputs.bool_optional) }},${{ tojson(inputs.number_required) }},${{ tojson(inputs.number_optional) }},${{ github.event_name }}"
      secret_out: ${{ secrets.TOKEN }}
    steps:
      - if: false
        run: echo skip
  second:
    needs: first
    if: ${{ needs.first.outputs.out != '' }}
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo skip
"#;

const INHERITED_YAML: &str = r#"
name: inherited
on:
  workflow_call:
    outputs:
      inherited:
        value: ${{ jobs.c.outputs.secret }}
jobs:
  c:
    runs-on: ubuntu-latest
    outputs:
      secret: ${{ secrets.SOURCE_TOKEN }}
    steps:
      - if: false
        run: echo skip
"#;

const MATRIX_CALLED_YAML: &str = r#"
name: matrix-called
on:
  workflow_call:
    inputs:
      who:
        required: true
        type: string
    outputs:
      last:
        value: ${{ jobs.w.outputs.who }}
jobs:
  w:
    runs-on: ubuntu-latest
    outputs:
      who: ${{ inputs.who }}
    steps:
      - if: false
        run: echo skip
"#;

const CALLER_YAML: &str = r#"
name: caller
on: push
jobs:
  call:
    uses: ./.github/workflows/called.yml
    with:
      string_required: pinned
      bool_required: ${{ true }}
      number_required: 7
    secrets:
      TOKEN: ${{ secrets.SOURCE_TOKEN }}
  inherit:
    needs: call
    uses: ./.github/workflows/inherited.yml
    secrets: inherit
  matrix:
    needs: inherit
    strategy:
      max-parallel: 1
      matrix:
        who: [a, b]
    uses: ./.github/workflows/matrix-called.yml
    with:
      who: ${{ matrix.who }}
  consumer:
    needs: [call, inherit, matrix]
    if: ${{ needs.call.outputs.out == 'pinned,from-default,true,true,7,1,push' && needs.call.outputs.secret_out == 'alpha123' && needs.inherit.outputs.inherited == 'alpha123' && needs.matrix.outputs.last == 'b' }}
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo skip
"#;

#[tokio::test]
async fn local_reusable_inputs_secrets_outputs_and_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write_workflow(root, ".github/workflows/called.yml", CALLED_YAML);
    write_workflow(root, ".github/workflows/inherited.yml", INHERITED_YAML);
    write_workflow(
        root,
        ".github/workflows/matrix-called.yml",
        MATRIX_CALLED_YAML,
    );
    write_workflow(root, ".github/workflows/caller.yml", CALLER_YAML);
    let mut plan = make_plan(CALLER_YAML);
    let sink = Arc::new(RecordingSink::default());
    let mut config = config_for(&root.to_string_lossy());
    config.secrets = BTreeMap::from([("SOURCE_TOKEN".to_owned(), "alpha123".to_owned())]);
    let runner = Runner::new(config).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("reusable workflow plan succeeds");

    let call = job_by_id(&plan, "call");
    assert_eq!(call.result, "success");
    assert_eq!(
        call.outputs["out"],
        "pinned,from-default,true,true,7,1,push"
    );
    assert_eq!(call.outputs["secret_out"], "alpha123");
    let inherit = job_by_id(&plan, "inherit");
    assert_eq!(inherit.outputs["inherited"], "alpha123");
    let matrix = job_by_id(&plan, "matrix");
    assert_eq!(matrix.outputs["last"], "b");
    assert_eq!(job_by_id(&plan, "consumer").result, "success");

    let succeeded = sink.job_names("Job succeeded");
    assert!(succeeded.iter().any(|job| job == "call/called/first"));
    assert!(succeeded.iter().any(|job| job == "call/called/second"));
    assert!(succeeded.iter().any(|job| job == "inherit/inherited/c"));
    assert!(
        succeeded
            .iter()
            .any(|job| job == "matrix-1/matrix-called/w")
    );
    assert!(
        succeeded
            .iter()
            .any(|job| job == "matrix-2/matrix-called/w")
    );
    assert!(succeeded.iter().any(|job| job == "caller/consumer"));
    assert!(
        !sink
            .messages()
            .iter()
            .any(|message| message.contains("alpha123")),
        "secret values must not appear in emitted messages"
    );
}

const NESTED_CALLER_YAML: &str = r#"
name: nested-caller
on: push
jobs:
  outer:
    uses: ./.github/workflows/middle.yml
    with:
      value: outer-value
    secrets:
      TOKEN: ${{ secrets.SOURCE_TOKEN }}
  check:
    needs: outer
    if: ${{ always() && needs.outer.result == 'success' && needs.outer.outputs.result == 'outer-value-suffix-alpha123' }}
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo skip
"#;

const MIDDLE_YAML: &str = r#"
name: middle
on:
  workflow_call:
    inputs:
      value:
        required: true
        type: string
    outputs:
      result:
        value: ${{ jobs.mid.outputs.inner_result }}
jobs:
  mid:
    uses: ./.github/workflows/inner.yml
    with:
      inner_value: ${{ inputs.value }}-suffix
    secrets:
      TOKEN: ${{ secrets.TOKEN }}
"#;

const INNER_YAML: &str = r#"
name: inner
on:
  workflow_call:
    inputs:
      inner_value:
        required: true
        type: string
    outputs:
      inner_result:
        value: ${{ jobs.innerjob.outputs.value }}
jobs:
  innerjob:
    runs-on: ubuntu-latest
    outputs:
      value: ${{ inputs.inner_value }}-${{ secrets.TOKEN }}
    steps:
      - if: false
        run: echo skip
"#;

#[tokio::test]
async fn nested_reusable_propagates_result_and_outputs_through_levels() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write_workflow(root, ".github/workflows/middle.yml", MIDDLE_YAML);
    write_workflow(root, ".github/workflows/inner.yml", INNER_YAML);
    write_workflow(root, ".github/workflows/caller.yml", NESTED_CALLER_YAML);
    let mut plan = make_plan(NESTED_CALLER_YAML);
    let sink = Arc::new(RecordingSink::default());
    let mut config = config_for(&root.to_string_lossy());
    config.secrets = BTreeMap::from([("SOURCE_TOKEN".to_owned(), "alpha123".to_owned())]);
    let runner = Runner::new(config).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("nested plan succeeds");

    let outer = job_by_id(&plan, "outer");
    assert_eq!(outer.result, "success");
    assert_eq!(outer.outputs["result"], "outer-value-suffix-alpha123");
    assert_eq!(job_by_id(&plan, "check").result, "success");
    let succeeded = sink.job_names("Job succeeded");
    assert!(succeeded.iter().any(|job| job == "mid/inner/innerjob"));
    assert!(succeeded.iter().any(|job| job == "nested-caller/check"));
    assert!(!succeeded.iter().any(|job| job == "outer/middle/mid"));
    assert!(!succeeded.iter().any(|job| job == "nested-caller/outer"));
}

#[tokio::test]
async fn nested_reusable_multiple_outputs_and_computed_outputs_propagate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write_workflow(
        root,
        ".github/workflows/leaf.yml",
        r#"
name: multi-leaf
on:
  workflow_call:
    inputs:
      prefix:
        required: true
        type: string
    outputs:
      first:
        value: ${{ jobs.work.outputs.first }}
      second:
        value: ${{ jobs.work.outputs.second }}
jobs:
  work:
    runs-on: ubuntu-latest
    outputs:
      first: ${{ inputs.prefix }}-leaf-first
      second: ${{ inputs.prefix }}-leaf-second
    steps:
      - if: false
        run: echo skip
"#,
    );
    write_workflow(
        root,
        ".github/workflows/middle.yml",
        r#"
name: multi-middle
on:
  workflow_call:
    inputs:
      prefix:
        required: true
        type: string
    outputs:
      first:
        value: ${{ jobs.mid.outputs.first }}
      second:
        value: ${{ jobs.mid.outputs.second }}
      combined:
        value: "${{ jobs.mid.outputs.first }}|${{ jobs.mid.outputs.second }}"
jobs:
  mid:
    uses: ./.github/workflows/leaf.yml
    with:
      prefix: ${{ inputs.prefix }}
"#,
    );
    let caller = r#"
name: multi-caller
on: push
jobs:
  outer:
    uses: ./.github/workflows/middle.yml
    with:
      prefix: p
  check:
    needs: outer
    if: ${{ always() && needs.outer.result == 'success' && needs.outer.outputs.first == 'p-leaf-first' && needs.outer.outputs.second == 'p-leaf-second' && needs.outer.outputs.combined == 'p-leaf-first|p-leaf-second' }}
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo skip
"#;
    write_workflow(root, ".github/workflows/caller.yml", caller);
    let mut plan = make_plan(caller);
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&root.to_string_lossy())).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("multi-output nested plan succeeds");
    let outer = job_by_id(&plan, "outer");
    assert_eq!(outer.result, "success");
    assert_eq!(outer.outputs["first"], "p-leaf-first");
    assert_eq!(outer.outputs["second"], "p-leaf-second");
    assert_eq!(outer.outputs["combined"], "p-leaf-first|p-leaf-second");
    assert_eq!(job_by_id(&plan, "check").result, "success");
}

#[tokio::test]
async fn nested_reusable_matrix_outputs_propagate_to_outer_caller() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write_workflow(
        root,
        ".github/workflows/leaf.yml",
        r#"
name: matrix-leaf
on:
  workflow_call:
    inputs:
      who:
        required: true
        type: string
    outputs:
      who:
        value: ${{ jobs.work.outputs.who }}
jobs:
  work:
    runs-on: ubuntu-latest
    outputs:
      who: ${{ inputs.who }}-leaf
    steps:
      - if: false
        run: echo skip
"#,
    );
    write_workflow(
        root,
        ".github/workflows/middle.yml",
        r#"
name: matrix-middle
on:
  workflow_call:
    outputs:
      last:
        value: ${{ jobs.mid.outputs.who }}
jobs:
  mid:
    strategy:
      max-parallel: 1
      matrix:
        who: [a, b]
    uses: ./.github/workflows/leaf.yml
    with:
      who: ${{ matrix.who }}
"#,
    );
    let caller = r#"
name: matrix-caller
on: push
jobs:
  outer:
    uses: ./.github/workflows/middle.yml
  check:
    needs: outer
    if: ${{ always() && needs.outer.result == 'success' && needs.outer.outputs.last == 'b-leaf' }}
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo skip
"#;
    write_workflow(root, ".github/workflows/caller.yml", caller);
    let mut plan = make_plan(caller);
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&root.to_string_lossy())).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("matrix nested plan succeeds");
    let outer = job_by_id(&plan, "outer");
    assert_eq!(outer.result, "success");
    assert_eq!(outer.outputs["last"], "b-leaf");
    assert_eq!(job_by_id(&plan, "check").result, "success");
    let succeeded = sink.job_names("Job succeeded");
    assert!(succeeded.iter().any(|job| job == "mid-1/matrix-leaf/work"));
    assert!(succeeded.iter().any(|job| job == "mid-2/matrix-leaf/work"));
}

#[tokio::test]
async fn nested_reusable_failure_and_skip_semantics() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write_workflow(
        root,
        ".github/workflows/fail-leaf.yml",
        r#"
name: fail-leaf
on: workflow_call
jobs:
  work:
    runs-on: ubuntu-latest
    steps:
      - uses: ./missing-action
"#,
    );
    write_workflow(
        root,
        ".github/workflows/fail-middle.yml",
        r#"
name: fail-middle
on: workflow_call
jobs:
  mid:
    uses: ./.github/workflows/fail-leaf.yml
"#,
    );
    let fail_caller = r#"
name: fail-caller
on: push
jobs:
  outer:
    uses: ./.github/workflows/fail-middle.yml
  next:
    needs: outer
    runs-on: ubuntu-latest
    steps:
      - run: echo never
"#;
    write_workflow(root, ".github/workflows/fail-caller.yml", fail_caller);
    let mut plan = make_plan(fail_caller);
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&root.to_string_lossy())).expect("runner");
    let error = runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect_err("nested callee failure must propagate");
    assert_eq!(error.to_string(), "Job 'work' failed");
    assert!(
        sink.job_names("Job failed")
            .iter()
            .any(|job| job == "mid/fail-leaf/work")
    );
    assert!(
        !sink
            .job_names("Run Set up job")
            .iter()
            .any(|job| job == "fail-caller/next")
    );

    let skip_root = tempfile::tempdir().expect("tempdir");
    write_workflow(
        skip_root.path(),
        ".github/workflows/skip-leaf.yml",
        r#"
name: skip-leaf
on: workflow_call
jobs:
  work:
    if: false
    runs-on: ubuntu-latest
    steps:
      - run: echo never
"#,
    );
    write_workflow(
        skip_root.path(),
        ".github/workflows/skip-middle.yml",
        r#"
name: skip-middle
on: workflow_call
jobs:
  mid:
    uses: ./.github/workflows/skip-leaf.yml
"#,
    );
    write_workflow(
        skip_root.path(),
        ".github/workflows/skip-middle-job.yml",
        r#"
name: skip-middle-job
on: workflow_call
jobs:
  mid:
    if: false
    uses: ./.github/workflows/skip-leaf.yml
"#,
    );
    let skip_caller = r#"
name: skip-caller
on: push
jobs:
  skipped_leaf:
    uses: ./.github/workflows/skip-middle.yml
  skipped_middle:
    uses: ./.github/workflows/skip-middle-job.yml
  after:
    needs: [skipped_leaf, skipped_middle]
    if: ${{ always() }}
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo skip
"#;
    let mut skip_plan = make_plan(skip_caller);
    let skip_sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&skip_root.path().to_string_lossy())).expect("runner");
    runner
        .run_plan(&mut skip_plan, skip_sink.clone())
        .await
        .expect("nested skip plan succeeds");
    assert_eq!(job_by_id(&skip_plan, "skipped_leaf").result, "");
    assert_eq!(job_by_id(&skip_plan, "skipped_middle").result, "");
    assert_eq!(job_by_id(&skip_plan, "after").result, "success");
    assert!(
        !skip_sink
            .job_names("Job succeeded")
            .iter()
            .any(|job| job.contains("skip-leaf"))
    );
}

const FAIL_CALLER_YAML: &str = r#"
name: fail-caller
on: push
jobs:
  failing:
    uses: ./.github/workflows/fail-callee.yml
  next:
    needs: failing
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo skip
"#;

const FAIL_CALLEE_YAML: &str = r#"
name: fail-callee
on: workflow_call
jobs:
  work:
    runs-on: ubuntu-latest
    steps:
      - uses: ./missing-action
"#;

#[tokio::test]
async fn reusable_failure_and_skip_propagation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write_workflow(root, ".github/workflows/fail-callee.yml", FAIL_CALLEE_YAML);
    write_workflow(root, ".github/workflows/caller.yml", FAIL_CALLER_YAML);
    let mut plan = make_plan(FAIL_CALLER_YAML);
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&root.to_string_lossy())).expect("runner");
    let error = runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect_err("callee failure must propagate");
    assert_eq!(error.to_string(), "Job 'work' failed");
    assert!(
        sink.job_names("Job failed")
            .iter()
            .any(|job| job == "failing/fail-callee/work")
    );
    assert!(
        !sink
            .job_names("Run Set up job")
            .iter()
            .any(|job| job == "fail-caller/next")
    );

    let skip_root = tempfile::tempdir().expect("tempdir");
    write_workflow(
        skip_root.path(),
        ".github/workflows/skip-callee.yml",
        r#"
name: skip-callee
on: workflow_call
jobs:
  work:
    if: false
    runs-on: ubuntu-latest
    steps:
      - run: echo never
"#,
    );
    let skip_caller = r#"
name: skip-caller
on: push
jobs:
  skipped_callee:
    uses: ./.github/workflows/skip-callee.yml
  skipped_caller:
    if: false
    uses: ./.github/workflows/skip-callee.yml
  after:
    needs: [skipped_callee, skipped_caller]
    if: ${{ always() }}
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo skip
"#;
    let mut skip_plan = make_plan(skip_caller);
    let skip_sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&skip_root.path().to_string_lossy())).expect("runner");
    runner
        .run_plan(&mut skip_plan, skip_sink.clone())
        .await
        .expect("skip plan succeeds");
    assert_eq!(job_by_id(&skip_plan, "skipped_callee").result, "");
    assert_eq!(job_by_id(&skip_plan, "skipped_caller").result, "skipped");
    assert_eq!(job_by_id(&skip_plan, "after").result, "success");
    assert!(
        !skip_sink
            .job_names("Job succeeded")
            .iter()
            .any(|job| job.contains("skip-callee"))
    );
}

#[tokio::test]
async fn reusable_paths_errors_cycles_and_depth() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write_workflow(
        root,
        ".github/workflows/called.yml",
        "name: called\non: workflow_call\njobs:\n  j:\n    if: false\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n",
    );

    // Escaping paths in local and remote forms must be refused outside the
    // repository root.
    let escape_yaml = r#"
name: caller
on: push
jobs:
  call:
    uses: ./../../outside.yml
"#;
    let mut plan = make_plan(escape_yaml);
    let runner = Runner::new(config_for(&root.to_string_lossy())).expect("runner");
    let error = runner
        .run_plan(&mut plan, Arc::new(RecordingSink::default()))
        .await
        .expect_err("escaping local path rejected");
    assert!(error.to_string().contains("resolves outside"), "{error}");

    let inside_yaml = r#"
name: caller
on: push
jobs:
  call:
    uses: ./.github/workflows/../workflows/called.yml
"#;
    let mut plan = make_plan(inside_yaml);
    let runner = Runner::new(config_for(&root.to_string_lossy())).expect("runner");
    runner
        .run_plan(&mut plan, Arc::new(RecordingSink::default()))
        .await
        .expect("parent traversal that stays inside is allowed");
    assert_eq!(job_by_id(&plan, "call").result, "");

    let remote_escape = r#"
name: caller
on: push
jobs:
  call:
    uses: org/repo/.github/workflows/../../../outside.yml@ref
"#;
    let source = dir.path().join("source");
    fs::create_dir_all(&source).expect("source dir");
    let mut plan = make_plan(remote_escape);
    let mut config = config_for(&root.to_string_lossy());
    config.local_repositories.insert(
        "org/repo@ref".to_owned(),
        source.to_string_lossy().into_owned(),
    );
    let runner = Runner::new(config).expect("runner");
    let error = runner
        .run_plan(&mut plan, Arc::new(RecordingSink::default()))
        .await
        .expect_err("symlink/path escape rejected");
    assert!(error.to_string().contains("refusing to read"), "{error}");

    let bad_remote = r#"
name: caller
on: push
jobs:
  call:
    uses: org/repo/some/path/workflow.yml@main
"#;
    let mut plan = make_plan(bad_remote);
    let runner = Runner::new(config_for(&root.to_string_lossy())).expect("runner");
    let error = runner
        .run_plan(&mut plan, Arc::new(RecordingSink::default()))
        .await
        .expect_err("remote format rejected");
    assert!(
        error.to_string().contains(
            "expected format {owner}/{repo}/{.github|.gitea|.forgejo}/workflows/{filename}@{ref}"
        ),
        "{error}"
    );

    let self_call = r#"
name: caller
on: push
jobs:
  call:
    uses: ./.github/workflows/self.yml
"#;
    write_workflow(
        root,
        ".github/workflows/self.yml",
        "name: self\non: workflow_call\njobs:\n  again:\n    uses: ./.github/workflows/self.yml\n",
    );
    let mut plan = make_plan(self_call);
    let runner = Runner::new(config_for(&root.to_string_lossy())).expect("runner");
    let error = runner
        .run_plan(&mut plan, Arc::new(RecordingSink::default()))
        .await
        .expect_err("cycle rejected");
    assert!(error.to_string().contains("cycle detected"), "{error}");

    for level in 0..10 {
        let body = if level == 9 {
            "name: n9\non: workflow_call\njobs:\n  j:\n    uses: ./.github/workflows/n10.yml\n"
                .to_owned()
        } else {
            format!(
                "name: n{level}\non: workflow_call\njobs:\n  j:\n    uses: ./.github/workflows/n{}.yml\n",
                level + 1
            )
        };
        write_workflow(root, &format!(".github/workflows/n{level}.yml"), &body);
    }
    let deep_caller = r#"
name: deep
on: push
jobs:
  call:
    uses: ./.github/workflows/n0.yml
"#;
    let mut plan = make_plan(deep_caller);
    let runner = Runner::new(config_for(&root.to_string_lossy())).expect("runner");
    let error = runner
        .run_plan(&mut plan, Arc::new(RecordingSink::default()))
        .await
        .expect_err("nesting depth limit rejected");
    assert!(error.to_string().contains("depth limit"), "{error}");
}

const REMOTE_CALLED_YAML: &str = r#"
name: remote-called
on:
  workflow_call:
    inputs:
      name:
        required: true
        type: string
    outputs:
      result:
        value: ${{ jobs.first.outputs.result }}
jobs:
  first:
    runs-on: ubuntu-latest
    outputs:
      result: ${{ inputs.name }}-remote
    steps:
      - if: false
        run: echo skip
"#;

const REMOTE_CALLER_YAML: &str = r#"
name: remote-caller
on: push
jobs:
  call:
    uses: org/repo/.github/workflows/called.yml@main
    with:
      name: from-local
  check:
    needs: call
    if: ${{ needs.call.outputs.result == 'from-local-remote' }}
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo skip
"#;

#[tokio::test]
async fn remote_reusable_uses_local_repository_override() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("work");
    let source = dir.path().join("source");
    fs::create_dir_all(&root).expect("workdir");
    write_workflow(&source, ".github/workflows/called.yml", REMOTE_CALLED_YAML);
    let mut plan = make_plan(REMOTE_CALLER_YAML);
    let sink = Arc::new(RecordingSink::default());
    let mut config = config_for(&root.to_string_lossy());
    config.action_offline_mode = true;
    config.local_repositories.insert(
        "org/repo@main".to_owned(),
        source.to_string_lossy().into_owned(),
    );
    let runner = Runner::new(config).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("local repository override works offline");
    assert_eq!(
        job_by_id(&plan, "call").outputs["result"],
        "from-local-remote"
    );
    assert_eq!(job_by_id(&plan, "check").result, "success");
    let messages = sink.messages();
    assert!(
        messages.iter().any(|message| message
            .contains("LocalRepositoryCache matched https://github.com/org/repo with ref main to")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|message| message.contains(
            "LocalRepositoryCache read cachedir org/repo@main with ref main and subpath '.github/workflows/called.yml'"
        )),
        "{messages:?}"
    );
    assert!(
        !messages
            .iter()
            .any(|message| message.starts_with("GoGitActionCache")),
        "matched local repository must bypass the parent cache: {messages:?}"
    );
}

fn run_git(args: &[&str], cwd: &Path) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git must be available for cache tests");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn remote_reusable_fetches_from_local_bare_repository_with_action_cache() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("work");
    let base = dir.path().join("server");
    let work = dir.path().join("remote-work");
    let bare = base.join("org").join("repo");
    let cache = dir.path().join("cache");
    fs::create_dir_all(&root).expect("workdir");
    fs::create_dir_all(&cache).expect("cache");
    fs::create_dir_all(work.join(".github/workflows")).expect("remote work");
    fs::write(
        work.join(".github/workflows/called.yml"),
        REMOTE_CALLED_YAML,
    )
    .expect("write remote workflow");
    run_git(&["init", "--bare", bare.to_str().unwrap()], dir.path());
    run_git(&["init"], &work);
    run_git(&["config", "user.email", "test@example.com"], &work);
    run_git(&["config", "user.name", "Test"], &work);
    run_git(&["add", "."], &work);
    run_git(&["commit", "-m", "init"], &work);
    run_git(&["branch", "-M", "main"], &work);
    run_git(&["remote", "add", "origin", bare.to_str().unwrap()], &work);
    run_git(&["push", "origin", "main"], &work);

    let mut plan = make_plan(REMOTE_CALLER_YAML);
    let sink = Arc::new(RecordingSink::default());
    let mut config = config_for(&root.to_string_lossy());
    config.action_cache_dir = cache.to_string_lossy().into_owned();
    config.env.insert(
        "GITHUB_SERVER_URL".to_owned(),
        format!("file://{}", base.to_string_lossy().replace('\\', "/")),
    );
    let runner = Runner::new(config).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("remote reusable fetches from bare cache");
    assert_eq!(
        job_by_id(&plan, "call").outputs["result"],
        "from-local-remote"
    );
    assert_eq!(job_by_id(&plan, "check").result, "success");
    let messages = sink.messages();
    assert!(
        messages
            .iter()
            .any(|message| message.contains("GoGitActionCache fetch")
                && message.contains("resolved to")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|message| message
            .contains("GoGitActionCache get content org/repo@main with sha")
            && message.contains("subpath '.github/workflows/called.yml'")),
        "{messages:?}"
    );
}
