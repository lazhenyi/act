//! Docker action and `docker://` step execution.

use super::*;
use crate::container::{apply_container_options, container_options_restricted};
use crate::context::Config;

impl ActionStep {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn exec_as_docker(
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
            logger,
            cancellation,
            timeout_minutes,
            if_expression,
            stage,
        )
        .await
    }
}

fn container_error(error: act_container::ContainerError) -> RunnerError {
    RunnerError::Container(error)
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

fn apply_step_container_options(
    spec: &mut ContainerSpec,
    config: &Config,
    base_network_mode: &str,
) -> Result<(), RunnerError> {
    if config.container_options.is_empty() {
        return Ok(());
    }
    let restrict = container_options_restricted(config)?;
    apply_container_options(
        spec,
        &config.container_options,
        restrict,
        base_network_mode,
        &config.container_cap_drop,
    )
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
    spec.network_mode = Some(network.clone());
    spec.privileged = rc.config.privileged;
    spec.userns_mode = (!rc.config.userns_mode.is_empty()).then(|| rc.config.userns_mode.clone());
    spec.cap_add = rc.config.container_cap_add.clone();
    spec.cap_drop = rc.config.container_cap_drop.clone();
    if !rc.config.dryrun {
        apply_step_container_options(&mut spec, &rc.config, &network)?;
    }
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

pub(super) async fn run_docker_url_stage(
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

#[cfg(test)]
mod tests {
    use super::*;
    use act_container::Mount;

    fn step_spec() -> ContainerSpec {
        let mut spec =
            ContainerSpec::new(ImageRef::new("act-docker-action-dockeraction:latest").unwrap());
        spec.entrypoint = vec!["/entrypoint.sh".to_owned()];
        spec.cmd = vec!["--flag".to_owned()];
        spec.working_dir = Some("/workspace".to_owned());
        spec.env = vec!["INPUT_GREETING=hi".to_owned(), "RUNNER_OS=Linux".to_owned()];
        spec.binds = vec!["/host/act:/var/run/act".to_owned()];
        spec.mounts = vec![Mount::Volume {
            source: Some("act-toolcache".to_owned()),
            target: "/opt/hostedtoolcache".to_owned(),
            read_only: false,
        }];
        spec.network_mode = Some("container:act-job".to_owned());
        spec
    }

    #[test]
    fn step_container_spec_applies_full_container_options() {
        let mut spec = step_spec();
        let config = Config {
            container_options: "--privileged --env OPTION_ENV=1 --label team=ops \
                --memory 128m --read-only --pid host --ipc shareable \
                --stop-signal SIGKILL --stop-timeout 15 --restart on-failure:2 \
                --device /dev/null:/dev/null:r --security-opt no-new-privileges \
                --volume /opt/host:/opt/volume \
                --mount type=volume,source=act-data,target=/mnt/data \
                --tmpfs /scratch:rw --hostname action-host --user 1000:1000"
                .to_owned(),
            container_options_policy: "allow".to_owned(),
            ..Config::default()
        };
        apply_step_container_options(&mut spec, &config, "container:act-job").unwrap();

        assert!(spec.privileged);
        assert_eq!(spec.env.len(), 3);
        assert!(spec.env.contains(&"INPUT_GREETING=hi".to_owned()));
        assert!(spec.env.contains(&"OPTION_ENV=1".to_owned()));
        assert_eq!(spec.labels.get("team").map(String::as_str), Some("ops"));
        assert_eq!(spec.memory_bytes, Some(128 * 1024 * 1024));
        assert!(spec.readonly_rootfs);
        assert_eq!(spec.pid_mode.as_deref(), Some("host"));
        assert_eq!(spec.ipc_mode.as_deref(), Some("shareable"));
        assert_eq!(spec.stop_signal.as_deref(), Some("SIGKILL"));
        assert_eq!(spec.stop_timeout, Some(15));
        let policy = spec.restart_policy.as_ref().expect("restart policy");
        assert_eq!(
            policy.name,
            act_container::types::RestartPolicyName::OnFailure
        );
        assert_eq!(policy.maximum_retry_count, Some(2));
        assert_eq!(spec.devices.len(), 1);
        assert_eq!(spec.security_opt, vec!["no-new-privileges"]);
        assert_eq!(spec.hostname.as_deref(), Some("action-host"));
        assert_eq!(spec.user.as_deref(), Some("1000:1000"));
        assert_eq!(
            spec.binds,
            vec![
                "/host/act:/var/run/act".to_owned(),
                "/opt/host:/opt/volume".to_owned(),
            ]
        );
        assert!(spec.mounts.iter().any(|mount| matches!(
            mount,
            Mount::Volume { source: Some(source), target, .. }
                if source == "act-toolcache" && target == "/opt/hostedtoolcache"
        )));
        assert!(spec.mounts.iter().any(|mount| matches!(
            mount,
            Mount::Volume { source: Some(source), target, .. }
                if source == "act-data" && target == "/mnt/data"
        )));
        assert!(spec.mounts.iter().any(|mount| matches!(
            mount,
            Mount::Tmpfs { target, options: Some(options) }
                if target == "/scratch" && options == "rw"
        )));
        assert_eq!(spec.network_mode.as_deref(), Some("container:act-job"));
        assert_eq!(spec.entrypoint, vec!["/entrypoint.sh".to_owned()]);
        assert_eq!(spec.cmd, vec!["--flag".to_owned()]);
        assert_eq!(spec.working_dir.as_deref(), Some("/workspace"));
    }

    #[test]
    fn step_container_options_restricted_policy_rejects_host_options() {
        let mut spec = step_spec();
        let config = Config {
            container_options: "--privileged --pid host --volume /etc:/host".to_owned(),
            container_options_policy: "restrict".to_owned(),
            ..Config::default()
        };
        let error = apply_step_container_options(&mut spec, &config, "container:act-job")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("--container-options-policy=allow"),
            "{error}"
        );
        assert!(error.contains("--privileged"), "{error}");
        assert!(!spec.privileged);
        assert_eq!(spec.pid_mode, None);
        assert_eq!(spec.binds, vec!["/host/act:/var/run/act".to_owned()]);
    }
}
