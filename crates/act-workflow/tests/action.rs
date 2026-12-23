//! Action metadata parser integration tests.

use act_workflow::RawValue;
use act_workflow::action::{ActionRunsUsing, parse_action};
use act_workflow::workflow::StepType;
use std::path::Path;

fn fixture(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/go/pkg/runner/testdata")
        .join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

#[test]
fn parse_node_action_fixture() {
    let action = parse_action(&fixture("actions/node20/action.yml")).expect("node20 action");
    assert_eq!(action.name, "Hello World");
    assert_eq!(action.description, "Greet someone and record the time");
    assert_eq!(action.runs.using, ActionRunsUsing::Node20);
    assert!(action.runs.using.is_node());
    assert!(!action.runs.using.is_docker());
    assert!(!action.runs.using.is_composite());
    assert_eq!(action.runs.main, "dist/index.js");
    assert_eq!(action.runs.pre_if, "always()");
    assert_eq!(action.runs.post_if, "always()");
    let input = &action.inputs["who-to-greet"];
    assert_eq!(input.description, "Who to greet");
    assert!(input.required);
    assert_eq!(input.default, "World");
    assert_eq!(
        action.outputs["time"].description,
        "The time we greeted you"
    );
}

#[test]
fn parse_node_version_fixtures() {
    for (path, expected) in [
        ("actions/node12/action.yml", ActionRunsUsing::Node12),
        ("actions/node16/action.yml", ActionRunsUsing::Node16),
    ] {
        let action = parse_action(&fixture(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert_eq!(action.runs.using, expected);
        assert!(action.runs.using.is_node());
        assert_eq!(action.runs.main, "dist/index.js");
    }
}

#[test]
fn parse_docker_action_fixtures() {
    let local = parse_action(&fixture("actions/docker-local/action.yml")).expect("docker-local");
    assert_eq!(local.runs.using, ActionRunsUsing::Docker);
    assert!(local.runs.using.is_docker());
    assert_eq!(local.runs.image, "Dockerfile");
    assert_eq!(local.runs.env["WHOAMI"], "${{ inputs.who-to-greet }}");
    assert_eq!(
        local.runs.args,
        vec!["${{ inputs.who-to-greet }}".to_owned()]
    );
    assert_eq!(local.runs.pre_if, "always()");
    assert_eq!(local.runs.post_if, "always()");

    let url = parse_action(&fixture("actions/docker-url/action.yml")).expect("docker-url");
    assert_eq!(url.name, "docker-url");
    assert_eq!(url.author, "nektos");
    assert_eq!(url.description, "testing");
    assert_eq!(url.runs.image, "docker://node:24-bookworm-slim");
    assert_eq!(url.runs.entrypoint, "/bin/sh -c");
    assert_eq!(url.runs.env["TEST"], "enabled");
    assert_eq!(url.runs.args, vec!["env".to_owned()]);
    assert!(url.inputs["who-to-greet"].required);
}

#[test]
fn parse_composite_action_fixture() {
    let action = parse_action(&fixture("uses-composite/composite_action/action.yml"))
        .expect("composite action");
    assert_eq!(action.name, "Test Composite Action");
    assert_eq!(action.runs.using, ActionRunsUsing::Composite);
    assert!(action.runs.using.is_composite());
    assert_eq!(action.inputs.len(), 6);
    assert!(action.inputs["test_input_required"].required);
    assert_eq!(
        action.inputs["test_input_optional"].default,
        "test_input_optional_value"
    );
    assert_eq!(
        action.outputs["test_output"].value,
        "${{ steps.output.outputs.test_output }}"
    );
    assert!(action.outputs["secret_output"].value.contains("format("));
    assert_eq!(action.runs.steps.len(), 9);
    assert_eq!(action.runs.steps[0].name, "echo inputs");
    assert_eq!(action.runs.steps[0].shell, "bash");
    assert_eq!(action.runs.steps[0].step_type(), StepType::Run);
    let output_step = action
        .runs
        .steps
        .iter()
        .find(|step| step.id == "output")
        .expect("output step");
    assert_eq!(output_step.shell, "bash");
    assert_eq!(output_step.raw_continue_on_error, "");
}

#[test]
fn parse_composite_action_with_uses_step() {
    let action = parse_action(&fixture("uses-composite-with-inputs/composite/action.yml"))
        .expect("composite inputs action");
    assert_eq!(action.runs.using, ActionRunsUsing::Composite);
    assert_eq!(action.runs.steps.len(), 3);
    assert_eq!(action.runs.steps[1].uses, "nektos/act-test-actions/js@main");
    assert_eq!(action.runs.steps[1].step_type(), StepType::UsesActionRemote);
}

#[test]
fn parse_node_pre_post_fixtures() {
    let action = parse_action(&fixture(
        "uses-composite-with-pre-and-post-steps/action-with-pre-and-post/action.yml",
    ))
    .expect("pre post action");
    assert_eq!(action.runs.using, ActionRunsUsing::Node16);
    assert_eq!(action.runs.pre, "pre.js");
    assert_eq!(action.runs.main, "main.js");
    assert_eq!(action.runs.post, "post.js");
    assert_eq!(action.runs.pre_if, "always()");
    assert_eq!(action.runs.post_if, "always()");

    let last = parse_action(&fixture(
        "uses-action-with-pre-and-post-step/last-action/action.yml",
    ))
    .expect("last action");
    assert_eq!(last.runs.main, "main.js");
    assert_eq!(last.runs.post, "post.js");
}

#[test]
fn parse_large_composite_dockerfile_fixture() {
    let action = parse_action(&fixture(
        "local-action-via-composite-dockerfile/action/action.yml",
    ))
    .expect("composite dockerfile action");
    assert_eq!(action.name, "");
    assert_eq!(action.inputs["who-to-greet"].default, "Mona the Octocat");
    assert_eq!(action.runs.using, ActionRunsUsing::Composite);
    assert!(action.runs.steps.len() >= 10);
    assert!(action.runs.steps[0].run.contains("GITHUB_ACTION_PATH"));
    let with_step = action
        .runs
        .steps
        .iter()
        .find(|step| step.id == "dockerlocal")
        .expect("dockerlocal step");
    assert_eq!(with_step.uses, "./actions/docker-local");
    assert!(with_step.with["who-to-greet"].contains("inputs.who-to-greet"));
    let env_step = action
        .runs
        .steps
        .iter()
        .find(|step| step.env_map().contains_key("SOMEVAR"))
        .expect("env step");
    assert_eq!(env_step.env_map()["SOMEVAR"], "Not Mona");
}

#[test]
fn parse_composite_if_and_step_env_fixture() {
    let action = parse_action(&fixture("act-composite-env-test/action1/action.yml"))
        .expect("composite env action");
    assert_eq!(action.runs.using, ActionRunsUsing::Composite);
    assert_eq!(action.runs.steps.len(), 4);
    let first = &action.runs.steps[0];
    assert_eq!(
        first.if_condition,
        RawValue::String("env.COMPOSITE_OVERRIDE != '1'".into())
    );
    let uses_step = &action.runs.steps[3];
    assert_eq!(uses_step.uses, "./act-composite-env-test/action2");
    assert_eq!(uses_step.env_map()["COMPOSITE_OVERRIDE"], "2");
    assert_eq!(uses_step.env_map()["COMPOSITE"], "1");
}

#[test]
fn action_runs_using_matches_go() {
    assert_eq!(
        ActionRunsUsing::parse("node12"),
        Ok(ActionRunsUsing::Node12)
    );
    assert_eq!(
        ActionRunsUsing::parse("NODE16"),
        Ok(ActionRunsUsing::Node16)
    );
    assert_eq!(
        ActionRunsUsing::parse("Node20"),
        Ok(ActionRunsUsing::Node20)
    );
    assert_eq!(
        ActionRunsUsing::parse("node24"),
        Ok(ActionRunsUsing::Node24)
    );
    assert_eq!(
        ActionRunsUsing::parse("DOCker"),
        Ok(ActionRunsUsing::Docker)
    );
    assert_eq!(
        ActionRunsUsing::parse("Composite"),
        Ok(ActionRunsUsing::Composite)
    );
    let error = ActionRunsUsing::parse("python").expect_err("invalid using");
    assert_eq!(
        error.to_string(),
        "The runs.using key in action.yml must be one of: [composite docker node12 node16 node20 node24], got python"
    );
    for using in [
        ActionRunsUsing::Node12,
        ActionRunsUsing::Node16,
        ActionRunsUsing::Node20,
        ActionRunsUsing::Node24,
    ] {
        assert!(using.is_node());
        assert!(!using.is_docker());
        assert!(!using.is_composite());
    }
    assert!(ActionRunsUsing::Docker.is_docker());
    assert!(ActionRunsUsing::Composite.is_composite());
    assert_eq!(ActionRunsUsing::Node24.as_str(), "node24");
    assert_eq!(ActionRunsUsing::Node24.to_string(), "node24");
}

#[test]
fn parse_inline_action_edge_cases() {
    let yaml = r"
name: Inline
author: tester
description: edge cases
branding:
  color: blue
  icon: check
inputs:
  count:
    description: numeric default
    required: true
    default: 5
outputs:
  answer:
    description: result
    value: ${{ steps.x.outputs.answer }}
runs:
  using: DOCKER
  image: docker://alpine:3
  pre-entrypoint: /pre.sh
  entrypoint: /main.sh
  post-entrypoint: /post.sh
  args: [arg1, 2]
  env:
    NUM: 7
";
    let action = parse_action(yaml).expect("inline action");
    assert_eq!(action.name, "Inline");
    assert_eq!(action.author, "tester");
    assert_eq!(action.description, "edge cases");
    assert_eq!(action.branding.color, "blue");
    assert_eq!(action.branding.icon, "check");
    assert_eq!(action.inputs["count"].default, "5");
    assert!(action.inputs["count"].required);
    assert_eq!(
        action.outputs["answer"].value,
        "${{ steps.x.outputs.answer }}"
    );
    assert_eq!(action.runs.using, ActionRunsUsing::Docker);
    assert_eq!(action.runs.image, "docker://alpine:3");
    assert_eq!(action.runs.pre_entrypoint, "/pre.sh");
    assert_eq!(action.runs.entrypoint, "/main.sh");
    assert_eq!(action.runs.post_entrypoint, "/post.sh");
    assert_eq!(action.runs.args, vec!["arg1".to_owned(), "2".to_owned()]);
    assert_eq!(action.runs.env["NUM"], "7");
    assert_eq!(action.runs.pre_if, "always()");
    assert_eq!(action.runs.post_if, "always()");
}

#[test]
fn parse_inline_composite_defaults_pre_and_post_if() {
    let yaml = r"
name: Composite Inline
runs:
  using: composite
  steps:
    - run: echo hi
      shell: bash
    - uses: actions/checkout@v4
      with:
        fetch-depth: 0
";
    let action = parse_action(yaml).expect("inline composite");
    // `action_schema.json` composite-runs rejects pre-if/post-if; decode fills
    // the Go ReadAction defaults of always() for every action kind.
    assert_eq!(action.runs.pre_if, "always()");
    assert_eq!(action.runs.post_if, "always()");
    assert_eq!(action.runs.steps.len(), 2);
    assert_eq!(action.runs.steps[0].run, "echo hi");
    assert_eq!(action.runs.steps[1].with["fetch-depth"], "0");
}

#[test]
fn parse_action_errors() {
    assert!(parse_action("").is_err());
    assert!(parse_action("name: no runs").is_err());

    let missing_using = "name: x\nruns:\n  main: index.js\n";
    assert_eq!(
        parse_action(missing_using).unwrap_err().to_string(),
        "missing field `runs.using` in action metadata"
    );

    let bad_using = "name: x\nruns:\n  using: ruby\n";
    assert!(parse_action(bad_using).is_err());

    // Go ReadAction accepts steps without `run`/`uses`; Step.Type reports
    // invalid only once the step is classified.
    let lonely_step = "runs:\n  using: composite\n  steps:\n    - name: lonely\n";
    let action = parse_action(lonely_step).expect("Go ReadAction accepts step without run/uses");
    assert_eq!(action.runs.steps[0].name, "lonely");
    assert_eq!(action.runs.steps[0].step_type(), StepType::Invalid);
    assert_eq!(action.runs.steps[0].step_type().as_str(), "invalid");
    let empty_step = parse_action("runs:\n  using: composite\n  steps:\n    - {}\n")
        .expect("Go ReadAction accepts empty step mapping");
    assert_eq!(empty_step.runs.steps[0].step_type(), StepType::Invalid);

    let schema_bad_step =
        "runs:\n  using: composite\n  steps:\n    - uses: a/b@v1\n      run: echo\n";
    assert!(parse_action(schema_bad_step).is_err());
}
