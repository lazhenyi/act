//! Action step execution: local, remote, composite, JavaScript, and Docker.
//!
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

mod composite;
mod docker;
mod env;
mod local;
mod remote;
mod util;

#[cfg(test)]
mod tests;

use docker::run_docker_url_stage;
use env::{
    apply_extra_path_for, exec_in_job_container, input_env_key, node_tool, populate_inputs,
    populate_saved_state, setup_action_env,
};
use local::{copy_dir_filtered, is_local_checkout};
pub(crate) use remote::logged_action_cache;
use remote::{LoggedCache, read_action_impl};
use util::{action_cache_root, get_container_action_paths, posix_join, remote_action_location};

/// Resolves the cached `node` executable path once per job.
///
/// Probes `node --no-warnings -e console.log(process.execPath)` and falls back
/// to `node` when the probe fails or prints multiple lines.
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
        let mut start_extra =
            BTreeMap::from([("stepPhase".to_owned(), serde_json::json!("start"))]);
        if let Some(minutes) = timeout_minutes {
            start_extra.insert("timeoutMinutes".to_owned(), serde_json::json!(minutes));
        }
        logger.emit_with_extra(
            LogLevel::Debug,
            format!("Starting step '{step_string}'"),
            start_extra,
        );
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
                        logger.emit_with_extra(
                            LogLevel::Debug,
                            "Step continue-on-error converted failure to success",
                            BTreeMap::from([
                                (
                                    "stepOutcome".to_owned(),
                                    serde_json::json!(step_result.outcome.as_str()),
                                ),
                                (
                                    "stepConclusion".to_owned(),
                                    serde_json::json!(step_result.conclusion.as_str()),
                                ),
                            ]),
                        );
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
        logger.emit_with_extra(
            LogLevel::Debug,
            format!("Step '{step_string}' finished"),
            BTreeMap::from([
                (
                    "stepOutcome".to_owned(),
                    serde_json::json!(step_result.outcome.as_str()),
                ),
                (
                    "stepConclusion".to_owned(),
                    serde_json::json!(step_result.conclusion.as_str()),
                ),
                (
                    "executionTime".to_owned(),
                    serde_json::json!(execution_time.as_nanos() as i64),
                ),
            ]),
        );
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
                // Local checkout copies the host workdir (optionally into
                // `with.path`) instead of fetching the remote action.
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
                self.prepare_local(rc, logger).await?;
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
        logger.emit_with_extra(
            LogLevel::Debug,
            format!(
                "Resolved action '{}' using {}",
                self.step.display_name(),
                action.runs.using.as_str()
            ),
            BTreeMap::from([
                (
                    "actionKind".to_owned(),
                    serde_json::json!(if self.kind == ActionKind::Local {
                        "local"
                    } else {
                        "remote"
                    }),
                ),
                (
                    "actionUsing".to_owned(),
                    serde_json::json!(action.runs.using.as_str()),
                ),
                (
                    "actionRepository".to_owned(),
                    serde_json::json!(self.action_repository),
                ),
            ]),
        );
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
}
