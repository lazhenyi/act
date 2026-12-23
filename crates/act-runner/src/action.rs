//! Action step execution: local, remote, composite, JavaScript, and Docker.
//!
//! Mirrors `pkg/runner/action.go`, `step_action_local.go`,
//! `step_action_remote.go`, `action_composite.go`, `step_docker.go`,
//! `step_factory.go`, `action_path.go`, and `action_cache*.go` at `9ae6f10`.
//! Resolution, fetching, caching, and path containment live in `act-actions`;
//! this module decides how an action's files are placed and executed for the
//! current host or container job.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use act_actions::{
    ActionCache, ActionCacheError, GoGitActionCache, GoGitActionCacheOfflineMode,
    LocalRepositoryCache, RemoteAction, join_under, os_safe_relative_path,
    reject_host_context_escape, resolve_docker_context, resolve_local_action_dir, rooted_write,
    safe_filename, validate_remote_action_paths,
};
use act_container::{
    BuildImageRequest, ContainerRuntime, ContainerSpec, ImageRef, LogStream, log_sink,
};
use act_core::logging::LogLevel;
use act_workflow::action::{Action, ActionRunsUsing};
use act_workflow::model::{Run as ModelRun, StepResult, StepStatus};
use act_workflow::parse_action;
use act_workflow::workflow::{Job, Step, StepType, Workflow};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::commands::{
    EnvFileTarget, process_env_file_command, process_github_env_file_command,
    process_summary_file_command, update_extra_path_from_file,
};
use crate::container::{
    CONTAINER_ACT_PATH, get_binds_and_mounts, log_create_or_run, log_pull,
    parse_container_platform, pull_auth, to_container_path,
};
use crate::context::RunContext;
use crate::error::RunnerError;
use crate::log::RunLogger;
use crate::step::{
    StepFiles, StepStage, apply_extra_path, apply_extra_path_container,
    effective_working_directory, execute_container_command, execute_host_command, find_in_path,
    format_go_duration, is_continue_on_error, is_step_enabled, merge_into_map_case_insensitive,
    merge_into_map_case_sensitive, parse_timeout_minutes, prepare_step_files,
    process_container_file_commands, setup_env, split_shell_words, step_if_value,
    write_step_result,
};

const MAX_SYMLINK_DEPTH: usize = 10;
const TRAMPOLINE_JS: &str = include_str!("../assets/trampoline.js");

/// Resolves the cached `node` executable path once per job.
///
/// Mirrors `RunContext.InitializeNodeTool` / `GetNodeToolFullPath`
/// (`pkg/runner/run_context.go:454-496 @9ae6f10`): probes
/// `node --no-warnings -e console.log(process.execPath)` and falls back to
/// `node` when the probe fails or prints multiple lines.
pub(crate) async fn initialize_node_tool(rc: &mut RunContext) {
    if !rc.node_tool_full_path.is_empty() {
        return;
    }
    if rc.config.dryrun {
        rc.node_tool_full_path = "node".to_owned();
        return;
    }
    if let Some(container) = &rc.container_env {
        rc.node_tool_full_path = container.node_tool_full_path().to_owned();
        if rc.node_tool_full_path.is_empty() {
            rc.node_tool_full_path = "node".to_owned();
        }
        return;
    }
    // Host job: probe node with the configured process PATH.
    let path_value = rc
        .config
        .process_env
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let mut env = BTreeMap::new();
    if !path_value.is_empty() {
        env.insert("PATH".to_owned(), path_value);
    }
    let Some(node) = find_in_path("node", &env) else {
        rc.node_tool_full_path = "node".to_owned();
        return;
    };
    let output = tokio::process::Command::new(&node)
        .args(["--no-warnings", "-e", "console.log(process.execPath)"])
        .env_clear()
        .envs(&env)
        .output()
        .await;
    match output {
        Ok(output) if output.status.success() => {
            let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !raw.is_empty() && !raw.contains('\r') && !raw.contains('\n') {
                rc.node_tool_full_path = raw;
            } else {
                rc.node_tool_full_path = "node".to_owned();
            }
        }
        _ => rc.node_tool_full_path = "node".to_owned(),
    }
}

// --- Step orchestration ---

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Persistent executor for one job step across pre/main/post stages.
pub(crate) enum StepExecutor {
    /// Ordinary `run:` step.
    Run(Step),
    /// `uses:` action step (local or remote).
    Action(Box<ActionStep>),
    /// `uses: docker://...` step.
    DockerUrl {
        step: Step,
        env: BTreeMap<String, String>,
    },
    /// Invalid step generated inside a composite action.
    Invalid(String),
}

impl StepExecutor {
    pub(crate) fn from_step(step: Step, rc: &RunContext) -> Self {
        match step.step_type() {
            StepType::Run => Self::Run(step),
            StepType::UsesDockerUrl => Self::DockerUrl {
                step,
                env: BTreeMap::new(),
            },
            StepType::UsesActionLocal => {
                Self::Action(Box::new(ActionStep::new(step, ActionKind::Local)))
            }
            StepType::UsesActionRemote => {
                Self::Action(Box::new(ActionStep::new(step, ActionKind::Remote)))
            }
            StepType::Invalid => {
                let job = rc
                    .run
                    .as_ref()
                    .map(|run| run.job_id.clone())
                    .unwrap_or_default();
                Self::Invalid(format!(
                    "Invalid run/uses syntax for job:{job} step:{}",
                    step.display_name()
                ))
            }
            StepType::ReusableWorkflowLocal | StepType::ReusableWorkflowRemote => {
                Self::Invalid(format!(
                    "Unable to determine how to run job:{} step:{}",
                    rc.run
                        .as_ref()
                        .map(|run| run.job_id.clone())
                        .unwrap_or_default(),
                    step.display_name()
                ))
            }
        }
    }

    pub(crate) fn run_stage<'a>(
        &'a mut self,
        stage: StepStage,
        rc: &'a mut RunContext,
        logger: &'a RunLogger,
        cancellation: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<(), RunnerError>> {
        Box::pin(async move {
            match self {
                Self::Run(step) => {
                    if stage == StepStage::Main {
                        crate::step::run_step(rc, step, stage, logger, cancellation).await
                    } else {
                        Ok(())
                    }
                }
                Self::Invalid(message) => {
                    if stage == StepStage::Main {
                        Err(RunnerError::Message {
                            message: message.clone(),
                        })
                    } else {
                        Ok(())
                    }
                }
                Self::DockerUrl { step, env } => {
                    run_docker_url_stage(step, env, stage, rc, logger, cancellation).await
                }
                Self::Action(action) => action.run_stage(stage, rc, logger, cancellation).await,
            }
        })
    }
}

// --- Action step state ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActionKind {
    Local,
    Remote,
}

struct CompositeState {
    rc: RunContext,
    steps: Result<Vec<StepExecutor>, String>,
}

/// Action cache wrapper that mirrors Go's cache info logs.
///
/// Wraps `GoGitActionCache` (optionally offline) and `LocalRepositoryCache`
/// so matched local repositories and parent fetches log in Go's order.
pub(crate) struct LoggedCache<'a> {
    base: GoGitActionCache,
    offline: Option<GoGitActionCacheOfflineMode>,
    local: Option<LocalRepositoryCache>,
    logger: &'a RunLogger,
    cache_root: String,
}

impl LoggedCache<'_> {
    fn git_path(&self, cache_dir: &str) -> PathBuf {
        Path::new(&self.cache_root).join(format!("{}.git", safe_filename(cache_dir)))
    }
}

/// Builds a logged cache honoring offline mode and `--local-repository`.
///
/// Mirrors the `Config.ActionCache` construction in `cmd/root.go:651-677
/// @9ae6f10`: offline mode wraps the bare git cache, and local repository
/// overrides wrap the result and share the cache-dir mapping state.
pub(crate) fn logged_action_cache<'a>(rc: &RunContext, logger: &'a RunLogger) -> LoggedCache<'a> {
    let cache_root = action_cache_root(rc);
    let base = GoGitActionCache::new(cache_root.clone());
    let offline = if rc.config.action_offline_mode {
        Some(GoGitActionCacheOfflineMode::new(base.clone()))
    } else {
        None
    };
    let local = if rc.config.local_repositories.is_empty() {
        None
    } else {
        let dirs = rc
            .local_repository_cache_dirs
            .clone()
            .unwrap_or_else(|| Arc::new(Mutex::new(BTreeMap::new())));
        Some(LocalRepositoryCache::with_cache_dirs(
            Arc::new(base.clone()),
            rc.config.local_repositories.clone(),
            dirs,
        ))
    };
    LoggedCache {
        base,
        offline,
        local,
        logger,
        cache_root,
    }
}

impl ActionCache for LoggedCache<'_> {
    fn fetch(
        &self,
        cache_dir: &str,
        url: &str,
        ref_: &str,
        token: &str,
    ) -> Result<String, ActionCacheError> {
        if let Some(local) = &self.local {
            self.logger
                .debug(format!("LocalRepositoryCache fetch {url} with ref {ref_}"));
            if let Some(destination) = local.match_local(cache_dir, url, ref_) {
                self.logger.info(format!(
                    "LocalRepositoryCache matched {url} with ref {ref_} to {destination}"
                ));
                return Ok(ref_.to_owned());
            }
            self.logger.info(format!(
                "LocalRepositoryCache not matched {url} with Ref {ref_}"
            ));
        }
        let git_path = self.git_path(cache_dir);
        if self.offline.is_some() {
            self.logger.info(format!(
                "GoGitActionCacheOfflineMode fetch content {url} with ref {ref_} at {}",
                git_path.display()
            ));
        }
        self.logger.info(format!(
            "GoGitActionCache fetch {url} with ref {ref_} at {}",
            git_path.display()
        ));
        match self.base.fetch(cache_dir, url, ref_, token) {
            Ok(sha) => {
                self.logger.info(format!(
                    "GoGitActionCache fetch {url} with ref {ref_} at {} resolved to {sha}",
                    git_path.display()
                ));
                if let Some(offline) = &self.offline
                    && offline.cached_sha(cache_dir, ref_).as_deref() != Some(sha.as_str())
                {
                    offline.store_sha(cache_dir, ref_, &sha)?;
                }
                Ok(sha)
            }
            Err(error) => {
                if let Some(offline) = &self.offline
                    && let Some(sha) = offline.cached_sha(cache_dir, ref_)
                {
                    return Ok(sha);
                }
                Err(error)
            }
        }
    }

    fn get_tar_archive(
        &self,
        cache_dir: &str,
        sha: &str,
        include_prefix: &str,
    ) -> Result<Vec<u8>, ActionCacheError> {
        if let Some(local) = &self.local {
            if let Some(destination) = local.matched_destination(cache_dir, sha) {
                self.logger.info(format!(
                    "LocalRepositoryCache read cachedir {cache_dir} with ref {sha} and subpath '{include_prefix}' from {destination}"
                ));
                return local.read_local_tar_archive(cache_dir, sha, include_prefix);
            }
            self.logger.info(format!(
                "LocalRepositoryCache not matched cachedir {cache_dir} with Ref {sha} and subpath '{include_prefix}'"
            ));
        }
        let git_path = self.git_path(cache_dir);
        self.logger.info(format!(
            "GoGitActionCache get content {cache_dir} with sha {sha} subpath '{include_prefix}' at {}",
            git_path.display()
        ));
        self.base.get_tar_archive(cache_dir, sha, include_prefix)
    }
}

pub(crate) struct ActionStep {
    step: Step,
    kind: ActionKind,
    env: BTreeMap<String, String>,
    action: Option<Action>,
    remote: Option<RemoteAction>,
    cache_dir: String,
    resolved_sha: Option<String>,
    action_dir: String,
    composite: Option<CompositeState>,
    action_repository: String,
    action_ref: String,
    action_path_env: String,
}

impl ActionStep {
    fn new(step: Step, kind: ActionKind) -> Self {
        Self {
            step,
            kind,
            env: BTreeMap::new(),
            action: None,
            remote: None,
            cache_dir: String::new(),
            resolved_sha: None,
            action_dir: String::new(),
            composite: None,
            action_repository: String::new(),
            action_ref: String::new(),
            action_path_env: String::new(),
        }
    }

    fn cache<'a>(&self, rc: &RunContext, logger: &'a RunLogger) -> LoggedCache<'a> {
        logged_action_cache(rc, logger)
    }

    fn github_for_action(&self, rc: &RunContext) -> act_workflow::model::GithubContext {
        let mut github = rc.get_github_context();
        if self.kind == ActionKind::Remote
            && let Some(remote) = &self.remote
        {
            github.action_repository = remote.repository();
            github.action_ref = remote.ref_.clone();
        }
        if !self.action_repository.is_empty() {
            github.action_repository = self.action_repository.clone();
            github.action_ref = self.action_ref.clone();
        }
        github
    }

    async fn prepare_remote(
        &mut self,
        rc: &mut RunContext,
        logger: &RunLogger,
    ) -> Result<(), RunnerError> {
        if self.remote.is_some() && self.action.is_some() {
            return Ok(());
        }
        let remote = RemoteAction::parse(&self.step.uses).ok_or_else(|| RunnerError::Message {
            message: format!(
                "Expected format {{org}}/{{repo}}[/path]@ref. Actual '{}' Input string was not in a correct format",
                self.step.uses
            ),
        })?;
        let github = rc.get_github_context();
        let mut remote = remote;
        remote.url = github.server_url.clone();
        let mut fetch_token = github.token.clone();
        // Mirrors pkg/runner/step_action_remote.go:60-65 @9ae6f10: matching
        // GHE actions are fetched from github.com with the configured token.
        for action in &rc.config.replace_ghe_action_with_github_com {
            if format!("{}/{}", remote.org, remote.repo).eq_ignore_ascii_case(action) {
                remote.url = "https://github.com".to_owned();
                fetch_token = rc.config.replace_ghe_action_token_with_github_com.clone();
            }
        }
        if remote.is_checkout()
            && is_local_checkout(&github, &self.step)
            && !rc.config.no_skip_checkout
        {
            self.remote = Some(remote);
            return Ok(());
        }
        let cache_dir = format!("{}/{}", remote.org, remote.repo);
        let repo_url = format!("{}/{}", remote.url, cache_dir);
        let cache = self.cache(rc, logger);
        let sha = cache
            .fetch(&cache_dir, &repo_url, &remote.ref_, &fetch_token)
            .map_err(|error| RunnerError::Message {
                message: format!(
                    "failed to fetch \"{repo_url}\" version \"{}\": {error}",
                    remote.ref_
                ),
            })?;
        self.cache_dir = cache_dir.clone();
        self.resolved_sha = Some(sha.clone());
        self.remote = Some(remote.clone());
        self.action_repository = remote.repository();
        self.action_ref = remote.ref_.clone();
        self.action_dir = format!(
            "{}/{}",
            action_cache_root(rc),
            safe_filename(&self.step.uses)
        );

        let read_file = |filename: &str| -> Result<Vec<u8>, std::io::Error> {
            read_remote_action_file(&cache, &cache_dir, &sha, &remote.path, filename)
        };
        let action_dir = self.action_dir.clone();
        let write_file = |filename: &str, data: &[u8], mode: u32| -> Result<(), RunnerError> {
            if Path::new(&action_dir).is_dir() {
                rooted_write(&action_dir, filename, data, mode).map_err(|error| {
                    RunnerError::Message {
                        message: error.to_string(),
                    }
                })
            } else {
                if let Some(parent) = Path::new(filename).parent() {
                    std::fs::create_dir_all(parent).map_err(|error| RunnerError::Message {
                        message: error.to_string(),
                    })?;
                }
                std::fs::write(filename, data).map_err(|error| RunnerError::Message {
                    message: error.to_string(),
                })
            }
        };
        let action = read_action_impl(
            &self.step,
            &self.action_dir,
            &remote.path,
            read_file,
            write_file,
        )?;
        validate_remote_action_paths(
            &action.runs.main,
            &action.runs.pre,
            &action.runs.post,
            &action.runs.image,
            &remote.path,
        )
        .map_err(|error| RunnerError::Message {
            message: error.to_string(),
        })?;
        self.action_path_env = self
            .container_action_dir(rc, &remote_action_location(&self.action_dir, &remote.path))
            .1;
        self.action = Some(action);
        Ok(())
    }

    fn container_action_dir(&self, rc: &RunContext, action_location: &str) -> (String, String) {
        get_container_action_paths(&self.step, action_location, rc)
    }

    fn if_expression(&self, stage: StepStage, rc: &RunContext) -> String {
        match stage {
            StepStage::Pre => match &self.action {
                Some(action) => {
                    if self.kind == ActionKind::Remote
                        && let Some(remote) = &self.remote
                        && remote.is_checkout()
                    {
                        let github = rc.get_github_context();
                        if is_local_checkout(&github, &self.step) && !rc.config.no_skip_checkout {
                            return "false".to_owned();
                        }
                    }
                    action.runs.pre_if.clone()
                }
                None => "false".to_owned(),
            },
            StepStage::Main => step_if_value(&self.step.if_condition),
            StepStage::Post => self
                .action
                .as_ref()
                .map(|action| action.runs.post_if.clone())
                .unwrap_or_default(),
        }
    }

    fn has_pre_stage(&self) -> bool {
        let Some(action) = &self.action else {
            return false;
        };
        match action.runs.using {
            ActionRunsUsing::Composite => true,
            ActionRunsUsing::Node12
            | ActionRunsUsing::Node16
            | ActionRunsUsing::Node20
            | ActionRunsUsing::Node24 => !action.runs.pre.is_empty(),
            ActionRunsUsing::Docker => !action.runs.pre_entrypoint.is_empty(),
        }
    }

    fn has_post_stage(&self) -> bool {
        let Some(action) = &self.action else {
            return false;
        };
        match action.runs.using {
            ActionRunsUsing::Composite => true,
            ActionRunsUsing::Node12
            | ActionRunsUsing::Node16
            | ActionRunsUsing::Node20
            | ActionRunsUsing::Node24 => !action.runs.post.is_empty(),
            ActionRunsUsing::Docker => !action.runs.post_entrypoint.is_empty(),
        }
    }

    fn should_run_post(&self, rc: &RunContext) -> bool {
        let Some(result) = rc.step_results.get(&self.step.id) else {
            return false;
        };
        if result.conclusion == StepStatus::Skipped {
            return false;
        }
        self.action.is_some()
    }

    async fn run_stage(
        &mut self,
        stage: StepStage,
        rc: &mut RunContext,
        logger: &RunLogger,
        cancellation: &CancellationToken,
    ) -> Result<(), RunnerError> {
        match (stage, self.kind) {
            (StepStage::Pre, ActionKind::Local) => {
                self.env = BTreeMap::new();
                return Ok(());
            }
            (StepStage::Pre, ActionKind::Remote) => {
                self.env = BTreeMap::new();
                self.prepare_remote(rc, logger).await?;
                if !self.has_pre_stage() {
                    return Ok(());
                }
            }
            (StepStage::Main, ActionKind::Remote) => {
                self.prepare_remote(rc, logger).await?;
            }
            (StepStage::Post, _) if !self.has_post_stage() || !self.should_run_post(rc) => {
                return Ok(());
            }
            _ => {}
        }
        let if_expression = self.if_expression(stage, rc);
        self.run_guarded(stage, &if_expression, rc, logger, cancellation)
            .await
    }

    async fn run_guarded(
        &mut self,
        stage: StepStage,
        if_expression: &str,
        rc: &mut RunContext,
        job_logger: &RunLogger,
        cancellation: &CancellationToken,
    ) -> Result<(), RunnerError> {
        rc.init_expression_evaluator();
        let step_display = rc
            .expr_eval
            .as_ref()
            .map(|evaluator| evaluator.interpolate(&self.step.display_name()))
            .unwrap_or_default();
        let logger = job_logger.with_step(&self.step.id, &step_display, stage.as_str());
        rc.current_step = self.step.id.clone();
        let mut step_result = StepResult {
            outcome: StepStatus::Success,
            conclusion: StepStatus::Success,
            outputs: BTreeMap::new(),
        };
        if stage == StepStage::Main {
            rc.step_results
                .insert(rc.current_step.clone(), step_result.clone());
        }
        setup_env(rc, &self.step, &mut self.env)?;
        let action_github = self.github_for_action(rc);
        let runtime = rc.config.runtime.clone();
        rc.with_github_env(&action_github, &mut self.env, &runtime);
        rc.cancelled = cancellation.is_cancelled();
        let run_step = match is_step_enabled(rc, &self.env, if_expression, stage) {
            Ok(value) => value,
            Err(error) => {
                step_result.outcome = StepStatus::Failure;
                step_result.conclusion = StepStatus::Failure;
                write_step_result(rc, stage == StepStage::Main, &self.step.id, &step_result);
                return Err(error);
            }
        };
        if !run_step {
            step_result.outcome = StepStatus::Skipped;
            step_result.conclusion = StepStatus::Skipped;
            if stage == StepStage::Main {
                write_step_result(rc, true, &self.step.id, &step_result);
                let extra = BTreeMap::from([(
                    "stepResult".to_owned(),
                    serde_json::json!(step_result.outcome.as_str()),
                )]);
                logger.emit_with_extra(
                    LogLevel::Debug,
                    format!(
                        "Skipping step '{}' due to '{}'",
                        self.step.display_name(),
                        if_expression
                    ),
                    extra,
                );
            }
            return Ok(());
        }
        let mut step_string = step_display;
        if step_string.contains("::add-mask::") {
            step_string = "add-mask command".to_owned();
        }
        logger.info(format!("\u{2b50} Run {} {step_string}", stage.as_str()));
        let step_files = prepare_step_files(rc, &mut self.env).await?;
        let timeout_text = rc
            .expr_eval
            .as_ref()
            .map(|evaluator| evaluator.interpolate(&self.step.timeout_minutes))
            .unwrap_or_default();
        let timeout_minutes = parse_timeout_minutes(&timeout_text);
        let start_time = Instant::now();
        let exec_result = self
            .execute_body(
                stage,
                rc,
                &logger,
                cancellation,
                timeout_minutes,
                if_expression,
            )
            .await;
        let execution_time = start_time.elapsed();
        let mut final_error: Option<RunnerError> = None;
        match exec_result {
            Ok(()) => {
                let extra = BTreeMap::from([
                    (
                        "executionTime".to_owned(),
                        serde_json::json!(execution_time.as_nanos() as i64),
                    ),
                    (
                        "stepResult".to_owned(),
                        serde_json::json!(step_result.outcome.as_str()),
                    ),
                ]);
                logger.emit_with_extra(
                    LogLevel::Info,
                    format!(
                        "  \u{2705}  Success - {} {step_string} [{}]",
                        stage.as_str(),
                        format_go_duration(execution_time)
                    ),
                    extra,
                );
            }
            Err(error) => {
                step_result.outcome = StepStatus::Failure;
                match is_continue_on_error(rc, &self.env, &self.step.raw_continue_on_error) {
                    Err(parse_error) => {
                        step_result.conclusion = StepStatus::Failure;
                        write_step_result(
                            rc,
                            stage == StepStage::Main,
                            &self.step.id,
                            &step_result,
                        );
                        return Err(parse_error);
                    }
                    Ok(true) => {
                        logger.info("Failed but continue next step");
                        step_result.conclusion = StepStatus::Success;
                    }
                    Ok(false) => {
                        step_result.conclusion = StepStatus::Failure;
                        final_error = Some(error);
                    }
                }
                let extra = BTreeMap::from([
                    (
                        "executionTime".to_owned(),
                        serde_json::json!(execution_time.as_nanos() as i64),
                    ),
                    (
                        "stepResult".to_owned(),
                        serde_json::json!(step_result.outcome.as_str()),
                    ),
                ]);
                logger.emit_with_extra(
                    LogLevel::Info,
                    format!(
                        "  \u{274c}  Failure - {} {step_string} [{}]",
                        stage.as_str(),
                        format_go_duration(execution_time)
                    ),
                    extra,
                );
            }
        }
        write_step_result(rc, stage == StepStage::Main, &self.step.id, &step_result);
        let mut errors: Vec<String> = final_error
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        let dryrun = rc.config.dryrun;
        let collect =
            |errors: &mut Vec<String>, result: Result<(), crate::commands::CommandFileError>| {
                if let Err(error) = result {
                    errors.push(error.message);
                }
            };
        match &step_files {
            StepFiles::Host(step_files) => {
                collect(
                    &mut errors,
                    process_github_env_file_command(rc, &logger, &step_files.env_path),
                );
                collect(
                    &mut errors,
                    process_env_file_command(
                        rc,
                        &logger,
                        &step_files.state_path,
                        EnvFileTarget::State,
                    ),
                );
                collect(
                    &mut errors,
                    process_env_file_command(
                        rc,
                        &logger,
                        &step_files.output_path,
                        EnvFileTarget::Output,
                    ),
                );
                collect(
                    &mut errors,
                    process_summary_file_command(&logger, &step_files.summary_path, dryrun),
                );
                collect(
                    &mut errors,
                    update_extra_path_from_file(rc, &logger, &step_files.path_path, dryrun),
                );
            }
            StepFiles::Container(step_files) => {
                if let Some(container) = rc.container_env.clone() {
                    process_container_file_commands(
                        rc,
                        &logger,
                        &container,
                        step_files,
                        dryrun,
                        &mut errors,
                    )
                    .await;
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(RunnerError::Message {
                message: errors.join("\n"),
            })
        }
    }

    async fn execute_body(
        &mut self,
        stage: StepStage,
        rc: &mut RunContext,
        logger: &RunLogger,
        cancellation: &CancellationToken,
        timeout_minutes: Option<i64>,
        if_expression: &str,
    ) -> Result<(), RunnerError> {
        match stage {
            StepStage::Pre => {
                self.execute_pre(rc, logger, cancellation, timeout_minutes, if_expression)
                    .await
            }
            StepStage::Main => {
                self.execute_main(rc, logger, cancellation, timeout_minutes, if_expression)
                    .await
            }
            StepStage::Post => {
                self.execute_post(rc, logger, cancellation, timeout_minutes, if_expression)
                    .await
            }
        }
    }

    async fn execute_pre(
        &mut self,
        rc: &mut RunContext,
        logger: &RunLogger,
        cancellation: &CancellationToken,
        timeout_minutes: Option<i64>,
        if_expression: &str,
    ) -> Result<(), RunnerError> {
        populate_inputs(rc, &mut self.env, self.action.as_ref().unwrap());
        let action = self.action.clone().unwrap();
        let action_path = self
            .remote
            .as_ref()
            .map(|remote| remote.path.clone())
            .unwrap_or_default();
        let action_location = remote_action_location(&self.action_dir, &action_path);
        let (_, container_action_dir) =
            get_container_action_paths(&self.step, &action_location, rc);
        match action.runs.using {
            using if using.is_node() => {
                self.maybe_copy_to_action_dir(rc, logger, &action_path, &container_action_dir)
                    .await?;
                let args = vec![
                    node_tool(rc, &self.env),
                    posix_join(&container_action_dir, &action.runs.pre),
                ];
                apply_extra_path_for(rc, &mut self.env);
                exec_in_job_container(
                    rc,
                    &self.step,
                    &args,
                    &self.env,
                    "",
                    logger,
                    cancellation,
                    timeout_minutes,
                    if_expression,
                    StepStage::Pre,
                )
                .await
            }
            ActionRunsUsing::Docker => {
                let local = self.kind == ActionKind::Local;
                let (basedir, subpath) = if local {
                    (String::new(), container_action_dir.clone())
                } else {
                    (self.action_dir.clone(), action_path.clone())
                };
                self.exec_as_docker(
                    rc,
                    &action,
                    &action_path,
                    &basedir,
                    &subpath,
                    local,
                    "pre-entrypoint",
                    logger,
                    cancellation,
                    timeout_minutes,
                    if_expression,
                    StepStage::Pre,
                )
                .await
            }
            ActionRunsUsing::Composite => {
                self.run_composite(StepStage::Pre, rc, logger, cancellation)
                    .await?;
                if self
                    .composite
                    .as_ref()
                    .is_some_and(|state| state.steps.is_err())
                {
                    return Err(RunnerError::Message {
                        message: "missing steps in composite action".to_owned(),
                    });
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn execute_main(
        &mut self,
        rc: &mut RunContext,
        logger: &RunLogger,
        cancellation: &CancellationToken,
        timeout_minutes: Option<i64>,
        if_expression: &str,
    ) -> Result<(), RunnerError> {
        if self.kind == ActionKind::Remote
            && let Some(remote) = self.remote.clone()
            && remote.is_checkout()
        {
            let github = rc.get_github_context();
            if is_local_checkout(&github, &self.step) && !rc.config.no_skip_checkout {
                if rc.config.bind_workdir {
                    logger
                        .debug("Skipping local actions/checkout because you bound your workspace");
                    return Ok(());
                }
                // Mirrors `stepActionRemote.main` (`pkg/runner/step_action_remote.go:186-193 @9ae6f10`):
                // local checkout copies the host workdir (optionally into `with.path`) instead of
                // fetching the remote action.
                let with_path = self.step.with.get("path").map_or("", String::as_str);
                let interpolated = rc.new_expression_evaluator().interpolate(with_path);
                let workdir = rc.config.workdir.clone();
                let source = PathBuf::from(&workdir);
                if let Some(container) = &rc.container_env {
                    let target = posix_join(container.workspace(), &interpolated);
                    if !rc.config.dryrun {
                        logger.info(format!(
                            "  \u{1f433}  docker cp src={workdir}{sep}. dst={target}",
                            sep = std::path::MAIN_SEPARATOR
                        ));
                        let archive = crate::host::archive_directory(&source).map_err(|error| {
                            RunnerError::Message {
                                message: error.to_string(),
                            }
                        })?;
                        container.copy_archive_to_dir(&target, &archive).await?;
                        container.chown_path(logger, &target).await;
                    }
                    return Ok(());
                }
                if let Some(host) = &rc.host_env {
                    let dest = PathBuf::from(host.to_container_path(&workdir)).join(&interpolated);
                    if dest != source {
                        copy_dir_filtered(&source, &dest, rc.config.use_gitignore)?;
                    }
                }
                return Ok(());
            }
        }
        if self.action.is_none() {
            if self.kind == ActionKind::Local {
                if rc.config.dryrun {
                    return Ok(());
                }
                self.prepare_local(rc).await?;
            } else {
                return Err(RunnerError::Message {
                    message: format!(
                        "Expected format {{org}}/{{repo}}[/path]@ref. Actual '{}' Input string was not in a correct format",
                        self.step.uses
                    ),
                });
            }
        }
        let action = self.action.clone().unwrap();
        let action_path = self
            .remote
            .as_ref()
            .map(|remote| remote.path.clone())
            .unwrap_or_default();
        let github = self.github_for_action(rc);
        let step_model = self.step.clone();
        setup_action_env(rc, &step_model, &mut self.env, &action, &github)?;
        let action_location = remote_action_location(&self.action_dir, &action_path);
        let (action_name, container_action_dir) =
            get_container_action_paths(&self.step, &action_location, rc);
        self.action_path_env = container_action_dir.clone();
        match action.runs.using {
            using if using.is_node() => {
                self.maybe_copy_to_action_dir(rc, logger, &action_path, &container_action_dir)
                    .await?;
                let args = vec![
                    node_tool(rc, &self.env),
                    posix_join(&container_action_dir, &action.runs.main),
                ];
                logger.debug(format!(
                    "executing remote job container: {}",
                    args.join(" ")
                ));
                apply_extra_path_for(rc, &mut self.env);
                exec_in_job_container(
                    rc,
                    &self.step,
                    &args,
                    &self.env,
                    "",
                    logger,
                    cancellation,
                    timeout_minutes,
                    if_expression,
                    StepStage::Main,
                )
                .await
            }
            ActionRunsUsing::Docker => {
                let local = self.kind == ActionKind::Local;
                let (basedir, subpath) = if local {
                    (String::new(), container_action_dir.clone())
                } else {
                    (self.action_dir.clone(), action_path.clone())
                };
                self.exec_as_docker(
                    rc,
                    &action,
                    &action_name,
                    &basedir,
                    &subpath,
                    local,
                    "entrypoint",
                    logger,
                    cancellation,
                    timeout_minutes,
                    if_expression,
                    StepStage::Main,
                )
                .await
            }
            ActionRunsUsing::Composite => {
                self.maybe_copy_to_action_dir(rc, logger, &action_path, &container_action_dir)
                    .await?;
                self.exec_as_composite(rc, logger, cancellation).await
            }
            other => Err(RunnerError::Message {
                message: format!(
                    "The runs.using key must be one of: [docker node12 node16 node20 node24 composite], got {}",
                    other
                ),
            }),
        }
    }

    async fn execute_post(
        &mut self,
        rc: &mut RunContext,
        logger: &RunLogger,
        cancellation: &CancellationToken,
        timeout_minutes: Option<i64>,
        if_expression: &str,
    ) -> Result<(), RunnerError> {
        let Some(action) = self.action.clone() else {
            return Ok(());
        };
        populate_saved_state(rc, &self.step.id, &mut self.env);
        populate_inputs(rc, &mut self.env, &action);
        let action_path = self
            .remote
            .as_ref()
            .map(|remote| remote.path.clone())
            .unwrap_or_default();
        let action_location = remote_action_location(&self.action_dir, &action_path);
        let (action_name, container_action_dir) =
            get_container_action_paths(&self.step, &action_location, rc);
        match action.runs.using {
            using if using.is_node() => {
                let args = vec![
                    node_tool(rc, &self.env),
                    posix_join(&container_action_dir, &action.runs.post),
                ];
                logger.debug(format!(
                    "executing remote job container: {}",
                    args.join(" ")
                ));
                apply_extra_path_for(rc, &mut self.env);
                exec_in_job_container(
                    rc,
                    &self.step,
                    &args,
                    &self.env,
                    "",
                    logger,
                    cancellation,
                    timeout_minutes,
                    if_expression,
                    StepStage::Post,
                )
                .await
            }
            ActionRunsUsing::Docker => {
                let local = self.kind == ActionKind::Local;
                let (basedir, subpath) = if local {
                    (String::new(), container_action_dir.clone())
                } else {
                    (self.action_dir.clone(), action_path.clone())
                };
                self.exec_as_docker(
                    rc,
                    &action,
                    &action_name,
                    &basedir,
                    &subpath,
                    local,
                    "post-entrypoint",
                    logger,
                    cancellation,
                    timeout_minutes,
                    if_expression,
                    StepStage::Post,
                )
                .await
            }
            ActionRunsUsing::Composite => {
                self.maybe_copy_to_action_dir(rc, logger, &action_path, &container_action_dir)
                    .await?;
                self.run_composite(StepStage::Post, rc, logger, cancellation)
                    .await
            }
            _ => Ok(()),
        }
    }

    async fn prepare_local(&mut self, rc: &mut RunContext) -> Result<(), RunnerError> {
        let action_dir =
            resolve_local_action_dir(&rc.config.workdir, &self.step.uses).map_err(|error| {
                RunnerError::Message {
                    message: error.to_string(),
                }
            })?;
        self.action_dir = action_dir.to_string_lossy().into_owned();

        let workspace_root = rc.config.workdir.clone();
        let relative = os_safe_relative_path(&self.action_dir, &workspace_root);
        let is_host = rc.host_env.is_some();
        let container_action_dir = if is_host {
            let host = rc.host_env.as_ref().unwrap();
            let base = host.to_container_path(&rc.config.workdir);
            if relative.is_empty() {
                // Mirrors `getContainerActionPaths` (pkg/runner/action.go:483-502
                // @9ae6f10): a local action at the workspace root reads from the
                // copied workspace root, where earlier steps may have written
                // action.yml/Dockerfile.
                base
            } else {
                lets_copy_host_action(rc, &action_dir, &self.step)?;
                format!("{base}/{relative}")
            }
        } else {
            let container = rc.container_env.as_ref().unwrap();
            if relative.is_empty() {
                container.workspace().to_owned()
            } else {
                format!("{}/{relative}", container.workspace())
            }
        };

        let reader_root = container_action_dir.clone();
        let host_mode = is_host;
        let mut prefetched: BTreeMap<String, Result<Vec<u8>, std::io::Error>> = BTreeMap::new();
        if !host_mode && let Some(container) = rc.container_env.clone() {
            for filename in ["action.yml", "action.yaml", "Dockerfile"] {
                let path = posix_join(&reader_root, filename);
                let result = match container.read_archive(&path).await {
                    Ok(archive) => act_container::archive::read_first_file_bytes_from_tar(&archive)
                        .map_err(|error| {
                            std::io::Error::new(std::io::ErrorKind::NotFound, error.to_string())
                        }),
                    Err(error) => Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        error.to_string(),
                    )),
                };
                prefetched.insert(filename.to_owned(), result);
            }
        }
        let read_file = move |filename: &str| -> Result<Vec<u8>, std::io::Error> {
            if host_mode {
                let full_path = posix_join(&reader_root, filename);
                std::fs::read(Path::new(&full_path)).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("lstat {full_path}: no such file or directory"),
                        )
                    } else {
                        error
                    }
                })
            } else {
                match prefetched.get(filename) {
                    Some(Ok(bytes)) => Ok(bytes.clone()),
                    Some(Err(error)) => Err(std::io::Error::new(error.kind(), error.to_string())),
                    None => Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "not found",
                    )),
                }
            }
        };
        let root_for_write = workspace_root.clone();
        let write_file = move |filename: &str, data: &[u8], mode: u32| -> Result<(), RunnerError> {
            rooted_write(&root_for_write, filename, data, mode).map_err(|error| {
                RunnerError::Message {
                    message: error.to_string(),
                }
            })
        };
        let action = read_action_impl(&self.step, &self.action_dir, "", read_file, write_file)?;
        self.action_path_env = container_action_dir;
        self.action = Some(action);
        Ok(())
    }

    async fn maybe_copy_to_action_dir(
        &self,
        rc: &RunContext,
        logger: &RunLogger,
        action_path: &str,
        container_action_dir: &str,
    ) -> Result<(), RunnerError> {
        if self.kind != ActionKind::Remote {
            if self.kind == ActionKind::Local
                && let Some(host) = &rc.host_env
            {
                // Local actions execute from the copied host scratch path.
                let action_dir = PathBuf::from(&self.action_dir);
                let action_name = os_safe_relative_path(&self.action_dir, &rc.config.workdir);
                let action_name = if action_name.is_empty() {
                    action_dir
                        .file_name()
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    action_name
                };
                let dest =
                    PathBuf::from(host.to_container_path(&rc.config.workdir)).join(action_name);
                copy_dir_filtered(&action_dir, &dest, rc.config.use_gitignore)?;
            }
            return Ok(());
        }
        let mut dest = container_action_dir
            .strip_suffix(action_path)
            .unwrap_or(container_action_dir)
            .to_owned();
        if !dest.ends_with('/') {
            dest.push('/');
        }
        if rc.config.dryrun {
            return Ok(());
        }
        let cache = self.cache(rc, logger);
        let sha = self.resolved_sha.as_deref().unwrap_or("");
        let archive = cache
            .get_tar_archive(&self.cache_dir, sha, "")
            .map_err(|error| RunnerError::Message {
                message: error.to_string(),
            })?;
        if let Some(host) = &rc.host_env {
            host.extract_tar(Path::new(dest.trim_end_matches('/')), &archive)
                .map_err(|error| RunnerError::Message {
                    message: error.to_string(),
                })?;
        } else if let Some(container) = &rc.container_env {
            container.copy_archive_to_dir(&dest, &archive).await?;
            container.chown_path(logger, &dest).await;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn exec_as_docker(
        &self,
        rc: &mut RunContext,
        action: &Action,
        action_name: &str,
        basedir: &str,
        subpath: &str,
        local_action: bool,
        entrypoint_type: &str,
        logger: &RunLogger,
        cancellation: &CancellationToken,
        timeout_minutes: Option<i64>,
        if_expression: &str,
        stage: StepStage,
    ) -> Result<(), RunnerError> {
        let mut env = self.env.clone();
        let image;
        let mut force_pull = false;
        let mut prep_build: Option<(String, Vec<u8>, String, String)> = None;
        if let Some(pinned) = action.runs.image.strip_prefix("docker://") {
            image = pinned.to_owned();
            force_pull = rc.config.force_pull;
        } else {
            let sanitized: String = action_name
                .chars()
                .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
                .collect();
            let trimmed = format!("{sanitized}-dockeraction:latest");
            image = format!("act-{}", trimmed.trim_start_matches('-')).to_lowercase();
            let (context_dir, file_name) =
                resolve_docker_context(subpath, &action.runs.image, local_action).map_err(
                    |error| RunnerError::Message {
                        message: error.to_string(),
                    },
                )?;
            let host_context = if local_action {
                context_dir.clone()
            } else {
                join_under(basedir, context_dir.trim_end_matches('/'))
                    .map_err(|error| RunnerError::Message {
                        message: error.to_string(),
                    })?
                    .to_string_lossy()
                    .into_owned()
            };
            if local_action {
                let root = if let Some(container) = &rc.container_env {
                    container.workspace().to_owned()
                } else if let Some(host) = &rc.host_env {
                    host.to_container_path(&rc.config.workdir)
                } else {
                    rc.config.workdir.clone()
                };
                reject_host_context_escape(&root, &context_dir).map_err(|error| {
                    RunnerError::Message {
                        message: error.to_string(),
                    }
                })?;
            }
            let platform_text = rc.config.container_architecture.clone();
            let platform = parse_container_platform(&platform_text)?;
            let runtime = rc.container_runtime.clone();
            if !rc.config.dryrun {
                if let Some(runtime) = &runtime {
                    let image_ref = ImageRef::new(image.clone())?;
                    let any = runtime
                        .image_exists(&image_ref, None)
                        .await
                        .map_err(container_error)?;
                    let correct = runtime
                        .image_exists(&image_ref, platform.as_ref())
                        .await
                        .map_err(container_error)?;
                    if any && !correct {
                        let removed = runtime
                            .remove_image(&image_ref, true, true)
                            .await
                            .map_err(container_error)?;
                        if !removed {
                            return Err(RunnerError::Message {
                                message: format!("failed to remove image '{image}'"),
                            });
                        }
                    }
                    let need_build = !correct || rc.config.force_rebuild;
                    if need_build {
                        let build_context: Vec<u8> = if local_action {
                            if let Some(host) = &rc.host_env {
                                host.archive_path(Path::new(&context_dir))
                                    .map_err(|error| RunnerError::Message {
                                        message: error.to_string(),
                                    })?
                            } else if let Some(container) = &rc.container_env {
                                container.read_archive(&format!("{context_dir}/.")).await?
                            } else {
                                Vec::new()
                            }
                        } else {
                            let cache = self.cache(rc, logger);
                            let sha = self.resolved_sha.as_deref().unwrap_or("");
                            cache
                                .get_tar_archive(&self.cache_dir, sha, &context_dir)
                                .map_err(|error| RunnerError::Message {
                                    message: error.to_string(),
                                })?
                        };
                        prep_build = Some((image.clone(), build_context, file_name, host_context));
                    }
                } else if self.cache_dir.is_empty() && local_action {
                    // Defer the runtime error until actually running.
                } else {
                    prep_build = Some((image.clone(), Vec::new(), file_name, host_context));
                }
            } else if !local_action || rc.container_env.is_some() {
                prep_build = Some((image.clone(), Vec::new(), file_name, host_context));
            }
        }
        let mut step_env_for_eval = env.clone();
        let eval = rc.new_step_expression_evaluator(&step_env_for_eval);
        let mut cmd = split_shell_words(
            &eval.interpolate(self.step.with.get("args").map(String::as_str).unwrap_or("")),
        )
        .map_err(|message| RunnerError::Message { message })?;
        if cmd.is_empty() {
            cmd = action.runs.args.clone();
            eval_docker_args(rc, action, &self.step, &mut cmd, &mut step_env_for_eval);
        }
        env = step_env_for_eval;
        let entrypoint_text = eval.interpolate(
            self.step
                .with
                .get(entrypoint_type)
                .map(String::as_str)
                .unwrap_or(""),
        );
        let mut entrypoint: Vec<String> = entrypoint_text
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if entrypoint.is_empty() {
            let fallback: String = match entrypoint_type {
                "pre-entrypoint" => action.runs.pre_entrypoint.clone(),
                "entrypoint" => action.runs.entrypoint.clone(),
                "post-entrypoint" => action.runs.post_entrypoint.clone(),
                _ => String::new(),
            };
            if !fallback.is_empty() {
                entrypoint = split_shell_words(&fallback)
                    .map_err(|message| RunnerError::Message { message })?;
            }
        }
        if let Some((tag, context, file_name, host_context)) = prep_build {
            let platform_text = rc.config.container_architecture.clone();
            let platform = parse_container_platform(&platform_text)?;
            let mut build_context = context;
            if build_context.is_empty()
                && !rc.config.dryrun
                && local_action
                && let Some(host) = &rc.host_env
            {
                let (context_dir, _) =
                    resolve_docker_context(subpath, &action.runs.image, local_action).map_err(
                        |error| RunnerError::Message {
                            message: error.to_string(),
                        },
                    )?;
                build_context = host
                    .archive_path(Path::new(&context_dir))
                    .map_err(|error| RunnerError::Message {
                        message: error.to_string(),
                    })?;
            }
            if platform.is_some() {
                logger.info(format!(
                    "  \u{1f433}  docker build -t {tag} --platform {platform_text} {host_context}"
                ));
            } else {
                logger.info(format!("  \u{1f433}  docker build -t {tag} {host_context}"));
            }
            if !rc.config.dryrun {
                let runtime = rc.container_runtime.clone().ok_or_else(|| RunnerError::Message {
                    message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
                })?;
                let username = rc
                    .config
                    .secrets
                    .get("DOCKER_USERNAME")
                    .cloned()
                    .unwrap_or_default();
                let password = rc
                    .config
                    .secrets
                    .get("DOCKER_PASSWORD")
                    .cloned()
                    .unwrap_or_default();
                let auth = pull_auth(&rc.config, &tag, &username, &password)?;
                runtime
                    .build_image(&BuildImageRequest {
                        tag: ImageRef::new(tag.clone())?,
                        context: build_context,
                        dockerfile: file_name,
                        platform,
                        auth,
                    })
                    .await
                    .map_err(container_error)?;
            }
        }
        run_step_container(
            rc,
            &self.step,
            &self.step.id,
            &image,
            &cmd,
            &entrypoint,
            &env,
            force_pull,
            true,
            logger,
            cancellation,
            timeout_minutes,
            if_expression,
            stage,
        )
        .await
    }

    async fn exec_as_composite(
        &mut self,
        rc: &mut RunContext,
        logger: &RunLogger,
        cancellation: &CancellationToken,
    ) -> Result<(), RunnerError> {
        // Mirrors `execAsComposite` (pkg/runner/action_composite.go:84-123
        // @9ae6f10): outputs and env updates are mapped even when a composite
        // step failed, before returning the collected job error.
        let composite_result = self
            .run_composite(StepStage::Main, rc, logger, cancellation)
            .await;
        let Some(action) = self.action.clone() else {
            composite_result?;
            return Ok(());
        };
        let Some(composite) = &mut self.composite else {
            return Ok(());
        };
        let composite_evaluator = composite.rc.new_expression_evaluator();
        let mut outputs = Vec::new();
        for (name, output) in &action.outputs {
            outputs.push((name.clone(), composite_evaluator.interpolate(&output.value)));
        }
        let composite_global_env = composite.rc.global_env.clone();
        let composite_extra_path = composite.rc.extra_path.clone();
        for (name, value) in outputs {
            set_step_output(rc, logger, &name, &value, rc.current_step.clone());
        }
        if rc.is_environment_case_insensitive() {
            merge_into_map_case_insensitive(&mut rc.global_env, &[&composite_global_env]);
            let env = rc.get_env();
            merge_into_map_case_insensitive(env, &[&composite_global_env]);
        } else {
            merge_into_map_case_sensitive(&mut rc.global_env, &[&composite_global_env]);
            let env = rc.get_env();
            merge_into_map_case_sensitive(env, &[&composite_global_env]);
        }
        rc.extra_path = composite_extra_path;
        composite_result
    }

    async fn run_composite(
        &mut self,
        stage: StepStage,
        rc: &mut RunContext,
        logger: &RunLogger,
        cancellation: &CancellationToken,
    ) -> Result<(), RunnerError> {
        let Some(action) = self.action.clone() else {
            return Err(RunnerError::Message {
                message: "missing steps in composite action".to_owned(),
            });
        };
        if self.composite.is_none() {
            self.build_composite_context(rc, &action)?;
        }
        let Some(mut composite) = self.composite.take() else {
            return Err(RunnerError::Message {
                message: "missing steps in composite action".to_owned(),
            });
        };
        let result = match (&mut composite.steps, stage) {
            (Err(message), StepStage::Main) => Err(RunnerError::Message {
                message: message.clone(),
            }),
            (Err(_), StepStage::Pre | StepStage::Post) => Err(RunnerError::Message {
                message: "missing steps in composite action".to_owned(),
            }),
            (Ok(steps), StepStage::Pre) => {
                // Mirrors `newCompositeStepLogExecutor`
                // (`pkg/runner/action_composite.go:222-236 @9ae6f10`): child
                // pre errors are logged and swallowed, recording the job error.
                let composite_logger = logger.with_composite_step(&self.step.id);
                for step in steps.iter_mut() {
                    let child_logger = if let Some(id) = step_step_id(step) {
                        composite_logger.with_composite_step(id)
                    } else {
                        composite_logger.clone()
                    };
                    if let Err(error) = step
                        .run_stage(
                            StepStage::Pre,
                            &mut composite.rc,
                            &child_logger,
                            cancellation,
                        )
                        .await
                    {
                        child_logger.error(error.to_string());
                        rc.pending_job_error = Some(error.to_string());
                    }
                }
                Ok(())
            }
            (Ok(steps), StepStage::Main) => {
                let composite_logger = logger.with_composite_step(&self.step.id);
                let mut first_error = None;
                for step in steps.iter_mut() {
                    let child_logger = if let Some(id) = step_step_id(step) {
                        composite_logger.with_composite_step(id)
                    } else {
                        composite_logger.clone()
                    };
                    if let Err(error) = step
                        .run_stage(
                            StepStage::Main,
                            &mut composite.rc,
                            &child_logger,
                            cancellation,
                        )
                        .await
                    {
                        child_logger.error(error.to_string());
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
                match first_error {
                    Some(error) => Err(error),
                    None => Ok(()),
                }
            }
            (Ok(steps), StepStage::Post) => {
                if steps.is_empty() {
                    // Mirrors `runPostStep` (`pkg/runner/action.go:704-712
                    // @9ae6f10`): a composite action without steps has no post
                    // executor.
                    return {
                        self.composite = Some(composite);
                        Err(RunnerError::Message {
                            message: "missing steps in composite action".to_owned(),
                        })
                    };
                }
                let composite_logger = logger.with_composite_step(&self.step.id);
                for step in steps.iter_mut().rev() {
                    let child_logger = if let Some(id) = step_step_id(step) {
                        composite_logger.with_composite_step(id)
                    } else {
                        composite_logger.clone()
                    };
                    if let Err(error) = step
                        .run_stage(
                            StepStage::Post,
                            &mut composite.rc,
                            &child_logger,
                            cancellation,
                        )
                        .await
                    {
                        child_logger.error(error.to_string());
                        rc.pending_job_error = Some(error.to_string());
                    }
                }
                Ok(())
            }
        };
        self.composite = Some(composite);
        result
    }

    fn build_composite_context(
        &mut self,
        parent: &mut RunContext,
        action: &Action,
    ) -> Result<(), RunnerError> {
        let remote = self.remote.clone();
        let mut github = parent.get_github_context();
        if self.kind == ActionKind::Remote
            && let Some(remote) = &remote
        {
            github.action_repository = remote.repository();
            github.action_ref = remote.ref_.clone();
        }
        let step_env = self.env.clone();
        let input_evaluator = parent.new_step_expression_evaluator_ext(&step_env, false);
        let mut env = BTreeMap::new();
        for (key, value) in &step_env {
            if !key.starts_with("INPUT_") {
                env.insert(key.clone(), value.clone());
            }
        }
        for (input_id, input) in &action.inputs {
            let env_key = input_env_key(input_id);
            if self.step.with.contains_key(input_id) && step_env.contains_key(&env_key) {
                if let Some(value) = step_env.get(&env_key) {
                    env.insert(env_key, value.clone());
                }
            } else {
                env.insert(env_key, input_evaluator.interpolate(&input.default));
            }
        }
        env.insert(
            "GITHUB_ACTION_REPOSITORY".to_owned(),
            github.action_repository.clone(),
        );
        env.insert("GITHUB_ACTION_REF".to_owned(), github.action_ref.clone());

        let run = parent.run.clone().map(|run| ModelRun {
            job_id: run.job_id.clone(),
            workflow: Workflow {
                name: run.workflow.name.clone(),
                jobs: BTreeMap::from([(run.job_id.clone(), Job::default())]),
                ..Workflow::default()
            },
        });
        let mut config = parent.config.clone();
        config.secrets = BTreeMap::new();
        let mut ancestors = parent.composite_ancestors.clone();
        ancestors.push(parent.current_step.clone());
        let mut composite_rc = RunContext {
            name: parent.name.clone(),
            job_name: parent.job_name.clone(),
            run,
            config,
            env: Some(env),
            global_env: parent.global_env.clone(),
            extra_path: parent.extra_path.clone(),
            step_results: BTreeMap::new(),
            action_path: self.action_path_env.clone(),
            masks: parent.masks.clone(),
            host_env: parent.host_env.clone(),
            container_env: parent.container_env.clone(),
            event_json: parent.event_json.clone(),
            node_tool_full_path: parent.node_tool_full_path.clone(),
            composite_ancestors: ancestors,
            container_runtime: parent.container_runtime.clone(),
            local_repository_cache_dirs: parent.local_repository_cache_dirs.clone(),
            ..RunContext::default()
        };
        composite_rc.init_expression_evaluator();
        let mut steps = Vec::new();
        let mut error = None;
        for (index, mut step) in action.runs.steps.clone().into_iter().enumerate() {
            if step.id.is_empty() {
                step.id = index.to_string();
            }
            let executor = StepExecutor::from_step(step, &composite_rc);
            if let StepExecutor::Invalid(message) = &executor {
                error = Some(message.clone());
                break;
            }
            steps.push(executor);
        }
        self.composite = Some(CompositeState {
            rc: composite_rc,
            steps: match error {
                Some(message) => Err(message),
                None => Ok(steps),
            },
        });
        Ok(())
    }
}

fn step_step_id(step: &StepExecutor) -> Option<&str> {
    match step {
        StepExecutor::Run(step) | StepExecutor::DockerUrl { step, .. } => Some(&step.id),
        StepExecutor::Action(action) => Some(&action.step.id),
        StepExecutor::Invalid(_) => None,
    }
}

fn action_cache_root(rc: &RunContext) -> String {
    if !rc.config.action_cache_dir.is_empty() {
        return rc.config.action_cache_dir.clone();
    }
    if let Some(xdg) = rc
        .config
        .process_env
        .get("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
    {
        return format!("{xdg}/act");
    }
    if let Some(home) = rc
        .config
        .process_env
        .get("HOME")
        .or_else(|| rc.config.process_env.get("USERPROFILE"))
        .filter(|value| !value.is_empty())
    {
        return format!("{home}/.cache/act");
    }
    std::env::temp_dir()
        .join("act")
        .to_string_lossy()
        .into_owned()
}

fn posix_join(base: &str, rel: &str) -> String {
    // Mirrors Go `path.Join` cleaning (used for action entry points such as
    // `./main.js`), which collapses `.` and duplicate separators.
    let joined = if base.is_empty() {
        rel.to_owned()
    } else if rel.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{rel}")
    };
    let absolute = joined.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let cleaned = parts.join("/");
    if absolute {
        format!("/{cleaned}")
    } else if cleaned.is_empty() {
        ".".to_owned()
    } else {
        cleaned
    }
}

fn remote_action_location(action_dir: &str, action_path: &str) -> String {
    if action_path.is_empty() {
        action_dir.to_owned()
    } else {
        posix_join(action_dir, action_path)
    }
}

fn get_container_action_paths(step: &Step, action_dir: &str, rc: &RunContext) -> (String, String) {
    let mut action_name;
    let container_action_dir;
    if step.step_type() != StepType::UsesActionRemote {
        action_name = os_safe_relative_path(action_dir, &rc.config.workdir);
        let base = if let Some(host) = &rc.host_env {
            host.to_container_path(&rc.config.workdir)
        } else if let Some(container) = &rc.container_env {
            container.workspace().to_owned()
        } else {
            rc.config.workdir.clone()
        };
        container_action_dir = format!("{base}/{action_name}");
        action_name = format!("./{action_name}");
    } else {
        let cache_root = action_cache_root(rc);
        action_name = os_safe_relative_path(action_dir, &cache_root);
        let base = if let Some(host) = &rc.host_env {
            host.act_path_string()
        } else if let Some(container) = &rc.container_env {
            container.act_path().to_owned()
        } else {
            CONTAINER_ACT_PATH.to_owned()
        };
        container_action_dir = format!("{base}/actions/{action_name}");
    }
    if action_name.is_empty() {
        action_name = Path::new(action_dir)
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    (action_name, container_action_dir)
}

fn input_env_key(input_id: &str) -> String {
    let upper = input_id.to_uppercase();
    let mut key = String::from("INPUT_");
    for ch in upper.chars() {
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '-' {
            key.push(ch);
        } else {
            key.push('_');
        }
    }
    key.to_uppercase()
}

fn setup_action_env(
    rc: &mut RunContext,
    step: &Step,
    env: &mut BTreeMap<String, String>,
    action: &Action,
    github: &act_workflow::model::GithubContext,
) -> Result<(), RunnerError> {
    rc.with_github_env(github, env, &rc.config.runtime);
    populate_saved_state(rc, &step.id, env);
    populate_inputs(rc, env, action);
    Ok(())
}

fn populate_saved_state(rc: &RunContext, step_id: &str, env: &mut BTreeMap<String, String>) {
    if let Some(state) = rc.intra_action_state.get(step_id) {
        for (name, value) in state {
            env.insert(format!("STATE_{name}"), value.clone());
        }
    }
}

fn populate_inputs(rc: &mut RunContext, env: &mut BTreeMap<String, String>, action: &Action) {
    let evaluator = rc.new_expression_evaluator();
    for (input_id, input) in &action.inputs {
        let key = input_env_key(input_id);
        env.entry(key)
            .or_insert_with(|| evaluator.interpolate(&input.default));
    }
}

fn node_tool(rc: &RunContext, _env: &BTreeMap<String, String>) -> String {
    if rc.node_tool_full_path.is_empty() {
        "node".to_owned()
    } else {
        rc.node_tool_full_path.clone()
    }
}

fn apply_extra_path_for(rc: &RunContext, env: &mut BTreeMap<String, String>) {
    if let Some(container) = &rc.container_env {
        apply_extra_path_container(rc, container, env);
    } else {
        apply_extra_path(rc, env);
    }
}

#[allow(clippy::too_many_arguments)]
async fn exec_in_job_container(
    rc: &mut RunContext,
    step: &Step,
    command: &[String],
    env: &BTreeMap<String, String>,
    workdir: &str,
    logger: &RunLogger,
    cancellation: &CancellationToken,
    timeout_minutes: Option<i64>,
    if_expression: &str,
    stage: StepStage,
) -> Result<(), RunnerError> {
    if let Some(host) = rc.host_env.clone() {
        let mut resolved = command.to_vec();
        let Some(program) = resolved.first().cloned() else {
            return Err(RunnerError::Message {
                message: "Cannot find:  in PATH".to_owned(),
            });
        };
        let path = if Path::new(&program).is_absolute() {
            PathBuf::from(&program)
        } else {
            find_in_path(&program, env).ok_or_else(|| RunnerError::Message {
                message: format!("Cannot find: {program} in PATH"),
            })?
        };
        resolved[0] = path.to_string_lossy().into_owned();
        let working_directory = effective_working_directory(&host, workdir);
        execute_host_command(
            rc,
            &resolved,
            env,
            &working_directory,
            logger,
            cancellation,
            timeout_minutes,
            if_expression,
            stage,
            step,
        )
        .await
    } else if let Some(container) = rc.container_env.clone() {
        execute_container_command(
            rc,
            &container,
            command,
            env,
            workdir,
            logger,
            cancellation,
            timeout_minutes,
            if_expression,
            stage,
        )
        .await
    } else {
        Err(RunnerError::Message {
            message: "host environment is not initialized".to_owned(),
        })
    }
}

fn container_error(error: act_container::ContainerError) -> RunnerError {
    RunnerError::Container(error)
}

// --- Action metadata reading ---

pub(crate) fn read_action_impl(
    step: &Step,
    action_dir: &str,
    action_path: &str,
    mut read_file: impl FnMut(&str) -> Result<Vec<u8>, std::io::Error>,
    mut write_file: impl FnMut(&str, &[u8], u32) -> Result<(), RunnerError>,
) -> Result<Action, RunnerError> {
    let mut all_errors: Vec<String> = Vec::new();
    let display = step.display_name();
    let mut add_error = |file_name: &str, error: Option<&std::io::Error>| {
        if let Some(error) = error {
            all_errors.push(format!(
                "failed to read '{file_name}' from action '{display}' with path '{action_path}' of step: {error}"
            ));
        } else {
            all_errors.clear();
        }
    };
    let mut content = None;
    let read_yml = read_file("action.yml");
    add_error("action.yml", read_yml.as_ref().err());
    let mut is_not_exist = read_yml
        .as_ref()
        .err()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    if let Ok(bytes) = &read_yml {
        content = Some(bytes.clone());
    }
    if is_not_exist {
        let read_yaml = read_file("action.yaml");
        add_error("action.yaml", read_yaml.as_ref().err());
        is_not_exist = read_yaml
            .as_ref()
            .err()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        if let Ok(bytes) = &read_yaml {
            content = Some(bytes.clone());
        }
        if is_not_exist {
            let read_dockerfile = read_file("Dockerfile");
            add_error("Dockerfile", read_dockerfile.as_ref().err());
            if read_dockerfile.is_ok() {
                return Ok(Action {
                    name: "(Synthetic)".to_owned(),
                    author: String::new(),
                    description: String::new(),
                    inputs: BTreeMap::new(),
                    outputs: BTreeMap::new(),
                    runs: act_workflow::action::ActionRuns {
                        using: ActionRunsUsing::Docker,
                        env: BTreeMap::new(),
                        main: String::new(),
                        pre: String::new(),
                        pre_if: "always()".to_owned(),
                        post: String::new(),
                        post_if: "always()".to_owned(),
                        image: "Dockerfile".to_owned(),
                        pre_entrypoint: String::new(),
                        entrypoint: String::new(),
                        post_entrypoint: String::new(),
                        args: Vec::new(),
                        steps: Vec::new(),
                    },
                    branding: act_workflow::action::Branding::default(),
                });
            }
            if let Some(value) = step.with.get("args") {
                let dest_rel = if action_path.is_empty() {
                    "trampoline.js".to_owned()
                } else {
                    format!(
                        "{}/trampoline.js",
                        action_path.replace('\\', "/").trim_end_matches('/')
                    )
                };
                let dest =
                    join_under(action_dir, &dest_rel).map_err(|error| RunnerError::Message {
                        message: error.to_string(),
                    })?;
                write_file(&dest.to_string_lossy(), TRAMPOLINE_JS.as_bytes(), 0o400)?;
                let default_cwd = if action_path.is_empty() {
                    action_dir.to_owned()
                } else {
                    format!("{action_dir}/{action_path}")
                };
                let mut inputs = BTreeMap::new();
                inputs.insert(
                    "cwd".to_owned(),
                    act_workflow::action::Input {
                        description: "(Actual working directory)".to_owned(),
                        required: false,
                        default: default_cwd,
                    },
                );
                inputs.insert(
                    "command".to_owned(),
                    act_workflow::action::Input {
                        description: "(Actual program)".to_owned(),
                        required: false,
                        default: value.clone(),
                    },
                );
                return Ok(Action {
                    name: "(Synthetic)".to_owned(),
                    author: String::new(),
                    description: String::new(),
                    inputs,
                    outputs: BTreeMap::new(),
                    runs: act_workflow::action::ActionRuns {
                        using: ActionRunsUsing::Node12,
                        env: BTreeMap::new(),
                        main: "trampoline.js".to_owned(),
                        pre: String::new(),
                        pre_if: "always()".to_owned(),
                        post: String::new(),
                        post_if: "always()".to_owned(),
                        image: String::new(),
                        pre_entrypoint: String::new(),
                        entrypoint: String::new(),
                        post_entrypoint: String::new(),
                        args: Vec::new(),
                        steps: Vec::new(),
                    },
                    branding: act_workflow::action::Branding::default(),
                });
            }
        }
    }
    if !all_errors.is_empty() {
        return Err(RunnerError::Message {
            message: all_errors.join("\n"),
        });
    }
    let Some(content) = content else {
        return Err(RunnerError::Message {
            message: format!(
                "failed to read 'action.yml' from action '{display}' with path '{action_path}' of step: not found"
            ),
        });
    };
    let text = String::from_utf8_lossy(&content);
    parse_action(&text).map_err(|error| RunnerError::Message {
        message: error.to_string(),
    })
}

fn read_remote_action_file(
    cache: &dyn ActionCache,
    cache_dir: &str,
    sha: &str,
    action_path: &str,
    filename: &str,
) -> Result<Vec<u8>, std::io::Error> {
    let mut spath = if action_path.is_empty() {
        filename.to_owned()
    } else {
        posix_join(action_path, filename)
    };
    for _ in 0..MAX_SYMLINK_DEPTH {
        let archive = cache
            .get_tar_archive(cache_dir, sha, &spath)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::NotFound, "not found"))?;
        let mut tar = tar::Archive::new(archive.as_slice());
        let mut entries = tar.entries().map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::NotFound, error.to_string())
        })?;
        let Some(entry) = entries.next() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "not found",
            ));
        };
        let mut entry = entry.map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::NotFound, error.to_string())
        })?;
        if entry.header().entry_type() == tar::EntryType::Symlink {
            let link = entry
                .link_name()
                .ok()
                .flatten()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            spath = act_actions::symlink_join(&spath, &link, ".")
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            continue;
        }
        let mut bytes = Vec::new();
        use std::io::Read;
        entry.read_to_end(&mut bytes).map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::NotFound, error.to_string())
        })?;
        return Ok(bytes);
    }
    Err(std::io::Error::other(format!(
        "max depth {MAX_SYMLINK_DEPTH} of symlinks exceeded while reading {spath}"
    )))
}

// --- Composite helpers ---

fn set_step_output(
    rc: &mut RunContext,
    logger: &RunLogger,
    name: &str,
    value: &str,
    current_step: String,
) {
    let mut step_id = current_step;
    let mut output_name = name.to_owned();
    if let Some((mapped_step, mapped_output)) = rc
        .output_mappings
        .get(&(step_id.clone(), output_name.clone()))
    {
        step_id = mapped_step.clone();
        output_name = mapped_output.clone();
    }
    if !rc.step_results.contains_key(&step_id) {
        logger.emit(
            LogLevel::Info,
            format!("  \u{2757}  no outputs used step '{step_id}'"),
        );
        return;
    }
    let extra = BTreeMap::from([
        ("command".to_owned(), serde_json::json!("set-output")),
        ("name".to_owned(), serde_json::json!(output_name)),
        ("arg".to_owned(), serde_json::json!(value)),
    ]);
    logger.emit_with_extra(
        LogLevel::Info,
        format!("  \u{2699}  ::set-output:: {output_name}={value}"),
        extra,
    );
    if let Some(result) = rc.step_results.get_mut(&step_id) {
        result.outputs.insert(output_name, value.to_owned());
    }
}

// --- Docker actions / docker:// steps ---

fn eval_docker_args(
    rc: &mut RunContext,
    action: &Action,
    step: &Step,
    cmd: &mut [String],
    env: &mut BTreeMap<String, String>,
) {
    let evaluator = rc.new_expression_evaluator();
    let mut inputs = BTreeMap::new();
    for (key, input) in &action.inputs {
        inputs.insert(key.clone(), evaluator.interpolate(&input.default));
    }
    for (key, value) in &step.with {
        inputs.insert(key.clone(), evaluator.interpolate(value));
    }
    if rc.is_environment_case_insensitive() {
        merge_into_map_case_insensitive(env, &[&inputs]);
    } else {
        merge_into_map_case_sensitive(env, &[&inputs]);
    }
    let step_evaluator = rc.new_step_expression_evaluator(env);
    for entry in cmd.iter_mut() {
        *entry = step_evaluator.interpolate(entry);
    }
    if rc.is_environment_case_insensitive() {
        merge_into_map_case_insensitive(env, &[&action.runs.env]);
    } else {
        merge_into_map_case_sensitive(env, &[&action.runs.env]);
    }
    let evaluator = rc.new_step_expression_evaluator(env);
    let keys: Vec<String> = env.keys().cloned().collect();
    for key in keys {
        if let Some(value) = env.get(&key).cloned() {
            env.insert(key, evaluator.interpolate(&value));
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_step_container(
    rc: &mut RunContext,
    step: &Step,
    step_id: &str,
    image: &str,
    cmd: &[String],
    entrypoint: &[String],
    env: &BTreeMap<String, String>,
    force_pull: bool,
    allow_options: bool,
    logger: &RunLogger,
    cancellation: &CancellationToken,
    timeout_minutes: Option<i64>,
    if_expression: &str,
    stage: StepStage,
) -> Result<(), RunnerError> {
    let platform_text = rc.config.container_architecture.clone();
    let platform = parse_container_platform(&platform_text)?;
    let username = rc
        .config
        .secrets
        .get("DOCKER_USERNAME")
        .cloned()
        .unwrap_or_default();
    let password = rc
        .config
        .secrets
        .get("DOCKER_PASSWORD")
        .cloned()
        .unwrap_or_default();
    let job_name = rc.job_container_name();
    let name = act_container::ContainerName::new(crate::context::create_container_name(&[
        &job_name, step_id,
    ]))?;
    let (binds, mounts, network, workdir) = step_container_layout(rc)?;
    let mut env_list: Vec<String> = env
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    env_list.push("RUNNER_TOOL_CACHE=/opt/hostedtoolcache".to_owned());
    env_list.push("RUNNER_OS=Linux".to_owned());
    let arch = match rc.runner.get("arch") {
        Some(act_expr::Value::String(text)) => text.clone(),
        _ => "X64".to_owned(),
    };
    env_list.push(format!("RUNNER_ARCH={arch}"));
    env_list.push("RUNNER_TEMP=/tmp".to_owned());
    let mut spec = ContainerSpec::new(ImageRef::new(image.to_owned())?);
    spec.name = Some(name.clone());
    spec.platform = platform.clone();
    spec.entrypoint = entrypoint.to_vec();
    spec.cmd = cmd.to_vec();
    spec.working_dir = Some(workdir.clone());
    spec.env = env_list;
    spec.binds = binds;
    spec.mounts = mounts;
    spec.network_mode = Some(network);
    spec.privileged = rc.config.privileged;
    spec.userns_mode = (!rc.config.userns_mode.is_empty()).then(|| rc.config.userns_mode.clone());
    spec.cap_add = rc.config.container_cap_add.clone();
    spec.cap_drop = rc.config.container_cap_drop.clone();
    let _ = allow_options;
    let runtime = rc.container_runtime.clone();
    log_pull(logger, image, &platform_text, &username, force_pull);
    if !rc.config.dryrun {
        let runtime = runtime.clone().ok_or_else(|| RunnerError::Message {
            message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
        })?;
        let auth = pull_auth(&rc.config, image, &username, &password)?;
        runtime
            .ensure_image(&act_container::EnsureImageRequest {
                image: ImageRef::new(image.to_owned())?,
                platform: platform.clone(),
                force: force_pull,
                auth,
            })
            .await
            .map_err(container_error)?;
    }
    if !rc.config.reuse_containers
        && !rc.config.dryrun
        && let Some(runtime) = &runtime
        && let Ok(containers) = runtime.list_containers(true).await
    {
        {
            let expected = name.as_str();
            for summary in containers {
                if summary
                    .names
                    .iter()
                    .any(|candidate| candidate.trim_start_matches('/') == expected)
                {
                    let _ = runtime
                        .remove_container(
                            &summary.id,
                            &act_container::RemoveContainerRequest {
                                force: true,
                                remove_volumes: true,
                            },
                        )
                        .await;
                }
            }
        }
    }
    log_create_or_run(
        logger,
        "create",
        image,
        &platform_text,
        entrypoint,
        cmd,
        spec.network_mode.as_deref().unwrap_or(""),
    );
    let mut container_id = None;
    if !rc.config.dryrun {
        let runtime = runtime.clone().ok_or_else(|| RunnerError::Message {
            message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
        })?;
        let id = runtime
            .create_container(&spec)
            .await
            .map_err(container_error)?;
        log_create_or_run(
            logger,
            "run",
            image,
            &platform_text,
            entrypoint,
            cmd,
            spec.network_mode.as_deref().unwrap_or(""),
        );
        runtime
            .start_container(&id)
            .await
            .map_err(container_error)?;
        container_id = Some(id);
    } else {
        log_create_or_run(
            logger,
            "run",
            image,
            &platform_text,
            entrypoint,
            cmd,
            spec.network_mode.as_deref().unwrap_or(""),
        );
    }

    let result = if let Some(id) = &container_id {
        let runtime = runtime.as_ref().unwrap();
        run_and_wait_container(
            rc,
            runtime,
            id,
            logger,
            cancellation,
            timeout_minutes,
            if_expression,
            stage,
            step,
        )
        .await
    } else {
        Ok(())
    };
    if let Some(id) = &container_id
        && !rc.config.reuse_containers
        && let Some(runtime) = &runtime
    {
        let _ = runtime
            .remove_container(
                id,
                &act_container::RemoveContainerRequest {
                    force: true,
                    remove_volumes: true,
                },
            )
            .await;
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_and_wait_container(
    rc: &mut RunContext,
    runtime: &Arc<dyn ContainerRuntime>,
    id: &act_container::ContainerId,
    logger: &RunLogger,
    cancellation: &CancellationToken,
    timeout_minutes: Option<i64>,
    _if_expression: &str,
    _stage: StepStage,
    _step: &Step,
) -> Result<(), RunnerError> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let sink = log_sink(move |_stream: LogStream, bytes: &[u8]| {
        let _ = tx.send(bytes.to_vec());
    });
    let log_cancel = CancellationToken::new();
    let logs_request = act_container::LogsRequest {
        follow: true,
        stdout: true,
        stderr: true,
        timestamps: false,
        tail: None,
    };
    let logs_token = log_cancel.clone();
    let logs_future = runtime.logs(id, &logs_request, &sink, &logs_token);
    let wait_token = act_container::CancellationToken::new();
    let wait_future = runtime.wait_container(id, &wait_token);
    tokio::pin!(logs_future);
    tokio::pin!(wait_future);
    let mut handler = crate::commands::CommandHandler::new();
    let mut pending = String::new();
    let mut output_error: Option<RunnerError> = None;
    let deadline = timeout_minutes
        .filter(|minutes| *minutes > 0)
        .map(|minutes| Instant::now() + Duration::from_secs((minutes as u64).saturating_mul(60)));
    let mut wait_result: Option<act_container::ExitCode> = None;
    loop {
        if cancellation.is_cancelled() || deadline.is_some_and(|at| Instant::now() >= at) {
            log_cancel.cancel();
            return Err(RunnerError::Message {
                message: "this step has been cancelled".to_owned(),
            });
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            item = rx.recv() => {
                if let Some(bytes) = item {
                    let text = String::from_utf8_lossy(&bytes);
                    pending.push_str(&text);
                    process_lines(&mut pending, rc, logger, &mut handler);
                }
            }
            res = &mut wait_future => {
                match res {
                    Ok(code) => wait_result = Some(code),
                    Err(error) => output_error = Some(container_error(error)),
                }
                break;
            }
        }
    }
    // Drain remaining output while the follow-log stream completes.
    let drain_deadline = Instant::now() + Duration::from_secs(2);
    let mut logs_finished = false;
    loop {
        if Instant::now() >= drain_deadline {
            break;
        }
        if logs_finished {
            match tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
                Ok(Some(bytes)) => {
                    pending.push_str(&String::from_utf8_lossy(&bytes));
                    process_lines(&mut pending, rc, logger, &mut handler);
                    continue;
                }
                _ => break,
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            item = rx.recv() => {
                if let Some(bytes) = item {
                    pending.push_str(&String::from_utf8_lossy(&bytes));
                    process_lines(&mut pending, rc, logger, &mut handler);
                }
            }
            _res = &mut logs_future => {
                logs_finished = true;
            }
        }
    }
    if !pending.is_empty() && !pending.ends_with('\n') {
        pending.push('\n');
        process_lines(&mut pending, rc, logger, &mut handler);
    }
    log_cancel.cancel();
    if let Some(error) = output_error {
        return Err(error);
    }
    if let Some(code) = wait_result
        && !code.is_success()
    {
        return Err(RunnerError::Message {
            message: format!("exit with `FAILURE`: {}", code.code()),
        });
    }
    Ok(())
}

fn process_lines(
    pending: &mut String,
    rc: &mut RunContext,
    logger: &RunLogger,
    handler: &mut crate::commands::CommandHandler,
) {
    while let Some(pos) = pending.find('\n') {
        let line = pending[..=pos].to_owned();
        pending.drain(..=pos);
        let keep = handler.handle_line(rc, logger, &line);
        if keep {
            let raw_logger = logger.with_raw_output();
            let level = if rc.config.log_output {
                LogLevel::Info
            } else {
                LogLevel::Debug
            };
            raw_logger.emit(level, line.trim_end_matches('\n'));
        }
    }
}

fn step_container_layout(
    rc: &RunContext,
) -> Result<(Vec<String>, Vec<act_container::Mount>, String, String), RunnerError> {
    let job_name = rc.job_container_name();
    if let Some(container) = &rc.container_env {
        let workspace = container.workspace().to_owned();
        let (binds, mounts) = get_binds_and_mounts(
            &rc.config,
            rc.job().cloned().as_ref(),
            &job_name,
            &workspace,
        )?;
        return Ok((binds, mounts, format!("container:{job_name}"), workspace));
    }
    let host = rc.host_env.as_ref().ok_or_else(|| RunnerError::Message {
        message: "host environment is not initialized".to_owned(),
    })?;
    let workspace = to_container_path(&rc.config.workdir)?;
    let mut binds = Vec::new();
    if rc.config.container_daemon_socket != "-" {
        let daemon = if rc.config.container_daemon_socket.is_empty() {
            crate::container::DEFAULT_DOCKER_SOCKET.to_owned()
        } else {
            crate::container::get_docker_daemon_socket_mount_path(
                &rc.config.container_daemon_socket,
            )
        };
        binds.push(format!("{daemon}:/var/run/docker.sock"));
    }
    binds.push(format!("{}:{CONTAINER_ACT_PATH}", host.act_path_string()));
    binds.push(format!(
        "{}:{workspace}",
        host.to_container_path(&rc.config.workdir)
    ));
    Ok((binds, Vec::new(), "default".to_owned(), workspace))
}

// --- Docker URL steps ---

async fn run_docker_url_stage(
    step: &mut Step,
    env: &mut BTreeMap<String, String>,
    stage: StepStage,
    rc: &mut RunContext,
    job_logger: &RunLogger,
    cancellation: &CancellationToken,
) -> Result<(), RunnerError> {
    match stage {
        StepStage::Pre | StepStage::Post => Ok(()),
        StepStage::Main => {
            env.clear();
            run_guarded_docker_url(step, env, rc, job_logger, cancellation).await
        }
    }
}

async fn run_guarded_docker_url(
    step: &mut Step,
    env: &mut BTreeMap<String, String>,
    rc: &mut RunContext,
    job_logger: &RunLogger,
    cancellation: &CancellationToken,
) -> Result<(), RunnerError> {
    rc.init_expression_evaluator();
    let step_display = rc
        .expr_eval
        .as_ref()
        .map(|evaluator| evaluator.interpolate(&step.display_name()))
        .unwrap_or_default();
    let logger = job_logger.with_step(&step.id, &step_display, StepStage::Main.as_str());
    let if_expression = step_if_value(&step.if_condition);
    rc.current_step = step.id.clone();
    let mut step_result = StepResult {
        outcome: StepStatus::Success,
        conclusion: StepStatus::Success,
        outputs: BTreeMap::new(),
    };
    rc.step_results
        .insert(rc.current_step.clone(), step_result.clone());
    setup_env(rc, step, env)?;
    rc.cancelled = cancellation.is_cancelled();
    let run_step = match is_step_enabled(rc, env, &if_expression, StepStage::Main) {
        Ok(value) => value,
        Err(error) => {
            step_result.outcome = StepStatus::Failure;
            step_result.conclusion = StepStatus::Failure;
            write_step_result(rc, true, &step.id, &step_result);
            return Err(error);
        }
    };
    if !run_step {
        step_result.outcome = StepStatus::Skipped;
        step_result.conclusion = StepStatus::Skipped;
        write_step_result(rc, true, &step.id, &step_result);
        return Ok(());
    }
    logger.info(format!("\u{2b50} Run Main {step_display}"));
    let step_files = prepare_step_files(rc, env).await?;
    let timeout_text = rc
        .expr_eval
        .as_ref()
        .map(|evaluator| evaluator.interpolate(&step.timeout_minutes))
        .unwrap_or_default();
    let timeout_minutes = parse_timeout_minutes(&timeout_text);
    let start_time = Instant::now();
    let image = step.uses.strip_prefix("docker://").unwrap_or(&step.uses);
    let eval = rc.new_expression_evaluator();
    let cmd_text = eval.interpolate(step.with.get("args").map(String::as_str).unwrap_or(""));
    let cmd = split_shell_words(&cmd_text).map_err(|message| RunnerError::Message { message })?;
    let entry_text = eval.interpolate(
        step.with
            .get("entrypoint")
            .map(String::as_str)
            .unwrap_or(""),
    );
    let entrypoint = if entry_text.is_empty() {
        Vec::new()
    } else {
        vec![entry_text]
    };
    let exec_result = run_step_container(
        rc,
        step,
        &step.id,
        image,
        &cmd,
        &entrypoint,
        env,
        rc.config.force_pull,
        false,
        &logger,
        cancellation,
        timeout_minutes,
        &if_expression,
        StepStage::Main,
    )
    .await;
    let execution_time = start_time.elapsed();
    let mut final_error: Option<RunnerError> = None;
    match exec_result {
        Ok(()) => {
            let extra = BTreeMap::from([
                (
                    "executionTime".to_owned(),
                    serde_json::json!(execution_time.as_nanos() as i64),
                ),
                ("stepResult".to_owned(), serde_json::json!("success")),
            ]);
            logger.emit_with_extra(
                LogLevel::Info,
                format!(
                    "  \u{2705}  Success - Main {step_display} [{}]",
                    format_go_duration(execution_time)
                ),
                extra,
            );
        }
        Err(error) => {
            step_result.outcome = StepStatus::Failure;
            match is_continue_on_error(rc, env, &step.raw_continue_on_error) {
                Err(parse_error) => {
                    step_result.conclusion = StepStatus::Failure;
                    write_step_result(rc, true, &step.id, &step_result);
                    return Err(parse_error);
                }
                Ok(true) => {
                    logger.info("Failed but continue next step");
                    step_result.conclusion = StepStatus::Success;
                }
                Ok(false) => {
                    step_result.conclusion = StepStatus::Failure;
                    final_error = Some(error);
                }
            }
            let extra = BTreeMap::from([
                (
                    "executionTime".to_owned(),
                    serde_json::json!(execution_time.as_nanos() as i64),
                ),
                ("stepResult".to_owned(), serde_json::json!("failure")),
            ]);
            logger.emit_with_extra(
                LogLevel::Info,
                format!(
                    "  \u{274c}  Failure - Main {step_display} [{}]",
                    format_go_duration(execution_time)
                ),
                extra,
            );
        }
    }
    write_step_result(rc, true, &step.id, &step_result);
    let dryrun = rc.config.dryrun;
    let mut errors: Vec<String> = final_error
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    match &step_files {
        StepFiles::Host(files) => {
            if let Err(error) = process_github_env_file_command(rc, &logger, &files.env_path) {
                errors.push(error.message);
            }
            if let Err(error) =
                process_env_file_command(rc, &logger, &files.state_path, EnvFileTarget::State)
            {
                errors.push(error.message);
            }
            if let Err(error) =
                process_env_file_command(rc, &logger, &files.output_path, EnvFileTarget::Output)
            {
                errors.push(error.message);
            }
            if let Err(error) = process_summary_file_command(&logger, &files.summary_path, dryrun) {
                errors.push(error.message);
            }
            if let Err(error) = update_extra_path_from_file(rc, &logger, &files.path_path, dryrun) {
                errors.push(error.message);
            }
        }
        StepFiles::Container(files) => {
            if let Some(container) = rc.container_env.clone() {
                process_container_file_commands(
                    rc,
                    &logger,
                    &container,
                    files,
                    dryrun,
                    &mut errors,
                )
                .await;
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(RunnerError::Message {
            message: errors.join("\n"),
        })
    }
}

// --- Local helpers used above ---

fn is_local_checkout(github: &act_workflow::model::GithubContext, step: &Step) -> bool {
    // Mirrors `isLocalCheckout` (`pkg/runner/run_context.go:1053-1077 @9ae6f10`).
    if step.step_type() != StepType::UsesActionRemote {
        return false;
    }
    let Some(remote) = RemoteAction::parse(&step.uses) else {
        return false;
    };
    if !remote.is_checkout() {
        return false;
    }
    if let Some(repository) = step.with.get("repository")
        && repository != &github.repository
    {
        return false;
    }
    if let Some(reference) = step.with.get("ref")
        && reference != &github.git_ref
    {
        return false;
    }
    true
}

fn copy_dir_filtered(source: &Path, dest: &Path, _use_gitignore: bool) -> Result<(), RunnerError> {
    let _ = std::fs::remove_dir_all(dest);
    copy_dir_recursive(source, dest).map_err(|error| RunnerError::Message {
        message: error.to_string(),
    })
}

fn copy_dir_recursive(source: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    let mut entries: Vec<_> = std::fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let target = dest.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else if meta.file_type().is_symlink() {
            let link = std::fs::read_link(&path)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(link, &target)?;
            #[cfg(not(unix))]
            {
                let _ = link;
            }
        } else {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn lets_copy_host_action(
    rc: &mut RunContext,
    action_dir: &Path,
    step: &Step,
) -> Result<(), RunnerError> {
    if !action_dir.exists() {
        return Ok(());
    }
    let rel = os_safe_relative_path(&action_dir.to_string_lossy(), &rc.config.workdir);
    if rel.is_empty() {
        return Ok(());
    }
    let host = rc.host_env.as_ref().unwrap();
    let dest = PathBuf::from(host.to_container_path(&rc.config.workdir)).join(rel);
    let _ = step;
    copy_dir_filtered(action_dir, &dest, rc.config.use_gitignore)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_action_yml_and_yaml_and_dockerfile_and_trampoline() {
        let yaml = "name: 'name'\nruns:\n  using: 'node16'\n  main: 'main.js'\n";
        let cases = [
            ("action.yml", yaml, "node16", "main.js", "name"),
            ("action.yaml", yaml, "node16", "main.js", "name"),
            (
                "Dockerfile",
                "FROM ubuntu:20.04",
                "docker",
                "Dockerfile",
                "(Synthetic)",
            ),
        ];
        for (filename, content, using, main_or_image, expected_name) in cases {
            let step = Step::default();
            let expected_filename = filename.to_owned();
            let filename = filename.to_owned();
            let content = content.to_owned();
            let read = move |requested: &str| -> Result<Vec<u8>, std::io::Error> {
                if requested == filename {
                    Ok(content.clone().into_bytes())
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "not found",
                    ))
                }
            };
            let written = std::cell::RefCell::new(Vec::<(String, u32)>::new());
            let written_ref = &written;
            let write = |name: &str, _data: &[u8], mode: u32| -> Result<(), RunnerError> {
                written_ref.borrow_mut().push((name.to_owned(), mode));
                Ok(())
            };
            let action = read_action_impl(&step, "actionDir", "actionPath", read, write)
                .expect(&expected_filename);
            assert_eq!(action.name, expected_name);
            assert_eq!(action.runs.using.as_str(), using);
            if using == "docker" {
                assert_eq!(action.runs.image, main_or_image);
            } else {
                assert_eq!(action.runs.main, main_or_image);
            }
            assert_eq!(action.runs.pre_if, "always()");
            assert_eq!(action.runs.post_if, "always()");
        }

        let step = Step {
            with: BTreeMap::from([("args".to_owned(), "cmd".to_owned())]),
            ..Step::default()
        };
        let read = |_: &str| -> Result<Vec<u8>, std::io::Error> {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "not found",
            ))
        };
        let written = std::cell::RefCell::new(Vec::<(String, u32, Vec<u8>)>::new());
        let written_ref = &written;
        let write = |name: &str, data: &[u8], mode: u32| -> Result<(), RunnerError> {
            written_ref
                .borrow_mut()
                .push((name.to_owned(), mode, data.to_vec()));
            Ok(())
        };
        let action = read_action_impl(&step, "actionDir", "actionPath", read, write)
            .expect("trampoline synthetic action");
        assert_eq!(action.name, "(Synthetic)");
        assert_eq!(action.runs.using.as_str(), "node12");
        assert_eq!(action.runs.main, "trampoline.js");
        assert!(action.inputs["cwd"].default.ends_with("actionPath"));
        assert_eq!(action.inputs["command"].default, "cmd");
        let written = written.into_inner();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].1, 0o400);
        assert!(written[0].0.ends_with("trampoline.js"));
        assert!(String::from_utf8_lossy(&written[0].2).contains("spawnSync"));

        let error = read_action_impl(
            &Step::default(),
            "actionDir",
            "",
            |_: &str| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "not found",
                ))
            },
            |_name: &str, _data: &[u8], _mode: u32| Ok(()),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("failed to read 'action.yml'"));
        assert!(error.contains("failed to read 'Dockerfile'"));
    }

    #[test]
    fn input_env_keys_match_go_normalization() {
        assert_eq!(input_env_key("foo_bar"), "INPUT_FOO_BAR");
        assert_eq!(input_env_key("foo-bar"), "INPUT_FOO-BAR");
        assert_eq!(input_env_key("Foo.Bar"), "INPUT_FOO_BAR");
    }

    #[test]
    fn composite_context_sets_inputs_repository_and_chain() {
        let dir = tempfile::tempdir().unwrap();
        let host = crate::host::HostEnvironment::create(
            &dir.path().to_string_lossy(),
            &dir.path().to_string_lossy(),
        )
        .unwrap();
        let mut rc = RunContext {
            config: crate::context::Config {
                workdir: dir.path().to_string_lossy().into_owned(),
                ..crate::context::Config::default()
            },
            host_env: Some(host),
            ..RunContext::default()
        };
        rc.init_expression_evaluator();
        rc.current_step = "c".to_owned();

        let mut composite = ActionStep {
            step: Step {
                id: "c".to_owned(),
                uses: "./action".to_owned(),
                with: BTreeMap::from([("key".to_owned(), "provided".to_owned())]),
                ..Step::default()
            },
            kind: ActionKind::Local,
            env: BTreeMap::new(),
            action: Some(
                parse_action(
                    "name: c\ninputs:\n  key:\n    default: default value\nruns:\n  using: composite\n  steps:\n    - run: echo hi\n      shell: bash\n",
                )
                .unwrap(),
            ),
            remote: None,
            cache_dir: String::new(),
            resolved_sha: None,
            action_dir: "actionDir".to_owned(),
            composite: None,
            action_repository: String::new(),
            action_ref: String::new(),
            action_path_env: "/var/run/act/actions/./action".to_owned(),
        };
        composite
            .env
            .insert("INPUT_KEY".to_owned(), "provided".to_owned());
        let action = composite.action.clone().unwrap();
        composite.build_composite_context(&mut rc, &action).unwrap();
        let state = composite.composite.as_ref().unwrap();
        assert_eq!(state.rc.env.as_ref().unwrap()["INPUT_KEY"], "provided");
        assert_eq!(state.rc.composite_ancestors, vec!["c".to_owned()]);
        assert_eq!(state.rc.action_path, "/var/run/act/actions/./action");
        assert_eq!(state.rc.composite_script_name("0"), "c-composite-0");
        assert!(state.rc.config.secrets.is_empty());
    }
}
