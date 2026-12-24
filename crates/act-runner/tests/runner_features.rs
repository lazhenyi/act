//! Job policy, timeout, fail-fast, and environment behavior tests.
use act_core::logging::{EventSink, LogEvent};
use act_runner::{Config, Runner};
use act_workflow::parse_workflow;
use act_workflow::planner::WorkflowPlanner;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<LogEvent>>,
}
impl RecordingSink {
    fn messages(&self) -> Vec<String> {
        self.events
            .lock()
            .expect("lock")
            .iter()
            .map(|event| event.message.clone())
            .collect()
    }
}
impl EventSink for RecordingSink {
    fn emit(&self, event: &LogEvent) {
        self.events.lock().expect("lock").push(event.clone());
    }
}

fn make_plan(yaml: &str) -> act_workflow::Plan {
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
        platforms: BTreeMap::from([("ubuntu-latest".to_owned(), "-self-hosted".to_owned())]),
        log_output: true,
        no_cache_server: true,
        process_env: std::env::vars().collect(),
        ..Config::default()
    }
}

#[tokio::test]
async fn job_continue_on_error_preserves_successful_plan_conclusion() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  tolerated:
    runs-on: ubuntu-latest
    continue-on-error: true
    steps:
      - shell: bash
        run: exit 1
"#;
    let mut plan = make_plan(yaml);
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&dir.path().to_string_lossy())).expect("runner");
    runner
        .run_plan(&mut plan, sink)
        .await
        .expect("tolerated failure");
    assert_eq!(plan.stages[0].runs[0].job().expect("job").result, "success");
}

#[tokio::test]
async fn job_timeout_cancels_running_step_and_fails_job() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = format!(
        r#"
name: wf
on: push
jobs:
  slow:
    runs-on: ubuntu-latest
    timeout-minutes: 0.01
    steps:
      - shell: {SLEEP_SHELL}
        run: {SLEEP_COMMAND}
"#
    );
    let mut plan = make_plan(&yaml);
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&dir.path().to_string_lossy())).expect("runner");
    let started = Instant::now();
    let result = runner.run_plan(&mut plan, sink.clone()).await;
    assert!(result.is_err(), "timed out job must fail the run");
    assert!(started.elapsed() < Duration::from_secs(4));
    let messages = sink.messages();
    assert!(
        messages
            .iter()
            .any(|message| message.contains("Job timed out")),
        "messages: {messages:#?}"
    );
}

#[tokio::test]
async fn invalid_job_timeout_is_reported() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  broken:
    runs-on: ubuntu-latest
    timeout-minutes: 0
    steps:
      - run: echo skipped
"#;
    let mut plan = make_plan(yaml);
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&dir.path().to_string_lossy())).expect("runner");
    let error = runner
        .run_plan(&mut plan, sink)
        .await
        .expect_err("invalid timeout must fail");
    assert!(
        error.to_string().contains("invalid timeout-minutes"),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn fail_fast_stops_pending_matrix_members_only_when_enabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let make = |fail_fast: bool| {
        format!(
            r#"
name: wf
on: push
jobs:
  matrixed:
    runs-on: ubuntu-latest
    strategy:
      max-parallel: 1
      fail-fast: {fail_fast}
      matrix:
        item: [1, 2, 3]
    steps:
      - shell: bash
        run: exit 1
"#
        )
    };
    let runner = Runner::new(config_for(&dir.path().to_string_lossy())).expect("runner");
    let sink = Arc::new(RecordingSink::default());
    let mut plan = make_plan(&make(true));
    assert!(runner.run_plan(&mut plan, sink.clone()).await.is_err());
    assert_eq!(
        sink.messages()
            .iter()
            .filter(|message| message.contains("Job failed"))
            .count(),
        1
    );

    let sink = Arc::new(RecordingSink::default());
    let mut plan = make_plan(&make(false));
    assert!(runner.run_plan(&mut plan, sink.clone()).await.is_err());
    assert_eq!(
        sink.messages()
            .iter()
            .filter(|message| message.contains("Job failed"))
            .count(),
        3
    );
}

#[cfg(windows)]
const TEST_SHELL: &str = "cmd";
#[cfg(not(windows))]
const TEST_SHELL: &str = "sh";
#[cfg(windows)]
const WRITE_COMMAND: &str = r#"echo %MY_VAR%_${{ secrets.MY_SECRET }}> {file}"#;
#[cfg(not(windows))]
const WRITE_COMMAND: &str = r#"printf '%s' "$MY_VAR|${{ secrets.MY_SECRET }}" > "{file}""#;
#[cfg(windows)]
const WRITE_TOKEN_COMMAND: &str = r#"echo x${{ github.token }}> "{file}""#;
#[cfg(not(windows))]
const WRITE_TOKEN_COMMAND: &str = r#"printf '%s' "x${{ github.token }}" > "{file}""#;
#[cfg(windows)]
const SLEEP_SHELL: &str = "cmd";
#[cfg(windows)]
const SLEEP_COMMAND: &str = "ping -n 6 127.0.0.1 > nul";
#[cfg(not(windows))]
const SLEEP_SHELL: &str = "bash";
#[cfg(not(windows))]
const SLEEP_COMMAND: &str = "sleep 5";

#[tokio::test]
async fn environment_variables_and_secrets_override_global_scope() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = dir.path().join("result.txt");
    let command = WRITE_COMMAND.replace("{file}", &output.display().to_string());
    let yaml = format!(
        r#"
name: wf
on: push
jobs:
  deployed:
    runs-on: ubuntu-latest
    environment:
      name: prod
      url: https://example.test
    env:
      MY_VAR: ${{{{ vars.MY_VAR }}}}
    steps:
      - if: ${{{{ vars.MY_VAR == 'value' }}}}
        shell: {TEST_SHELL}
        run: {command}
"#
    );
    let mut plan = make_plan(&yaml);
    let sink = Arc::new(RecordingSink::default());
    let mut config = config_for(&dir.path().to_string_lossy());
    config.vars = BTreeMap::from([("MY_VAR".to_owned(), "global".to_owned())]);
    config.environment_variables = BTreeMap::from([(
        "prod".to_owned(),
        BTreeMap::from([("MY_VAR".to_owned(), "value".to_owned())]),
    )]);
    config.secrets = BTreeMap::from([("MY_SECRET".to_owned(), "global".to_owned())]);
    config.environment_secrets = BTreeMap::from([(
        "prod".to_owned(),
        BTreeMap::from([("MY_SECRET".to_owned(), "scoped".to_owned())]),
    )]);
    let runner = Runner::new(config).expect("runner");
    if let Err(error) = runner.run_plan(&mut plan, sink.clone()).await {
        panic!("run failed: {error}; messages: {:#?}", sink.messages());
    }
    let written = std::fs::read_to_string(output).expect("result file");
    #[cfg(windows)]
    assert_eq!(written.trim(), "value_scoped");
    #[cfg(not(windows))]
    assert_eq!(written.trim(), "value|scoped");
}

#[tokio::test]
async fn explicit_empty_permissions_hide_token_and_reserved_secret() {
    let dir = tempfile::tempdir().expect("tempdir");
    let denied_path = dir.path().join("token-none.txt");
    let allowed_path = dir.path().join("token-ok.txt");
    let denied_command = WRITE_TOKEN_COMMAND.replace("{file}", &denied_path.display().to_string());
    let allowed_command =
        WRITE_TOKEN_COMMAND.replace("{file}", &allowed_path.display().to_string());
    let yaml = format!(
        r#"
name: wf
on: push
jobs:
  denied:
    runs-on: ubuntu-latest
    permissions: {{}}
    steps:
      - shell: {TEST_SHELL}
        run: {denied_command}
  allowed:
    runs-on: ubuntu-latest
    permissions:
      contents: read
    steps:
      - shell: {TEST_SHELL}
        run: {allowed_command}
"#,
    );
    let mut plan = make_plan(&yaml);
    let sink = Arc::new(RecordingSink::default());
    let mut config = config_for(&dir.path().to_string_lossy());
    config.token = "tok".to_owned();
    config
        .secrets
        .insert("GITHUB_TOKEN".to_owned(), "override".to_owned());
    let runner = Runner::new(config).expect("runner");
    if let Err(error) = runner.run_plan(&mut plan, sink.clone()).await {
        panic!("run failed: {error}; messages: {:#?}", sink.messages());
    }
    let denied = std::fs::read_to_string(denied_path).expect("denied file");
    let allowed = std::fs::read_to_string(allowed_path).expect("allowed file");
    assert_eq!(denied.trim(), "x");
    assert_eq!(allowed.trim(), "xtok");
}
