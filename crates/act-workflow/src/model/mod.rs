//! Runner-facing model contexts mirroring `pkg/model` at `9ae6f10`.
//!
//! `GithubContext`, `JobContext`, and `StepResult` are the pure data shapes
//! the expression engine sees through JSON tags. Git lookups used by
//! [`GithubContext`] are injected through the [`GitInfo`] port so this crate
//! stays free of filesystem, process, and clock access. Conversions into the
//! expression-facing types in `act-expr` live here to keep one canonical
//! model shape for the rest of the workspace.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::workflow::Workflow;

/// Result of resolving the checked-out git revision.
///
/// Mirrors the return values of `FindGitRevision` in
/// `pkg/common/git/git.go:58 @9ae6f10`: a seven-character short SHA and the
/// full SHA.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitRevision {
    /// First seven characters of the revision hash.
    pub short_sha: String,
    /// Full trimmed revision hash.
    pub sha: String,
}

/// Git lookups required to populate [`GithubContext`].
///
/// The Go model package calls package-level helpers that read the repository
/// through go-git. This port keeps the model crate pure and lets the runner
/// inject the real implementation; tests inject deterministic stubs.
pub trait GitInfo {
    /// Returns the checked-out ref (for example `refs/heads/main`).
    ///
    /// # Errors
    ///
    /// Returns a diagnostic message when the repository or ref cannot be
    /// resolved; callers fall back to the event/default branch.
    fn find_git_ref(&self, repo_path: &str) -> Result<String, String>;

    /// Returns the checked-out revision.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic message when the repository or `HEAD` cannot be
    /// resolved.
    fn find_git_revision(&self, repo_path: &str) -> Result<GitRevision, String>;

    /// Returns the `owner/repo` slug of the configured remote.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic message when the repository or remote cannot be
    /// resolved.
    fn find_github_repo(
        &self,
        repo_path: &str,
        github_instance: &str,
        remote_name: &str,
    ) -> Result<String, String>;
}

/// [`GitInfo`] implementation that always fails.
///
/// Mirrors a checkout outside any resolvable git repository: `GithubContext`
/// falls back to the `nektos/act` repository and the `/master` branch defaults
/// just like Go when the git helpers return errors.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoGitInfo;

impl GitInfo for NoGitInfo {
    fn find_git_ref(&self, _repo_path: &str) -> Result<String, String> {
        Err("git information unavailable".to_owned())
    }

    fn find_git_revision(&self, _repo_path: &str) -> Result<GitRevision, String> {
        Err("git information unavailable".to_owned())
    }

    fn find_github_repo(
        &self,
        _repo_path: &str,
        _github_instance: &str,
        _remote_name: &str,
    ) -> Result<String, String> {
        Err("git information unavailable".to_owned())
    }
}

/// The `github` context (`model.GithubContext` in `pkg/model/github_context.go`).
///
/// Field names match the Go struct's json tags. `event` holds the parsed
/// webhook payload as JSON values; [`GithubContext::to_expr_context`] converts
/// JSON numbers to Go `float64`-style [`act_expr::Value::Float`] values the
/// way `encoding/json` decodes into `map[string]interface{}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GithubContext {
    /// `event`: parsed webhook payload.
    #[serde(default)]
    pub event: BTreeMap<String, serde_json::Value>,
    /// `event_path`.
    pub event_path: String,
    /// `workflow`.
    pub workflow: String,
    /// `run_attempt`.
    pub run_attempt: String,
    /// `run_id`.
    pub run_id: String,
    /// `run_number`.
    pub run_number: String,
    /// `actor`.
    pub actor: String,
    /// `repository`.
    pub repository: String,
    /// `event_name`.
    pub event_name: String,
    /// `sha`.
    pub sha: String,
    /// `ref` (Go field `Ref`).
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// `ref_name`.
    pub ref_name: String,
    /// `ref_type`.
    pub ref_type: String,
    /// `head_ref`.
    pub head_ref: String,
    /// `base_ref`.
    pub base_ref: String,
    /// `token`.
    pub token: String,
    /// `workspace`.
    pub workspace: String,
    /// `action`.
    pub action: String,
    /// `action_path`.
    pub action_path: String,
    /// `action_ref`.
    pub action_ref: String,
    /// `action_repository`.
    pub action_repository: String,
    /// `job`.
    pub job: String,
    /// `job_name`.
    pub job_name: String,
    /// `repository_owner`.
    pub repository_owner: String,
    /// `retention_days`.
    pub retention_days: String,
    /// `runner_perflog`.
    pub runner_perflog: String,
    /// `runner_tracking_id`.
    pub runner_tracking_id: String,
    /// `server_url`.
    pub server_url: String,
    /// `api_url`.
    pub api_url: String,
    /// `graphql_url`.
    pub graphql_url: String,
}

/// Looks up nested string keys in a parsed event map.
///
/// Mirrors `nestedMapLookup` in `pkg/model/github_context.go:58-72` and
/// `pkg/runner/run_context.go:1079-1094` @9ae6f10: every intermediate value
/// must be an object; a missing key or non-object yields `None`. An empty key
/// slice is degenerate and yields `None`.
#[must_use]
pub fn nested_map_lookup<'a>(
    map: &'a BTreeMap<String, serde_json::Value>,
    keys: &[&str],
) -> Option<&'a serde_json::Value> {
    let (first, rest) = keys.split_first()?;
    let mut current = map.get(*first)?;
    for key in rest {
        let serde_json::Value::Object(object) = current else {
            return None;
        };
        current = object.get(*key)?;
    }
    Some(current)
}

fn as_string(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

fn format_pull_number(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::Number(number)) => {
            format!("{:.0}", number.as_f64().unwrap_or(0.0))
        }
        // Go's `fmt.Sprintf("%.0f", nil)` renders `%!f(<nil>)`.
        Some(serde_json::Value::String(text)) => text.clone(),
        None | Some(serde_json::Value::Null) => "%!f(<nil>)".to_owned(),
        _ => String::new(),
    }
}

/// Converts a JSON value into the expression engine's value model.
///
/// `encoding/json` decodes every JSON number into `float64` when the target is
/// `interface{}`, so numbers become [`act_expr::Value::Float`] here.
#[must_use]
pub fn json_to_expr_value(value: &serde_json::Value) -> act_expr::Value {
    match value {
        serde_json::Value::Null => act_expr::Value::Null,
        serde_json::Value::Bool(flag) => act_expr::Value::Bool(*flag),
        serde_json::Value::Number(number) => {
            act_expr::Value::Float(number.as_f64().unwrap_or(f64::NAN))
        }
        serde_json::Value::String(text) => act_expr::Value::String(text.clone()),
        serde_json::Value::Array(items) => {
            act_expr::Value::Array(items.iter().map(json_to_expr_value).collect())
        }
        serde_json::Value::Object(object) => act_expr::Value::Object(
            object
                .iter()
                .map(|(key, item)| (key.clone(), json_to_expr_value(item)))
                .collect(),
        ),
    }
}

impl GithubContext {
    /// Returns the expression-facing `github` context.
    #[must_use]
    pub fn to_expr_context(&self) -> act_expr::GithubContext {
        act_expr::GithubContext {
            event: self
                .event
                .iter()
                .map(|(key, value)| (key.clone(), json_to_expr_value(value)))
                .collect(),
            event_path: self.event_path.clone(),
            workflow: self.workflow.clone(),
            run_attempt: self.run_attempt.clone(),
            run_id: self.run_id.clone(),
            run_number: self.run_number.clone(),
            actor: self.actor.clone(),
            repository: self.repository.clone(),
            event_name: self.event_name.clone(),
            sha: self.sha.clone(),
            git_ref: self.git_ref.clone(),
            ref_name: self.ref_name.clone(),
            ref_type: self.ref_type.clone(),
            head_ref: self.head_ref.clone(),
            base_ref: self.base_ref.clone(),
            token: self.token.clone(),
            workspace: self.workspace.clone(),
            action: self.action.clone(),
            action_path: self.action_path.clone(),
            action_ref: self.action_ref.clone(),
            action_repository: self.action_repository.clone(),
            job: self.job.clone(),
            job_name: self.job_name.clone(),
            repository_owner: self.repository_owner.clone(),
            retention_days: self.retention_days.clone(),
            runner_perflog: self.runner_perflog.clone(),
            runner_tracking_id: self.runner_tracking_id.clone(),
            server_url: self.server_url.clone(),
            api_url: self.api_url.clone(),
            graphql_url: self.graphql_url.clone(),
        }
    }

    fn with_default_branch(&mut self, branch: &str) {
        // Mirrors withDefaultBranch (pkg/model/github_context.go:74-93
        // @9ae6f10): a missing repository object is created; an existing
        // non-object repository is left untouched; an existing default_branch
        // always wins.
        let repository = self
            .event
            .entry("repository".to_owned())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        let serde_json::Value::Object(object) = repository else {
            return;
        };
        object
            .entry("default_branch".to_owned())
            .or_insert_with(|| serde_json::Value::String(branch.to_owned()));
    }

    /// Populates `ref` from event data, git, or the default branch.
    ///
    /// Mirrors `SetRef` in `pkg/model/github_context.go:100-139 @9ae6f10`.
    /// Logging of git failures is omitted because `act-workflow` is pure; the
    /// same fallbacks run.
    pub fn set_ref(&mut self, default_branch: &str, repo_path: &str, git: &dyn GitInfo) {
        match self.event_name.as_str() {
            "pull_request_target" => {
                self.git_ref = format!("refs/heads/{}", self.base_ref);
            }
            "pull_request" | "pull_request_review" | "pull_request_review_comment" => {
                let number = format_pull_number(self.event.get("number"));
                self.git_ref = format!("refs/pull/{number}/merge");
            }
            "deployment" | "deployment_status" => {
                self.git_ref = as_string(nested_map_lookup(&self.event, &["deployment", "ref"]));
            }
            "release" => {
                self.git_ref = format!(
                    "refs/tags/{}",
                    as_string(nested_map_lookup(&self.event, &["release", "tag_name"]))
                );
            }
            "push" | "create" | "workflow_dispatch" => {
                self.git_ref = as_string(self.event.get("ref"));
            }
            _ => {
                let event_branch = as_string(nested_map_lookup(
                    &self.event,
                    &["repository", "default_branch"],
                ));
                if !event_branch.is_empty() {
                    self.git_ref = format!("refs/heads/{event_branch}");
                }
            }
        }
        if self.git_ref.is_empty() {
            if let Ok(git_ref) = git.find_git_ref(repo_path) {
                self.git_ref = git_ref;
            }
            // Set the branch in the event data, preserving an existing value.
            if default_branch.is_empty() {
                self.with_default_branch("master");
            } else {
                self.with_default_branch(default_branch);
            }
            if self.git_ref.is_empty() {
                let branch = as_string(nested_map_lookup(
                    &self.event,
                    &["repository", "default_branch"],
                ));
                self.git_ref = format!("refs/heads/{branch}");
            }
        }
    }

    /// Populates `sha` from event data or git.
    ///
    /// Mirrors `SetSha` in `pkg/model/github_context.go:141-167 @9ae6f10`.
    /// Only non-deleted `push`/`create`/`workflow_dispatch` events take the
    /// payload `after` field; everything else falls back to the resolved
    /// revision.
    pub fn set_sha(&mut self, repo_path: &str, git: &dyn GitInfo) {
        match self.event_name.as_str() {
            "pull_request_target" => {
                self.sha = as_string(nested_map_lookup(
                    &self.event,
                    &["pull_request", "base", "sha"],
                ));
            }
            "deployment" | "deployment_status" => {
                self.sha = as_string(nested_map_lookup(&self.event, &["deployment", "sha"]));
            }
            "push" | "create" | "workflow_dispatch" => {
                if let Some(serde_json::Value::Bool(false)) = self.event.get("deleted") {
                    self.sha = as_string(self.event.get("after"));
                }
            }
            _ => {}
        }
        if self.sha.is_empty()
            && let Ok(revision) = git.find_git_revision(repo_path)
        {
            self.sha = revision.sha;
        }
    }

    /// Populates `repository` and `repository_owner`.
    ///
    /// Mirrors `SetRepositoryAndOwner` in
    /// `pkg/model/github_context.go:169-185 @9ae6f10`: resolution failure
    /// falls back to the `nektos/act` repository so `act` can run as a default
    /// action.
    pub fn set_repository_and_owner(
        &mut self,
        github_instance: &str,
        remote_name: &str,
        repo_path: &str,
        git: &dyn GitInfo,
    ) {
        if self.repository.is_empty() {
            match git.find_github_repo(repo_path, github_instance, remote_name) {
                Ok(repo) => self.repository = repo,
                Err(_) => {
                    self.repository = "nektos/act".to_owned();
                    self.repository_owner = self
                        .repository
                        .split('/')
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    return;
                }
            }
        }
        self.repository_owner = self
            .repository
            .split('/')
            .next()
            .unwrap_or_default()
            .to_owned();
    }

    /// Derives `ref_type` and `ref_name` from `ref` when unset.
    ///
    /// Mirrors `SetRefTypeAndName` in
    /// `pkg/model/github_context.go:187-208 @9ae6f10`.
    pub fn set_ref_type_and_name(&mut self) {
        let mut ref_type = "";
        let mut ref_name = "";
        if let Some(rest) = self.git_ref.strip_prefix("refs/tags/") {
            ref_type = "tag";
            ref_name = rest;
        } else if let Some(rest) = self.git_ref.strip_prefix("refs/heads/") {
            ref_type = "branch";
            ref_name = rest;
        } else if let Some(rest) = self.git_ref.strip_prefix("refs/pull/") {
            ref_type = "";
            ref_name = rest;
        }
        if self.ref_type.is_empty() {
            self.ref_type = ref_type.to_owned();
        }
        if self.ref_name.is_empty() {
            self.ref_name = ref_name.to_owned();
        }
    }

    /// Fills `base_ref` and `head_ref` from pull-request payloads.
    ///
    /// Mirrors `SetBaseAndHeadRef` in
    /// `pkg/model/github_context.go:210-217 @9ae6f10`.
    pub fn set_base_and_head_ref(&mut self) {
        if self.event_name == "pull_request" || self.event_name == "pull_request_target" {
            if self.base_ref.is_empty() {
                self.base_ref = as_string(nested_map_lookup(
                    &self.event,
                    &["pull_request", "base", "ref"],
                ));
            }
            if self.head_ref.is_empty() {
                self.head_ref = as_string(nested_map_lookup(
                    &self.event,
                    &["pull_request", "head", "ref"],
                ));
            }
        }
    }
}

impl From<&GithubContext> for act_expr::GithubContext {
    fn from(context: &GithubContext) -> Self {
        context.to_expr_context()
    }
}

/// `job.container` sub-context (`model.JobContext` anonymous struct).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobContainer {
    /// Container id.
    pub id: String,
    /// Container network.
    pub network: String,
}

/// One entry of `job.services` (`model.JobContext` anonymous map value).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobService {
    /// Service container id.
    pub id: String,
}

/// The `job` context (`model.JobContext` in `pkg/model/job_context.go`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobContext {
    /// Current job or step status (`status`).
    pub status: String,
    /// `container`.
    #[serde(default)]
    pub container: JobContainer,
    /// `services`.
    #[serde(default)]
    pub services: BTreeMap<String, JobService>,
}

impl From<&JobContext> for act_expr::JobContext {
    fn from(context: &JobContext) -> Self {
        act_expr::JobContext {
            status: context.status.clone(),
            container: act_expr::JobContainer {
                id: context.container.id.clone(),
                network: context.container.network.clone(),
            },
            services: context
                .services
                .iter()
                .map(|(name, service)| {
                    (
                        name.clone(),
                        act_expr::JobService {
                            id: service.id.clone(),
                        },
                    )
                })
                .collect(),
        }
    }
}

/// Completion state of a step (`stepStatus` in `pkg/model/step_result.go`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepStatus {
    /// `success`; the zero value in Go.
    #[default]
    Success,
    /// `failure`.
    Failure,
    /// `skipped`.
    Skipped,
}

impl StepStatus {
    /// Text used by `MarshalText` and expressions.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Skipped => "skipped",
        }
    }
}

impl fmt::Display for StepStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned when a step status string is not one of the three Go names.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid step status {value:?}")]
pub struct StepStatusError {
    /// The rejected text.
    pub value: String,
}

impl FromStr for StepStatus {
    type Err = StepStatusError;

    // Mirrors UnmarshalText in pkg/model/step_result.go:23-32 @9ae6f10.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "success" => Ok(Self::Success),
            "failure" => Ok(Self::Failure),
            "skipped" => Ok(Self::Skipped),
            _ => Err(StepStatusError {
                value: value.to_owned(),
            }),
        }
    }
}

impl From<StepStatus> for act_expr::StepStatus {
    fn from(status: StepStatus) -> Self {
        match status {
            StepStatus::Success => act_expr::StepStatus::Success,
            StepStatus::Failure => act_expr::StepStatus::Failure,
            StepStatus::Skipped => act_expr::StepStatus::Skipped,
        }
    }
}

impl From<act_expr::StepStatus> for StepStatus {
    fn from(status: act_expr::StepStatus) -> Self {
        match status {
            act_expr::StepStatus::Success => StepStatus::Success,
            act_expr::StepStatus::Failure => StepStatus::Failure,
            act_expr::StepStatus::Skipped => StepStatus::Skipped,
        }
    }
}

/// Result of one step (`model.StepResult` in `pkg/model/step_result.go`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepResult {
    /// Step outputs (`outputs`).
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
    /// Final conclusion after `continue-on-error` (`conclusion`).
    #[serde(default)]
    pub conclusion: StepStatus,
    /// Raw outcome before `continue-on-error` (`outcome`).
    #[serde(default)]
    pub outcome: StepStatus,
}

impl From<&StepResult> for act_expr::StepResult {
    fn from(result: &StepResult) -> Self {
        act_expr::StepResult {
            outputs: result.outputs.clone(),
            conclusion: result.conclusion.into(),
            outcome: result.outcome.into(),
        }
    }
}

/// One workflow run: job id plus its owning workflow.
///
/// Mirrors Go `model.Run` (`pkg/model/planner.go:34 @9ae6f10`) without the
/// planner's shared `Arc` wrapper, because the runner mutates per-run state
/// such as job results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Run {
    /// Id of the job this run represents.
    pub job_id: String,
    /// Workflow that owns the job.
    pub workflow: Workflow,
}

impl Run {
    /// Returns the current job, or `None` when the id is unknown.
    #[must_use]
    pub fn job(&self) -> Option<&crate::workflow::Job> {
        self.workflow.job(&self.job_id)
    }

    /// Returns the current job mutably.
    #[must_use]
    pub fn job_mut(&mut self) -> Option<&mut crate::workflow::Job> {
        self.workflow.jobs.get_mut(&self.job_id)
    }
}
