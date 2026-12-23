//! Schema validation tests ported from Go `pkg/schema/schema_test.go` plus
//! oracle-driven coverage for `parse_workflow`/`parse_action` integration.

use act_workflow::action::parse_action;
use act_workflow::schema::Schema;
use act_workflow::workflow::parse_workflow;

const LENIENT_SUFFIX: &str = "\nActions YAML Schema Validation Error detected:\nFor more information, see: https://nektosact.com/usage/schema.html";
const STRICT_SUFFIX: &str = "\nActions YAML Strict Schema Validation Error detected:\nFor more information, see: https://nektosact.com/usage/schema.html";

fn workflow_error(yaml: &str, strict: bool) -> String {
    match parse_workflow(yaml, strict) {
        Ok(_) => panic!("expected workflow schema error for strict={strict}"),
        Err(error) => error.to_string(),
    }
}

fn action_error(yaml: &str) -> String {
    match parse_action(yaml) {
        Ok(_) => panic!("expected action schema error"),
        Err(error) => error.to_string(),
    }
}

// Mirrors pkg/schema/schema_test.go:10 @9ae6f10 TestAdditionalFunctions.
#[test]
fn additional_functions() {
    let yaml = r"
on: push
jobs:
  job-with-condition:
    runs-on: self-hosted
    if: success() || success('joba', 'jobb') || failure() || failure('joba', 'jobb') || always() || cancelled()
    steps:
    - run: exit 0
";
    parse_workflow(yaml, true).expect("workflow-root-strict should accept status functions");
    Schema::workflow()
        .expect("workflow schema")
        .validate_workflow(yaml, true)
        .expect("direct schema validation should accept status functions");
}

// Mirrors pkg/schema/schema_test.go:31 @9ae6f10 TestAdditionalFunctionsFailure.
#[test]
fn additional_functions_failure() {
    let yaml = r"
on: push
jobs:
  job-with-condition:
    runs-on: self-hosted
    if: success() || success('joba', 'jobb') || failure() || failure('joba', 'jobb') || always('error')
    steps:
    - run: exit 0
";
    let error = workflow_error(yaml, true);
    assert!(
        error.contains("Too many parameters for always expected <= 0 got 1"),
        "unexpected error: {error}"
    );
    assert!(error.ends_with(STRICT_SUFFIX));
}

// Mirrors pkg/schema/schema_test.go:52 @9ae6f10 TestAdditionalFunctionsSteps.
#[test]
fn additional_functions_steps() {
    let yaml = r"
on: push
jobs:
  job-with-condition:
    runs-on: self-hosted
    steps:
    - run: exit 0
      if: success() || failure() || always()
";
    parse_workflow(yaml, true).expect("step if status functions should pass");
}

// Mirrors pkg/schema/schema_test.go:73 @9ae6f10
// TestAdditionalFunctionsStepsExprSyntax.
#[test]
fn additional_functions_steps_expr_syntax() {
    let yaml = r"
on: push
jobs:
  job-with-condition:
    runs-on: self-hosted
    steps:
    - run: exit 0
      if: ${{ success() || failure() || always() }}
";
    parse_workflow(yaml, true).expect("wrapped step if expression should pass");
}

#[test]
fn missing_required_properties_are_accepted_like_go() {
    // pkg/schema/schema.go parses `required` but never enforces it.
    for strict in [false, true] {
        parse_workflow("on: push\n", strict).expect("workflow missing jobs is schema-valid");
        parse_workflow(
            "on: push\njobs:\n  a:\n    steps:\n      - run: echo\n",
            strict,
        )
        .expect("job missing runs-on is schema-valid");
    }
    let schema = Schema::action().expect("action schema");
    schema
        .validate_action("name: no runs\n")
        .expect("action missing runs is schema-valid in Go");
    schema
        .validate_action("name: x\nruns:\n  main: index.js\n")
        .expect("action runs missing using is schema-valid in Go");
    // Known decode-layer difference documented in docs/porting/mapping.md:
    // the Rust decode pass still requires `runs`.
    assert!(parse_action("name: no runs\n").is_err());
}

#[test]
fn explicit_tags_and_null_definition_match_go_yaml() {
    let wf_bool = |value: &str| {
        format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    continue-on-error: {value}\n    steps:\n      - run: echo\n"
        )
    };
    let wf_num = |value: &str| {
        format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: {value}\n    steps:\n      - run: echo\n"
        )
    };

    let error = workflow_error(&wf_bool("!!bool yes"), false);
    assert!(error.starts_with(
        "Line: 4 Column 5: Failed to match job-factory: yaml: cannot decode !!str `yes` as a !!bool\n"
    ));
    parse_workflow(&wf_bool("!!bool true"), false).expect("!!bool true");
    parse_workflow(&wf_bool("!!bool false"), false).expect("!!bool false");
    assert!(
        workflow_error(&wf_bool("!!bool 1"), false)
            .contains("yaml: cannot decode !!int `1` as a !!bool")
    );
    assert!(
        workflow_error(&wf_bool("!!str true"), false)
            .contains("yaml: unmarshal errors:\n  line 5: cannot unmarshal !!str `true` into bool")
    );
    parse_workflow(&wf_bool("!!str yes"), false).expect("!!str yes keeps bool compatibility");

    parse_workflow(&wf_num("!!int 5"), false).expect("!!int 5");
    parse_workflow(&wf_num("!!float 5"), false).expect("!!float 5");
    assert!(
        workflow_error(&wf_num("!!str 5"), false)
            .contains("yaml: unmarshal errors:\n  line 5: cannot unmarshal !!str `5` into float64")
    );
    assert!(
        workflow_error(&wf_num("!!int abc"), false)
            .contains("yaml: cannot decode !!str `abc` as a !!int")
    );
    assert!(
        workflow_error(&wf_num("!!float abc"), false)
            .contains("yaml: cannot decode !!str `abc` as a !!float")
    );
    assert!(
        workflow_error(&wf_num("!!null foo"), false)
            .contains("yaml: cannot decode !!str `foo` as a !!null")
    );
    parse_workflow(&wf_num("!!null ~"), false).expect("!!null ~");
    assert!(workflow_error(&wf_num("!!bool true"), false).contains(
        "yaml: unmarshal errors:\n  line 5: cannot unmarshal !!bool `true` into float64"
    ));
    assert!(workflow_error(&wf_num("!!timestamp 2020-01-01"), false).contains(
        "yaml: unmarshal errors:\n  line 5: cannot unmarshal !!timestamp `2020-01-01` into float64"
    ));
    assert!(
        workflow_error(&wf_num("!!timestamp nope"), false)
            .contains("yaml: cannot decode !!str `nope` as a !!timestamp")
    );

    // Explicit `!!float` integer boundaries: go-yaml converts signed int/int64
    // to float64, but uint64 values remain `!!int` and fail tag compatibility.
    for accepted in [
        "!!float 9223372036854775807",
        "!!float 18446744073709551616",
        "!!float -9223372036854775808",
        "!!float -9223372036854775809",
        "!!float 1",
        "!!float 5",
        "!!float 1.5",
        "!!float -5",
        "!!float 0x10",
        "!!int 18446744073709551615",
        "18446744073709551615",
        "18446744073709551616",
        "-9223372036854775809",
    ] {
        parse_workflow(&wf_num(accepted), false)
            .unwrap_or_else(|error| panic!("expected ok for {accepted}: {error}"));
    }
    for (rejected, needle) in [
        (
            "!!float 9223372036854775808",
            "yaml: cannot decode !!int `9223372036854775808` as a !!float",
        ),
        (
            "!!float 18446744073709551615",
            "yaml: cannot decode !!int `18446744073709551615` as a !!float",
        ),
        (
            "!!int 18446744073709551616",
            "yaml: cannot decode !!float `18446744073709551616` as a !!int",
        ),
    ] {
        let error = workflow_error(&wf_num(rejected), false);
        assert!(
            error.contains(needle),
            "value={rejected}: expected {needle:?} in {error}"
        );
    }

    // Same `!!float` boundary through the strict `null`/`uint8` path.
    let create_float = |value: &str| {
        format!(
            "on:\n  create: !!float {value}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"
        )
    };
    for accepted in ["1", "255", "-0.5"] {
        parse_workflow(&create_float(accepted), true).expect("accepted uint8 float");
    }
    assert!(
        workflow_error(&create_float("9223372036854775807"), true)
            .contains("cannot unmarshal !!float `9223372...` into uint8")
    );
    assert!(
        workflow_error(&create_float("9223372036854775808"), true)
            .contains("cannot decode !!int `9223372036854775808` as a !!float")
    );
    assert!(
        workflow_error(&create_float("18446744073709551615"), true)
            .contains("cannot decode !!int `18446744073709551615` as a !!float")
    );
    assert!(
        workflow_error(&create_float("18446744073709551616"), true)
            .contains("cannot unmarshal !!float `1844674...` into uint8")
    );
    assert!(
        workflow_error(&create_float("256"), true)
            .contains("cannot unmarshal !!float `256` into uint8")
    );

    let create = |value: &str| {
        format!(
            "on:\n  create: {value}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"
        )
    };
    parse_workflow(&create("-0.5"), true).expect("Go accepts negative fraction for *byte");
    parse_workflow(&create("0.5"), true).expect("Go accepts 0.5 for *byte");
    parse_workflow(&create("1.9"), true).expect("Go accepts 1.9 for *byte");
    parse_workflow(&create("255"), true).expect("Go accepts 255 for *byte");
    parse_workflow(&create("255.999"), true).expect("Go accepts 255.999 for *byte");
    parse_workflow(&create("~"), true).expect("Go accepts null for *byte");
    parse_workflow(
        "on:\n  create:\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
        true,
    )
    .expect("Go accepts an empty value for *byte");
    for rejected in [
        "256", "-1", "true", "\"x\"", "-1.0", "1e300", ".nan", ".inf",
    ] {
        let error = workflow_error(&create(rejected), true);
        assert!(error.contains("Failed to match on-mapping-strict: yaml: unmarshal errors:\n  line 2: cannot unmarshal "), "value={rejected}: {error}");
        assert!(error.contains(" into uint8"), "value={rejected}: {error}");
        assert!(error.ends_with(STRICT_SUFFIX), "value={rejected}");
    }
}

#[test]
fn timestamp_detection_matches_go_yaml() {
    let timeout = |value: &str| {
        format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: {value}\n    steps:\n      - run: echo\n"
        )
    };
    let valid_timestamps = [
        "2020-01-01",
        "2020-02-29",
        "2000-02-29",
        "2020-2-9",
        "2020-01-01T12:30:45Z",
        "2020-01-01T12:30:45+02:00",
        "2020-01-01T12:30:45.123456789Z",
        "2020-01-01 12:30:45",
        "2020-01-01t12:30:45Z",
        "2020-01-01 12:30:45.5",
        "2020-1-2T3:4:5Z",
        "9999-12-31",
        "0000-01-01",
        "2020-01-01 12:30:45.1234567899",
        "2020-01-01T12:30:45-05:30",
        "2020-01-01T12:30:45+24:00",
        "2020-01-01T12:30:45-24:00",
        "2020-01-01T12:30:45+24:01",
        "2020-01-01T12:30:45+23:60",
        "2020-01-01T12:30:45+23:59",
        "2020-01-01T12:30:45+00:60",
        "2020-01-01T12:30:45-00:00",
        "2020-01-01T12:30:45+00:00",
        "2020-01-01 12:30:45,5",
        "2020-01-01T12:30:45,5Z",
        "2020-01-01t12:30:45,5Z",
        "2020-01-01T12:30:45,5+02:00",
        "2020-01-01 12:30:45,123456789",
        "2020-01-01 12:30:45,1234567899",
    ];
    for value in valid_timestamps {
        let error = workflow_error(&timeout(value), false);
        assert!(
            error.contains("cannot unmarshal !!timestamp `"),
            "expected timestamp for {value}: {error}"
        );
    }
    let invalid_dates = [
        "2020-13-99",
        "2021-02-29",
        "1900-02-29",
        "2020-02-30",
        "2020-00-10",
        "2020-01-00",
        "2020-01-01T25:00:00Z",
        "2020-01-01T12:60:00Z",
        "2020-01-01T12:30:60Z",
        "2020-01-01T12:30:45",
        "2020-01-01T12:30:45z",
        "2020-01-01 12:30",
        "2020-01-01T12:30:45+25:00",
        "2020-01-01T12:30:45-25:00",
        "2020-01-01T12:30:45+00:61",
        "2020-01-01T12:30:45+2:00",
        "2020-01-01T12:30:45+0200",
        "2020-01-01 12:30:45,",
        "2020-01-01 12:30:45,.",
        "2020-01-01 12:30:45.",
        "2020-01-01 12:30:45,,5",
        "2020-01-01 12:30:45, 5",
        "2020-01-01T12:30:45,5+25:00",
        "2020-01-01T12:30:45,5z",
    ];
    for value in invalid_dates {
        let error = workflow_error(&timeout(value), false);
        assert!(
            error.contains("cannot unmarshal !!str `"),
            "expected string fallback for {value}: {error}"
        );
    }

    let explicit_timestamp = |value: &str| {
        format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: !!timestamp {value}\n    steps:\n      - run: echo\n"
        )
    };
    for value in [
        "2020-01-01 12:30:45,5",
        "2020-01-01T12:30:45,5Z",
        "2020-01-01T12:30:45+24:00",
        "2020-01-01T12:30:45,5+02:00",
    ] {
        let error = workflow_error(&explicit_timestamp(value), false);
        assert!(
            error.contains("cannot unmarshal !!timestamp `"),
            "expected explicit timestamp for {value}: {error}"
        );
    }
    for value in [
        "2020-01-01T12:30:45+25:00",
        "2020-01-01T12:30:45+00:61",
        "2020-13-99",
        "2020-01-01 12:30:45,",
    ] {
        let error = workflow_error(&explicit_timestamp(value), false);
        assert!(
            error.contains(&format!(
                "yaml: cannot decode !!str `{value}` as a !!timestamp"
            )),
            "expected explicit timestamp rejection for {value}: {error}"
        );
    }
}

#[test]
fn steps_without_run_or_uses_parse_like_go() {
    let action = parse_action("runs:\n  using: composite\n  steps:\n    - name: lonely\n")
        .expect("Go ReadAction accepts step without run/uses");
    assert_eq!(action.runs.steps[0].step_type().as_str(), "invalid");

    let workflow = parse_workflow(
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - name: lonely\n",
        false,
    )
    .expect("Go ReadWorkflow accepts step without run/uses");
    assert_eq!(workflow.jobs["a"].steps[0].step_type().as_str(), "invalid");

    let empty_action = parse_action("runs:\n  using: composite\n  steps:\n    - {}\n")
        .expect("Go ReadAction accepts empty step mapping");
    assert_eq!(empty_action.runs.steps[0].step_type().as_str(), "invalid");
}

#[test]
fn root_and_nested_unknown_property() {
    let root_unknown = "\
name: x
on: push
extra: value
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
";
    assert_eq!(
        workflow_error(root_unknown, false),
        format!("Line: 3 Column 1: Unknown Property extra{LENIENT_SUFFIX}")
    );
    assert_eq!(
        workflow_error(root_unknown, true),
        format!("Line: 3 Column 1: Unknown Property extra{STRICT_SUFFIX}")
    );

    // Action `output-definition` has no loose-value-type, so nested unknown
    // properties fail even though action-root accepts loose top-level keys.
    let action_outputs = "\
name: x
outputs:
  answer:
    description: d
    extra: y
runs:
  using: node20
  main: index.js
";
    assert_eq!(
        action_error(action_outputs),
        "Line: 5 Column 5: Unknown Property extra"
    );

    // Action root accepts unknown keys through loose-key/loose-value typing.
    let action = parse_action("name: x\nextra: value\nruns:\n  using: node20\n  main: index.js\n")
        .expect("action-root loose mapping should accept extra keys");
    assert_eq!(action.name, "x");
}

#[test]
fn wrong_types_and_decode_errors() {
    let base = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
";
    let jobs_scalar = "on: push\njobs: oops\n";
    assert_eq!(
        workflow_error(jobs_scalar, false),
        format!("Line: 2 Column 7: Expected a mapping got scalar{LENIENT_SUFFIX}")
    );
    assert_eq!(
        workflow_error(jobs_scalar, true),
        format!("Line: 2 Column 7: Expected a mapping got scalar{STRICT_SUFFIX}")
    );

    let env_sequence = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    env: [x]
    steps:
      - run: echo
";
    let error = workflow_error(env_sequence, false);
    assert!(error.contains(
        "Line: 4 Column 5: Failed to match job-factory: Line: 5 Column 10: Expected a mapping got sequence\n"
    ));
    assert!(error.ends_with(LENIENT_SUFFIX));

    let env_nested = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    env:
      A:
        nested: value
    steps:
      - run: echo
";
    let error = workflow_error(env_nested, false);
    assert!(error.contains(
        "Line: 4 Column 5: Failed to match job-factory: Line: 7 Column 9: Expected a scalar got mapping\n"
    ));

    let num = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    timeout-minutes: abc
    steps:
      - run: echo
";
    let error = workflow_error(num, false);
    assert!(error.contains(
        "Line: 4 Column 5: Failed to match job-factory: yaml: unmarshal errors:\n  line 5: cannot unmarshal !!str `abc` into float64\n"
    ));
    assert!(error.contains("Line: 5 Column 5: Unknown Property timeout-minutes\n"));
    assert!(error.ends_with(LENIENT_SUFFIX));

    let bool_bad = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    continue-on-error: nope
    steps:
      - run: echo
";
    let error = workflow_error(bool_bad, false);
    assert!(error.contains(
        "Line: 4 Column 5: Failed to match job-factory: yaml: unmarshal errors:\n  line 5: cannot unmarshal !!str `nope` into bool\n"
    ));

    let action_runs = action_error("name: x\nruns: oops\n");
    assert_eq!(
        action_runs,
        "Line: 2 Column 7: Failed to match container-runs: Line: 2 Column 7: Expected a mapping got scalar\nLine: 2 Column 7: Failed to match node-runs: Line: 2 Column 7: Expected a mapping got scalar\nLine: 2 Column 7: Failed to match plugin-runs: Line: 2 Column 7: Expected a mapping got scalar\nLine: 2 Column 7: Failed to match composite-runs: Line: 2 Column 7: Expected a mapping got scalar"
    );
    assert_eq!(
        action_error("name: x\ninputs: [a]\nruns:\n  using: node20\n  main: index.js\n"),
        "Line: 2 Column 9: Expected a mapping got sequence"
    );
    // `base` is valid; keep it exercised so the fixture strings above stay
    // anchored to a known-good workflow.
    parse_workflow(base, false).expect("base workflow");
}

#[test]
fn one_of_constant_and_allowed_values() {
    let base = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
";
    let constant = format!("on: push\npermissions:\n  contents: bogus\n{base}");
    let error = workflow_error(&constant, false);
    assert_eq!(
        error,
        format!(
            "Line: 3 Column 3: Failed to match permissions-mapping: Line: 3 Column 13: Failed to match permission-level-read: Line: 3 Column 13: Expected read got bogus\n\
Line: 3 Column 13: Failed to match permission-level-write: Line: 3 Column 13: Expected write got bogus\n\
Line: 3 Column 13: Failed to match permission-level-no-access: Line: 3 Column 13: Expected none got bogus\n\
Line: 3 Column 3: Failed to match permission-level-shorthand-read-all: Line: 3 Column 3: Expected a scalar got mapping\n\
Line: 3 Column 3: Failed to match permission-level-shorthand-write-all: Line: 3 Column 3: Expected a scalar got mapping{LENIENT_SUFFIX}"
        )
    );

    let allowed = "on:\n  issues:\n    types: [bogus]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
    let error = workflow_error(allowed, true);
    assert!(error.contains(
        "Line: 3 Column 13: Expected one of opened,edited,deleted,transferred,pinned,unpinned,closed,reopened,assigned,unassigned,labeled,unlabeled,locked,unlocked,milestoned,demilestoned got bogus"
    ));
    assert!(error.ends_with(STRICT_SUFFIX));

    let both_job =
        "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    uses: ./.github/workflows/x.yml\n";
    let error = workflow_error(both_job, false);
    assert_eq!(
        error,
        format!(
            "Line: 4 Column 5: Failed to match job-factory: Line: 5 Column 5: Unknown Property uses\n\
Line: 4 Column 5: Failed to match workflow-job: Line: 4 Column 5: Unknown Property runs-on{LENIENT_SUFFIX}"
        )
    );

    // Reusable job passes through workflow-job branch.
    parse_workflow(
        "on: push\njobs:\n  call:\n    uses: ./.github/workflows/other.yml\n",
        true,
    )
    .expect("reusable job");
}

#[test]
fn string_constants_and_is_expression_fields() {
    let valid_bare = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    if: success() || failure()
    steps:
      - run: echo
";
    parse_workflow(valid_bare, true).expect("bare if expression");

    let valid_wrapped = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    if: ${{ success() }}
    steps:
      - run: echo
";
    parse_workflow(valid_wrapped, true).expect("wrapped if expression");

    let unknown_var = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    if: foo.bar
    steps:
      - run: echo
";
    assert_eq!(
        workflow_error(unknown_var, true),
        format!(
            "Line: 4 Column 5: Failed to match job-factory: Line: 5 Column 9: Unknown Variable Access foo\n\
Line: 4 Column 5: Failed to match workflow-job: Line: 4 Column 5: Unknown Property runs-on\n\
Line: 5 Column 9: Unknown Variable Access foo\n\
Line: 6 Column 5: Unknown Property steps{STRICT_SUFFIX}"
        )
    );

    let unknown_fn = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    if: bogus()
    steps:
      - run: echo
";
    assert!(
        workflow_error(unknown_fn, true).contains("Line: 5 Column 9: Unknown Function Call bogus")
    );

    let parse_error = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    if: success(
    steps:
      - run: echo
";
    assert!(workflow_error(parse_error, true).contains(
        "Line: 5 Column 9: Failed to parse: unexpected end of input while parsing variable access, function call, null, bool, int, float or string. expecting \"IDENT\", \"(\", \"INTEGER\", \"FLOAT\", \"STRING\""
    ));

    // Literal expressions pass even where no context is available.
    let schema = Schema::action().expect("action schema");
    schema
        .validate_action("name: ${{ 1 }}\nruns:\n  using: node20\n  main: index.js\n")
        .expect("literal expression is allowed without context");
    assert_eq!(
        schema
            .validate_action("name: ${{ github.ref }}\nruns:\n  using: node20\n  main: index.js\n")
            .unwrap_err()
            .to_string(),
        "Line: 1 Column 7: expressions are not allowed here"
    );
}

#[test]
fn context_function_specs_and_parameter_limits() {
    let step_yaml = |condition: &str| {
        format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        if: {condition}\n"
        )
    };
    let job_yaml = |condition: &str| {
        format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    if: {condition}\n    steps:\n      - run: echo\n"
        )
    };

    parse_workflow(&job_yaml("success('a', 'b', 'c')"), true)
        .expect("job-if success allows MAX parameters");
    parse_workflow(&step_yaml("success()"), true).expect("step-if success takes zero");

    let error = workflow_error(&step_yaml("FAILURE('x')"), true);
    assert_eq!(
        error,
        format!(
            "Line: 4 Column 5: Failed to match job-factory: Line: 6 Column 9: Failed to match run-step: Line: 7 Column 13: Too many parameters for FAILURE expected <= 0 got 1\n\
Line: 6 Column 9: Failed to match regular-step: Line: 6 Column 9: Unknown Property run\n\
Line: 7 Column 13: Too many parameters for FAILURE expected <= 0 got 1\n\
Line: 4 Column 5: Failed to match workflow-job: Line: 4 Column 5: Unknown Property runs-on\n\
Line: 5 Column 5: Unknown Property steps{STRICT_SUFFIX}"
        )
    );

    let error = workflow_error(&step_yaml("hashFiles()"), true);
    assert!(
        error.contains("Line: 7 Column 13: Missing parameters for hashFiles expected >= 1 got 0")
    );

    let error = workflow_error(&job_yaml("contains('a')"), true);
    assert!(
        error.contains("Line: 5 Column 9: Missing parameters for contains expected >= 2 got 1")
    );

    let error = workflow_error(&job_yaml("format()"), true);
    assert!(error.contains("Line: 5 Column 9: Missing parameters for format expected >= 1 got 0"));

    let error = workflow_error(&step_yaml("bogusA() || unknownB"), true);
    assert!(error.contains(
        "Line: 7 Column 13: Unknown Function Call bogusA\nUnknown Variable Access unknownb"
    ));

    // Case-insensitive context variables.
    parse_workflow(&job_yaml("GITHUB.event_name == 'push'"), true)
        .expect("context variables match case-insensitively");
}

#[test]
fn expression_scanner_multiple_interpolations_and_errors() {
    let run_yaml = |run: &str| {
        format!(
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: {run}\n"
        )
    };

    let error = workflow_error(&run_yaml("echo ${{ github.ref }} ${{ bogus }}"), true);
    assert!(error.contains(
        "Line: 6 Column 9: Failed to match run-step: Line: 6 Column 14: Unknown Variable Access bogus\n"
    ));

    let error = workflow_error(&run_yaml("echo ${{ bogus1 }} ${{ bogus2 }}"), true);
    assert!(error.contains(
        "Line: 6 Column 14: Unknown Variable Access bogus1\nLine: 6 Column 14: Unknown Variable Access bogus2\n"
    ));

    let error = workflow_error(&run_yaml("echo ${{ github. }} ${{ github.ref }}"), true);
    assert!(error.contains(
        "Line: 6 Column 14: Failed to parse: unexpected end of input while parsing object property dereference like 'a.b' or array element dereference like 'a.*'. expecting \"IDENT\", \"*\"\n"
    ));
    // The valid second interpolation does not add another error: only the
    // run-step branch reports the parse failure.
    assert_eq!(error.matches("Failed to parse").count(), 1);
}

#[test]
fn insert_directive_context_gating() {
    let base = "\
jobs:
  a:
    runs-on: ubuntu-latest
    steps:
      - run: echo
";
    let root_insert = format!("\"${{{{ insert }}}}\": x\non: push\n{base}");
    assert_eq!(
        workflow_error(&root_insert, false),
        format!("Line: 1 Column 1: insert is not allowed here{LENIENT_SUFFIX}")
    );

    let env_insert = format!("on: push\nenv:\n  \"${{{{ insert }}}}\": x\n  A: '1'\n{base}");
    parse_workflow(&env_insert, false).expect("insert allowed where context exists");

    assert_eq!(
        action_error("\"${{ insert }}\": x\nname: x\nruns:\n  using: node20\n  main: index.js\n"),
        "Line: 1 Column 1: insert is not allowed here"
    );
    parse_action(
        "name: x\nruns:\n  using: docker\n  image: alpine\n  env:\n    \"${{ insert }}\": x\n    A: b\n",
    )
    .expect("action container env has inputs context and allows insert");
}

#[test]
fn action_schema_validation_cases() {
    assert_eq!(
        action_error(
            "name: x\ninputs:\n  a:\n    default: ${{ inputs.b }}\nruns:\n  using: node20\n  main: index.js\n"
        ),
        "Line: 4 Column 14: Unknown Variable Access inputs"
    );
    assert!(action_error(
        "name: x\nruns:\n  using: composite\n  pre-if: always()\n  steps:\n    - run: echo\n      shell: bash\n"
    )
    .contains("Line: 4 Column 3: Unknown Property pre-if"));
    assert_eq!(
        action_error("name: x\ninputs: [a]\nruns:\n  using: node20\n  main: index.js\n"),
        "Line: 2 Column 9: Expected a mapping got sequence"
    );
    // Top-level and nested loose mappings accept arbitrary scalar-keyed data.
    parse_action(
        "name: x\nbranding:\n  color: blue\n  icon: check\nextra: 1\nruns:\n  using: node20\n  main: index.js\n",
    )
    .expect("loose action mappings");
}

#[test]
fn line_column_positions_match_go() {
    let flow = "on: push\njobs: {a: {runs-on: ubuntu-latest, extra: x}}\n";
    let error = workflow_error(flow, false);
    assert_eq!(
        error,
        format!(
            "Line: 2 Column 11: Failed to match job-factory: Line: 2 Column 36: Unknown Property extra\n\
Line: 2 Column 11: Failed to match workflow-job: Line: 2 Column 12: Unknown Property runs-on\n\
Line: 2 Column 36: Unknown Property extra{LENIENT_SUFFIX}"
        )
    );

    let block_job = "\
on: push
jobs:
  a:
    runs-on: ubuntu-latest
    extra: 1
    steps:
      - run: echo
";
    let error = workflow_error(block_job, false);
    assert!(error.starts_with(
        "Line: 4 Column 5: Failed to match job-factory: Line: 5 Column 5: Unknown Property extra\n"
    ));
}

#[test]
fn go_oracle_differential_cases() {
    // Workflow cases (8 invalid inputs) captured from `model.ReadWorkflow`.
    let workflow_cases: Vec<(&str, &str, bool, String)> = vec![
        (
            "unknown root property",
            "name: x\non: push\nextra: value\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            false,
            "Line: 3 Column 1: Unknown Property extra".to_owned() + LENIENT_SUFFIX,
        ),
        (
            "unknown job property",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    extra: value\n    steps:\n      - run: echo\n",
            false,
            "Line: 4 Column 5: Failed to match job-factory: Line: 5 Column 5: Unknown Property extra\nLine: 4 Column 5: Failed to match workflow-job: Line: 4 Column 5: Unknown Property runs-on\nLine: 5 Column 5: Unknown Property extra\nLine: 6 Column 5: Unknown Property steps".to_owned() + LENIENT_SUFFIX,
        ),
        (
            "unknown step property",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n        extra: value\n",
            false,
            "Line: 4 Column 5: Failed to match job-factory: Line: 6 Column 9: Failed to match run-step: Line: 7 Column 9: Unknown Property extra\nLine: 6 Column 9: Failed to match regular-step: Line: 6 Column 9: Unknown Property run\nLine: 7 Column 9: Unknown Property extra\nLine: 4 Column 5: Failed to match workflow-job: Line: 4 Column 5: Unknown Property runs-on\nLine: 5 Column 5: Unknown Property steps".to_owned() + LENIENT_SUFFIX,
        ),
        (
            "bad jobs type",
            "on: push\njobs: oops\n",
            false,
            "Line: 2 Column 7: Expected a mapping got scalar".to_owned() + LENIENT_SUFFIX,
        ),
        (
            "bad job if variable",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    if: foo.bar\n    steps:\n      - run: echo\n",
            true,
            "Line: 4 Column 5: Failed to match job-factory: Line: 5 Column 9: Unknown Variable Access foo\nLine: 4 Column 5: Failed to match workflow-job: Line: 4 Column 5: Unknown Property runs-on\nLine: 5 Column 9: Unknown Variable Access foo\nLine: 6 Column 5: Unknown Property steps".to_owned() + STRICT_SUFFIX,
        ),
        (
            "timeout-minutes decode error",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    timeout-minutes: abc\n    steps:\n      - run: echo\n",
            false,
            "Line: 4 Column 5: Failed to match job-factory: yaml: unmarshal errors:\n  line 5: cannot unmarshal !!str `abc` into float64\nLine: 4 Column 5: Failed to match workflow-job: Line: 4 Column 5: Unknown Property runs-on\nLine: 5 Column 5: Unknown Property timeout-minutes\nLine: 6 Column 5: Unknown Property steps".to_owned() + LENIENT_SUFFIX,
        ),
        (
            "invalid event strict",
            "on: push2\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            true,
            // The strict event one-of produces a long chain; verify its
            // distinctive tail plus the strict suffix.
            String::new(),
        ),
        (
            "insert directive",
            "\"${{ insert }}\": x\non: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
            false,
            "Line: 1 Column 1: insert is not allowed here".to_owned() + LENIENT_SUFFIX,
        ),
    ];
    for (name, yaml, strict, expected) in workflow_cases {
        let actual = workflow_error(yaml, strict);
        if expected.is_empty() {
            assert!(
                actual.contains("Failed to match on-string-strict"),
                "{name}: {actual}"
            );
            assert!(
                actual.contains("Expected push got push2"),
                "{name}: {actual}"
            );
            assert!(
                actual.contains("Failed to match on-mapping-strict"),
                "{name}: {actual}"
            );
            assert!(actual.ends_with(STRICT_SUFFIX), "{name}");
        } else {
            assert_eq!(actual, expected, "{name}");
        }
    }
    // Non-strict accepts unknown string events like Go.
    parse_workflow(
        "on: push2\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
        false,
    )
    .expect("lenient on allows arbitrary event string");

    // Action cases (4 invalid inputs) captured from `model.ReadAction`.
    let action_cases: Vec<(&str, &str, &str)> = vec![
        (
            "bad runs type",
            "name: x\nruns: oops\n",
            "Line: 2 Column 7: Failed to match container-runs: Line: 2 Column 7: Expected a mapping got scalar\nLine: 2 Column 7: Failed to match node-runs: Line: 2 Column 7: Expected a mapping got scalar\nLine: 2 Column 7: Failed to match plugin-runs: Line: 2 Column 7: Expected a mapping got scalar\nLine: 2 Column 7: Failed to match composite-runs: Line: 2 Column 7: Expected a mapping got scalar",
        ),
        (
            "bad inputs type",
            "name: x\ninputs: [a]\nruns:\n  using: node20\n  main: index.js\n",
            "Line: 2 Column 9: Expected a mapping got sequence",
        ),
        (
            "unknown output property",
            "name: x\noutputs:\n  answer:\n    description: d\n    extra: y\nruns:\n  using: node20\n  main: index.js\n",
            "Line: 5 Column 5: Unknown Property extra",
        ),
        (
            "unknown input variable",
            "name: x\ninputs:\n  a:\n    default: ${{ inputs.b }}\nruns:\n  using: node20\n  main: index.js\n",
            "Line: 4 Column 14: Unknown Variable Access inputs",
        ),
    ];
    for (name, yaml, expected) in action_cases {
        assert_eq!(action_error(yaml), expected, "{name}");
    }
}

#[test]
fn empty_input_reports_eof_like_go() {
    assert_eq!(parse_workflow("", false).unwrap_err().to_string(), "EOF");
    assert_eq!(
        parse_workflow("   \n", true).unwrap_err().to_string(),
        "EOF"
    );
    assert_eq!(parse_action("").unwrap_err().to_string(), "EOF");
}

#[test]
fn schema_public_text_api() {
    let workflow_schema = Schema::workflow().expect("workflow schema");
    let error = workflow_schema
        .validate_workflow("on: push\njobs: oops\n", false)
        .expect_err("bad jobs type");
    assert_eq!(
        error.message(),
        "Line: 2 Column 7: Expected a mapping got scalar"
    );
    assert!(workflow_schema.validate_workflow("on: [", false).is_err());

    let action_schema = Schema::action().expect("action schema");
    action_schema
        .validate_action("name: x\nruns:\n  using: node20\n  main: index.js\n")
        .expect("valid action");
    assert!(action_schema.validate_action("runs: oops\n").is_err());
}
