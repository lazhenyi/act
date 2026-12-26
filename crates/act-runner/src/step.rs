//! Step execution, environment assembly, and log event production.
//!
//! Runs `run:` steps by writing a script under the job's act path and
//! executing the selected shell on the host or through `ContainerRuntime::exec`,
//! with stdout and stderr merged through the workflow command handler.
//! Action steps (`uses:`) are handled by `action.rs`, which shares the stage
//! helpers in this module.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use act_container::{ExecRequest, FileEntry, log_sink};
use act_core::logging::LogLevel;
use act_expr::{DefaultStatusCheck, Value};
use act_workflow::RawValue;
use act_workflow::model::{StepResult, StepStatus};
use act_workflow::workflow::Step;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::commands::{
    CommandFileError, CommandHandler, EnvFileTarget, apply_env_entries, apply_github_env_entries,
    apply_path_content, emit_summary_content, process_env_file_command,
    process_github_env_file_command, process_summary_file_command, update_extra_path_from_file,
};
use crate::container::ContainerEnvironment;
use crate::context::RunContext;
use crate::error::RunnerError;
use crate::log::RunLogger;

/// Stage of a step execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStage {
    /// Pre action hook (`Pre`).
    Pre,
    /// Main step execution (`Main`).
    Main,
    /// Post action hook (`Post`).
    Post,
}

impl StepStage {
    /// Returns the display name used in log fields and messages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pre => "Pre",
            Self::Main => "Main",
            Self::Post => "Post",
        }
    }
}

/// Merges maps into `target`, letting later maps overwrite earlier keys.
pub fn merge_into_map_case_sensitive(
    target: &mut BTreeMap<String, String>,
    maps: &[&BTreeMap<String, String>],
) {
    for map in maps {
        for (key, value) in *map {
            target.insert(key.clone(), value.clone());
        }
    }
}

/// Merges maps into `target` matching existing keys case-insensitively.
///
/// Preserves the original key casing for existing entries.
pub fn merge_into_map_case_insensitive(
    target: &mut BTreeMap<String, String>,
    maps: &[&BTreeMap<String, String>],
) {
    let mut fold_keys: BTreeMap<String, String> = BTreeMap::new();
    for key in target.keys() {
        fold_keys.insert(key.to_lowercase(), key.clone());
    }
    let mut to_key = |value: &str| -> String {
        let folded = value.to_lowercase();
        if let Some(key) = fold_keys.get(&folded) {
            return key.clone();
        }
        fold_keys.insert(folded.to_lowercase(), value.to_owned());
        value.to_owned()
    };
    for map in maps {
        for (key, value) in *map {
            let target_key = to_key(key);
            target.insert(target_key, value.clone());
        }
    }
}

pub(crate) fn step_if_value(node: &RawValue) -> String {
    match node {
        RawValue::Null => String::new(),
        RawValue::Bool(flag) => flag.to_string(),
        RawValue::Number(number) => number.clone(),
        RawValue::String(text) => text.clone(),
        RawValue::Sequence(_) | RawValue::Mapping(_) => String::new(),
    }
}

fn merge_env(rc: &mut RunContext, step: &Step, env: &mut BTreeMap<String, String>) {
    let base_env = rc.get_env().clone();
    let container_env = rc
        .job()
        .and_then(|job| job.container())
        .map(|container| container.env)
        .unwrap_or_default();
    if rc.is_environment_case_insensitive() {
        merge_into_map_case_insensitive(env, &[&base_env, &container_env]);
    } else {
        merge_into_map_case_sensitive(env, &[&base_env, &container_env]);
    }
    let github = rc.get_github_context();
    let runtime = rc.config.runtime.clone();
    rc.with_github_env(&github, env, &runtime);
    if !step.uses.is_empty() {
        env.retain(|key, _| !key.contains("INPUT_"));
    }
}

/// Builds the step environment before evaluation and execution.
///
/// Merges the workflow/job/config env, GitHub variables, and step env, then
/// interpolates non-`INPUT_` values with the job evaluator and `INPUT_*`
/// values with an evaluator built from the step env.
///
/// # Errors
///
/// Currently infallible; the result type lets callers propagate errors
/// uniformly.
pub fn setup_env(
    rc: &mut RunContext,
    step: &Step,
    env: &mut BTreeMap<String, String>,
) -> Result<(), RunnerError> {
    merge_env(rc, step, env);
    let step_env = step.get_env();
    if rc.is_environment_case_insensitive() {
        merge_into_map_case_insensitive(env, &[&step_env]);
    } else {
        merge_into_map_case_sensitive(env, &[&step_env]);
    }
    let evaluator = rc.new_expression_evaluator();
    let keys: Vec<String> = env
        .keys()
        .filter(|key| !key.starts_with("INPUT_"))
        .cloned()
        .collect();
    for key in keys {
        if let Some(value) = env.get(&key).cloned() {
            env.insert(key, evaluator.interpolate(&value));
        }
    }
    let step_snapshot = env.clone();
    let input_evaluator = rc.new_expression_evaluator_with_env(step_snapshot);
    let input_keys: Vec<String> = env
        .keys()
        .filter(|key| key.starts_with("INPUT_"))
        .cloned()
        .collect();
    for key in input_keys {
        if let Some(value) = env.get(&key).cloned() {
            env.insert(key, input_evaluator.interpolate(&value));
        }
    }
    Ok(())
}

/// Evaluates whether a step should run for `stage`.
///
/// Post stages use `always()` as the default status check; main/pre stages use
/// `success()`. Main steps receive job-level `inputs`, other stages do not.
///
/// # Errors
///
/// Returns [`RunnerError::InvalidIfExpression`] when the expression fails to
/// evaluate.
pub fn is_step_enabled(
    rc: &mut RunContext,
    step_env: &BTreeMap<String, String>,
    if_expression: &str,
    stage: StepStage,
) -> Result<bool, RunnerError> {
    let default_status_check = if stage == StepStage::Post {
        DefaultStatusCheck::Always
    } else {
        DefaultStatusCheck::Success
    };
    let evaluator = rc.new_step_expression_evaluator_ext(step_env, stage == StepStage::Main);
    crate::expression::eval_bool(&evaluator, if_expression, default_status_check).map_err(|error| {
        RunnerError::InvalidIfExpression {
            value: if_expression.to_owned(),
            message: error.to_string(),
        }
    })
}

/// Evaluates a step's raw `continue-on-error` value.
///
/// An absent or whitespace-only value is false; otherwise the expression is
/// evaluated with no default status check.
///
/// # Errors
///
/// Returns [`RunnerError::InvalidContinueOnError`] when evaluation fails.
pub fn is_continue_on_error(
    rc: &mut RunContext,
    step_env: &BTreeMap<String, String>,
    expression: &str,
) -> Result<bool, RunnerError> {
    if expression.trim().is_empty() {
        return Ok(false);
    }
    let evaluator = rc.new_step_expression_evaluator(step_env);
    crate::expression::eval_bool(&evaluator, expression, DefaultStatusCheck::None).map_err(
        |error| RunnerError::InvalidContinueOnError {
            value: expression.to_owned(),
            message: error.to_string(),
        },
    )
}

/// Parses an interpolated `timeout-minutes` value.
///
/// Non-integer or empty values produce no timeout; negative and zero values
/// cancel immediately.
#[must_use]
pub fn parse_timeout_minutes(interpolated: &str) -> Option<i64> {
    if interpolated.is_empty() {
        return None;
    }
    interpolated.parse::<i64>().ok()
}

/// Formats a duration in a compact human-readable form.
#[must_use]
pub fn format_go_duration(duration: Duration) -> String {
    let nanos = duration.as_nanos();
    if nanos < 1_000 {
        return format!("{nanos}ns");
    }
    if nanos < 1_000_000 {
        let value = nanos as f64 / 1_000.0;
        return format!("{}µs", trim_decimal(value, 3));
    }
    if nanos < 1_000_000_000 {
        let value = nanos as f64 / 1_000_000.0;
        return format!("{}ms", trim_decimal(value, 6));
    }
    let seconds = nanos / 1_000_000_000;
    let minutes = seconds / 60;
    let secs = seconds % 60;
    let remainder = nanos % 1_000_000_000;
    let frac = if remainder == 0 {
        String::new()
    } else {
        let digits = format!("{remainder:09}");
        format!(".{}", digits.trim_end_matches('0'))
    };
    if minutes > 0 {
        format!("{minutes}m{secs}{frac}s")
    } else {
        format!("{secs}{frac}s")
    }
}

fn trim_decimal(value: f64, precision: usize) -> String {
    let mut text = format!("{value:.precision$}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
}

/// Splits a POSIX-style command line into words.
///
/// Supports single and double quotes and backslash escapes without variable
/// expansion or globbing.
///
/// # Errors
///
/// Returns a message when a quote is not terminated.
pub fn split_shell_words(cmdline: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut state = QuoteState::None;
    let mut chars = cmdline.chars().peekable();
    while let Some(ch) = chars.next() {
        match state {
            QuoteState::None => match ch {
                ' ' | '\t' | '\n' | '\r' => {
                    if in_word {
                        words.push(std::mem::take(&mut current));
                        in_word = false;
                    }
                }
                '\'' => {
                    state = QuoteState::Single;
                    in_word = true;
                }
                '"' => {
                    state = QuoteState::Double;
                    in_word = true;
                }
                '\\' => {
                    in_word = true;
                    match chars.next() {
                        Some('\n') => {}
                        Some(escaped) => current.push(escaped),
                        None => current.push('\\'),
                    }
                }
                other => {
                    in_word = true;
                    current.push(other);
                }
            },
            QuoteState::Single => match ch {
                '\'' => state = QuoteState::None,
                other => current.push(other),
            },
            QuoteState::Double => match ch {
                '"' => state = QuoteState::None,
                '\\' => match chars.next() {
                    Some(escaped @ ('"' | '\\' | '$' | '`')) => current.push(escaped),
                    Some('\n') => {}
                    Some(other) => {
                        current.push('\\');
                        current.push(other);
                    }
                    None => current.push('\\'),
                },
                other => current.push(other),
            },
        }
    }
    match state {
        QuoteState::None => {}
        QuoteState::Single => return Err("Unterminated single quote".to_owned()),
        QuoteState::Double => return Err("Unterminated double quote".to_owned()),
    }
    if in_word {
        words.push(current);
    }
    Ok(words)
}

enum QuoteState {
    None,
    Single,
    Double,
}

fn path_value(env: &BTreeMap<String, String>) -> Option<&String> {
    if cfg!(windows) {
        env.iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value)
    } else {
        env.get("PATH")
    }
}

pub(crate) fn apply_extra_path(rc: &RunContext, env: &mut BTreeMap<String, String>) {
    if rc.extra_path.is_empty() {
        return;
    }
    let mut path_var = if cfg!(windows) {
        "Path".to_owned()
    } else {
        "PATH".to_owned()
    };
    if cfg!(windows)
        && let Some(existing) = env.keys().find(|key| key.eq_ignore_ascii_case("Path"))
    {
        path_var = existing.clone();
    }
    let current = env.get(&path_var).cloned().unwrap_or_default();
    let current = if current.is_empty() {
        rc.config
            .process_env
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&path_var))
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    } else {
        current
    };
    let separator = if cfg!(windows) { ';' } else { ':' };
    let mut parts: Vec<String> = rc.extra_path.clone();
    parts.push(current);
    env.insert(path_var, parts.join(&separator.to_string()));
}

pub(crate) fn find_in_path(program: &str, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let path = path_value(env)?;
    let extensions: Vec<String> = if cfg!(windows) {
        let pathext = env
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("PATHEXT"))
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_owned());
        pathext
            .split(';')
            .filter(|ext| !ext.is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        Vec::new()
    };
    for dir in std::env::split_paths(&OsString::from(path)) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
        if cfg!(windows) && Path::new(program).extension().is_none() {
            for extension in &extensions {
                let mut name = program.to_owned();
                name.push_str(extension);
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

pub(crate) fn effective_working_directory(
    host: &crate::host::HostEnvironment,
    workdir: &str,
) -> PathBuf {
    if workdir.is_empty() {
        host.path.clone()
    } else {
        let path = Path::new(workdir);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            host.path.join(path)
        }
    }
}

pub(crate) fn write_step_result(
    rc: &mut RunContext,
    is_main: bool,
    step_id: &str,
    result: &StepResult,
) {
    if !is_main {
        return;
    }
    if let Some(existing) = rc.step_results.get_mut(step_id) {
        existing.outcome = result.outcome;
        existing.conclusion = result.conclusion;
    } else {
        rc.step_results.insert(step_id.to_owned(), result.clone());
    }
}

/// Executes one step stage, emitting structured log events.
///
/// Only the `Main` stage does work for `run:` steps; pre/post stages are
/// no-ops. Action/docker `uses:` steps return an explicit unsupported error.
///
/// # Errors
///
/// Returns expression errors (`if:`/`continue-on-error`), process errors, or
/// file-command errors.
pub async fn run_step(
    rc: &mut RunContext,
    step: &mut Step,
    stage: StepStage,
    job_logger: &RunLogger,
    cancellation: &CancellationToken,
) -> Result<(), RunnerError> {
    if stage != StepStage::Main {
        return Ok(());
    }
    // Refresh the evaluator so step display names and conditions see outputs
    // and GITHUB_ENV updates from earlier steps.
    rc.init_expression_evaluator();
    let step_display = rc
        .expr_eval
        .as_ref()
        .map(|evaluator| evaluator.interpolate(&step.display_name()))
        .unwrap_or_default();
    let logger = job_logger.with_step(&step.id, &step_display, stage.as_str());
    let if_expression = step_if_value(&step.if_condition);
    rc.current_step = step.id.clone();

    let mut step_result = StepResult {
        outcome: StepStatus::Success,
        conclusion: StepStatus::Success,
        outputs: BTreeMap::new(),
    };
    rc.step_results
        .insert(rc.current_step.clone(), step_result.clone());

    let mut env = BTreeMap::new();
    setup_env(rc, step, &mut env)?;
    rc.cancelled = cancellation.is_cancelled();

    let run_step = match is_step_enabled(rc, &env, &if_expression, stage) {
        Ok(value) => value,
        Err(error) => {
            step_result.conclusion = StepStatus::Failure;
            step_result.outcome = StepStatus::Failure;
            write_step_result(rc, true, &step.id, &step_result);
            return Err(error);
        }
    };
    if !run_step {
        step_result.conclusion = StepStatus::Skipped;
        step_result.outcome = StepStatus::Skipped;
        write_step_result(rc, true, &step.id, &step_result);
        let extra =
            BTreeMap::from([("stepResult".to_owned(), json!(step_result.outcome.as_str()))]);
        logger.emit_with_extra(
            LogLevel::Debug,
            format!(
                "Skipping step '{}' due to '{}'",
                step.display_name(),
                if_expression
            ),
            extra,
        );
        return Ok(());
    }

    let mut step_string = step_display;
    if step_string.contains("::add-mask::") {
        step_string = "add-mask command".to_owned();
    }
    logger.info(format!("\u{2b50} Run {} {step_string}", stage.as_str()));

    let step_files = prepare_step_files(rc, &mut env).await?;

    let timeout_text = rc
        .expr_eval
        .as_ref()
        .map(|evaluator| evaluator.interpolate(&step.timeout_minutes))
        .unwrap_or_default();
    let timeout_minutes = parse_timeout_minutes(&timeout_text);
    let mut start_extra = BTreeMap::from([("stepPhase".to_owned(), json!("start"))]);
    if let Some(minutes) = timeout_minutes {
        start_extra.insert("timeoutMinutes".to_owned(), json!(minutes));
    }
    logger.emit_with_extra(
        LogLevel::Debug,
        format!("Starting step '{step_string}'"),
        start_extra,
    );
    let start_time = Instant::now();

    let exec_result = execute_step_body(
        rc,
        step,
        &mut env,
        &logger,
        cancellation,
        timeout_minutes,
        &if_expression,
        stage,
    )
    .await;
    let execution_time = start_time.elapsed();

    let mut final_error: Option<RunnerError> = None;
    match exec_result {
        Ok(()) => {
            let extra = BTreeMap::from([
                (
                    "executionTime".to_owned(),
                    json!(execution_time.as_nanos() as i64),
                ),
                ("stepResult".to_owned(), json!(step_result.outcome.as_str())),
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
            match is_continue_on_error(rc, &env, &step.raw_continue_on_error) {
                Err(parse_error) => {
                    step_result.conclusion = StepStatus::Failure;
                    write_step_result(rc, true, &step.id, &step_result);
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
                                json!(step_result.outcome.as_str()),
                            ),
                            (
                                "stepConclusion".to_owned(),
                                json!(step_result.conclusion.as_str()),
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
                    json!(execution_time.as_nanos() as i64),
                ),
                ("stepResult".to_owned(), json!(step_result.outcome.as_str())),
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
                json!(step_result.outcome.as_str()),
            ),
            (
                "stepConclusion".to_owned(),
                json!(step_result.conclusion.as_str()),
            ),
            (
                "executionTime".to_owned(),
                json!(execution_time.as_nanos() as i64),
            ),
        ]),
    );
    write_step_result(rc, true, &step.id, &step_result);

    let mut errors: Vec<String> = final_error
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    let dryrun = rc.config.dryrun;
    let collect = |errors: &mut Vec<String>, result: Result<(), CommandFileError>| {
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
                process_env_file_command(rc, &logger, &step_files.state_path, EnvFileTarget::State),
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

#[allow(clippy::too_many_arguments)]
async fn execute_step_body(
    rc: &mut RunContext,
    step: &mut Step,
    env: &mut BTreeMap<String, String>,
    logger: &RunLogger,
    cancellation: &CancellationToken,
    timeout_minutes: Option<i64>,
    if_expression: &str,
    stage: StepStage,
) -> Result<(), RunnerError> {
    if step.run.is_empty() {
        if !step.uses.is_empty() {
            return Err(RunnerError::Message {
                message: format!(
                    "Step '{}' uses '{}': action and docker steps are not supported yet",
                    step.display_name(),
                    step.uses
                ),
            });
        }
        return Err(RunnerError::Message {
            message: "invalid Step: missing run or uses key".to_owned(),
        });
    }
    if !step.uses.is_empty() {
        return Err(RunnerError::Message {
            message: format!(
                "Invalid run/uses syntax for job:{} step:{}",
                rc.run
                    .as_ref()
                    .map(|run| run.job_id.clone())
                    .unwrap_or_default(),
                step.display_name()
            ),
        });
    }
    setup_shell(rc, step, env);
    let workdir = setup_working_directory(rc, step);
    let host = rc.host_env.clone();
    let container = rc.container_env.clone();
    if host.is_none() && container.is_none() {
        return Err(RunnerError::Message {
            message: "host environment is not initialized".to_owned(),
        });
    }
    let script = rc.new_step_expression_evaluator(env).interpolate(&step.run);
    let shell_command = step.shell_command();
    let mut name = format!("workflow/{}", rc.composite_script_name(&step.id));
    let mut run_prepend = String::new();
    let mut run_append = String::new();
    match step.shell.as_str() {
        "bash" | "sh" => name.push_str(".sh"),
        "pwsh" | "powershell" => {
            name.push_str(".ps1");
            run_prepend = "$ErrorActionPreference = 'stop'".to_owned();
            run_append =
                "if ((Test-Path -LiteralPath variable:/LASTEXITCODE)) { exit $LASTEXITCODE }"
                    .to_owned();
        }
        "cmd" => {
            name.push_str(".cmd");
            run_prepend = "@echo off".to_owned();
        }
        "python" => name.push_str(".py"),
        _ => {}
    }
    let script = format!("{run_prepend}\n{script}\n{run_append}");
    if !script.contains("::add-mask::") && !rc.config.insecure_secrets {
        logger.debug(format!("Wrote command \n{script}\n to '{name}'"));
    } else {
        logger.debug(format!("Wrote add-mask command to '{name}'"));
    }
    let script_path = if let Some(host) = &host {
        host.write_script(&name, &script)?;
        format!("{}/{name}", host.act_path_string())
    } else {
        let Some(container) = &container else {
            return Err(RunnerError::Message {
                message: "host environment is not initialized".to_owned(),
            });
        };
        if !container.is_dry_run() {
            container
                .copy_files(
                    container.act_path(),
                    &[FileEntry::new(
                        name.clone(),
                        0o755,
                        script.clone().into_bytes(),
                    )],
                )
                .await?;
        }
        format!("{}/{name}", container.act_path())
    };
    let cmdline = shell_command.replacen("{0}", &script_path, 1);
    let mut command =
        split_shell_words(&cmdline).map_err(|message| RunnerError::Message { message })?;
    if let Some(host) = &host {
        let working_directory = effective_working_directory(host, &workdir);
        apply_extra_path(rc, env);
        let Some(program) = command.first().cloned() else {
            return Err(RunnerError::Message {
                message: "Cannot find:  in PATH".to_owned(),
            });
        };
        let Some(resolved) = find_in_path(&program, env) else {
            let message = format!("Cannot find: {program} in PATH");
            let raw_logger = logger.with_raw_output();
            let level = if rc.config.log_output {
                LogLevel::Info
            } else {
                LogLevel::Debug
            };
            raw_logger.emit(level, format!("{message}\n"));
            return Err(RunnerError::Message { message });
        };
        command[0] = resolved.to_string_lossy().into_owned();
        execute_host_command(
            rc,
            &command,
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
    } else {
        let Some(container) = container else {
            return Err(RunnerError::Message {
                message: "host environment is not initialized".to_owned(),
            });
        };
        apply_extra_path_container(rc, &container, env);
        execute_container_command(
            rc,
            &container,
            &command,
            env,
            &workdir,
            logger,
            cancellation,
            timeout_minutes,
            if_expression,
            stage,
        )
        .await
    }
}

#[derive(Debug)]
pub(crate) struct ContainerStepFiles {
    pub(crate) output_path: String,
    pub(crate) state_path: String,
    pub(crate) path_path: String,
    pub(crate) env_path: String,
    pub(crate) summary_path: String,
}

pub(crate) enum StepFiles {
    Host(crate::host::StepFiles),
    Container(ContainerStepFiles),
}

pub(crate) async fn prepare_step_files(
    rc: &mut RunContext,
    env: &mut BTreeMap<String, String>,
) -> Result<StepFiles, RunnerError> {
    if let Some(host) = rc.host_env.clone() {
        let files = host.prepare_step_files()?;
        env.insert("GITHUB_OUTPUT".to_owned(), files.output_var.clone());
        env.insert("GITHUB_STATE".to_owned(), files.state_var.clone());
        env.insert("GITHUB_PATH".to_owned(), files.path_var.clone());
        env.insert("GITHUB_ENV".to_owned(), files.env_var.clone());
        env.insert("GITHUB_STEP_SUMMARY".to_owned(), files.summary_var.clone());
        return Ok(StepFiles::Host(files));
    }
    if let Some(container) = rc.container_env.clone() {
        let act = container.act_path().to_owned();
        if !container.is_dry_run() {
            // Truncate the five runner file-command files before every step.
            let entries = vec![
                FileEntry::new("workflow/outputcmd.txt", 0o666, Vec::new()),
                FileEntry::new("workflow/statecmd.txt", 0o666, Vec::new()),
                FileEntry::new("workflow/pathcmd.txt", 0o666, Vec::new()),
                FileEntry::new("workflow/envs.txt", 0o666, Vec::new()),
                FileEntry::new("workflow/SUMMARY.md", 0o666, Vec::new()),
            ];
            container.copy_files(&act, &entries).await?;
        }
        let make = |name: &str| format!("{act}/workflow/{name}");
        let files = ContainerStepFiles {
            output_path: make("outputcmd.txt"),
            state_path: make("statecmd.txt"),
            path_path: make("pathcmd.txt"),
            env_path: make("envs.txt"),
            summary_path: make("SUMMARY.md"),
        };
        env.insert("GITHUB_OUTPUT".to_owned(), files.output_path.clone());
        env.insert("GITHUB_STATE".to_owned(), files.state_path.clone());
        env.insert("GITHUB_PATH".to_owned(), files.path_path.clone());
        env.insert("GITHUB_ENV".to_owned(), files.env_path.clone());
        env.insert("GITHUB_STEP_SUMMARY".to_owned(), files.summary_path.clone());
        return Ok(StepFiles::Container(files));
    }
    Err(RunnerError::Message {
        message: "host environment is not initialized".to_owned(),
    })
}

pub(crate) async fn process_container_file_commands(
    rc: &mut RunContext,
    logger: &RunLogger,
    container: &ContainerEnvironment,
    files: &ContainerStepFiles,
    dryrun: bool,
    errors: &mut Vec<String>,
) {
    if dryrun || container.is_dry_run() {
        return;
    }
    match container.read_env_file_text(&files.env_path).await {
        Ok(Some(content)) => match crate::commands::parse_env_file(&content) {
            Ok(entries) => {
                if let Err(error) = apply_github_env_entries(rc, logger, entries) {
                    errors.push(error.message);
                }
            }
            Err(error) => errors.push(error.to_string()),
        },
        Ok(None) => {}
        Err(error) => errors.push(error.to_string()),
    }
    for (path, target) in [
        (&files.state_path, EnvFileTarget::State),
        (&files.output_path, EnvFileTarget::Output),
    ] {
        match container.read_env_file_text(path).await {
            Ok(Some(content)) => match crate::commands::parse_env_file(&content) {
                Ok(entries) => apply_env_entries(rc, logger, entries, target),
                Err(error) => errors.push(error.to_string()),
            },
            Ok(None) => {}
            Err(error) => errors.push(error.to_string()),
        }
    }
    match container.read_file_text(&files.summary_path).await {
        Ok(content) => emit_summary_content(logger, &content),
        Err(error) => errors.push(error.to_string()),
    }
    match container.read_file_text(&files.path_path).await {
        Ok(content) => apply_path_content(rc, logger, &content),
        Err(error) => errors.push(error.to_string()),
    }
}

pub(crate) fn apply_extra_path_container(
    rc: &RunContext,
    container: &ContainerEnvironment,
    env: &mut BTreeMap<String, String>,
) {
    if rc.extra_path.is_empty() {
        return;
    }
    let current = env
        .get("PATH")
        .filter(|value| !value.is_empty())
        .cloned()
        .unwrap_or_else(|| container.image_path().to_owned());
    let mut parts = rc.extra_path.clone();
    parts.push(current);
    env.insert("PATH".to_owned(), parts.join(":"));
}

pub(crate) fn process_container_chunk(
    rc: &mut RunContext,
    handler: &mut CommandHandler,
    pending: &mut Vec<u8>,
    chunk: &[u8],
    logger: &RunLogger,
    log_output: bool,
) {
    pending.extend_from_slice(chunk);
    while let Some(position) = pending.iter().position(|&byte| byte == b'\n') {
        let line_bytes: Vec<u8> = pending.drain(..=position).collect();
        let line = String::from_utf8_lossy(&line_bytes).into_owned();
        let keep = handler.handle_line(rc, logger, &line);
        if keep {
            let level = if log_output {
                LogLevel::Info
            } else {
                LogLevel::Debug
            };
            logger.with_raw_output().emit(level, line);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_container_command(
    rc: &mut RunContext,
    container: &ContainerEnvironment,
    command: &[String],
    env: &BTreeMap<String, String>,
    raw_workdir: &str,
    logger: &RunLogger,
    cancellation: &CancellationToken,
    timeout_minutes: Option<i64>,
    if_expression: &str,
    stage: StepStage,
) -> Result<(), RunnerError> {
    logger.info(format!(
        "  \u{1f433}  docker exec cmd=[{}] user= workdir={raw_workdir}",
        command.join(" ")
    ));
    if container.is_dry_run() {
        return Ok(());
    }
    let runtime = container.runtime().ok_or_else(|| RunnerError::Message {
        message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
    })?;
    let id = container
        .job_container_id()
        .ok_or_else(|| RunnerError::Message {
            message: "job container is not running".to_owned(),
        })?;
    let resolved_workdir = if raw_workdir.is_empty() {
        container.workspace().to_owned()
    } else if raw_workdir.starts_with('/') {
        raw_workdir.to_owned()
    } else {
        format!("{}/{}", container.workspace(), raw_workdir)
    };
    let request = ExecRequest {
        command: command.to_vec(),
        env: env
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect(),
        user: None,
        working_dir: Some(resolved_workdir),
        tty: false,
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let sink = log_sink(move |_stream, bytes| {
        let _ = tx.send(bytes.to_vec());
    });
    let exec_cancel = CancellationToken::new();
    let exec_future = runtime.exec(id, &request, &sink, &exec_cancel);
    tokio::pin!(exec_future);

    let deadline = timeout_minutes.map(|minutes| {
        let seconds = if minutes > 0 {
            minutes.saturating_mul(60) as u64
        } else {
            0
        };
        Instant::now() + Duration::from_secs(seconds)
    });
    let log_output = rc.config.log_output;
    let mut handler = CommandHandler::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut exec_result: Option<Result<act_container::ExitCode, act_container::ContainerError>> =
        None;
    let mut cancelled_handled = false;
    let mut timed_out = false;
    let mut cancelled_by_job = false;

    loop {
        if exec_result.is_some() {
            while let Ok(chunk) = rx.try_recv() {
                process_container_chunk(rc, &mut handler, &mut pending, &chunk, logger, log_output);
            }
            break;
        }
        if let Some(deadline) = deadline
            && Instant::now() >= deadline
        {
            timed_out = true;
            exec_cancel.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(5), &mut exec_future).await;
            break;
        }
        tokio::select! {
            chunk = rx.recv() => {
                if let Some(chunk) = chunk {
                    process_container_chunk(
                        rc,
                        &mut handler,
                        &mut pending,
                        &chunk,
                        logger,
                        log_output,
                    );
                }
            }
            result = &mut exec_future => {
                exec_result = Some(result);
            }
            _ = cancellation.cancelled(), if !cancelled_handled => {
                cancelled_handled = true;
                rc.cancelled = true;
                logger.info(format!(
                    "Reevaluate condition {if_expression} due to cancellation"
                ));
                let keep = is_step_enabled(rc, env, if_expression, stage);
                let keep_running = matches!(keep, Ok(true));
                logger.info(format!(
                    "Result condition keepStepRunning={keep_running}"
                ));
                if !keep_running || keep.is_err() {
                    cancelled_by_job = true;
                    exec_cancel.cancel();
                    let _ = tokio::time::timeout(
                        Duration::from_secs(5),
                        &mut exec_future,
                    )
                    .await;
                    break;
                }
            }
        }
    }

    if timed_out {
        return Err(RunnerError::Message {
            message: "context deadline exceeded".to_owned(),
        });
    }
    if cancelled_by_job {
        return Err(RunnerError::Message {
            message: "context canceled".to_owned(),
        });
    }
    match exec_result {
        Some(Ok(exit)) => match exit.code() {
            0 => Ok(()),
            127 => Err(RunnerError::Message {
                message: "exitcode '127': command not found, please refer to https://github.com/nektos/act/issues/107 for more information".to_owned(),
            }),
            code => Err(RunnerError::Message {
                message: format!("exitcode '{code}': failure"),
            }),
        },
        Some(Err(act_container::ContainerError::Cancelled)) => Err(RunnerError::Message {
            message: "context canceled".to_owned(),
        }),
        Some(Err(error)) => Err(RunnerError::Message {
            message: error.to_string(),
        }),
        None => Err(RunnerError::Message {
            message: "container exec did not complete".to_owned(),
        }),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_host_command(
    rc: &mut RunContext,
    command: &[String],
    env: &BTreeMap<String, String>,
    working_directory: &Path,
    logger: &RunLogger,
    cancellation: &CancellationToken,
    timeout_minutes: Option<i64>,
    if_expression: &str,
    _stage: StepStage,
    _step: &Step,
) -> Result<(), RunnerError> {
    let mut process = Command::new(&command[0]);
    process.args(&command[1..]);
    process.current_dir(working_directory);
    process.env_clear();
    process.envs(env);
    process.stdin(Stdio::null());
    process.stdout(Stdio::piped());
    process.stderr(Stdio::piped());
    process.kill_on_drop(true);
    let mut child = process.spawn().map_err(|error| RunnerError::Message {
        message: error.to_string(),
    })?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    if let Some(stdout) = stdout {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut buffer = Vec::new();
            loop {
                buffer.clear();
                match reader.read_until(b'\n', &mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if buffer.ends_with(b"\n") {
                            let line = String::from_utf8_lossy(&buffer).into_owned();
                            if tx.send(line).is_err() {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
        });
    }
    if let Some(stderr) = stderr {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut buffer = Vec::new();
            loop {
                buffer.clear();
                match reader.read_until(b'\n', &mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if buffer.ends_with(b"\n") {
                            let line = String::from_utf8_lossy(&buffer).into_owned();
                            if tx.send(line).is_err() {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
        });
    }
    drop(tx);

    let deadline = timeout_minutes.map(|minutes| {
        let seconds = if minutes > 0 {
            minutes.saturating_mul(60) as u64
        } else {
            0
        };
        Instant::now() + Duration::from_secs(seconds)
    });
    let mut handler = CommandHandler::new();
    let mut status: Option<std::process::ExitStatus> = None;
    let mut stream_closed = false;
    let mut cancelled_handled = false;
    let log_output = rc.config.log_output;
    let raw_logger = logger.with_raw_output();
    loop {
        if status.is_some() && stream_closed {
            break;
        }
        if let Some(deadline) = deadline
            && Instant::now() >= deadline
        {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(RunnerError::Message {
                message: "this step has been cancelled: signal: killed".to_owned(),
            });
        }
        tokio::select! {
            line = rx.recv(), if !stream_closed => {
                match line {
                    Some(line) => {
                        let keep = handler.handle_line(rc, logger, &line);
                        if keep {
                            let level = if log_output { LogLevel::Info } else { LogLevel::Debug };
                            raw_logger.emit(level, line);
                        }
                    }
                    None => stream_closed = true,
                }
            }
            _ = cancellation.cancelled(), if !cancelled_handled => {
                cancelled_handled = true;
                rc.cancelled = true;
                logger.info(format!("Reevaluate condition {if_expression} due to cancellation"));
                let keep = is_step_enabled(rc, env, if_expression, _stage);
                let keep_running = matches!(keep, Ok(true));
                logger.info(format!("Result condition keepStepRunning={keep_running}"));
                if !keep_running || keep.is_err() {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(RunnerError::Message {
                        message: "this step has been cancelled: signal: killed".to_owned(),
                    });
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(5)) => {
                if status.is_none() {
                    match child.try_wait() {
                        Ok(Some(exit)) => status = Some(exit),
                        Ok(None) => {}
                        Err(error) => {
                            return Err(RunnerError::Message { message: error.to_string() });
                        }
                    }
                }
            }
        }
    }
    if let Some(deadline) = deadline
        && Instant::now() >= deadline
    {
        return Err(RunnerError::Message {
            message: "this step has been cancelled: signal: killed".to_owned(),
        });
    }
    match status {
        Some(exit) if exit.success() => Ok(()),
        Some(exit) => Err(RunnerError::Message {
            message: match exit.code() {
                Some(code) => format!("exit status {code}"),
                None => "signal: killed".to_owned(),
            },
        }),
        None => Err(RunnerError::Message {
            message: "process did not exit".to_owned(),
        }),
    }
}

pub(crate) fn setup_shell(rc: &mut RunContext, step: &mut Step, env: &BTreeMap<String, String>) {
    let job_shell = rc
        .job()
        .map(|job| job.defaults.run.shell.clone())
        .unwrap_or_default();
    let workflow_shell = rc
        .run
        .as_ref()
        .map(|run| run.workflow.defaults.run.shell.clone())
        .unwrap_or_default();
    if step.shell.is_empty() {
        step.workflow_shell = job_shell;
    } else {
        step.workflow_shell = step.shell.clone();
    }
    let interpolated = rc
        .new_expression_evaluator()
        .interpolate(&step.workflow_shell);
    step.workflow_shell = interpolated;
    if step.workflow_shell.is_empty() {
        step.workflow_shell = workflow_shell;
    }
    if step.workflow_shell.is_empty() {
        if rc.host_env.is_some() {
            let (first, second) = if cfg!(windows) {
                ("pwsh", "powershell")
            } else {
                ("bash", "sh")
            };
            step.shell = first.to_owned();
            let mut probe_env = env.clone();
            apply_extra_path(rc, &mut probe_env);
            if find_in_path(first, &probe_env).is_none() {
                step.shell = second.to_owned();
            }
        } else if !rc.container_image().is_empty() {
            // Only the job `container:` image selects sh by default; platform
            // images keep GitHub's default bash shell.
            step.shell = "sh".to_owned();
        }
    } else {
        step.shell.clone_from(&step.workflow_shell);
    }
}

pub(crate) fn setup_working_directory(rc: &mut RunContext, step: &Step) -> String {
    let job_workdir = rc
        .job()
        .map(|job| job.defaults.run.working_directory.clone())
        .unwrap_or_default();
    let workflow_workdir = rc
        .run
        .as_ref()
        .map(|run| run.workflow.defaults.run.working_directory.clone())
        .unwrap_or_default();
    let mut workdir = if step.working_directory.is_empty() {
        job_workdir
    } else {
        step.working_directory.clone()
    };
    workdir = rc.new_expression_evaluator().interpolate(&workdir);
    if workdir.is_empty() {
        workdir = workflow_workdir;
    }
    workdir
}

/// Returns the matrix value converted for step/log use.
#[must_use]
pub fn matrix_value_to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(flag) => serde_json::Value::Bool(*flag),
        Value::Int(number) => json!(number),
        Value::Float(number) => json!(number),
        Value::String(text) => serde_json::Value::String(text.clone()),
        Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(matrix_value_to_json).collect())
        }
        Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), matrix_value_to_json(value)))
                .collect(),
        ),
        Value::Struct { .. } | Value::Pointer { .. } => serde_json::Value::Null,
    }
}
