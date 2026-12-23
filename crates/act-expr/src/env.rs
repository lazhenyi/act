//! Evaluation environment, contexts, configuration, and I/O seams.
//!
//! Types here mirror `EvaluationEnvironment`, `Config`, and the `model`
//! context structs consumed by Go `pkg/exprparser` (`interpreter.go` and
//! `functions.go` @9ae6f10), converted into pure data so the expression engine
//! performs no I/O and reads no globals.

use std::collections::BTreeMap;

use crate::value::Value;

/// The `github` context (`model.GithubContext` in the Go reference).
///
/// Field names follow the Go json tags. Missing or unset values are empty
/// strings (or an empty `event` object), and `github.<missing>` yields `""`
/// through struct property lookup like Go. Lookup is case-insensitive on the
/// json-tag names; Go matches json tags case-sensitively and then falls back
/// to Go field names, so an index access such as `github['EVENT_PATH']`
/// resolves here but is empty in Go.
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
    /// `github.ref` (Go `GithubContext.Ref`).
    pub git_ref: String,
    /// `github.ref_name` (Go `GithubContext.RefName`).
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

/// The `job` context (`model.JobContext` in the Go reference).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobContext {
    /// Current job or step status (`success`, `failure`, `cancelled`, ...).
    pub status: String,
    /// `job.container`.
    pub container: JobContainer,
    /// `job.services`.
    pub services: BTreeMap<String, JobService>,
}

/// Completion state of a finished step (`stepStatus` in the Go model).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StepStatus {
    /// `success`; also the zero value in Go, so an unset status reports success.
    #[default]
    Success,
    /// `failure`.
    Failure,
    /// `skipped`.
    Skipped,
}

impl StepStatus {
    /// Text used in expressions (`MarshalText` in Go).
    pub fn as_str(self) -> &'static str {
        match self {
            StepStatus::Success => "success",
            StepStatus::Failure => "failure",
            StepStatus::Skipped => "skipped",
        }
    }
}

/// One entry of the `steps` context (`model.StepResult` in the Go reference).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepResult {
    /// Step outputs.
    pub outputs: BTreeMap<String, String>,
    /// Final conclusion of the step.
    pub conclusion: StepStatus,
    /// Raw outcome before `continue-on-error`.
    pub outcome: StepStatus,
}

/// One entry of the `needs` context (`exprparser.Needs` in the Go reference).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needs {
    /// Outputs exported by the needed job.
    pub outputs: BTreeMap<String, String>,
    /// Result of the needed job.
    pub result: String,
}

/// One entry of the `jobs` context (`model.WorkflowCallResult` in the Go
/// reference). Go's struct has no json tags, so its JSON field name is
/// `Outputs`; property lookup stays case-insensitive like `github.*`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowCallResult {
    /// Outputs of the called workflow job.
    pub outputs: BTreeMap<String, String>,
}

/// All contexts visible to an expression.
///
/// Mirrors `EvaluationEnvironment` (`interpreter.go:14-33` @9ae6f10) without
/// the Go-only `HashFiles` callback; the filesystem port lives on
/// [`Config::hash_files`]. Go maps that are `nil` behave like empty maps for
/// every lookup here; the only observable difference is that `toJSON` renders
/// them as `{}` where Go renders `null`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EvalEnvironment {
    /// `github` context. `Some` evaluates to Go's `*model.GithubContext`
    /// pointer value (falsy, stringifies as `<*model.GithubContext Value>`);
    /// `None` is a typed nil pointer with the same kind and name.
    pub github: Option<GithubContext>,
    /// `env` context.
    pub env: BTreeMap<String, String>,
    /// `job` context. `Some` evaluates to Go's `*model.JobContext` pointer
    /// value (falsy, stringifies as `<*model.JobContext Value>`); `None` is a
    /// typed nil pointer with the same kind and name.
    pub job: Option<JobContext>,
    /// `jobs` context; `None` makes `jobs` unavailable
    /// (`Unavailable context: jobs`), matching Go's nil
    /// `*map[string]*WorkflowCallResult`. `Some` evaluates to that pointer to
    /// map: property lookup and JSON encoding see the map, while truthiness is
    /// false and string coercion yields
    /// `<*map[string]*model.WorkflowCallResult Value>`.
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
}

/// Default status check injected around expressions that do not call a status
/// function (`DefaultStatusCheck` in `interpreter.go:41-62` @9ae6f10).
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
/// Mirrors the parts of Go `Config.Run` that `functions.go:244-295` reads:
/// `Run.Workflow.Jobs[id].Result`, `Run.Job().Needs()`, and
/// `Workflow.GetJob(need).Needs()`.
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
    /// Visits every entry below `root` in Go `filepath.Walk` order:
    /// depth-first with each directory's entries sorted bytewise by name and
    /// directories reported before their descendants. The root directory
    /// itself need not be reported.
    ///
    /// `path` is relative to `root`, separated by `/`, with no leading `./`;
    /// `is_dir` marks directories. Directories are never hashed but should
    /// still be reported so implementations mirror Go's walk.
    ///
    /// # Errors
    /// Returns a message wrapped by `hashFiles` as
    /// `Unable to filepath.Walk: <message>`.
    fn walk(&self, root: &str, visit: &mut dyn FnMut(&str, bool)) -> Result<(), String>;

    /// Reads the complete contents of the file at `relative_path` under
    /// `root`.
    ///
    /// # Errors
    /// Returns a message wrapped by `hashFiles` as
    /// `Unable to os.Open: <message>`.
    fn read(&self, root: &str, relative_path: &str) -> Result<Vec<u8>, String>;
}

/// Evaluator configuration (`Config` in `interpreter.go:35-39` @9ae6f10 plus
/// the `hashFiles` port).
#[derive(Default)]
pub struct Config {
    /// Root directory passed to [`HashFilesSource`] for `hashFiles`
    /// (Go `Config.WorkingDir`).
    pub working_dir: String,
    /// Status function context: `"job"` or `"step"`. Any other value makes
    /// `success()`/`failure()` return
    /// `Context '<value>' must be one of 'job' or 'step'` like Go
    /// `Config.Context`.
    pub context: String,
    /// Job graph and results for job-level status functions
    /// (Go `Config.Run`).
    pub run: Option<JobRunStatus>,
    /// Filesystem implementation used by `hashFiles`; without it the function
    /// returns an error instead of reading the host filesystem.
    pub hash_files: Option<Box<dyn HashFilesSource>>,
}

// Go type names that `reflect.Value.String()` embeds in `<Type Value>` when
// `coerceToString` hits a struct or pointer (`interpreter.go:456-491`
// @9ae6f10). Spellings were captured from the Go oracle; the anonymous
// container/service struct tags are part of `reflect.Type.String()`.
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
        // `github` is a `*model.GithubContext` in Go, so truthiness is false
        // and string coercion yields `<*model.GithubContext Value>`.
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
        // `job` is a `*model.JobContext` in Go.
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
        // Map lookups unwrap `*StepResult` via Go's `getMapValue`, so the
        // value observed in expressions is the struct itself.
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
        // Go's WorkflowCallResult has no json tags, so encoding/json names
        // the field `Outputs`; map lookups unwrap the pointer.
        Value::Struct {
            type_name: WORKFLOW_CALL_RESULT_TYPE.to_string(),
            fields: vec![("Outputs".to_string(), outputs)],
        }
    }
}
