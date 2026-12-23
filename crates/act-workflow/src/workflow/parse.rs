//! Decoding of [`RawValue`] trees into workflow model types.
//!
//! Mirrors the decode helpers in `pkg/model/workflow.go @9ae6f10`
//! (`nodeAsStringSlice`, `environment`, `Job.Container`, etc.) while keeping
//! strict unknown-field enforcement separate from the future S04 schema pass.

use super::{
    Concurrency, ContainerSpec, Defaults, Environment, Job, Permissions, RunDefaults, Step,
    Strategy, Workflow, WorkflowCall, WorkflowCallInput, WorkflowCallOutput, WorkflowDispatch,
    WorkflowDispatchInput, WorkflowError, scalar_text,
};
use crate::yaml::{RawValue, parse_yaml};
use std::collections::BTreeMap;

const WORKFLOW_FIELDS: &[&str] = &[
    "name",
    "run-name",
    "on",
    "env",
    "defaults",
    "jobs",
    "permissions",
    "concurrency",
    "description",
];
const JOB_FIELDS: &[&str] = &[
    "name",
    "needs",
    "runs-on",
    "env",
    "if",
    "steps",
    "timeout-minutes",
    "strategy",
    "container",
    "services",
    "defaults",
    "outputs",
    "uses",
    "with",
    "secrets",
    "permissions",
    "concurrency",
    "environment",
    "continue-on-error",
    "cancel-timeout-minutes",
];
const STEP_FIELDS: &[&str] = &[
    "id",
    "if",
    "name",
    "uses",
    "run",
    "working-directory",
    "shell",
    "env",
    "with",
    "continue-on-error",
    "timeout-minutes",
];
const STRATEGY_FIELDS: &[&str] = &["fail-fast", "max-parallel", "matrix"];
const DEFAULTS_FIELDS: &[&str] = &["run"];
const RUN_DEFAULTS_FIELDS: &[&str] = &["shell", "working-directory"];
const CONTAINER_FIELDS: &[&str] = &["image", "env", "ports", "volumes", "options", "credentials"];
const CONTAINER_CREDENTIAL_FIELDS: &[&str] = &["username", "password"];
const DISPATCH_INPUT_FIELDS: &[&str] = &["description", "required", "default", "type", "options"];
const CALL_INPUT_FIELDS: &[&str] = &["description", "required", "default", "type"];
const CALL_OUTPUT_FIELDS: &[&str] = &["description", "value"];
const CONCURRENCY_FIELDS: &[&str] = &["group", "cancel-in-progress"];
const ENVIRONMENT_FIELDS: &[&str] = &["name", "url"];

const EVENT_NAMES: &[&str] = &[
    "branch_protection_rule",
    "check_run",
    "check_suite",
    "create",
    "delete",
    "deployment",
    "deployment_status",
    "discussion",
    "discussion_comment",
    "fork",
    "gollum",
    "issue_comment",
    "issues",
    "label",
    "merge_group",
    "milestone",
    "page_build",
    "project",
    "project_card",
    "project_column",
    "public",
    "pull_request",
    "pull_request_comment",
    "pull_request_review",
    "pull_request_review_comment",
    "pull_request_target",
    "push",
    "registry_package",
    "release",
    "repository_dispatch",
    "schedule",
    "status",
    "watch",
    "workflow_call",
    "workflow_dispatch",
    "workflow_run",
];

// Mirrors pkg/model/workflow.go:714 @9ae6f10: ReadWorkflow chooses the strict
// decoder path; S03 folds strict field/event checks into one pure function.
pub(crate) fn parse_workflow_impl(input: &str, strict: bool) -> Result<Workflow, WorkflowError> {
    let value = parse_yaml(input)?;
    let entries = expect_mapping(&value, "workflow")?;
    check_known(entries, WORKFLOW_FIELDS, strict, "workflow")?;

    let raw_on = get(entries, "on").cloned().unwrap_or(RawValue::Null);
    if strict {
        validate_strict_events(&raw_on)?;
    }
    let name = opt_string(entries, "name", "workflow")?;
    let run_name = opt_string(entries, "run-name", "workflow")?;
    let env = match get(entries, "env") {
        Some(value) => decode_string_map(value, "env")?,
        None => BTreeMap::new(),
    };
    let defaults = match get(entries, "defaults") {
        Some(value) => decode_defaults(value, strict)?,
        None => Defaults::default(),
    };
    let permissions = match get(entries, "permissions") {
        Some(value) => decode_permissions(value)?,
        None => None,
    };
    let concurrency = match get(entries, "concurrency") {
        Some(value) => decode_concurrency(value, strict)?,
        None => None,
    };

    let mut jobs = BTreeMap::new();
    match get(entries, "jobs") {
        None | Some(RawValue::Null) => {}
        Some(RawValue::Mapping(job_entries)) => {
            for (job_id, job_value) in job_entries {
                let job = decode_job(job_value, strict)?;
                jobs.insert(job_id.clone(), job);
            }
        }
        Some(_) => return Err(expected("jobs", "a mapping")),
    }

    let workflow = Workflow {
        file: String::new(),
        name,
        raw_on,
        env,
        jobs,
        defaults,
        run_name,
        permissions,
        concurrency,
    };
    workflow.validate_job_names()?;
    Ok(workflow)
}

fn validate_strict_events(raw_on: &RawValue) -> Result<(), WorkflowError> {
    match raw_on {
        RawValue::Null => Ok(()),
        RawValue::String(event) => check_event(event),
        RawValue::Bool(flag) => check_event(&flag.to_string()),
        RawValue::Number(number) => check_event(number),
        RawValue::Sequence(items) => {
            for item in items {
                match scalar_text(item) {
                    Some(event) => check_event(&event)?,
                    None => {
                        return Err(WorkflowError::UnknownEvent {
                            event: "<non-scalar>".to_owned(),
                        });
                    }
                }
            }
            Ok(())
        }
        RawValue::Mapping(entries) => {
            for (key, _) in entries {
                check_event(key)?;
            }
            Ok(())
        }
    }
}

fn check_event(event: &str) -> Result<(), WorkflowError> {
    if EVENT_NAMES.contains(&event) {
        Ok(())
    } else {
        Err(WorkflowError::UnknownEvent {
            event: event.to_owned(),
        })
    }
}

fn decode_job(value: &RawValue, strict: bool) -> Result<Job, WorkflowError> {
    let entries = expect_mapping(value, "job")?;
    check_known(entries, JOB_FIELDS, strict, "job")?;

    let raw_runs_on = get(entries, "runs-on").cloned().unwrap_or(RawValue::Null);
    if strict {
        validate_runs_on_strict(&raw_runs_on)?;
    }
    let env = get(entries, "env").cloned().unwrap_or(RawValue::Null);
    if !env.is_null() {
        decode_string_map(&env, "env")?;
    }
    let raw_container = get(entries, "container").cloned().unwrap_or(RawValue::Null);
    if strict && let RawValue::Mapping(container_entries) = &raw_container {
        check_known(container_entries, CONTAINER_FIELDS, true, "container")?;
        validate_credentials_strict(container_entries)?;
    }

    let steps = decode_steps(get(entries, "steps"), strict)?;
    let services = match get(entries, "services") {
        None | Some(RawValue::Null) => BTreeMap::new(),
        Some(RawValue::Mapping(service_entries)) => {
            let mut map = BTreeMap::new();
            for (name, service) in service_entries {
                if matches!(service, RawValue::Null | RawValue::Sequence(_)) {
                    return Err(expected("services", "a container string or mapping"));
                }
                let spec = decode_container(service, strict)?;
                map.insert(name.clone(), spec);
            }
            map
        }
        Some(_) => return Err(expected("services", "a mapping")),
    };
    let strategy = match get(entries, "strategy") {
        None | Some(RawValue::Null) => None,
        Some(value) => Some(decode_strategy(value, strict)?),
    };
    let defaults = match get(entries, "defaults") {
        None | Some(RawValue::Null) => Defaults::default(),
        Some(value) => decode_defaults(value, strict)?,
    };
    let outputs = match get(entries, "outputs") {
        None | Some(RawValue::Null) => BTreeMap::new(),
        Some(value) => decode_string_map(value, "outputs")?,
    };
    let with = match get(entries, "with") {
        None | Some(RawValue::Null) => BTreeMap::new(),
        Some(RawValue::Mapping(with_entries)) => with_entries.iter().cloned().collect(),
        Some(_) => return Err(expected("with", "a mapping")),
    };
    let permissions = match get(entries, "permissions") {
        Some(value) => decode_permissions(value)?,
        None => None,
    };
    let concurrency = match get(entries, "concurrency") {
        Some(value) => decode_concurrency(value, strict)?,
        None => None,
    };
    let environment = match get(entries, "environment") {
        Some(value) => decode_environment(value, strict)?,
        None => None,
    };

    Ok(Job {
        name: opt_string(entries, "name", "job")?,
        raw_needs: get(entries, "needs").cloned().unwrap_or(RawValue::Null),
        raw_runs_on,
        env,
        if_condition: get(entries, "if").cloned().unwrap_or(RawValue::Null),
        steps,
        timeout_minutes: opt_string(entries, "timeout-minutes", "job")?,
        services,
        strategy,
        raw_container,
        defaults,
        outputs,
        uses: opt_string(entries, "uses", "job")?,
        with,
        raw_secrets: get(entries, "secrets").cloned().unwrap_or(RawValue::Null),
        result: String::new(),
        permissions,
        concurrency,
        environment,
        continue_on_error: get(entries, "continue-on-error").cloned(),
    })
}

fn validate_runs_on_strict(raw_runs_on: &RawValue) -> Result<(), WorkflowError> {
    if let RawValue::Mapping(entries) = raw_runs_on {
        check_known(entries, &["group", "labels"], true, "runs-on")?;
    }
    Ok(())
}

fn validate_credentials_strict(
    container_entries: &[(String, RawValue)],
) -> Result<(), WorkflowError> {
    if let Some(RawValue::Mapping(credentials)) = get(container_entries, "credentials") {
        check_known(
            credentials,
            CONTAINER_CREDENTIAL_FIELDS,
            true,
            "credentials",
        )?;
    }
    Ok(())
}

fn decode_steps(value: Option<&RawValue>, strict: bool) -> Result<Vec<Step>, WorkflowError> {
    match value {
        None | Some(RawValue::Null) => Ok(Vec::new()),
        Some(RawValue::Sequence(items)) => {
            items.iter().map(|item| decode_step(item, strict)).collect()
        }
        Some(_) => Err(expected("steps", "a sequence")),
    }
}

pub(crate) fn decode_step(value: &RawValue, strict: bool) -> Result<Step, WorkflowError> {
    let entries = expect_mapping(value, "step")?;
    check_known(entries, STEP_FIELDS, strict, "step")?;

    let has_run = entries.iter().any(|(key, _)| key == "run");
    let has_uses = entries.iter().any(|(key, _)| key == "uses");
    if has_run == has_uses {
        return Err(WorkflowError::InvalidStep);
    }
    let env = get(entries, "env").cloned().unwrap_or(RawValue::Null);
    if !env.is_null() {
        decode_string_map(&env, "env")?;
    }
    let with = match get(entries, "with") {
        None | Some(RawValue::Null) => BTreeMap::new(),
        Some(value) => decode_string_map(value, "with")?,
    };

    Ok(Step {
        id: opt_string(entries, "id", "step")?,
        if_condition: get(entries, "if").cloned().unwrap_or(RawValue::Null),
        name: opt_string(entries, "name", "step")?,
        uses: opt_string(entries, "uses", "step")?,
        run: opt_string(entries, "run", "step")?,
        working_directory: opt_string(entries, "working-directory", "step")?,
        workflow_shell: String::new(),
        shell: opt_string(entries, "shell", "step")?,
        env,
        with,
        raw_continue_on_error: opt_string(entries, "continue-on-error", "step")?,
        timeout_minutes: opt_string(entries, "timeout-minutes", "step")?,
    })
}

fn decode_strategy(value: &RawValue, strict: bool) -> Result<Strategy, WorkflowError> {
    let entries = expect_mapping(value, "strategy")?;
    check_known(entries, STRATEGY_FIELDS, strict, "strategy")?;
    Ok(Strategy {
        fail_fast: false,
        max_parallel: 0,
        fail_fast_string: opt_string(entries, "fail-fast", "strategy")?,
        max_parallel_string: opt_string(entries, "max-parallel", "strategy")?,
        raw_matrix: get(entries, "matrix").cloned().unwrap_or(RawValue::Null),
    })
}

pub(crate) fn decode_strategy_matrix(
    raw_matrix: &RawValue,
) -> Option<BTreeMap<String, Vec<RawValue>>> {
    let RawValue::Mapping(entries) = raw_matrix else {
        return None;
    };
    let mut map = BTreeMap::new();
    for (key, value) in entries {
        let RawValue::Sequence(items) = value else {
            return None;
        };
        map.insert(key.clone(), items.clone());
    }
    Some(map)
}

fn decode_defaults(value: &RawValue, strict: bool) -> Result<Defaults, WorkflowError> {
    let entries = expect_mapping(value, "defaults")?;
    check_known(entries, DEFAULTS_FIELDS, strict, "defaults")?;
    let run = match get(entries, "run") {
        None | Some(RawValue::Null) => RunDefaults::default(),
        Some(value) => {
            let run_entries = expect_mapping(value, "defaults.run")?;
            check_known(run_entries, RUN_DEFAULTS_FIELDS, strict, "defaults.run")?;
            RunDefaults {
                shell: opt_string(run_entries, "shell", "defaults.run")?,
                working_directory: opt_string(run_entries, "working-directory", "defaults.run")?,
            }
        }
    };
    Ok(Defaults { run })
}

pub(crate) fn decode_container_lenient(value: &RawValue) -> Option<ContainerSpec> {
    decode_container(value, false).ok()
}

fn decode_container(value: &RawValue, strict: bool) -> Result<ContainerSpec, WorkflowError> {
    match value {
        RawValue::String(image) => Ok(ContainerSpec {
            image: image.clone(),
            ..ContainerSpec::default()
        }),
        RawValue::Bool(flag) => Ok(ContainerSpec {
            image: flag.to_string(),
            ..ContainerSpec::default()
        }),
        RawValue::Number(number) => Ok(ContainerSpec {
            image: number.clone(),
            ..ContainerSpec::default()
        }),
        RawValue::Null => Ok(ContainerSpec::default()),
        RawValue::Sequence(_) => Err(expected("container", "a string or mapping")),
        RawValue::Mapping(entries) => {
            check_known(entries, CONTAINER_FIELDS, strict, "container")?;
            validate_credentials_strict(entries)?;
            let env = match get(entries, "env") {
                None | Some(RawValue::Null) => BTreeMap::new(),
                Some(value) => decode_string_map(value, "container.env")?,
            };
            let ports = match get(entries, "ports") {
                None | Some(RawValue::Null) => Vec::new(),
                Some(value) => decode_string_list(value, "container.ports")?,
            };
            let volumes = match get(entries, "volumes") {
                None | Some(RawValue::Null) => Vec::new(),
                Some(value) => decode_string_list(value, "container.volumes")?,
            };
            let credentials = match get(entries, "credentials") {
                None | Some(RawValue::Null) => BTreeMap::new(),
                Some(value) => decode_string_map(value, "container.credentials")?,
            };
            Ok(ContainerSpec {
                image: opt_string(entries, "image", "container")?,
                env,
                ports,
                volumes,
                options: opt_string(entries, "options", "container")?,
                credentials,
                ..ContainerSpec::default()
            })
        }
    }
}

fn decode_permissions(value: &RawValue) -> Result<Option<Permissions>, WorkflowError> {
    match value {
        RawValue::Null => Ok(None),
        RawValue::Mapping(entries) => {
            let mut scopes = BTreeMap::new();
            for (key, level) in entries {
                scopes.insert(key.clone(), scalar_to_string(level, "permissions")?);
            }
            Ok(Some(Permissions::Scopes(scopes)))
        }
        RawValue::Sequence(_) => Err(expected("permissions", "a string or mapping")),
        other => Ok(Some(Permissions::Shorthand(scalar_to_string(
            other,
            "permissions",
        )?))),
    }
}

fn decode_concurrency(
    value: &RawValue,
    strict: bool,
) -> Result<Option<Concurrency>, WorkflowError> {
    match value {
        RawValue::Null => Ok(None),
        RawValue::Mapping(entries) => {
            check_known(entries, CONCURRENCY_FIELDS, strict, "concurrency")?;
            Ok(Some(Concurrency {
                group: opt_string(entries, "group", "concurrency")?,
                cancel_in_progress: get(entries, "cancel-in-progress").cloned(),
            }))
        }
        RawValue::Sequence(_) => Err(expected("concurrency", "a string or mapping")),
        other => Ok(Some(Concurrency {
            group: scalar_to_string(other, "concurrency")?,
            cancel_in_progress: None,
        })),
    }
}

fn decode_environment(
    value: &RawValue,
    strict: bool,
) -> Result<Option<Environment>, WorkflowError> {
    match value {
        RawValue::Null => Ok(None),
        RawValue::Mapping(entries) => {
            check_known(entries, ENVIRONMENT_FIELDS, strict, "environment")?;
            let url = match get(entries, "url") {
                None | Some(RawValue::Null) => None,
                Some(raw) => Some(scalar_to_string(raw, "environment.url")?),
            };
            Ok(Some(Environment {
                name: opt_string(entries, "name", "environment")?,
                url,
            }))
        }
        RawValue::Sequence(_) => Err(expected("environment", "a string or mapping")),
        other => Ok(Some(Environment {
            name: scalar_to_string(other, "environment")?,
            url: None,
        })),
    }
}

pub(crate) fn parse_workflow_dispatch(value: &RawValue) -> Option<WorkflowDispatch> {
    match value {
        RawValue::Null => Some(WorkflowDispatch::default()),
        RawValue::Mapping(entries) => {
            let inputs = match get(entries, "inputs") {
                None | Some(RawValue::Null) => BTreeMap::new(),
                Some(RawValue::Mapping(input_entries)) => {
                    let mut map = BTreeMap::new();
                    for (name, input) in input_entries {
                        map.insert(name.clone(), parse_dispatch_input(input).ok()?);
                    }
                    map
                }
                Some(_) => return None,
            };
            Some(WorkflowDispatch { inputs })
        }
        _ => None,
    }
}

fn parse_dispatch_input(value: &RawValue) -> Result<WorkflowDispatchInput, WorkflowError> {
    let entries = expect_mapping(value, "workflow_dispatch input")?;
    let _ = check_known(
        entries,
        DISPATCH_INPUT_FIELDS,
        false,
        "workflow_dispatch input",
    );
    let required = match get(entries, "required") {
        None | Some(RawValue::Null) => false,
        Some(raw) => decode_bool(raw, "required")?,
    };
    let options = match get(entries, "options") {
        None | Some(RawValue::Null) => Vec::new(),
        Some(raw) => decode_string_list(raw, "options")?,
    };
    Ok(WorkflowDispatchInput {
        description: opt_string(entries, "description", "workflow_dispatch input")?,
        required,
        default: opt_string(entries, "default", "workflow_dispatch input")?,
        input_type: opt_string(entries, "type", "workflow_dispatch input")?,
        options,
    })
}

pub(crate) fn parse_workflow_call(value: &RawValue) -> Result<WorkflowCall, WorkflowError> {
    match value {
        RawValue::Null => Ok(WorkflowCall::default()),
        RawValue::Mapping(entries) => {
            let mut inputs = BTreeMap::new();
            if let Some(RawValue::Mapping(input_entries)) = get(entries, "inputs") {
                for (name, input) in input_entries {
                    let input_entries = expect_mapping(input, "workflow_call input")?;
                    let _ = check_known(
                        input_entries,
                        CALL_INPUT_FIELDS,
                        false,
                        "workflow_call input",
                    );
                    let required = match get(input_entries, "required") {
                        None | Some(RawValue::Null) => false,
                        Some(raw) => decode_bool(raw, "required")?,
                    };
                    inputs.insert(
                        name.clone(),
                        WorkflowCallInput {
                            description: opt_string(
                                input_entries,
                                "description",
                                "workflow_call input",
                            )?,
                            required,
                            default: get(input_entries, "default")
                                .cloned()
                                .unwrap_or(RawValue::Null),
                            input_type: opt_string(input_entries, "type", "workflow_call input")?,
                        },
                    );
                }
            }
            let mut outputs = BTreeMap::new();
            if let Some(RawValue::Mapping(output_entries)) = get(entries, "outputs") {
                for (name, output) in output_entries {
                    let output_entries = expect_mapping(output, "workflow_call output")?;
                    let _ = check_known(
                        output_entries,
                        CALL_OUTPUT_FIELDS,
                        false,
                        "workflow_call output",
                    );
                    outputs.insert(
                        name.clone(),
                        WorkflowCallOutput {
                            description: opt_string(
                                output_entries,
                                "description",
                                "workflow_call output",
                            )?,
                            value: opt_string(output_entries, "value", "workflow_call output")?,
                        },
                    );
                }
            }
            Ok(WorkflowCall { inputs, outputs })
        }
        _ => Ok(WorkflowCall::default()),
    }
}

fn expect_mapping<'a>(
    value: &'a RawValue,
    field: &str,
) -> Result<&'a [(String, RawValue)], WorkflowError> {
    match value {
        RawValue::Mapping(entries) => Ok(entries),
        _ => Err(expected(field, "a mapping")),
    }
}

fn check_known(
    entries: &[(String, RawValue)],
    allowed: &[&str],
    strict: bool,
    context: &str,
) -> Result<(), WorkflowError> {
    if !strict {
        return Ok(());
    }
    for (key, _) in entries {
        if !allowed.contains(&key.as_str()) {
            return Err(WorkflowError::UnknownField {
                field: key.clone(),
                context: context.to_owned(),
            });
        }
    }
    Ok(())
}

fn get<'a>(entries: &'a [(String, RawValue)], key: &str) -> Option<&'a RawValue> {
    entries
        .iter()
        .find(|(candidate, _)| candidate == key)
        .map(|(_, value)| value)
}

pub(crate) fn expected(field: &str, expected: &'static str) -> WorkflowError {
    WorkflowError::Expected {
        field: field.to_owned(),
        expected,
    }
}

pub(crate) fn opt_string(
    entries: &[(String, RawValue)],
    key: &str,
    context: &str,
) -> Result<String, WorkflowError> {
    match get(entries, key) {
        None => Ok(String::new()),
        Some(value) => scalar_to_string(value, &format!("{context}.{key}")),
    }
}

pub(crate) fn scalar_to_string(value: &RawValue, field: &str) -> Result<String, WorkflowError> {
    scalar_text(value).ok_or_else(|| expected(field, "a scalar"))
}

fn decode_bool(value: &RawValue, field: &str) -> Result<bool, WorkflowError> {
    match value {
        RawValue::Bool(flag) => Ok(*flag),
        RawValue::String(text) => match text.as_str() {
            "true" | "True" | "TRUE" => Ok(true),
            "false" | "False" | "FALSE" => Ok(false),
            _ => Err(expected(field, "a boolean")),
        },
        RawValue::Null => Ok(false),
        _ => Err(expected(field, "a boolean")),
    }
}

pub(crate) fn decode_string_map(
    value: &RawValue,
    field: &str,
) -> Result<BTreeMap<String, String>, WorkflowError> {
    match value {
        RawValue::Null => Ok(BTreeMap::new()),
        RawValue::Mapping(entries) => {
            let mut map = BTreeMap::new();
            for (key, item) in entries {
                map.insert(key.clone(), scalar_to_string(item, field)?);
            }
            Ok(map)
        }
        _ => Err(expected(field, "a mapping")),
    }
}

fn decode_string_list(value: &RawValue, field: &str) -> Result<Vec<String>, WorkflowError> {
    match value {
        RawValue::Null => Ok(Vec::new()),
        RawValue::Sequence(items) => items
            .iter()
            .map(|item| scalar_to_string(item, field))
            .collect(),
        _ => Err(expected(field, "a sequence")),
    }
}
