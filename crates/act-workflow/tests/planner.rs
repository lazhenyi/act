//! Parity tests for the pure planner port of `pkg/model/planner.go`.

use act_workflow::planner::{Plan, PlannerError, Run, Stage, WorkflowPlanner, create_stages};
use act_workflow::{Job, RawValue, Workflow, parse_workflow};
use std::path::Path;
use std::sync::Arc;

fn fixture(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/go/pkg/model/testdata")
        .join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn workflow(name: &str, file: &str, on: RawValue) -> Workflow {
    Workflow {
        name: name.to_owned(),
        file: file.to_owned(),
        raw_on: on,
        ..Workflow::default()
    }
}

fn job(name: &str, needs: &[&str]) -> Job {
    let raw_needs = if needs.is_empty() {
        RawValue::Null
    } else {
        RawValue::Sequence(
            needs
                .iter()
                .map(|need| RawValue::String((*need).to_owned()))
                .collect(),
        )
    };
    Job {
        name: name.to_owned(),
        raw_needs,
        ..Job::default()
    }
}

fn add_job(workflow: &mut Workflow, id: &str, job: Job) {
    workflow.jobs.insert(id.to_owned(), job);
}

fn push_event() -> RawValue {
    RawValue::String("push".to_owned())
}

fn sequence_events(events: &[&str]) -> RawValue {
    RawValue::Sequence(
        events
            .iter()
            .map(|event| RawValue::String((*event).to_owned()))
            .collect(),
    )
}

fn run(workflow: &Arc<Workflow>, job_id: &str) -> Run {
    Run {
        workflow: Arc::clone(workflow),
        job_id: job_id.to_owned(),
    }
}

// Mirrors pkg/model/planner_test.go:43 @9ae6f10 TestWorkflow: a valid job id
// yields stages without error.
#[test]
fn go_test_workflow_create_stages_valid_job() {
    let mut workflow = Workflow::default();
    add_job(&mut workflow, "valid_job", job("valid_job", &[]));
    let workflow = Arc::new(workflow);
    let stages = create_stages(&workflow, &["valid_job".to_owned()]).expect("stages");
    assert!(!stages.is_empty());
    assert_eq!(stages.len(), 1);
    assert_eq!(stages[0].job_ids(), vec!["valid_job".to_owned()]);
}

#[test]
fn create_stages_builds_dependency_stages_deterministically() {
    let mut workflow = workflow("deps", "deps.yml", push_event());
    add_job(&mut workflow, "c", job("c", &["b"]));
    add_job(&mut workflow, "a", job("a", &[]));
    add_job(&mut workflow, "e", job("e", &[]));
    add_job(&mut workflow, "b", job("b", &["a"]));
    let workflow = Arc::new(workflow);

    let stages = create_stages(&workflow, &["c".to_owned(), "e".to_owned()]).expect("stages");
    let ids: Vec<Vec<String>> = stages.iter().map(Stage::job_ids).collect();
    assert_eq!(
        ids,
        vec![
            vec!["a".to_owned(), "e".to_owned()],
            vec!["b".to_owned()],
            vec!["c".to_owned()],
        ]
    );

    // The closure only walks requested jobs and their needs; unrelated jobs
    // never enter the graph.
    let closure = create_stages(&workflow, &["b".to_owned()]).expect("closure");
    let closure_ids: Vec<Vec<String>> = closure.iter().map(Stage::job_ids).collect();
    assert_eq!(
        closure_ids,
        vec![vec!["a".to_owned()], vec!["b".to_owned()]]
    );
}

#[test]
fn create_stages_handles_scalar_needs() {
    let mut workflow = workflow("scalar", "scalar.yml", push_event());
    add_job(&mut workflow, "a", job("a", &[]));
    let mut b = job("b", &[]);
    b.raw_needs = RawValue::String("a".to_owned());
    add_job(&mut workflow, "b", b);
    let workflow = Arc::new(workflow);
    let stages = create_stages(&workflow, &["b".to_owned()]).expect("scalar needs");
    assert_eq!(
        stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec!["a".to_owned()], vec!["b".to_owned()]]
    );
}

#[test]
fn create_stages_cycle_and_unknown_need_report_dependency_graph_error() {
    let mut cycle = workflow("cyc", "cyc.yml", push_event());
    add_job(&mut cycle, "a", job("a", &["b"]));
    add_job(&mut cycle, "b", job("b", &["a"]));
    let cycle = Arc::new(cycle);
    let error = create_stages(&cycle, &["a".to_owned()]).expect_err("cycle");
    assert_eq!(
        error,
        PlannerError::DependencyGraph {
            workflow_name: "cyc".to_owned(),
            workflow_file: "cyc.yml".to_owned(),
        }
    );
    assert_eq!(
        error.to_string(),
        "unable to build dependency graph for cyc (cyc.yml)"
    );

    let mut self_cycle = workflow("self", "self.yml", push_event());
    add_job(&mut self_cycle, "a", job("a", &["a"]));
    let self_cycle = Arc::new(self_cycle);
    assert_eq!(
        create_stages(&self_cycle, &["a".to_owned()])
            .expect_err("self cycle")
            .to_string(),
        "unable to build dependency graph for self (self.yml)"
    );

    let mut unknown = workflow("deps", "deps.yml", push_event());
    add_job(&mut unknown, "d", job("d", &["missing"]));
    let unknown = Arc::new(unknown);
    assert_eq!(
        create_stages(&unknown, &["d".to_owned()])
            .expect_err("unknown need")
            .to_string(),
        "unable to build dependency graph for deps (deps.yml)"
    );

    // An independent job still gets placed before the cycle is detected.
    let mut mixed = workflow("mixed", "mixed.yml", push_event());
    add_job(&mut mixed, "a", job("a", &["b"]));
    add_job(&mut mixed, "b", job("b", &["a"]));
    add_job(&mut mixed, "c", job("c", &[]));
    let mixed = Arc::new(mixed);
    assert_eq!(
        create_stages(&mixed, &["a".to_owned(), "c".to_owned()])
            .expect_err("mixed cycle")
            .to_string(),
        "unable to build dependency graph for mixed (mixed.yml)"
    );
}

#[test]
fn merge_stages_aligns_by_index_and_keeps_existing_runs_first() {
    let workflow = Arc::new(workflow("merge", "merge.yml", push_event()));
    let a = run(&workflow, "a");
    let b = run(&workflow, "b");
    let c = run(&workflow, "c");
    let d = run(&workflow, "d");
    let e = run(&workflow, "e");
    let f = run(&workflow, "f");
    let g = run(&workflow, "g");
    let h = run(&workflow, "h");

    let mut plan = Plan {
        stages: vec![Stage { runs: vec![a] }, Stage { runs: vec![b] }],
    };
    plan.merge_stages(vec![Stage { runs: vec![c] }, Stage { runs: vec![d] }]);
    assert_eq!(
        plan.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec!["a", "c"], vec!["b", "d"]]
    );

    plan.merge_stages(vec![Stage { runs: vec![e] }]);
    assert_eq!(
        plan.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec!["a", "c", "e"], vec!["b", "d"]]
    );

    plan.merge_stages(vec![
        Stage { runs: vec![f] },
        Stage { runs: vec![g] },
        Stage { runs: vec![h] },
    ]);
    assert_eq!(
        plan.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec!["a", "c", "e", "f"], vec!["b", "d", "g"], vec!["h"],]
    );

    plan.merge_stages(Vec::new());
    assert_eq!(plan.stages.len(), 3);
    assert_eq!(
        plan.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec!["a", "c", "e", "f"], vec!["b", "d", "g"], vec!["h"],]
    );
}

#[test]
fn plan_event_filters_events_skips_empty_and_merges_workflows() {
    let mut first = workflow("first", "first.yml", push_event());
    add_job(&mut first, "a", job("a", &[]));
    add_job(&mut first, "b", job("b", &["a"]));

    let mut other = workflow("other", "other.yml", sequence_events(&["pull_request"]));
    add_job(&mut other, "c", job("c", &[]));

    let mut empty = workflow("empty", "empty.yml", RawValue::Null);
    add_job(&mut empty, "d", job("d", &[]));

    let mut mapping = workflow(
        "mapping",
        "mapping.yml",
        RawValue::Mapping(vec![("push".to_owned(), RawValue::Null)]),
    );
    add_job(&mut mapping, "e", job("e", &[]));

    let planner = WorkflowPlanner::new(vec![first, other, empty, mapping]);
    let (plan, error) = planner.plan_event("push");
    assert!(error.is_none());
    assert_eq!(
        plan.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec!["a", "e"], vec!["b"]]
    );

    let (pull_request, error) = planner.plan_event("pull_request");
    assert!(error.is_none());
    assert_eq!(
        pull_request
            .stages
            .iter()
            .map(Stage::job_ids)
            .collect::<Vec<_>>(),
        vec![vec!["c"]]
    );

    let (missing, error) = planner.plan_event("workflow_dispatch");
    assert!(error.is_none());
    assert!(missing.stages.is_empty());
}

#[test]
fn plan_event_records_last_error_and_keeps_other_workflows() {
    let mut bad1 = workflow("bad1", "bad1.yml", push_event());
    add_job(&mut bad1, "x", job("x", &["missing"]));
    let mut good = workflow("good", "good.yml", push_event());
    add_job(&mut good, "ok", job("ok", &[]));
    let mut bad2 = workflow("bad2", "bad2.yml", push_event());
    add_job(&mut bad2, "y", job("y", &["missing"]));
    let planner = WorkflowPlanner::new(vec![bad1, good, bad2]);

    let (plan, error) = planner.plan_event("push");
    assert_eq!(
        error.expect("last error").to_string(),
        "unable to build dependency graph for bad2 (bad2.yml)"
    );
    assert_eq!(
        plan.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec!["ok"]]
    );

    let only_good = WorkflowPlanner::new(vec![{
        let mut workflow = workflow("good", "good.yml", push_event());
        add_job(&mut workflow, "ok", job("ok", &[]));
        workflow
    }]);
    let (plan, error) = only_good.plan_event("push");
    assert!(error.is_none());
    assert_eq!(plan.stages.len(), 1);
    let empty_planner = WorkflowPlanner::default();
    let (empty, error) = empty_planner.plan_event("push");
    assert!(error.is_none());
    assert!(empty.stages.is_empty());
}

#[test]
fn plan_job_selects_job_and_dependencies_across_workflows() {
    let mut first = workflow("first", "first.yml", push_event());
    add_job(&mut first, "prep", job("prep", &[]));
    add_job(&mut first, "build", job("build", &["prep"]));
    add_job(&mut first, "unrelated", job("unrelated", &[]));

    let mut second = workflow("second", "second.yml", push_event());
    add_job(&mut second, "build", job("build", &[]));
    add_job(&mut second, "deploy", job("deploy", &["missing"]));

    let planner = WorkflowPlanner::new(vec![first, second]);
    let (plan, error) = planner.plan_job("build");
    // The second workflow's broken `deploy` job is outside this job's closure.
    assert!(error.is_none());
    assert_eq!(
        plan.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec!["prep", "build"], vec!["build"]]
    );

    let (missing, error) = planner.plan_job("does-not-exist");
    assert!(error.is_none());
    assert!(missing.stages.is_empty());

    let (_, error) = planner.plan_job("deploy");
    assert_eq!(
        error.expect("deploy error").to_string(),
        "unable to build dependency graph for second (second.yml)"
    );
}

#[test]
fn plan_all_includes_all_jobs_and_handles_empty_workflows() {
    let planner = WorkflowPlanner::default();
    let (empty, error) = planner.plan_all();
    assert!(error.is_none());
    assert!(empty.stages.is_empty());
    assert!(planner.get_events().is_empty());

    let mut all = workflow("all", "all.yml", push_event());
    add_job(&mut all, "c", job("c", &["a"]));
    add_job(&mut all, "a", job("a", &[]));
    let no_jobs = workflow("nojobs", "nojobs.yml", push_event());
    let planner = WorkflowPlanner::new(vec![all, no_jobs]);
    let (plan, error) = planner.plan_all();
    assert!(error.is_none());
    assert_eq!(
        plan.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec!["a"], vec!["c"]]
    );
}

#[test]
fn get_events_preserves_go_overlap_quirk_and_sorts() {
    let mut first = workflow("a", "a.yml", sequence_events(&["push"]));
    add_job(&mut first, "a", job("a", &[]));
    let mut second = workflow("b", "b.yml", sequence_events(&["pull_request", "schedule"]));
    add_job(&mut second, "b", job("b", &[]));
    let mut third = workflow(
        "c",
        "c.yml",
        sequence_events(&["push", "workflow_dispatch"]),
    );
    add_job(&mut third, "c", job("c", &[]));
    let planner = WorkflowPlanner::new(vec![first, second, third]);

    // Go's GetEvents appends a workflow's events only when none already
    // exist; `workflow_dispatch` is therefore omitted from the list.
    assert_eq!(
        planner.get_events(),
        vec![
            "pull_request".to_owned(),
            "push".to_owned(),
            "schedule".to_owned(),
        ]
    );

    let (plan, error) = planner.plan_event("workflow_dispatch");
    assert!(error.is_none());
    assert_eq!(
        plan.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec!["c"]]
    );
}

#[test]
fn get_events_appends_disjoint_workflow_events_and_sorts() {
    let first = workflow("a", "a.yml", sequence_events(&["push", "pull_request"]));
    let second = workflow("b", "b.yml", sequence_events(&["schedule", "push"]));
    let planner = WorkflowPlanner::new(vec![first, second]);
    // Second workflow overlaps (`push`) so it contributes nothing at all.
    assert_eq!(
        planner.get_events(),
        vec!["pull_request".to_owned(), "push".to_owned()]
    );
}

#[test]
fn run_job_applies_go_defaults_and_name_fallback() {
    let mut workflow = workflow("defaults", "defaults.yml", push_event());
    add_job(&mut workflow, "no_name", Job::default());
    let mut explicit = job("Explicit", &[]);
    explicit.if_condition = RawValue::String("always()".to_owned());
    add_job(&mut workflow, "explicit", explicit);
    let mut empty_if = job("empty_if", &[]);
    empty_if.if_condition = RawValue::String(String::new());
    add_job(&mut workflow, "empty_if", empty_if);
    let mut bool_if = job("bool_if", &[]);
    bool_if.if_condition = RawValue::Bool(false);
    add_job(&mut workflow, "bool_if", bool_if);
    let workflow = Arc::new(workflow);

    let defaulted = run(&workflow, "no_name");
    let job = defaulted.job().expect("job");
    assert_eq!(job.name, "no_name");
    assert_eq!(job.if_condition, RawValue::String("success()".to_owned()));
    assert_eq!(defaulted.to_string(), "no_name");
    assert_eq!(defaulted.name(), "no_name");

    let explicit = run(&workflow, "explicit");
    assert_eq!(explicit.to_string(), "Explicit");
    assert_eq!(
        explicit.job().expect("job").if_condition,
        RawValue::String("always()".to_owned())
    );

    let empty_if = run(&workflow, "empty_if");
    assert_eq!(
        empty_if.job().expect("job").if_condition,
        RawValue::String("success()".to_owned())
    );

    let bool_if = run(&workflow, "bool_if");
    assert_eq!(
        bool_if.job().expect("job").if_condition,
        RawValue::Bool(false)
    );
}

fn yaml_with_job_if(if_line: Option<&str>) -> String {
    let if_block = if_line.map_or_else(String::new, |line| format!("    {line}\n"));
    format!(
        "name: probe\non: push\njobs:\n  j:\n{if_block}    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"
    )
}

// Captured from a Go oracle probe of Workflow.GetJob and Run.Job().If:
// accepted forms keep their yaml.Node.Value, while only a missing `if`
// (Value "") receives the `success()` default.
struct IfCase {
    label: &'static str,
    if_line: Option<&'static str>,
    raw_condition: RawValue,
    explicit: bool,
    raw_value: &'static str,
    after_get_job: RawValue,
    after_value: &'static str,
    after_plan: RawValue,
}

#[test]
fn go_probe_if_forms_match_parse_get_job_and_run_defaults() {
    let accepted = [
        IfCase {
            label: "missing",
            if_line: None,
            raw_condition: RawValue::Null,
            explicit: false,
            raw_value: "",
            after_get_job: RawValue::String("success()".to_owned()),
            after_value: "success()",
            after_plan: RawValue::String("success()".to_owned()),
        },
        IfCase {
            label: "if-null",
            if_line: Some("if: null"),
            raw_condition: RawValue::Null,
            explicit: true,
            raw_value: "null",
            after_get_job: RawValue::Null,
            after_value: "null",
            after_plan: RawValue::Null,
        },
        IfCase {
            label: "if-quoted-null",
            if_line: Some("if: 'null'"),
            raw_condition: RawValue::String("null".to_owned()),
            explicit: true,
            raw_value: "null",
            after_get_job: RawValue::String("null".to_owned()),
            after_value: "null",
            after_plan: RawValue::String("null".to_owned()),
        },
        IfCase {
            label: "if-false",
            if_line: Some("if: false"),
            raw_condition: RawValue::Bool(false),
            explicit: true,
            raw_value: "false",
            after_get_job: RawValue::Bool(false),
            after_value: "false",
            after_plan: RawValue::Bool(false),
        },
        IfCase {
            label: "if-true",
            if_line: Some("if: true"),
            raw_condition: RawValue::Bool(true),
            explicit: true,
            raw_value: "true",
            after_get_job: RawValue::Bool(true),
            after_value: "true",
            after_plan: RawValue::Bool(true),
        },
        IfCase {
            label: "if-always",
            if_line: Some("if: always()"),
            raw_condition: RawValue::String("always()".to_owned()),
            explicit: true,
            raw_value: "always()",
            after_get_job: RawValue::String("always()".to_owned()),
            after_value: "always()",
            after_plan: RawValue::String("always()".to_owned()),
        },
        IfCase {
            label: "tag-null-null",
            if_line: Some("if: !!null null"),
            raw_condition: RawValue::Null,
            explicit: true,
            raw_value: "null",
            after_get_job: RawValue::Null,
            after_value: "null",
            after_plan: RawValue::Null,
        },
        IfCase {
            label: "tag-bool-false",
            if_line: Some("if: !!bool false"),
            raw_condition: RawValue::Bool(false),
            explicit: true,
            raw_value: "false",
            after_get_job: RawValue::Bool(false),
            after_value: "false",
            after_plan: RawValue::Bool(false),
        },
        IfCase {
            label: "tag-int-zero",
            if_line: Some("if: !!int 0"),
            raw_condition: RawValue::Number("0".to_owned()),
            explicit: true,
            raw_value: "0",
            after_get_job: RawValue::Number("0".to_owned()),
            after_value: "0",
            after_plan: RawValue::Number("0".to_owned()),
        },
    ];

    for case in accepted {
        let label = case.label;
        let yaml = yaml_with_job_if(case.if_line);
        let workflow =
            parse_workflow(&yaml, false).unwrap_or_else(|error| panic!("{label}: {error}"));
        let raw_job = &workflow.jobs["j"];
        assert_eq!(
            raw_job.if_condition, case.raw_condition,
            "{label} raw condition"
        );
        assert_eq!(
            raw_job.if_condition_explicit, case.explicit,
            "{label} explicit flag"
        );
        assert_eq!(raw_job.if_value(), case.raw_value, "{label} raw if value");

        let mut for_get_job = workflow.clone();
        let job = for_get_job.get_job("j").expect("job");
        assert_eq!(job.name, "j", "{label} name default");
        assert_eq!(
            job.if_condition, case.after_get_job,
            "{label} get_job condition"
        );
        assert_eq!(job.if_value(), case.after_value, "{label} get_job value");

        let planner = WorkflowPlanner::new(vec![workflow]);
        let (plan, error) = planner.plan_event("push");
        assert!(error.is_none(), "{label} plan error");
        let run = &plan.stages[0].runs[0];
        let run_job = run.job().expect("run job");
        assert_eq!(run_job.name, "j", "{label} run job name");
        assert_eq!(
            run_job.if_condition, case.after_plan,
            "{label} run if condition"
        );
        assert_eq!(run_job.if_value(), case.after_value, "{label} run if value");
        assert_eq!(run.to_string(), "j", "{label} run string");
    }

    let rejected = [
        ("empty-string", "if: \"\"", "Failed to parse"),
        ("empty-value", "if:", "Failed to parse"),
        ("null-upper", "if: NULL", "Unknown Variable Access null"),
        ("null-title", "if: Null", "Unknown Variable Access null"),
        ("tilde", "if: ~", "unexpected character '~'"),
        ("tag-null-empty", "if: !!null \"\"", "Failed to parse"),
        ("tag-null-tilde", "if: !!null ~", "unexpected character '~'"),
    ];
    for (label, if_line, expected_fragment) in rejected {
        let yaml = yaml_with_job_if(Some(if_line));
        let error = parse_workflow(&yaml, false).expect_err(label).to_string();
        assert!(
            error.contains(expected_fragment),
            "{label}: expected {expected_fragment:?} in {error}"
        );
    }
}

#[test]
fn max_run_name_len_counts_utf8_bytes_and_uses_fallback_ids() {
    let mut workflow = workflow("names", "names.yml", push_event());
    add_job(&mut workflow, "id", Job::default());
    add_job(&mut workflow, "unicode", job("名字", &[]));
    let long_id = "aaaaaaaaaa";
    add_job(&mut workflow, long_id, Job::default());
    let workflow = Arc::new(workflow);
    let plan = Plan {
        stages: vec![Stage {
            runs: vec![
                run(&workflow, "id"),
                run(&workflow, "unicode"),
                run(&workflow, long_id),
            ],
        }],
    };
    assert_eq!(plan.max_run_name_len(), long_id.len());

    let unicode_plan = Plan {
        stages: vec![Stage {
            runs: vec![run(&workflow, "unicode")],
        }],
    };
    assert_eq!(unicode_plan.max_run_name_len(), 6);
    // Lazy defaults never mutate the shared workflow: the id fallback is
    // computed on the fly for `id` while `unicode` keeps its explicit name.
    assert_eq!(workflow.jobs["id"].name, "");
    assert_eq!(workflow.jobs["unicode"].name, "名字");
}

#[test]
fn fixture_strategy_plan_matches_go_probe() {
    let yaml = fixture("strategy/push.yml");
    let workflow = parse_workflow(&yaml, false).expect("strategy fixture parses");
    let planner = WorkflowPlanner::new(vec![workflow]);
    assert_eq!(planner.get_events(), vec!["push".to_owned()]);
    let (plan, error) = planner.plan_event("push");
    assert!(error.is_none());
    assert_eq!(
        plan.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec![
            "strategy-all",
            "strategy-no-matrix",
            "strategy-only-fail-fast",
            "strategy-only-max-parallel",
        ]]
    );
    assert_eq!(plan.max_run_name_len(), 74);
    let matrix_run = plan.stages[0]
        .runs
        .iter()
        .find(|run| run.job_id == "strategy-all")
        .expect("matrix run");
    assert_eq!(
        matrix_run.to_string(),
        "${{ matrix.node-version }} | ${{ matrix.site }} | ${{ matrix.datacenter }}"
    );
    let (all, error) = planner.plan_all();
    assert!(error.is_none());
    assert_eq!(
        all.stages.iter().map(Stage::job_ids).collect::<Vec<_>>(),
        vec![vec![
            "strategy-all",
            "strategy-no-matrix",
            "strategy-only-fail-fast",
            "strategy-only-max-parallel",
        ]]
    );
}
