//! Evaluation environment, contexts, configuration, and I/O seams.
//!
//! All inputs are plain data so the expression engine performs no I/O and
//! reads no globals.

use std::collections::BTreeMap;

use crate::value::Value;

/// The `github` context.
///
/// Field names match the GitHub context property names. Missing or unset
/// values are empty strings (or an empty `event` object), and
/// `github.<missing>` yields `""` through struct property lookup. Lookup is
/// case-insensitive on the property names, including for index access such as
/// `github['EVENT_PATH']`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GithubContext {
    /// `github.event`: parsed webhook payload.
    pub event: BTreeMap<String, Value>,
    /// `github.event_path`.
    pub event_path: String,
    /// `github.workflow`.
    pub workflow: String,
    /// `github.run_attempt`.
    pub run_attempt: String,
    /// `github.run_id`.
    pub run_id: String,
    /// `github.run_number`.
    pub run_number: String,
    /// `github.actor`.
    pub actor: String,
    /// `github.repository`.
    pub repository: String,
    /// `github.event_name`.
    pub event_name: String,
    /// `github.sha`.
    pub sha: String,
    /// `github.ref`.
    pub git_ref: String,
    /// `github.ref_name`.
    pub ref_name: String,
    /// `github.ref_type`.
    pub ref_type: String,
    /// `github.head_ref`.
    pub head_ref: String,
    /// `github.base_ref`.
    pub base_ref: String,
    /// `github.token`.
    pub token: String,
    /// `github.workspace`.
    pub workspace: String,
    /// `github.action`.
    pub action: String,
    /// `github.action_path`.
    pub action_path: String,
    /// `github.action_ref`.
    pub action_ref: String,
    /// `github.action_repository`.
    pub action_repository: String,
    /// `github.job`.
    pub job: String,
    /// `github.job_name`.
    pub job_name: String,
    /// `github.repository_owner`.
    pub repository_owner: String,
    /// `github.retention_days`.
    pub retention_days: String,
    /// `github.runner_perflog`.
    pub runner_perflog: String,
    /// `github.runner_tracking_id`.
    pub runner_tracking_id: String,
    /// `github.server_url`.
    pub server_url: String,
    /// `github.api_url`.
    pub api_url: String,
    /// `github.graphql_url`.
    pub graphql_url: String,
}

/// `job.container` sub-context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobContainer {
    /// Container id.
    pub id: String,
    /// Container network.
    pub network: String,
}

/// One entry of `job.services`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobService {
    /// Service container id.
    pub id: String,
}

/// The `job` context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobContext {
    /// Current job or step status (`success`, `failure`, `cancelled`, ...).
    pub status: String,
    /// `job.container`.
    pub container: JobContainer,
    /// `job.services`.
    pub services: BTreeMap<String, JobService>,
}

/// Completion state of a finished step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StepStatus {
    /// `success`; this is the default, so an unset status reports success.
    #[default]
    Success,
    /// `failure`.
    Failure,
    /// `skipped`.
    Skipped,
}

impl StepStatus {
    /// Text used in expressions.
    pub fn as_str(self) -> &'static str {
        match self {
            StepStatus::Success => "success",
            StepStatus::Failure => "failure",
            StepStatus::Skipped => "skipped",
        }
    }
}

/// One entry of the `steps` context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepResult {
    /// Step outputs.
    pub outputs: BTreeMap<String, String>,
    /// Final conclusion of the step.
    pub conclusion: StepStatus,
    /// Raw outcome before `continue-on-error`.
    pub outcome: StepStatus,
}

/// One entry of the `needs` context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needs {
    /// Outputs exported by the needed job.
    pub outputs: BTreeMap<String, String>,
    /// Result of the needed job.
    pub result: String,
}

/// One entry of the `jobs` context.
///
/// The JSON field name is `Outputs`, while property lookup is
/// case-insensitive like `github.*`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowCallResult {
    /// Outputs of the called workflow job.
    pub outputs: BTreeMap<String, String>,
}

/// All contexts visible to an expression.
///
/// The filesystem port for `hashFiles` lives on [`Config::hash_files`].
/// Empty maps behave as empty contexts for every lookup and `toJSON` renders
/// them as `{}`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EvalEnvironment {
    /// `github` context. `Some` evaluates to a pointer value (falsy,
    /// stringifying as `"<*Type Value>"`); `None` is a typed nil pointer with
    /// the same kind and name.
    pub github: Option<GithubContext>,
    /// `env` context.
    pub env: BTreeMap<String, String>,
    /// `job` context. `Some` evaluates to a pointer value (falsy,
    /// stringifying as `"<*Type Value>"`); `None` is a typed nil pointer with
    /// the same kind and name.
    pub job: Option<JobContext>,
    /// `jobs` context; `None` makes `jobs` unavailable
    /// (`Unavailable context: jobs`). `Some` evaluates to a pointer to a map:
    /// property lookup and JSON encoding see the map, while truthiness is
    /// false and string coercion yields `"<*Type Value>"`.
    pub jobs: Option<BTreeMap<String, WorkflowCallResult>>,
    /// `steps` context.
    pub steps: BTreeMap<String, StepResult>,
    /// `runner` context.
    pub runner: BTreeMap<String, Value>,
    /// `secrets` context.
    pub secrets: BTreeMap<String, String>,
    /// `vars` context.
    pub vars: BTreeMap<String, String>,
    /// `strategy` context.
    pub strategy: BTreeMap<String, Value>,
    /// `matrix` context.
    pub matrix: BTreeMap<String, Value>,
    /// `needs` context.
    pub needs: BTreeMap<String, Needs>,
    /// `inputs` context.
    pub inputs: BTreeMap<String, Value>,
    /// `gitea` context; `None` makes it unavailable, as on GitHub.
    pub gitea: Option<BTreeMap<String, Value>>,
    /// `forgejo` context; `None` makes it unavailable, as on GitHub.
    pub forgejo: Option<BTreeMap<String, Value>>,
}

/// Default status check injected around expressions that do not call a status
/// function.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DefaultStatusCheck {
    /// No injection.
    #[default]
    None,
    /// Inject `success() && <expr>`.
    Success,
    /// Inject `always() && <expr>`.
    Always,
    /// Inject `cancelled() && <expr>`.
    Cancelled,
    /// Inject `failure() && <expr>`.
    Failure,
}

impl DefaultStatusCheck {
    /// Function name injected as the left operand, or `""` for
    /// [`DefaultStatusCheck::None`].
    pub fn as_str(self) -> &'static str {
        match self {
            DefaultStatusCheck::None => "",
            DefaultStatusCheck::Success => "success",
            DefaultStatusCheck::Always => "always",
            DefaultStatusCheck::Cancelled => "cancelled",
            DefaultStatusCheck::Failure => "failure",
        }
    }
}

/// Job graph and results read by job-level `success()`/`failure()`.
///
/// Holds each job's result, the current job's direct needs, and every job's
/// direct needs for transitive expansion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobRunStatus {
    /// Result of each job keyed by job id (`"success"`, `"failure"`, ...).
    pub results: BTreeMap<String, String>,
    /// Direct needs of the current job.
    pub current_job_needs: Vec<String>,
    /// Direct needs of every job id, used to expand transitive needs.
    pub needs: BTreeMap<String, Vec<String>>,
}

/// Filesystem port used by `hashFiles`.
///
/// `act-expr` is pure logic and never touches the filesystem. The caller
/// installs an adapter on [`Config::hash_files`]; the runner supplies a real
/// filesystem implementation later, while tests use fixture or in-memory
/// adapters. The walk order is part of the contract because file contents are
/// concatenated in that order before hashing.
pub trait HashFilesSource: Send + Sync {
    /// Visits every entry below `root` in depth-first order: each directory's
    /// entries are sorted bytewise by name and directories are reported
    /// before their descendants. The root directory itself need not be
    /// reported.
    ///
    /// `path` is relative to `root`, separated by `/`, with no leading `./`;
    /// `is_dir` marks directories. Directories are never hashed but should
    /// still be reported so child entries are visited in order.
    ///
    /// # Errors
    /// Returns a message that `hashFiles` reports as a walk failure.
    fn walk(&self, root: &str, visit: &mut dyn FnMut(&str, bool)) -> Result<(), String>;

    /// Reads the complete contents of the file at `relative_path` under
    /// `root`.
    ///
    /// # Errors
    /// Returns a message that `hashFiles` reports as a file-open failure.
    fn read(&self, root: &str, relative_path: &str) -> Result<Vec<u8>, String>;
}

/// Evaluator configuration, including the `hashFiles` port.
#[derive(Default)]
pub struct Config {
    /// Root directory passed to [`HashFilesSource`] for `hashFiles`.
    pub working_dir: String,
    /// Status function context: `"job"` or `"step"`. Any other value makes
    /// `success()`/`failure()` return
    /// `Context '<value>' must be one of 'job' or 'step'`.
    pub context: String,
    /// Job graph and results for job-level status functions.
    pub run: Option<JobRunStatus>,
    /// Filesystem implementation used by `hashFiles`; without it the function
    /// returns an error instead of reading the host filesystem.
    pub hash_files: Option<Box<dyn HashFilesSource>>,
}

// Type names embedded in `<Type Value>` when string coercion encounters a
// struct or pointer. The anonymous container/service struct tags are part of
// the rendered type name.
pub(crate) const GITHUB_CONTEXT_TYPE: &str = "model.GithubContext";
pub(crate) const GITHUB_CONTEXT_POINTER_TYPE: &str = "*model.GithubContext";
pub(crate) const JOB_CONTEXT_TYPE: &str = "model.JobContext";
pub(crate) const JOB_CONTEXT_POINTER_TYPE: &str = "*model.JobContext";
pub(crate) const JOB_CONTAINER_TYPE: &str =
    r#"struct { ID string "json:\"id\""; Network string "json:\"network\"" }"#;
pub(crate) const JOB_SERVICE_TYPE: &str = r#"struct { ID string "json:\"id\"" }"#;
pub(crate) const STEP_RESULT_TYPE: &str = "model.StepResult";
pub(crate) const NEEDS_TYPE: &str = "exprparser.Needs";
pub(crate) const WORKFLOW_CALL_RESULT_TYPE: &str = "model.WorkflowCallResult";
pub(crate) const JOBS_MAP_POINTER_TYPE: &str = "*map[string]*model.WorkflowCallResult";

impl From<&GithubContext> for Value {
    fn from(context: &GithubContext) -> Self {
        let event = Value::Object(context.event.clone());
        let fields = vec![
            ("event".to_string(), event),
            ("event_path".to_string(), context.event_path.clone().into()),
            ("workflow".to_string(), context.workflow.clone().into()),
            (
                "run_attempt".to_string(),
                context.run_attempt.clone().into(),
            ),
            ("run_id".to_string(), context.run_id.clone().into()),
            ("run_number".to_string(), context.run_number.clone().into()),
            ("actor".to_string(), context.actor.clone().into()),
            ("repository".to_string(), context.repository.clone().into()),
            ("event_name".to_string(), context.event_name.clone().into()),
            ("sha".to_string(), context.sha.clone().into()),
            ("ref".to_string(), context.git_ref.clone().into()),
            ("ref_name".to_string(), context.ref_name.clone().into()),
            ("ref_type".to_string(), context.ref_type.clone().into()),
            ("head_ref".to_string(), context.head_ref.clone().into()),
            ("base_ref".to_string(), context.base_ref.clone().into()),
            ("token".to_string(), context.token.clone().into()),
            ("workspace".to_string(), context.workspace.clone().into()),
            ("action".to_string(), context.action.clone().into()),
            (
                "action_path".to_string(),
                context.action_path.clone().into(),
            ),
            ("action_ref".to_string(), context.action_ref.clone().into()),
            (
                "action_repository".to_string(),
                context.action_repository.clone().into(),
            ),
            ("job".to_string(), context.job.clone().into()),
            ("job_name".to_string(), context.job_name.clone().into()),
            (
                "repository_owner".to_string(),
                context.repository_owner.clone().into(),
            ),
            (
                "retention_days".to_string(),
                context.retention_days.clone().into(),
            ),
            (
                "runner_perflog".to_string(),
                context.runner_perflog.clone().into(),
            ),
            (
                "runner_tracking_id".to_string(),
                context.runner_tracking_id.clone().into(),
            ),
            ("server_url".to_string(), context.server_url.clone().into()),
            ("api_url".to_string(), context.api_url.clone().into()),
            (
                "graphql_url".to_string(),
                context.graphql_url.clone().into(),
            ),
        ];
        // `github` is represented as a pointer, so truthiness is false and
        // string coercion yields `<*Type Value>`.
        Value::Pointer {
            type_name: GITHUB_CONTEXT_POINTER_TYPE.to_string(),
            target: Some(Box::new(Value::Struct {
                type_name: GITHUB_CONTEXT_TYPE.to_string(),
                fields,
            })),
        }
    }
}

impl From<&JobContext> for Value {
    fn from(context: &JobContext) -> Self {
        let container = Value::Struct {
            type_name: JOB_CONTAINER_TYPE.to_string(),
            fields: vec![
                ("id".to_string(), context.container.id.clone().into()),
                (
                    "network".to_string(),
                    context.container.network.clone().into(),
                ),
            ],
        };
        let services = Value::Object(
            context
                .services
                .iter()
                .map(|(name, service)| {
                    (
                        name.clone(),
                        Value::Struct {
                            type_name: JOB_SERVICE_TYPE.to_string(),
                            fields: vec![("id".to_string(), service.id.clone().into())],
                        },
                    )
                })
                .collect(),
        );
        let fields = vec![
            ("status".to_string(), context.status.clone().into()),
            ("container".to_string(), container),
            ("services".to_string(), services),
        ];
        // `job` is represented as a pointer.
        Value::Pointer {
            type_name: JOB_CONTEXT_POINTER_TYPE.to_string(),
            target: Some(Box::new(Value::Struct {
                type_name: JOB_CONTEXT_TYPE.to_string(),
                fields,
            })),
        }
    }
}

impl From<&StepResult> for Value {
    fn from(result: &StepResult) -> Self {
        let outputs = Value::Object(
            result
                .outputs
                .iter()
                .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                .collect(),
        );
        // Map lookups yield the struct itself rather than a pointer.
        Value::Struct {
            type_name: STEP_RESULT_TYPE.to_string(),
            fields: vec![
                ("outputs".to_string(), outputs),
                (
                    "conclusion".to_string(),
                    Value::String(result.conclusion.as_str().to_string()),
                ),
                (
                    "outcome".to_string(),
                    Value::String(result.outcome.as_str().to_string()),
                ),
            ],
        }
    }
}

impl From<&Needs> for Value {
    fn from(needs: &Needs) -> Self {
        let outputs = Value::Object(
            needs
                .outputs
                .iter()
                .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                .collect(),
        );
        Value::Struct {
            type_name: NEEDS_TYPE.to_string(),
            fields: vec![
                ("outputs".to_string(), outputs),
                ("result".to_string(), Value::String(needs.result.clone())),
            ],
        }
    }
}

impl From<&WorkflowCallResult> for Value {
    fn from(result: &WorkflowCallResult) -> Self {
        let outputs = Value::Object(
            result
                .outputs
                .iter()
                .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                .collect(),
        );
        // The serialized field is named `Outputs`, and map lookups unwrap the
        // pointer.
        Value::Struct {
            type_name: WORKFLOW_CALL_RESULT_TYPE.to_string(),
            fields: vec![("Outputs".to_string(), outputs)],
        }
    }
}
