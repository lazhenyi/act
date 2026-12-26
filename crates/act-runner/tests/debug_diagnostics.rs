//! Runner debug diagnostics and permission-decision event tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use act_core::logging::{EventSink, LogEvent, LogLevel};
use act_runner::{Config, Runner};
use act_workflow::WorkflowPlanner;
use act_workflow::parse_workflow;
use serde_json::json;

#[cfg(windows)]
const TEST_SHELL: &str = "cmd";
#[cfg(not(windows))]
const TEST_SHELL: &str = "sh";

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<LogEvent>>,
}

impl RecordingSink {
    fn events(&self) -> Vec<LogEvent> {
        self.events.lock().expect("lock").clone()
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

fn find_debug<'a>(events: &'a [LogEvent], message: &str) -> &'a LogEvent {
    let matching: Vec<&LogEvent> = events
        .iter()
        .filter(|event| event.message == message)
        .collect();
    assert!(
        !matching.is_empty(),
        "missing debug event '{message}' in {:?}",
        events
            .iter()
            .map(|event| (&event.level, event.message.as_str()))
            .collect::<Vec<_>>()
    );
    assert!(
        matching.iter().all(|event| event.level == LogLevel::Debug),
        "event '{message}' must only be emitted at debug level: {matching:?}"
    );
    matching[0]
}

#[tokio::test]
async fn runner_emits_representative_debug_diagnostics_without_secret_values() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = format!(
        r#"
name: debug-wf
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    permissions:
      contents: read
    steps:
      - shell: {TEST_SHELL}
        run: echo hi
      - if: false
        shell: {TEST_SHELL}
        run: echo skipped
"#,
    );
    let mut plan = make_plan(&yaml);
    let sink = Arc::new(RecordingSink::default());
    let mut config = config_for(&dir.path().to_string_lossy());
    config.token = "super-secret-token".to_owned();
    let runner = Runner::new(config).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan runs");
    let events = sink.events();

    assert!(
        events
            .iter()
            .any(|event| event.message.starts_with("Starting job '")
                && event.level == LogLevel::Debug),
        "missing job start debug event: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event.message.starts_with("Starting step '")
                && event.level == LogLevel::Debug),
        "missing step start debug event: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event.message.starts_with("Step '")
                && event.message.ends_with("finished")
                && event.level == LogLevel::Debug),
        "missing step finish debug event: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event.message.starts_with("Skipping step '")
                && event.level == LogLevel::Debug),
        "missing skipped-step debug event: {events:?}"
    );

    let context_event = find_debug(&events, "Initialized expression context for job");
    assert_eq!(context_event.extra.get("secretCount"), Some(&json!(1)));
    find_debug(&events, "GITHUB_TOKEN is exposed to the job");
    find_debug(&events, "Selected host environment for job");
    find_debug(&events, "Job execution finished");

    let permissions_event = find_debug(
        &events,
        "Effective permissions are limited to [contents: read]; a local runner cannot narrow an opaque token per scope",
    );
    assert_eq!(
        permissions_event.extra.get("effectivePermissions"),
        Some(&json!({"all": "none", "scopes": {"contents": "read"}}))
    );
    assert_eq!(
        permissions_event.extra.get("tokenExposed"),
        Some(&json!(true))
    );
    assert_eq!(
        permissions_event.extra.get("tokenNarrowingEnforced"),
        Some(&json!(false))
    );

    for event in &events {
        let serialized = serde_json::to_string(&event.extra).unwrap_or_default();
        assert!(
            !event.message.contains("super-secret-token")
                && !serialized.contains("super-secret-token"),
            "debug events must never contain token values: {event:?}"
        );
    }
}

#[tokio::test]
async fn empty_permissions_emit_suppression_diagnostics_without_token_values() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = format!(
        r#"
name: empty-perms
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    permissions: {{}}
    steps:
      - shell: {TEST_SHELL}
        run: echo hi
"#,
    );
    let mut plan = make_plan(&yaml);
    let sink = Arc::new(RecordingSink::default());
    let mut config = config_for(&dir.path().to_string_lossy());
    config.token = "super-secret-token".to_owned();
    let runner = Runner::new(config).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan runs");
    let events = sink.events();

    let suppression = find_debug(
        &events,
        "GITHUB_TOKEN exposure suppressed because effective permissions allow no scopes",
    );
    assert_eq!(suppression.extra.get("tokenExposed"), Some(&json!(false)));
    assert_eq!(
        suppression.extra.get("tokenSuppressionReason"),
        Some(&json!("permissions"))
    );
    let permissions_event = find_debug(
        &events,
        "Effective permissions declare no scopes; GITHUB_TOKEN exposure is suppressed and an opaque local token cannot be narrowed",
    );
    assert_eq!(
        permissions_event.extra.get("effectivePermissions"),
        Some(&json!({"all": "none", "scopes": {}}))
    );
    assert_eq!(
        permissions_event.extra.get("tokenExposed"),
        Some(&json!(false))
    );
    for event in &events {
        let serialized = serde_json::to_string(&event.extra).unwrap_or_default();
        assert!(
            !event.message.contains("super-secret-token")
                && !serialized.contains("super-secret-token"),
            "permission diagnostics must never contain token values: {event:?}"
        );
    }
}
