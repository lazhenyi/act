//! Workflow YAML model and pure parser.
//!
//! The types mirror `pkg/model/workflow.go` at `9ae6f10` and keep raw YAML
//! nodes wherever Go keeps `yaml.Node` or `interface{}`. Parsing is a pure
//! text-to-model operation: no file, environment, clock, or network access.
//! Schema validation ([`crate::schema`]) runs on the YAML AST before decoding,
//! matching Go `Workflow.UnmarshalYAML`.

mod parse;

use crate::yaml::{RawValue, YamlError};
use std::collections::BTreeMap;
use std::fmt;

pub(crate) use parse::decode_step;
pub(crate) mod parse_helpers {
    pub(crate) use super::parse::{decode_string_map, scalar_to_string};
}

/// Errors produced while parsing or validating a workflow document.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkflowError {
    /// Underlying YAML syntax, alias, or merge-key failure.
    #[error(transparent)]
    Yaml(#[from] YamlError),
    /// A field had a YAML shape the model cannot consume.
    #[error("expected {expected} for `{field}`")]
    Expected {
        /// Field or context name being decoded.
        field: String,
        /// Human-readable expectation such as `a mapping`.
        expected: &'static str,
    },
    /// Schema validation failed in lenient mode.
    ///
    /// The message mirrors Go's `errors.Join` output: the validator detail
    /// followed by the schema guidance suffix.
    #[error(
        "{detail}\nActions YAML Schema Validation Error detected:\nFor more information, see: https://nektosact.com/usage/schema.html"
    )]
    SchemaValidation {
        /// Validator error text before the guidance suffix.
        detail: String,
    },
    /// Schema validation failed in strict mode.
    #[error(
        "{detail}\nActions YAML Strict Schema Validation Error detected:\nFor more information, see: https://nektosact.com/usage/schema.html"
    )]
    StrictSchemaValidation {
        /// Validator error text before the guidance suffix.
        detail: String,
    },
    /// The embedded schema asset could not be decoded.
    #[error("{0}")]
    Schema(#[from] crate::schema::SchemaError),
    /// A job id does not satisfy GitHub's job-name grammar.
    #[error(
        "workflow is not valid. '{workflow_name}': Job name '{job_id}' is invalid. Names must start with a letter or '_' and contain only alphanumeric characters, '-', or '_'"
    )]
    InvalidJobName {
        /// Workflow display name used in the error message.
        workflow_name: String,
        /// Invalid job id.
        job_id: String,
    },
    /// A reusable-workflow `uses` path is neither local nor remote-valid.
    #[error(
        "`uses` key references invalid workflow path '{uses}'. Must start with './' if it's a local workflow, or must start with '<org>/<repo>/' and include an '@' if it's a remote workflow"
    )]
    InvalidReusableWorkflowPath {
        /// The offending `uses` value.
        uses: String,
    },
    /// A matrix `exclude` entry names a key absent from the matrix.
    #[error(
        "the workflow is not valid. Matrix exclude key \"{key}\" does not match any key within the matrix"
    )]
    InvalidMatrixExclude {
        /// Matrix key that did not exist.
        key: String,
    },
}

/// Parses a workflow YAML document into the model.
///
/// Mirrors `ReadWorkflow` from `pkg/model/workflow.go:714 @9ae6f10`. Job id
/// validation is intentionally not performed here; Go performs it in the
/// planner's `validateJobName` (`pkg/model/planner.go:186 @9ae6f10`), and the
/// planner stage calls [`Workflow::validate_job_names`] for that check.
///
/// # Errors
///
/// Returns [`WorkflowError`] when the YAML is malformed, has unresolved or
/// cyclic aliases, violates the workflow schema (`workflow-root` or
/// `workflow-root-strict`), or defines a step without exactly one of
/// `run`/`uses`.
pub fn parse_workflow(input: &str, strict: bool) -> Result<Workflow, WorkflowError> {
    parse::parse_workflow_impl(input, strict)
}

/// Workflow document root.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Workflow {
    /// Source file name; filled by callers that know the file.
    pub file: String,
    /// Workflow display name (`name`).
    pub name: String,
    /// Raw `on` trigger node preserving scalar, sequence, or mapping shape.
    pub raw_on: RawValue,
    /// Workflow-level environment variables (`env`).
    pub env: BTreeMap<String, String>,
    /// Jobs keyed by job id (`jobs`).
    pub jobs: BTreeMap<String, Job>,
    /// Workflow-level run defaults (`defaults`).
    pub defaults: Defaults,
    /// Run-name template (`run-name`).
    pub run_name: String,
    /// Optional top-level `permissions` block.
    pub permissions: Option<Permissions>,
    /// Optional workflow-level `concurrency` block.
    pub concurrency: Option<Concurrency>,
}

impl Workflow {
    /// Returns the workflow event names from `on`.
    ///
    /// Scalar and sequence forms yield their strings; the mapping form yields
    /// its keys. Missing or null `on` yields an empty list.
    #[must_use]
    pub fn on(&self) -> Vec<String> {
        match &self.raw_on {
            RawValue::String(text) => vec![text.clone()],
            RawValue::Bool(flag) => vec![flag.to_string()],
            RawValue::Number(number) => vec![number.clone()],
            RawValue::Sequence(items) => items.iter().filter_map(scalar_text).collect::<Vec<_>>(),
            RawValue::Mapping(entries) => entries.iter().map(|(key, _)| key.clone()).collect(),
            RawValue::Null => Vec::new(),
        }
    }

    /// Returns the raw configuration attached to one event in a mapping `on`.
    #[must_use]
    pub fn on_event(&self, event: &str) -> Option<&RawValue> {
        match &self.raw_on {
            RawValue::Mapping(entries) => entries
                .iter()
                .find(|(key, _)| key == event)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// Returns `workflow_dispatch` configuration when the workflow declares it.
    #[must_use]
    pub fn workflow_dispatch_config(&self) -> Option<WorkflowDispatch> {
        match &self.raw_on {
            RawValue::String(event) if event == "workflow_dispatch" => {
                Some(WorkflowDispatch::default())
            }
            RawValue::Sequence(items) => {
                let found = items
                    .iter()
                    .filter_map(scalar_text)
                    .any(|event| event == "workflow_dispatch");
                found.then(WorkflowDispatch::default)
            }
            RawValue::Mapping(entries) => {
                let value = entries
                    .iter()
                    .find(|(key, _)| key == "workflow_dispatch")
                    .map(|(_, value)| value)?;
                parse::parse_workflow_dispatch(value)
            }
            RawValue::String(_) | RawValue::Bool(_) | RawValue::Number(_) | RawValue::Null => None,
        }
    }

    /// Returns `workflow_call` configuration; absent or shorthand forms yield
    /// an empty configuration like Go's `WorkflowCallConfig`.
    #[must_use]
    pub fn workflow_call_config(&self) -> WorkflowCall {
        match &self.raw_on {
            RawValue::Mapping(entries) => {
                let Some(value) = entries
                    .iter()
                    .find(|(key, _)| key == "workflow_call")
                    .map(|(_, value)| value)
                else {
                    return WorkflowCall::default();
                };
                parse::parse_workflow_call(value).unwrap_or_default()
            }
            _ => WorkflowCall::default(),
        }
    }

    /// Looks up a job by id without mutating defaults.
    #[must_use]
    pub fn job(&self, job_id: &str) -> Option<&Job> {
        self.jobs.get(job_id)
    }

    /// Looks up a job by id and applies Go `GetJob` defaults in place.
    #[must_use]
    pub fn get_job(&mut self, job_id: &str) -> Option<&mut Job> {
        let job = self.jobs.get_mut(job_id)?;
        if job.name.is_empty() {
            job.name = job_id.to_owned();
        }
        // Mirrors pkg/model/workflow.go:726 @9ae6f10: only an empty
        // `yaml.Node.Value` (`if` missing) defaults to `success()`.
        if job.if_value().is_empty() {
            job.if_condition = RawValue::String("success()".to_owned());
        }
        Some(job)
    }

    /// Returns all job ids in deterministic key order.
    #[must_use]
    pub fn job_ids(&self) -> Vec<String> {
        self.jobs.keys().cloned().collect()
    }

    /// Validates job ids against GitHub's job-name grammar.
    ///
    /// Mirrors `validateJobName` from `pkg/model/planner.go:186 @9ae6f10`;
    /// exposed here for the planner to call after parsing.
    ///
    /// # Errors
    ///
    /// Returns [`WorkflowError::InvalidJobName`] for the first invalid id.
    pub fn validate_job_names(&self) -> Result<(), WorkflowError> {
        for job_id in self.jobs.keys() {
            if !is_valid_job_id(job_id) {
                return Err(WorkflowError::InvalidJobName {
                    workflow_name: self.name.clone(),
                    job_id: job_id.clone(),
                });
            }
        }
        Ok(())
    }
}

fn is_valid_job_id(job_id: &str) -> bool {
    let mut chars = job_id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// One `workflow_dispatch` input definition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowDispatchInput {
    /// Input description.
    pub description: String,
    /// Whether the input must be provided.
    pub required: bool,
    /// Default value rendered as text.
    pub default: String,
    /// Input type (`string`, `choice`, `boolean`, `number`, `environment`).
    pub input_type: String,
    /// Allowed choices for `choice` inputs.
    pub options: Vec<String>,
}

/// Configuration under `on.workflow_dispatch`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowDispatch {
    /// Inputs keyed by input name.
    pub inputs: BTreeMap<String, WorkflowDispatchInput>,
}

/// One `workflow_call` input definition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowCallInput {
    /// Input description.
    pub description: String,
    /// Whether the input is required.
    pub required: bool,
    /// Raw default value; Go keeps a `yaml.Node` here.
    pub default: RawValue,
    /// Input type (`string`, `number`, `boolean`).
    pub input_type: String,
}

/// One `workflow_call` output definition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowCallOutput {
    /// Output description.
    pub description: String,
    /// Expression computing the output value.
    pub value: String,
}

/// Configuration under `on.workflow_call`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowCall {
    /// Inputs keyed by input name.
    pub inputs: BTreeMap<String, WorkflowCallInput>,
    /// Outputs keyed by output name.
    pub outputs: BTreeMap<String, WorkflowCallOutput>,
}

/// Outputs returned by a completed reusable workflow call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowCallResult {
    /// Output values keyed by output name.
    pub outputs: BTreeMap<String, String>,
}

/// `permissions` block: either a shorthand string or scope-to-level mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Permissions {
    /// Shorthand form such as `read-all` or `write-all`.
    Shorthand(String),
    /// Per-scope levels keyed by scope name.
    Scopes(BTreeMap<String, String>),
}

/// `concurrency` block with optional cancellation flag.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Concurrency {
    /// Concurrency group expression or literal.
    pub group: String,
    /// Raw `cancel-in-progress` value (boolean or expression).
    pub cancel_in_progress: Option<RawValue>,
}

/// Deployment environment reference on a job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    /// Environment name.
    pub name: String,
    /// Optional environment URL.
    pub url: Option<String>,
}

/// One job in a workflow.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Job {
    /// Job display name (`name`).
    pub name: String,
    /// Raw `needs` node (scalar or sequence).
    pub raw_needs: RawValue,
    /// Raw `runs-on` node (string, sequence, or `{group, labels}` mapping).
    pub raw_runs_on: RawValue,
    /// Raw `env` node.
    pub env: RawValue,
    /// Raw `if` condition node (boolean or expression string).
    pub if_condition: RawValue,
    /// Whether the `if` key was present in the YAML document.
    ///
    /// Go's `yaml.Node.Value` is empty for a missing `if` but `"null"` for an
    /// explicit `if: null`, so this distinguishes the two without changing
    /// [`Job::if_condition`] away from [`RawValue::Null`].
    pub if_condition_explicit: bool,
    /// Ordered steps (`steps`).
    pub steps: Vec<Step>,
    /// Timeout in minutes as text (`timeout-minutes`).
    pub timeout_minutes: String,
    /// Service containers keyed by service id (`services`).
    pub services: BTreeMap<String, ContainerSpec>,
    /// Optional matrix/strategy block (`strategy`).
    pub strategy: Option<Strategy>,
    /// Raw `container` node (string or mapping).
    pub raw_container: RawValue,
    /// Job-level run defaults (`defaults`).
    pub defaults: Defaults,
    /// Job outputs keyed by output name (`outputs`).
    pub outputs: BTreeMap<String, String>,
    /// Reusable workflow reference (`uses`).
    pub uses: String,
    /// Reusable workflow inputs (`with`), preserving arbitrary YAML values.
    pub with: BTreeMap<String, RawValue>,
    /// Raw `secrets` node (`inherit` or mapping).
    pub raw_secrets: RawValue,
    /// Runtime job result; filled by the runner.
    pub result: String,
    /// Optional job-level `permissions`.
    pub permissions: Option<Permissions>,
    /// Optional job-level `concurrency`.
    pub concurrency: Option<Concurrency>,
    /// Optional deployment `environment`.
    pub environment: Option<Environment>,
    /// Optional job-level `continue-on-error` raw value.
    pub continue_on_error: Option<RawValue>,
}

impl Job {
    /// Returns Go `Job.If.Value` text used for default checks and expressions.
    ///
    /// Mirrors `pkg/model/workflow.go:726 @9ae6f10`: a missing `if` yields
    /// `""`, an explicit `if: null` yields `"null"` (despite staying
    /// [`RawValue::Null`]), and scalar bool/number/string values keep their
    /// YAML text.
    #[must_use]
    pub fn if_value(&self) -> String {
        match &self.if_condition {
            RawValue::Null if self.if_condition_explicit => "null".to_owned(),
            RawValue::Null => String::new(),
            RawValue::Bool(flag) => flag.to_string(),
            RawValue::Number(number) => number.clone(),
            RawValue::String(text) => text.clone(),
            RawValue::Sequence(_) | RawValue::Mapping(_) => String::new(),
        }
    }

    /// Returns the `needs` list; a scalar yields one entry.
    #[must_use]
    pub fn needs(&self) -> Vec<String> {
        match &self.raw_needs {
            RawValue::String(text) => vec![text.clone()],
            RawValue::Bool(flag) => vec![flag.to_string()],
            RawValue::Number(number) => vec![number.clone()],
            RawValue::Sequence(items) => items.iter().filter_map(scalar_text).collect(),
            RawValue::Mapping(_) | RawValue::Null => Vec::new(),
        }
    }

    /// Returns runner labels from `runs-on`, including `group` if present.
    #[must_use]
    pub fn runs_on(&self) -> Vec<String> {
        runs_on_labels(&self.raw_runs_on)
    }

    /// Returns true when `secrets` is the scalar value `inherit`.
    #[must_use]
    pub fn inherit_secrets(&self) -> bool {
        matches!(&self.raw_secrets, RawValue::String(text) if text == "inherit")
    }

    /// Decodes a mapping `secrets` block, or `None` for other shapes.
    #[must_use]
    pub fn secrets(&self) -> Option<BTreeMap<String, String>> {
        let RawValue::Mapping(entries) = &self.raw_secrets else {
            return None;
        };
        let mut map = BTreeMap::new();
        for (key, value) in entries {
            map.insert(key.clone(), scalar_text(value)?);
        }
        Some(map)
    }

    /// Decodes the raw `container` field; string form becomes an image name.
    #[must_use]
    pub fn container(&self) -> Option<ContainerSpec> {
        match &self.raw_container {
            RawValue::Null => None,
            value => parse::decode_container_lenient(value),
        }
    }

    /// Returns the string-keyed map from the job `env` node.
    #[must_use]
    pub fn env_map(&self) -> BTreeMap<String, String> {
        decode_string_map_lenient(&self.env)
    }

    /// Decodes `strategy.matrix` into raw value lists, or `None` when absent.
    #[must_use]
    pub fn matrix(&self) -> Option<BTreeMap<String, Vec<RawValue>>> {
        let strategy = self.strategy.as_ref()?;
        parse::decode_strategy_matrix(&strategy.raw_matrix)
    }

    /// Computes the matrix cross product like Go's `Job.GetMatrixes`.
    ///
    /// Updates `strategy.fail_fast` and `strategy.max_parallel` with defaults
    /// resolved the same way as Go.
    ///
    /// # Errors
    ///
    /// Returns [`WorkflowError::InvalidMatrixExclude`] when an `exclude`
    /// entry names a key that does not exist in the matrix dimensions.
    // Mirrors pkg/model/workflow.go:401 @9ae6f10: include/exclude handling
    // and the Cartesian product, including the exclude-key hard failure.
    pub fn matrixes(&mut self) -> Result<Vec<BTreeMap<String, RawValue>>, WorkflowError> {
        let Some(strategy) = self.strategy.as_mut() else {
            return Ok(vec![BTreeMap::new()]);
        };
        strategy.fail_fast = strategy.fail_fast();
        strategy.max_parallel = strategy.max_parallel();

        let Some(mut matrix) = parse::decode_strategy_matrix(&strategy.raw_matrix) else {
            return Ok(vec![BTreeMap::new()]);
        };

        let includes = extract_matrix_maps(matrix.remove("include").unwrap_or_default());
        let exclude_maps = extract_matrix_maps(matrix.get("exclude").cloned().unwrap_or_default());
        let exclude_entries: Vec<BTreeMap<String, RawValue>> =
            exclude_maps.into_iter().map(flatten_mapping).collect();
        matrix.remove("exclude");

        for exclude in &exclude_entries {
            for key in exclude.keys() {
                if !matrix.contains_key(key) {
                    return Err(WorkflowError::InvalidMatrixExclude { key: key.clone() });
                }
            }
        }

        let product = cartesian_product(&matrix);
        let mut matrixes: Vec<BTreeMap<String, RawValue>> = Vec::new();
        for entry in product {
            let excluded = exclude_entries
                .iter()
                .any(|exclude| common_keys_match(&entry, exclude));
            if !excluded {
                matrixes.push(entry);
            }
        }

        let dimensions: Vec<String> = matrix.keys().cloned().collect();
        let mut extra_includes = Vec::new();
        for include in includes.into_iter().map(flatten_mapping) {
            let mut matched = false;
            for entry in &mut matrixes {
                if common_keys_match_with_dimensions(entry, &include, &dimensions) {
                    matched = true;
                    for (key, value) in &include {
                        entry.insert(key.clone(), value.clone());
                    }
                }
            }
            if !matched {
                extra_includes.push(include);
            }
        }
        matrixes.extend(extra_includes);
        if matrixes.is_empty() {
            matrixes.push(BTreeMap::new());
        }
        Ok(matrixes)
    }

    /// Classifies the job like Go `Job.Type`.
    ///
    /// # Errors
    ///
    /// Returns [`WorkflowError::InvalidReusableWorkflowPath`] when `uses` is
    /// set but is neither a local `./*.yml` path nor a remote `org/repo/...@ref`.
    // Mirrors pkg/model/workflow.go:530 @9ae6f10: local and remote reusable
    // workflow path rules and their error message.
    pub fn job_type(&self) -> Result<JobType, WorkflowError> {
        if self.uses.is_empty() {
            return Ok(JobType::Default);
        }
        let uses = &self.uses;
        if has_yaml_workflow_extension(uses) {
            if uses.starts_with("./") {
                return Ok(JobType::ReusableWorkflowLocal);
            }
            if is_remote_reusable_path(uses) {
                return Ok(JobType::ReusableWorkflowRemote);
            }
        }
        Err(WorkflowError::InvalidReusableWorkflowPath { uses: uses.clone() })
    }
}

fn extract_matrix_maps(values: Vec<RawValue>) -> Vec<RawValue> {
    let mut maps = Vec::new();
    for value in values {
        match value {
            RawValue::Sequence(inner) => maps.extend(inner),
            other => maps.push(other),
        }
    }
    maps
}

fn flatten_mapping(value: RawValue) -> BTreeMap<String, RawValue> {
    match value {
        RawValue::Mapping(entries) => entries.into_iter().collect(),
        _ => BTreeMap::new(),
    }
}

fn cartesian_product(matrix: &BTreeMap<String, Vec<RawValue>>) -> Vec<BTreeMap<String, RawValue>> {
    if matrix.is_empty() {
        return Vec::new();
    }
    let mut result = vec![BTreeMap::new()];
    for (key, values) in matrix {
        let mut next = Vec::with_capacity(result.len() * values.len());
        for partial in &result {
            for value in values {
                let mut entry = partial.clone();
                entry.insert(key.clone(), value.clone());
                next.push(entry);
            }
        }
        result = next;
    }
    result
}

fn common_keys_match(
    matrix: &BTreeMap<String, RawValue>,
    exclude: &BTreeMap<String, RawValue>,
) -> bool {
    for (key, value) in matrix {
        if let Some(excluded) = exclude.get(key)
            && excluded != value
        {
            return false;
        }
    }
    true
}

fn common_keys_match_with_dimensions(
    matrix: &BTreeMap<String, RawValue>,
    include: &BTreeMap<String, RawValue>,
    dimensions: &[String],
) -> bool {
    for (key, value) in matrix {
        if dimensions.iter().any(|dim| dim == key)
            && let Some(included) = include.get(key)
            && included != value
        {
            return false;
        }
    }
    true
}

fn has_yaml_workflow_extension(uses: &str) -> bool {
    for suffix in [".yml", ".yaml"] {
        let mut search_from = 0;
        while let Some(pos) = uses[search_from..].find(suffix) {
            let end = search_from + pos + suffix.len();
            if end == uses.len() || uses[end..].starts_with('@') {
                return true;
            }
            search_from = end;
        }
    }
    false
}

fn is_remote_reusable_path(uses: &str) -> bool {
    if uses.starts_with('.') {
        return false;
    }
    let mut yaml_at = None;
    for suffix in [".yml@", ".yaml@"] {
        if let Some(pos) = uses.find(suffix) {
            yaml_at = Some((pos, suffix.len()));
            break;
        }
    }
    let Some((pos, len)) = yaml_at else {
        return false;
    };
    let path = &uses[..pos];
    let slash_count = path.matches('/').count();
    let filename = path.rsplit('/').next().unwrap_or("");
    // Require the `filename.yml@ref` tail plus at least two slash-separated segments.
    slash_count >= 2 && !filename.is_empty() && uses.len() > pos + len - 1
}

fn decode_string_map_lenient(value: &RawValue) -> BTreeMap<String, String> {
    let RawValue::Mapping(entries) = value else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    for (key, item) in entries {
        if let Some(text) = scalar_text(item) {
            map.insert(key.clone(), text);
        }
    }
    map
}

/// Returns runner labels from a decoded `runs-on` node.
///
/// Mirrors `Job.RunsOn` (`pkg/model/workflow.go:312-345 @9ae6f10`) for an
/// already expression-evaluated node; the runner calls this after
/// `EvaluateYamlNode` replaces expression scalars/sequences.
#[must_use]
pub fn runs_on_labels(node: &RawValue) -> Vec<String> {
    match node {
        RawValue::Mapping(entries) => {
            let labels = entries
                .iter()
                .find(|(key, _)| key == "labels")
                .map(|(_, value)| node_as_string_slice(value))
                .unwrap_or_default();
            let mut result = labels;
            if let Some(group) = entries
                .iter()
                .find(|(key, _)| key == "group")
                .and_then(|(_, value)| scalar_text(value))
                && !group.is_empty()
            {
                result.push(group);
            }
            result
        }
        other => node_as_string_slice(other),
    }
}

fn node_as_string_slice(node: &RawValue) -> Vec<String> {
    match node {
        RawValue::Sequence(items) => items.iter().filter_map(scalar_text).collect(),
        other => scalar_text(other).into_iter().collect(),
    }
}

pub(crate) fn scalar_text(value: &RawValue) -> Option<String> {
    match value {
        RawValue::Null => Some(String::new()),
        RawValue::Bool(flag) => Some(flag.to_string()),
        RawValue::Number(number) => Some(number.clone()),
        RawValue::String(text) => Some(text.clone()),
        RawValue::Sequence(_) | RawValue::Mapping(_) => None,
    }
}

/// Strategy block on a job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Strategy {
    /// Resolved fail-fast flag (populated by [`Job::matrixes`]).
    pub fail_fast: bool,
    /// Resolved max-parallel limit (populated by [`Job::matrixes`]).
    pub max_parallel: i64,
    /// Raw `fail-fast` value rendered as text.
    pub fail_fast_string: String,
    /// Raw `max-parallel` value rendered as text.
    pub max_parallel_string: String,
    /// Raw `matrix` node.
    pub raw_matrix: RawValue,
}

impl Strategy {
    /// Resolves `max-parallel` with Go's default of 4.
    #[must_use]
    pub fn max_parallel(&self) -> i64 {
        if self.max_parallel_string.is_empty() {
            return 4;
        }
        self.max_parallel_string.parse::<i64>().unwrap_or(0)
    }

    /// Resolves `fail-fast` with Go's default of true.
    #[must_use]
    pub fn fail_fast(&self) -> bool {
        if self.fail_fast_string.is_empty() {
            return true;
        }
        match self.fail_fast_string.as_str() {
            "1" | "t" | "T" | "TRUE" | "true" | "True" => true,
            "0" | "f" | "F" | "FALSE" | "false" | "False" => false,
            _ => false,
        }
    }
}

/// Default settings applying to all steps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Defaults {
    /// Defaults for `run` steps (`run`).
    pub run: RunDefaults,
}

/// Defaults for run steps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunDefaults {
    /// Default shell (`shell`).
    pub shell: String,
    /// Default working directory (`working-directory`).
    pub working_directory: String,
}

/// Container specification used by job containers and services.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContainerSpec {
    /// Container image (`image`).
    pub image: String,
    /// Container environment (`env`).
    pub env: BTreeMap<String, String>,
    /// Exposed ports (`ports`).
    pub ports: Vec<String>,
    /// Volume mounts (`volumes`).
    pub volumes: Vec<String>,
    /// Extra docker options (`options`).
    pub options: String,
    /// Registry credentials (`credentials`).
    pub credentials: BTreeMap<String, String>,
    /// Runtime entrypoint override (untagged in Go).
    pub entrypoint: String,
    /// Runtime arguments override (untagged in Go).
    pub args: String,
    /// Runtime container name (untagged in Go).
    pub name: String,
    /// Whether the container is reused (untagged in Go).
    pub reuse: bool,
}

/// One step in a job or composite action.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Step {
    /// Step id (`id`).
    pub id: String,
    /// Raw `if` condition (boolean or expression).
    pub if_condition: RawValue,
    /// Step display name (`name`).
    pub name: String,
    /// Action reference (`uses`).
    pub uses: String,
    /// Shell script (`run`).
    pub run: String,
    /// Working directory override (`working-directory`).
    pub working_directory: String,
    /// Effective shell from job/workflow defaults (untagged in Go).
    pub workflow_shell: String,
    /// Step shell (`shell`).
    pub shell: String,
    /// Raw `env` node.
    pub env: RawValue,
    /// Action inputs (`with`).
    pub with: BTreeMap<String, String>,
    /// Raw `continue-on-error` value rendered as text.
    pub raw_continue_on_error: String,
    /// Step timeout in minutes as text (`timeout-minutes`).
    pub timeout_minutes: String,
}

impl Step {
    /// Returns the display label Go's `Step.String` produces.
    #[must_use]
    pub fn display_name(&self) -> String {
        if !self.name.is_empty() {
            self.name.clone()
        } else if !self.uses.is_empty() {
            self.uses.clone()
        } else if !self.run.is_empty() {
            self.run.clone()
        } else {
            self.id.clone()
        }
    }

    /// Returns the string-keyed map from the step `env` node.
    #[must_use]
    pub fn env_map(&self) -> BTreeMap<String, String> {
        decode_string_map_lenient(&self.env)
    }

    /// Returns env plus `INPUT_*` entries derived from `with`.
    #[must_use]
    pub fn get_env(&self) -> BTreeMap<String, String> {
        let mut env = self.env_map();
        for (key, value) in &self.with {
            let mut env_key = String::from("INPUT_");
            for ch in key.to_uppercase().chars() {
                if ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '-' {
                    env_key.push(ch);
                } else {
                    env_key.push('_');
                }
            }
            env.insert(env_key, value.clone());
        }
        env
    }

    /// Returns the shell invocation template Go's `ShellCommand` selects.
    #[must_use]
    // Mirrors pkg/model/workflow.go:615 @9ae6f10: shell templates taken from
    // actions/runner ScriptHandlerHelpers.
    pub fn shell_command(&self) -> String {
        match self.shell.as_str() {
            "" => "bash -e {0}".to_owned(),
            "bash" => {
                if self.workflow_shell.is_empty() {
                    "bash -e {0}".to_owned()
                } else {
                    "bash --noprofile --norc -e -o pipefail {0}".to_owned()
                }
            }
            "pwsh" => "pwsh -command . '{0}'".to_owned(),
            "python" => "python {0}".to_owned(),
            "sh" => "sh -e {0}".to_owned(),
            "cmd" => "cmd /D /E:ON /V:OFF /S /C \"CALL \"{0}\"\"".to_owned(),
            "powershell" => "powershell -command . '{0}'".to_owned(),
            other => other.to_owned(),
        }
    }

    /// Classifies the step like Go `Step.Type`.
    #[must_use]
    // Mirrors pkg/model/workflow.go:691 @9ae6f10: classification order is
    // significant because remote reusable workflows also contain .github/workflows.
    pub fn step_type(&self) -> StepType {
        if self.run.is_empty() && self.uses.is_empty() {
            return StepType::Invalid;
        }
        if !self.run.is_empty() {
            if !self.uses.is_empty() {
                return StepType::Invalid;
            }
            return StepType::Run;
        }
        if self.uses.starts_with("docker://") {
            StepType::UsesDockerUrl
        } else if self.uses.starts_with("./.github/workflows")
            && (self.uses.ends_with(".yml") || self.uses.ends_with(".yaml"))
        {
            StepType::ReusableWorkflowLocal
        } else if !self.uses.starts_with("./")
            && self.uses.contains(".github/workflows")
            && (self.uses.contains(".yml@") || self.uses.contains(".yaml@"))
        {
            StepType::ReusableWorkflowRemote
        } else if self.uses.starts_with("./") {
            StepType::UsesActionLocal
        } else {
            StepType::UsesActionRemote
        }
    }
}

/// Classification of a workflow job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobType {
    /// Ordinary job executing steps.
    Default,
    /// Job calling a local reusable workflow.
    ReusableWorkflowLocal,
    /// Job calling a reusable workflow from another repository.
    ReusableWorkflowRemote,
    /// Job with an invalid reusable-workflow reference.
    Invalid,
}

impl JobType {
    /// Returns Go's `JobType.String` text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::ReusableWorkflowLocal => "local-reusable-workflow",
            Self::ReusableWorkflowRemote => "remote-reusable-workflow",
            Self::Invalid => "unknown",
        }
    }
}

impl fmt::Display for JobType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classification of a workflow step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepType {
    /// Step running a shell command.
    Run,
    /// Step using a `docker://` action reference.
    UsesDockerUrl,
    /// Step using a local action directory.
    UsesActionLocal,
    /// Step using a remote action reference.
    UsesActionRemote,
    /// Step calling a local reusable workflow.
    ReusableWorkflowLocal,
    /// Step calling a remote reusable workflow.
    ReusableWorkflowRemote,
    /// Step with neither or both `run` and `uses`.
    Invalid,
}

impl StepType {
    /// Returns Go's `StepType.String` text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::UsesDockerUrl => "docker",
            Self::UsesActionLocal => "local-action",
            Self::UsesActionRemote => "remote-action",
            Self::ReusableWorkflowLocal => "local-reusable-workflow",
            Self::ReusableWorkflowRemote => "remote-reusable-workflow",
            Self::Invalid => "invalid",
        }
    }
}

impl fmt::Display for StepType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
