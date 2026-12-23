//! Real-daemon container job test for S10.
//!
//! Runs only when `ACT_CONTAINER_INTEGRATION=1` so the default workspace test
//! suite stays hermetic. Configure the daemon with `ACT_CONTAINER_HOST`
//! (default rootless WSL Podman socket) and image with `ACT_CONTAINER_IMAGE`
//! (default `docker.io/library/alpine:3.20`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use act_container::{BollardRuntime, ContainerRuntime, DEFAULT_TIMEOUT, VolumeName};
use act_core::logging::{EventSink, LogEvent};
use act_runner::{Config, Runner};
use act_workflow::parse_workflow;
use act_workflow::planner::WorkflowPlanner;

const DEFAULT_HOST: &str = "unix:///run/user/1001/podman/podman.sock";
const DEFAULT_IMAGE: &str = "docker.io/library/alpine:3.20";

fn enabled() -> bool {
    std::env::var("ACT_CONTAINER_INTEGRATION").ok().as_deref() == Some("1")
}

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
async fn container_job_runs_with_real_daemon() {
    if !enabled() {
        return;
    }
    let host = std::env::var("ACT_CONTAINER_HOST").unwrap_or_else(|_| DEFAULT_HOST.to_owned());
    let image = std::env::var("ACT_CONTAINER_IMAGE").unwrap_or_else(|_| DEFAULT_IMAGE.to_owned());
    let runtime = Arc::new(BollardRuntime::connect(&host, DEFAULT_TIMEOUT).expect("connect"));
    let before: Vec<String> = runtime
        .list_containers(true)
        .await
        .expect("list before")
        .into_iter()
        .map(|container| container.id.as_str().to_owned())
        .collect();

    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = format!(
        r#"
name: wf
on: push
jobs:
  first:
    runs-on: ubuntu-latest
    container:
      image: {image}
    outputs:
      result: ${{{{ steps.s1.outputs.out }}}}
    steps:
      - id: s1
        run: |
          echo "workspace=$GITHUB_WORKSPACE"
          echo "out=ok" >> "$GITHUB_OUTPUT"
          echo "MYENV=abc" >> "$GITHUB_ENV"
          echo "::add-mask::sekret"
          echo "secret-value sekret"
      - run: echo "within=$MYENV"
  second:
    needs: first
    runs-on: ubuntu-latest
    container:
      image: {image}
    steps:
      - run: echo "needs=${{{{ needs.first.outputs.result }}}}"
"#
    );
    let workflow = parse_workflow(&yaml, false).expect("workflow");
    let planner = WorkflowPlanner::new(vec![workflow]);
    let (mut plan, error) = planner.plan_event("push");
    assert!(error.is_none(), "planner error: {error:?}");
    let config = Config {
        workdir: dir.path().to_string_lossy().into_owned(),
        event_name: "push".to_owned(),
        platforms: BTreeMap::new(),
        container_daemon_socket: "-".to_owned(),
        container_network_mode: "host".to_owned(),
        force_pull: false,
        log_output: true,
        action_cache_dir: dir.path().to_string_lossy().into_owned(),
        no_cache_server: true,
        ..Config::default()
    };
    let runner = Runner::new(config.clone())
        .expect("runner")
        .with_container_runtime(runtime.clone());
    let sink = Arc::new(RecordingSink::default());
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan ok");
    let messages = sink.messages();
    assert!(
        messages
            .iter()
            .any(|message| message.contains("workspace=/"))
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("within=abc"))
    );
    assert!(messages.iter().any(|message| message.contains("needs=ok")));
    assert!(
        messages
            .iter()
            .any(|message| message.contains("secret-value sekret"))
    );
    assert!(config.masks.snapshot().contains(&"sekret".to_owned()));
    for stage in &plan.stages {
        for run in &stage.runs {
            let job = run.job().expect("job");
            assert_eq!(job.result, "success", "job {}", run.job_id);
        }
    }
    let after: Vec<String> = runtime
        .list_containers(true)
        .await
        .expect("list after")
        .into_iter()
        .map(|container| container.id.as_str().to_owned())
        .collect();
    for id in after {
        assert!(before.contains(&id), "container {id} was left behind");
    }
    // Go's container cleanup keeps the shared act-toolcache named volume;
    // remove it best-effort so the test leaves no daemon artifacts behind.
    if let Ok(volume) = VolumeName::new("act-toolcache".to_owned()) {
        let _ = runtime.remove_volume(&volume, false).await;
    }
}
