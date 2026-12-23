//! Real-daemon docker action test for S11; skips without API.
use act_container::{BollardRuntime, ContainerRuntime, DEFAULT_TIMEOUT, ImageRef, VolumeName};
use act_core::logging::{EventSink, LogEvent};
use act_runner::{Config, Runner};
use act_workflow::parse_workflow;
use act_workflow::planner::WorkflowPlanner;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
#[derive(Default)]
struct Sink(Mutex<Vec<LogEvent>>);
impl EventSink for Sink {
    fn emit(&self, event: &LogEvent) {
        self.0.lock().expect("lock").push(event.clone());
    }
}
#[tokio::test]
async fn docker_action_runs_with_real_daemon() {
    if std::env::var("ACT_ACTION_INTEGRATION").ok().as_deref() != Some("1") {
        return;
    }
    let host = std::env::var("ACT_CONTAINER_HOST")
        .unwrap_or_else(|_| "unix:///run/user/1001/podman/podman.sock".to_owned());
    let image = std::env::var("ACT_CONTAINER_IMAGE")
        .unwrap_or_else(|_| "docker.io/library/alpine:3.20".to_owned());
    let runtime = Arc::new(BollardRuntime::connect(&host, DEFAULT_TIMEOUT).expect("connect"));
    let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/action/scenario-docker");
    let yaml = std::fs::read_to_string(fixture.join(".github/workflows/ci.yml")).expect("wf");
    let workflow = parse_workflow(&yaml, false).expect("parse");
    let (mut plan, error) = WorkflowPlanner::new(vec![workflow]).plan_event("push");
    assert!(error.is_none(), "{error:?}");
    let cache = tempfile::tempdir().expect("tempdir");
    let config = Config {
        workdir: fixture.to_string_lossy().into_owned(),
        event_name: "push".to_owned(),
        platforms: BTreeMap::from([("ubuntu-latest".to_owned(), image.clone())]),
        bind_workdir: true,
        container_daemon_socket: "-".to_owned(),
        container_network_mode: "host".to_owned(),
        action_cache_dir: cache.path().to_string_lossy().into_owned(),
        log_output: true,
        no_cache_server: true,
        ..Config::default()
    };
    let runner = Runner::new(config.clone())
        .expect("runner")
        .with_container_runtime(runtime.clone());
    let sink = Arc::new(Sink::default());
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan");
    let messages: Vec<String> = sink
        .0
        .lock()
        .expect("lock")
        .iter()
        .map(|e| e.message.clone())
        .collect();
    for needle in [
        "pinned-docker-step",
        "docker-action greeting=docker-hello",
        "docker-action-post",
        "::set-output:: value=from-docker",
    ] {
        assert!(
            messages.iter().any(|m| m.contains(needle)),
            "missing {needle}"
        );
    }
    for stage in &plan.stages {
        for run in &stage.runs {
            assert_eq!(run.job().expect("job").result, "success");
        }
    }
    let _ = runtime
        .remove_image(
            &ImageRef::new("act-docker-action-dockeraction:latest".to_owned()).unwrap(),
            true,
            true,
        )
        .await;
    if let Ok(volume) = VolumeName::new("act-toolcache".to_owned()) {
        let _ = runtime.remove_volume(&volume, false).await;
    }
}
