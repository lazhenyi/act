//! Pure trigger-filter evaluation and planner integration tests.
use act_workflow::planner::WorkflowPlanner;
use act_workflow::{RefKind, TriggerContext, TriggerFilterError, parse_workflow, workflow_matches};

fn workflow() -> act_workflow::Workflow {
    parse_workflow(
        r#"
name: filtered
on:
  push:
    branches: ["main", "release/**"]
    branches-ignore: ["main"]
    paths: ["src/**"]
  pull_request:
    types: [opened, synchronize]
    paths-ignore: ["docs/**"]
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: echo hi
"#,
        false,
    )
    .expect("workflow")
}

#[test]
fn branch_and_path_filters_apply_together() {
    let workflow = workflow();
    let matching = TriggerContext {
        event_name: "push".to_owned(),
        ref_kind: Some(RefKind::Branch),
        ref_name: Some("release/1.0".to_owned()),
        event_type: None,
        changed_files: Some(vec!["src/lib.rs".to_owned()]),
    };
    assert_eq!(workflow_matches(&workflow, &matching), Ok(true));

    let ignored_branch = TriggerContext {
        ref_name: Some("main".to_owned()),
        ..matching.clone()
    };
    assert_eq!(workflow_matches(&workflow, &ignored_branch), Ok(false));

    let unmatched_paths = TriggerContext {
        changed_files: Some(vec!["README.md".to_owned()]),
        ..matching.clone()
    };
    assert_eq!(workflow_matches(&workflow, &unmatched_paths), Ok(false));

    let tag = TriggerContext {
        ref_kind: Some(RefKind::Tag),
        ref_name: Some("v1".to_owned()),
        changed_files: None,
        ..matching.clone()
    };
    assert_eq!(workflow_matches(&workflow, &tag), Ok(false));

    let tagged_workflow = parse_workflow(
        r#"
name: tagged
on:
  push:
    tags: ["v*"]
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: echo hi
"#,
        false,
    )
    .expect("workflow");
    assert_eq!(workflow_matches(&tagged_workflow, &tag), Ok(true));
    assert_eq!(workflow_matches(&tagged_workflow, &matching), Ok(false));
}

#[test]
fn missing_filter_facts_are_errors_not_matches() {
    let workflow = workflow();
    let no_ref = TriggerContext {
        event_name: "push".to_owned(),
        changed_files: Some(vec!["src/lib.rs".to_owned()]),
        ..TriggerContext::default()
    };
    assert!(matches!(
        workflow_matches(&workflow, &no_ref),
        Err(TriggerFilterError::MissingRef { .. })
    ));
    let no_files = TriggerContext {
        event_name: "push".to_owned(),
        ref_kind: Some(RefKind::Branch),
        ref_name: Some("release/1.0".to_owned()),
        changed_files: None,
        ..TriggerContext::default()
    };
    assert!(matches!(
        workflow_matches(&workflow, &no_files),
        Err(TriggerFilterError::MissingChangedFiles { .. })
    ));
}

#[test]
fn event_type_and_ignore_filters_are_honored() {
    let workflow = workflow();
    let matching = TriggerContext {
        event_name: "pull_request".to_owned(),
        ref_kind: Some(RefKind::Branch),
        ref_name: Some("feature".to_owned()),
        event_type: Some("opened".to_owned()),
        changed_files: Some(vec!["src/lib.rs".to_owned()]),
    };
    assert_eq!(workflow_matches(&workflow, &matching), Ok(true));

    let wrong_type = TriggerContext {
        event_type: Some("closed".to_owned()),
        ..matching.clone()
    };
    assert_eq!(workflow_matches(&workflow, &wrong_type), Ok(false));

    let only_ignored = TriggerContext {
        changed_files: Some(vec!["docs/guide.md".to_owned()]),
        ..matching.clone()
    };
    assert_eq!(workflow_matches(&workflow, &only_ignored), Ok(false));

    let missing_type = TriggerContext {
        event_type: None,
        ..matching
    };
    assert!(matches!(
        workflow_matches(&workflow, &missing_type),
        Err(TriggerFilterError::MissingEventType { .. })
    ));
}

#[test]
fn planner_omits_filtered_workflows_and_reports_missing_inputs() {
    let planner = WorkflowPlanner::new(vec![workflow()]);
    let context = TriggerContext {
        event_name: "push".to_owned(),
        ref_kind: Some(RefKind::Branch),
        ref_name: Some("main".to_owned()),
        changed_files: Some(vec!["src/lib.rs".to_owned()]),
        ..TriggerContext::default()
    };
    let (plan, errors, graph_errors) = planner.plan_event_filtered(&context);
    assert!(errors.is_empty());
    assert!(graph_errors.is_empty());
    assert!(plan.stages.is_empty());

    let missing = TriggerContext {
        ref_name: Some("release/1.0".to_owned()),
        changed_files: None,
        ..context
    };
    let (plan, errors, _) = planner.plan_event_filtered(&missing);
    assert!(plan.stages.is_empty());
    assert_eq!(errors.len(), 1);
}

#[test]
fn planner_preserves_every_graph_error() {
    let cyclic = |name: &str| {
        parse_workflow(
            &format!(
                r#"
name: {name}
on: push
jobs:
  a:
    needs: b
    runs-on: ubuntu-latest
    steps: [{{ run: echo a }}]
  b:
    needs: a
    runs-on: ubuntu-latest
    steps: [{{ run: echo b }}]
"#
            ),
            false,
        )
        .expect("workflow")
    };
    let planner = WorkflowPlanner::new(vec![cyclic("first"), cyclic("second")]);
    let context = TriggerContext {
        event_name: "push".to_owned(),
        ..TriggerContext::default()
    };
    let (plan, filter_errors, graph_errors) = planner.plan_event_filtered(&context);
    assert!(plan.stages.is_empty());
    assert!(filter_errors.is_empty());
    assert_eq!(graph_errors.len(), 2);
}
