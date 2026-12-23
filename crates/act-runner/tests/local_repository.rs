//! Runner-level tests for `--local-repository` overrides on remote actions.

use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex};

use act_core::logging::{EventSink, LogEvent};
use act_runner::{Config, Runner};
use act_workflow::WorkflowPlanner;
use act_workflow::parse_workflow;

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

#[tokio::test]
async fn remote_action_uses_local_repository_override() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("work");
    let source = dir.path().join("source");
    let cache = dir.path().join("cache");
    fs::create_dir_all(&root).expect("workdir");
    fs::create_dir_all(&source).expect("source");
    fs::write(
        source.join("action.yml"),
        r#"name: override
description: local override fixture
inputs:
  greeting:
    description: greeting
    default: hi
runs:
  using: composite
  steps:
    - shell: sh
      if: false
      run: echo skipped
"#,
    )
    .expect("action.yml");
    let yaml = r#"
name: override-caller
on: push
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: org/action-repo@main
        with:
          greeting: hello
"#;
    let workflow = parse_workflow(yaml, false).expect("workflow");
    let planner = WorkflowPlanner::new(vec![workflow]);
    let (mut plan, error) = planner.plan_event("push");
    assert!(error.is_none());
    let sink = Arc::new(RecordingSink::default());
    let mut config = Config {
        workdir: root.to_string_lossy().into_owned(),
        event_name: "push".to_owned(),
        github_instance: "github.com".to_owned(),
        platforms: BTreeMap::from([("ubuntu-latest".to_owned(), "-self-hosted".to_owned())]),
        log_output: true,
        action_cache_dir: cache.to_string_lossy().into_owned(),
        action_offline_mode: true,
        no_cache_server: true,
        ..Config::default()
    };
    config.local_repositories.insert(
        "org/action-repo@main".to_owned(),
        source.to_string_lossy().into_owned(),
    );
    let runner = Runner::new(config).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("remote action runs from local repository");
    let messages = sink.messages();
    assert!(
        messages.iter().any(|message| message.contains(
            "LocalRepositoryCache matched https://github.com/org/action-repo with ref main to"
        )),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|message| message.contains(
            "LocalRepositoryCache read cachedir org/action-repo with ref main and subpath 'action.yml'"
        )),
        "{messages:?}"
    );
    assert!(
        !messages
            .iter()
            .any(|message| message.starts_with("GoGitActionCache")),
        "matched local repository must bypass parent cache: {messages:?}"
    );
}
