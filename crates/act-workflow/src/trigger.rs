//! Pure evaluation of workflow `on` filters.
//!
//! The planner receives trigger facts explicitly so this crate never reads
//! event files, git, or the filesystem. Path and ref filters reuse
//! [`crate::workflow_pattern`] for glob semantics.
use crate::workflow::Workflow;
use crate::workflow_pattern::{
    EmptyTraceWriter, WorkflowPattern, compile_patterns, filter as ignored, skip,
};
use crate::yaml::RawValue;
/// Whether the triggering ref is a branch, tag, or neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    /// `refs/heads/*`.
    Branch,
    /// `refs/tags/*`.
    Tag,
    /// Any other ref or an unknown ref.
    Other,
}
/// Facts used to evaluate a workflow's `on.<event>` filters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriggerContext {
    /// Event name matched against workflow `on` keys.
    pub event_name: String,
    /// Classification of the triggering ref, when known.
    pub ref_kind: Option<RefKind>,
    /// Branch or tag name without the `refs/...` prefix, when known.
    pub ref_name: Option<String>,
    /// Event activity type (`actions`, `types`), when present in the payload.
    pub event_type: Option<String>,
    /// Files changed by the event, when they can be determined.
    pub changed_files: Option<Vec<String>>,
}
/// Reason a workflow filter could not be evaluated.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TriggerFilterError {
    /// A branch/tag filter needs ref information that was not supplied.
    #[error("cannot evaluate {filter} filter for `{event}` without a known ref")]
    MissingRef {
        /// Event whose configuration contains the filter.
        event: String,
        /// Filter key such as `branches`.
        filter: &'static str,
    },
    /// A `types` filter needs the event payload's activity type.
    #[error("cannot evaluate `types` for `{event}` without the event activity type")]
    MissingEventType {
        /// Event whose configuration contains the filter.
        event: String,
    },
    /// A `paths` filter needs the changed-file list.
    #[error("cannot evaluate `paths` for `{event}` without changed files")]
    MissingChangedFiles {
        /// Event whose configuration contains the filter.
        event: String,
    },
    /// A glob pattern failed to compile.
    #[error("invalid {filter} pattern for `{event}`: {message}")]
    InvalidPattern {
        /// Event whose configuration contains the filter.
        event: String,
        /// Filter key containing the invalid pattern.
        filter: &'static str,
        /// Underlying pattern error text.
        message: String,
    },
}
/// Evaluates all configured filters for one workflow and event.
///
/// # Errors
///
/// Returns [`TriggerFilterError`] when a filter is present but the required
/// trigger fact is unavailable, or when a glob is invalid. Missing information
/// is never treated as an empty match.
pub fn workflow_matches(
    workflow: &Workflow,
    context: &TriggerContext,
) -> Result<bool, TriggerFilterError> {
    let Some(config) = workflow.on_event(&context.event_name) else {
        return Ok(workflow
            .on()
            .iter()
            .any(|event| event == &context.event_name));
    };
    let RawValue::Mapping(entries) = config else {
        return Ok(true);
    };
    let event = context.event_name.clone();
    if let Some(types) = string_list(entries, "types") {
        let Some(actual) = context.event_type.as_deref() else {
            return Err(TriggerFilterError::MissingEventType { event });
        };
        if !types.iter().any(|value| value == actual) {
            return Ok(false);
        }
    }
    let branches = string_list(entries, "branches");
    let branches_ignore = string_list(entries, "branches-ignore");
    let tags = string_list(entries, "tags");
    let tags_ignore = string_list(entries, "tags-ignore");
    if branches.is_some() || branches_ignore.is_some() {
        match context.ref_kind {
            None => {
                return Err(TriggerFilterError::MissingRef {
                    event: event.clone(),
                    filter: "branches",
                });
            }
            Some(RefKind::Branch) => {
                let ref_name =
                    context
                        .ref_name
                        .as_deref()
                        .ok_or_else(|| TriggerFilterError::MissingRef {
                            event: event.clone(),
                            filter: "branches",
                        })?;
                if !ref_matches(
                    ref_name,
                    branches.as_deref(),
                    branches_ignore.as_deref(),
                    &event,
                )? {
                    return Ok(false);
                }
            }
            Some(RefKind::Tag | RefKind::Other) => return Ok(false),
        }
    }
    if tags.is_some() || tags_ignore.is_some() {
        match context.ref_kind {
            None => {
                return Err(TriggerFilterError::MissingRef {
                    event: event.clone(),
                    filter: "tags",
                });
            }
            Some(RefKind::Tag) => {
                let ref_name =
                    context
                        .ref_name
                        .as_deref()
                        .ok_or_else(|| TriggerFilterError::MissingRef {
                            event: event.clone(),
                            filter: "tags",
                        })?;
                if !ref_matches(ref_name, tags.as_deref(), tags_ignore.as_deref(), &event)? {
                    return Ok(false);
                }
            }
            Some(RefKind::Branch | RefKind::Other) => return Ok(false),
        }
    }
    let paths = string_list(entries, "paths");
    let paths_ignore = string_list(entries, "paths-ignore");
    if (paths.is_some() || paths_ignore.is_some()) && context.ref_kind != Some(RefKind::Tag) {
        let Some(files) = context.changed_files.as_deref() else {
            return Err(TriggerFilterError::MissingChangedFiles { event });
        };
        if let Some(patterns) = paths.as_deref() {
            let compiled = compile(patterns, &event, "paths")?;
            if skip(&compiled, files, &EmptyTraceWriter) {
                return Ok(false);
            }
        }
        if let Some(patterns) = paths_ignore.as_deref() {
            let compiled = compile(patterns, &event, "paths-ignore")?;
            if ignored(&compiled, files, &EmptyTraceWriter) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn ref_matches(
    name: &str,
    include: Option<&[String]>,
    exclude: Option<&[String]>,
    event: &str,
) -> Result<bool, TriggerFilterError> {
    let input = [name.to_owned()];
    if let Some(patterns) = include {
        let compiled = compile(patterns, event, "branches/tags")?;
        if skip(&compiled, &input, &EmptyTraceWriter) {
            return Ok(false);
        }
    }
    if let Some(patterns) = exclude {
        let compiled = compile(patterns, event, "branches-ignore/tags-ignore")?;
        if ignored(&compiled, &input, &EmptyTraceWriter) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn compile(
    patterns: &[String],
    event: &str,
    filter_name: &'static str,
) -> Result<Vec<WorkflowPattern>, TriggerFilterError> {
    compile_patterns(patterns.iter().map(String::as_str)).map_err(|error| {
        TriggerFilterError::InvalidPattern {
            event: event.to_owned(),
            filter: filter_name,
            message: error.to_string(),
        }
    })
}

fn string_list(entries: &[(String, RawValue)], key: &str) -> Option<Vec<String>> {
    let (_, value) = entries.iter().find(|(name, _)| name == key)?;
    match value {
        RawValue::String(text) => Some(vec![text.clone()]),
        RawValue::Sequence(items) => Some(
            items
                .iter()
                .filter_map(|item| match item {
                    RawValue::String(text) => Some(text.clone()),
                    RawValue::Number(number) => Some(number.clone()),
                    _ => None,
                })
                .collect(),
        ),
        RawValue::Number(number) => Some(vec![number.clone()]),
        RawValue::Bool(flag) => Some(vec![flag.to_string()]),
        RawValue::Mapping(_) | RawValue::Null => None,
    }
}
