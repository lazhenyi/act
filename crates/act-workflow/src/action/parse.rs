//! Decoding of [`RawValue`] trees into action model types.

use super::{Action, ActionError, ActionRuns, ActionRunsUsing, Branding, Input, Output};
use crate::schema::Schema;
use crate::workflow::WorkflowError;
use crate::workflow::decode_step;
use crate::workflow::parse_helpers::{decode_string_map, scalar_to_string};
use crate::yaml::{RawValue, parse_ast, resolve_aliases, value_from_ast};
use std::collections::BTreeMap;

// Mirrors pkg/model/action.go:102-117 @9ae6f10: validate `action-root` before
// decoding (aliases stay unresolved during schema validation in Go), then
// fill pre-if/post-if with "always()" when absent.
pub(crate) fn parse_action_impl(input: &str) -> Result<Action, ActionError> {
    let (ast, root) = parse_ast(input)?;
    let schema = Schema::action()?;
    if let Err(error) = schema.validate_action_ast(&ast, root) {
        return Err(ActionError::Schema(error));
    }
    resolve_aliases(&ast, root)?;
    let value = value_from_ast(&ast, root)?;
    let entries = expect_mapping(&value, "action")?;

    let inputs = match get(entries, "inputs") {
        None | Some(RawValue::Null) => BTreeMap::new(),
        Some(RawValue::Mapping(input_entries)) => {
            let mut map = BTreeMap::new();
            for (name, raw) in input_entries {
                let input_entries = expect_mapping(raw, "input")?;
                let required = match get(input_entries, "required") {
                    None | Some(RawValue::Null) => false,
                    Some(raw_flag) => decode_bool(raw_flag, "required")?,
                };
                map.insert(
                    name.clone(),
                    Input {
                        description: opt_string(input_entries, "description", "input")?,
                        required,
                        default: opt_string(input_entries, "default", "input")?,
                    },
                );
            }
            map
        }
        Some(_) => return Err(expected("inputs", "a mapping")),
    };

    let outputs = match get(entries, "outputs") {
        None | Some(RawValue::Null) => BTreeMap::new(),
        Some(RawValue::Mapping(output_entries)) => {
            let mut map = BTreeMap::new();
            for (name, raw) in output_entries {
                let output_entries = expect_mapping(raw, "output")?;
                map.insert(
                    name.clone(),
                    Output {
                        description: opt_string(output_entries, "description", "output")?,
                        value: opt_string(output_entries, "value", "output")?,
                    },
                );
            }
            map
        }
        Some(_) => return Err(expected("outputs", "a mapping")),
    };

    let runs_value = get(entries, "runs").ok_or_else(|| expected("runs", "a mapping"))?;
    let runs = decode_runs(runs_value)?;

    let branding = match get(entries, "branding") {
        None | Some(RawValue::Null) => Branding::default(),
        Some(value) => {
            let branding_entries = expect_mapping(value, "branding")?;
            Branding {
                color: opt_string(branding_entries, "color", "branding")?,
                icon: opt_string(branding_entries, "icon", "branding")?,
            }
        }
    };

    Ok(Action {
        name: opt_string(entries, "name", "action")?,
        author: opt_string(entries, "author", "action")?,
        description: opt_string(entries, "description", "action")?,
        inputs,
        outputs,
        runs,
        branding,
    })
}

fn decode_runs(value: &RawValue) -> Result<ActionRuns, ActionError> {
    let entries = expect_mapping(value, "runs")?;
    let using_raw = get(entries, "using").ok_or(ActionError::MissingRunsUsing)?;
    let using_text = scalar_to_string(using_raw, "runs.using").map_err(map_workflow_error)?;
    let using = ActionRunsUsing::parse(&using_text)?;

    let env = match get(entries, "env") {
        None | Some(RawValue::Null) => BTreeMap::new(),
        Some(raw) => decode_string_map(raw, "runs.env").map_err(map_workflow_error)?,
    };
    let args = match get(entries, "args") {
        None | Some(RawValue::Null) => Vec::new(),
        Some(raw) => decode_string_list(raw, "runs.args").map_err(map_workflow_error)?,
    };
    let steps = match get(entries, "steps") {
        None | Some(RawValue::Null) => Vec::new(),
        Some(RawValue::Sequence(items)) => {
            let mut steps = Vec::with_capacity(items.len());
            for item in items {
                steps.push(decode_step(item).map_err(map_step_error)?);
            }
            steps
        }
        Some(_) => return Err(expected("runs.steps", "a sequence")),
    };

    let mut pre_if = opt_string(entries, "pre-if", "runs")?;
    let mut post_if = opt_string(entries, "post-if", "runs")?;
    if pre_if.is_empty() {
        pre_if = "always()".to_owned();
    }
    if post_if.is_empty() {
        post_if = "always()".to_owned();
    }

    Ok(ActionRuns {
        using,
        env,
        main: opt_string(entries, "main", "runs")?,
        pre: opt_string(entries, "pre", "runs")?,
        pre_if,
        post: opt_string(entries, "post", "runs")?,
        post_if,
        image: opt_string(entries, "image", "runs")?,
        pre_entrypoint: opt_string(entries, "pre-entrypoint", "runs")?,
        entrypoint: opt_string(entries, "entrypoint", "runs")?,
        post_entrypoint: opt_string(entries, "post-entrypoint", "runs")?,
        args,
        steps,
    })
}

fn expect_mapping<'a>(
    value: &'a RawValue,
    field: &str,
) -> Result<&'a [(String, RawValue)], ActionError> {
    match value {
        RawValue::Mapping(entries) => Ok(entries),
        _ => Err(expected(field, "a mapping")),
    }
}

fn get<'a>(entries: &'a [(String, RawValue)], key: &str) -> Option<&'a RawValue> {
    entries
        .iter()
        .find(|(candidate, _)| candidate == key)
        .map(|(_, value)| value)
}

fn expected(field: &str, expected: &'static str) -> ActionError {
    ActionError::Expected {
        field: field.to_owned(),
        expected,
    }
}

fn opt_string(
    entries: &[(String, RawValue)],
    key: &str,
    context: &str,
) -> Result<String, ActionError> {
    match get(entries, key) {
        None => Ok(String::new()),
        Some(value) => {
            scalar_to_string(value, &format!("{context}.{key}")).map_err(map_workflow_error)
        }
    }
}

fn decode_bool(value: &RawValue, field: &str) -> Result<bool, ActionError> {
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

fn decode_string_list(value: &RawValue, field: &str) -> Result<Vec<String>, WorkflowError> {
    match value {
        RawValue::Null => Ok(Vec::new()),
        RawValue::Sequence(items) => items
            .iter()
            .map(|item| scalar_to_string(item, field))
            .collect(),
        _ => Err(WorkflowError::Expected {
            field: field.to_owned(),
            expected: "a sequence",
        }),
    }
}

fn map_step_error(error: WorkflowError) -> ActionError {
    match error {
        WorkflowError::InvalidStep => ActionError::InvalidStep,
        WorkflowError::Expected { field, expected } => ActionError::Expected { field, expected },
        other => ActionError::Message(other.to_string()),
    }
}

fn map_workflow_error(error: WorkflowError) -> ActionError {
    match error {
        WorkflowError::Expected { field, expected } => ActionError::Expected { field, expected },
        other => ActionError::Message(other.to_string()),
    }
}
