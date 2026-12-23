//! Orchestration, matrix filtering, and job semantics tests for S08.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use act_core::logging::{EventSink, LogEvent};
use act_runner::{Config, Runner, select_matrixes};
use act_workflow::RawValue;
use act_workflow::parse_workflow;
use act_workflow::planner::WorkflowPlanner;
use act_workflow::workflow::Workflow;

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
}

impl EventSink for RecordingSink {
    fn emit(&self, event: &LogEvent) {
        self.events.lock().expect("lock").push(event.clone());
    }
}

fn raw_matrix(entries: &[(&str, RawValue)]) -> BTreeMap<String, RawValue> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

// Mirrors selectMatrixes (pkg/runner/runner.go:237-254 @9ae6f10).
#[test]
fn select_matrixes_filters_with_go_printf_semantics() {
    let string = |value: &str| RawValue::String(value.to_owned());
    let original = vec![
        raw_matrix(&[
            ("os", string("ubuntu-latest")),
            ("node", RawValue::Number("18".to_owned())),
        ]),
        raw_matrix(&[
            ("os", string("ubuntu-latest")),
            ("node", RawValue::Number("20".to_owned())),
        ]),
        raw_matrix(&[
            ("os", string("windows-latest")),
            ("node", RawValue::Number("20".to_owned())),
        ]),
        raw_matrix(&[("flag", RawValue::Bool(true))]),
        raw_matrix(&[("list", RawValue::Sequence(vec![string("a"), string("b")]))]),
    ];
    assert_eq!(select_matrixes(&original, &BTreeMap::new()), original);

    let target = |entries: &[(&str, &[&str])]| {
        entries
            .iter()
            .map(|(key, values)| {
                (
                    (*key).to_owned(),
                    values
                        .iter()
                        .map(|value| ((*value).to_owned(), true))
                        .collect::<BTreeMap<String, bool>>(),
                )
            })
            .collect::<BTreeMap<String, BTreeMap<String, bool>>>()
    };

    // Combinations without the filtered dimension are always kept, matching
    // Go's loop over each original map's keys.
    let filtered = select_matrixes(&original, &target(&[("os", &["ubuntu-latest"])]));
    assert_eq!(filtered.len(), 4);
    assert!(!filtered.contains(&original[2]));

    let filtered = select_matrixes(&original, &target(&[("os", &["windows-latest"])]));
    assert_eq!(filtered.len(), 3);
    assert!(filtered.contains(&original[2]));

    let filtered = select_matrixes(&original, &target(&[("node", &["20"])]));
    assert_eq!(filtered.len(), 4);
    assert!(!filtered.contains(&original[0]));

    let filtered = select_matrixes(
        &original,
        &target(&[("os", &["ubuntu-latest"]), ("node", &["20"])]),
    );
    assert_eq!(filtered.len(), 3);
    assert!(filtered.contains(&original[1]));
    assert!(!filtered.contains(&original[0]));

    // Dimensions absent from the target matrix are ignored.
    let filtered = select_matrixes(&original, &target(&[("unknown", &["x"])]));
    assert_eq!(filtered.len(), original.len());

    // Go fmt.Sprintf("%v", val) for bool and []interface{}.
    let filtered = select_matrixes(&original, &target(&[("flag", &["true"])]));
    assert_eq!(filtered.len(), original.len());
    let filtered = select_matrixes(&original, &target(&[("flag", &["false"])]));
    assert_eq!(filtered.len(), original.len() - 1);
    assert!(!filtered.contains(&original[3]));
    let filtered = select_matrixes(&original, &target(&[("list", &["[a b]"])]));
    assert_eq!(filtered.len(), original.len());
    let filtered = select_matrixes(&original, &target(&[("list", &["a,b"])]));
    assert_eq!(filtered.len(), original.len() - 1);
    assert!(!filtered.contains(&original[4]));

    let filtered = select_matrixes(&original, &target(&[("os", &["macos-latest"])]));
    assert_eq!(filtered.len(), 2);
}

#[test]
fn config_concurrent_jobs_resolution() {
    let explicit = Config {
        concurrent_jobs: 3,
        ..Config::default()
    };
    assert_eq!(explicit.get_concurrent_jobs(), 3);
    let automatic = Config::default();
    assert!(automatic.get_concurrent_jobs() >= 1);
}

fn make_plan(yaml: &str) -> act_workflow::Plan {
    let workflow = parse_workflow(yaml, false).expect("valid workflow");
    let planner = WorkflowPlanner::new(vec![workflow]);
    let (plan, error) = planner.plan_event("push");
    assert!(error.is_none(), "planner error: {error:?}");
    assert!(!plan.stages.is_empty());
    plan
}

fn config_for(workdir: &str) -> Config {
    Config {
        workdir: workdir.to_owned(),
        event_name: "push".to_owned(),
        platforms: BTreeMap::from([("ubuntu-latest".to_owned(), "-self-hosted".to_owned())]),
        log_output: true,
        no_cache_server: true,
        ..Config::default()
    }
}

#[tokio::test]
async fn orchestrator_runs_skipped_and_matrix_jobs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  skipped:
    if: false
    runs-on: ubuntu-latest
    steps:
      - run: echo hi
  matrixed:
    runs-on: ubuntu-latest
    strategy:
      matrix:
        os: [a, b]
    steps:
      - if: false
        run: echo hi
"#;
    let mut plan = make_plan(yaml);
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&dir.path().to_string_lossy())).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan ok");
    let jobs = &plan.stages[0].runs;
    let by_id: BTreeMap<String, String> = jobs
        .iter()
        .map(|run| {
            (
                run.job_id.clone(),
                run.job().map(|job| job.result.clone()).unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(by_id["skipped"], "skipped");
    assert_eq!(by_id["matrixed"], "success");
    let matrix_events: Vec<String> = sink
        .messages()
        .into_iter()
        .filter(|message| message.contains("Matrix: "))
        .collect();
    assert_eq!(matrix_events.len(), 2);
    assert!(
        matrix_events
            .iter()
            .any(|message| message.contains("map[os:a]"))
    );
    assert!(
        matrix_events
            .iter()
            .any(|message| message.contains("map[os:b]"))
    );
    let job_results: Vec<String> = sink
        .messages()
        .into_iter()
        .filter(|message| message.contains("Job succeeded"))
        .collect();
    assert_eq!(job_results.len(), 2);
}

#[tokio::test]
async fn orchestrator_applies_user_matrix_filter() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  matrixed:
    runs-on: ubuntu-latest
    strategy:
      matrix:
        os: [a, b, c]
    steps:
      - if: false
        run: echo hi
"#;
    let mut plan = make_plan(yaml);
    let sink = Arc::new(RecordingSink::default());
    let mut config = config_for(&dir.path().to_string_lossy());
    config.matrix = BTreeMap::from([("os".to_owned(), BTreeMap::from([("b".to_owned(), true)]))]);
    let runner = Runner::new(config).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan ok");
    let matrix_events: Vec<String> = sink
        .messages()
        .into_iter()
        .filter(|message| message.contains("Matrix: "))
        .collect();
    assert_eq!(matrix_events, vec!["🧪  Matrix: map[os:b]".to_owned()]);
}

#[tokio::test]
async fn orchestrator_failure_propagates_to_needs_and_outputs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  first:
    runs-on: ubuntu-latest
    outputs:
      out: "value-${{ github.event_name }}"
    steps:
      - uses: ./missing-action
  second:
    needs: first
    runs-on: ubuntu-latest
    steps:
      - run: echo second
"#;
    let mut plan = make_plan(yaml);
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&dir.path().to_string_lossy())).expect("runner");
    let error = runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect_err("failed job reported");
    assert_eq!(error.to_string(), "Job 'first' failed");
    let all_runs = || plan.stages.iter().flat_map(|stage| stage.runs.iter());
    let by_id: BTreeMap<String, String> = all_runs()
        .map(|run| {
            (
                run.job_id.clone(),
                run.job().map(|job| job.result.clone()).unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(by_id["first"], "failure");
    assert_eq!(by_id["second"], "skipped");
    let first = all_runs()
        .find(|run| run.job_id == "first")
        .and_then(|run| run.job())
        .expect("first job");
    assert_eq!(first.outputs["out"], "value-push");
    assert!(
        sink.messages()
            .iter()
            .any(|message| message.contains("failed to read 'action.yml'"))
    );
}

#[tokio::test]
async fn orchestrator_empty_steps_job_logs_no_steps_found() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workflow = Workflow {
        name: "wf".to_owned(),
        raw_on: RawValue::Mapping(vec![("push".to_owned(), RawValue::Null)]),
        jobs: BTreeMap::from([(
            "empty".to_owned(),
            act_workflow::workflow::Job {
                raw_runs_on: RawValue::String("ubuntu-latest".to_owned()),
                steps: Vec::new(),
                ..act_workflow::workflow::Job::default()
            },
        )]),
        ..Workflow::default()
    };
    let planner = WorkflowPlanner::new(vec![workflow]);
    let (mut plan, error) = planner.plan_event("push");
    assert!(error.is_none());
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&dir.path().to_string_lossy())).expect("runner");
    runner.run_plan(&mut plan, sink.clone()).await.expect("ok");
    assert!(
        sink.messages()
            .iter()
            .any(|message| message == "No steps found")
    );
    let result = plan.stages[0].runs[0]
        .job()
        .map(|job| job.result.clone())
        .unwrap_or_default();
    assert_eq!(result, "");
}

#[tokio::test]
async fn matrix_max_parallel_one_runs_in_index_order_deterministically() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  first:
    runs-on: ubuntu-latest
    strategy:
      max-parallel: 1
      matrix:
        item: [one, two]
    steps:
      - if: false
        run: echo hi
"#;
    for _ in 0..3 {
        let mut plan = make_plan(yaml);
        let sink = Arc::new(RecordingSink::default());
        let runner = Runner::new(config_for(&dir.path().to_string_lossy())).expect("runner");
        runner
            .run_plan(&mut plan, sink.clone())
            .await
            .expect("plan ok");
        let matrix_messages: Vec<String> = sink
            .messages()
            .into_iter()
            .filter(|message| message.starts_with("\u{1f9ea}  Matrix:"))
            .collect();
        assert_eq!(
            matrix_messages,
            vec![
                "\u{1f9ea}  Matrix: map[item:one]".to_owned(),
                "\u{1f9ea}  Matrix: map[item:two]".to_owned()
            ]
        );
        let job_names: Vec<String> = sink
            .events()
            .into_iter()
            .filter(|event| event.message.contains("Job succeeded"))
            .filter_map(|event| event.job)
            .map(|job| job.trim_end().to_owned())
            .collect();
        assert_eq!(
            job_names,
            vec!["wf/first-1".to_owned(), "wf/first-2".to_owned()]
        );
    }
}

#[tokio::test]
async fn matrix_outputs_use_go_shared_in_place_interpolation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  first:
    runs-on: ubuntu-latest
    strategy:
      max-parallel: 1
      matrix:
        item: [one, two]
    outputs:
      out: "matrix-${{ matrix.item }}-${{ github.event_name }}"
    steps:
      - if: false
        run: echo hi
  second:
    needs: first
    runs-on: ubuntu-latest
    outputs:
      seen: ${{ needs.first.outputs.out }}
    steps:
      - if: false
        run: echo hi
"#;
    for _ in 0..2 {
        let mut plan = make_plan(yaml);
        let sink = Arc::new(RecordingSink::default());
        let runner = Runner::new(config_for(&dir.path().to_string_lossy())).expect("runner");
        runner.run_plan(&mut plan, sink).await.expect("plan ok");
        let all_runs = || plan.stages.iter().flat_map(|stage| stage.runs.iter());
        let first = all_runs()
            .find(|run| run.job_id == "first")
            .and_then(|run| run.job())
            .expect("first job");
        assert_eq!(first.outputs["out"], "matrix-one-push");
        let second = all_runs()
            .find(|run| run.job_id == "second")
            .and_then(|run| run.job())
            .expect("second job");
        assert_eq!(second.outputs["seen"], "matrix-one-push");
    }
}

#[tokio::test]
async fn multi_stage_job_name_padding_matches_go_oracle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo hi
  longername:
    needs: a
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo hi
  z:
    needs: a
    runs-on: ubuntu-latest
    steps:
      - if: false
        run: echo hi
"#;
    let mut plan = make_plan(yaml);
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config_for(&dir.path().to_string_lossy())).expect("runner");
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan ok");
    let events = sink.events();
    let a_job = events
        .iter()
        .find(|event| {
            event.message.contains("Run Set up job")
                && event
                    .job
                    .as_deref()
                    .is_some_and(|job| job.starts_with("wf/a"))
        })
        .and_then(|event| event.job.clone())
        .expect("a event");
    // Go oracle probe: stage 0 has no longer sibling, so `wf/a` is not padded
    // by the longer names in the later stage (per-stage cumulative max).
    assert_eq!(a_job, "wf/a");
    let width = "wf/longername".len();
    let long_job = events
        .iter()
        .find(|event| {
            event.message.contains("Run Set up job")
                && event
                    .job
                    .as_deref()
                    .is_some_and(|job| job.starts_with("wf/longername"))
        })
        .and_then(|event| event.job.clone())
        .expect("long event");
    assert_eq!(long_job, "wf/longername");
    let z_job = events
        .iter()
        .find(|event| {
            event.message.contains("Run Set up job")
                && event
                    .job
                    .as_deref()
                    .is_some_and(|job| job.starts_with("wf/z"))
        })
        .and_then(|event| event.job.clone())
        .expect("z event");
    assert_eq!(z_job, format!("{:<width$}", "wf/z", width = width));
}
