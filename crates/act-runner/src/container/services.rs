//! Credentials, service planning, container lifecycle, and job container startup.

use super::*;

// --- Credentials and workflow volume validation ---

fn handle_credentials(
    config: &Config,
    job: Option<&Job>,
    evaluator: &ExpressionEvaluator,
) -> Result<(String, String), RunnerError> {
    let mut username = config
        .secrets
        .get("DOCKER_USERNAME")
        .cloned()
        .unwrap_or_default();
    let mut password = config
        .secrets
        .get("DOCKER_PASSWORD")
        .cloned()
        .unwrap_or_default();
    let container = job.and_then(Job::container);
    let Some(container) = container else {
        return Ok((username, password));
    };
    if container.credentials.is_empty() {
        return Ok((username, password));
    }
    let credential_error = |message: &str| RunnerError::Message {
        message: format!("failed to handle credentials: {message}"),
    };
    if container.credentials.len() != 2 {
        return Err(credential_error(
            "invalid property count for key 'credentials:'",
        ));
    }
    let raw_username = container
        .credentials
        .get("username")
        .map(String::as_str)
        .unwrap_or("");
    let raw_password = container
        .credentials
        .get("password")
        .map(String::as_str)
        .unwrap_or("");
    username = evaluator.interpolate(raw_username);
    if username.is_empty() {
        return Err(credential_error(
            "failed to interpolate container.credentials.username",
        ));
    }
    password = evaluator.interpolate(raw_password);
    if password.is_empty() {
        return Err(credential_error(
            "failed to interpolate container.credentials.password",
        ));
    }
    if raw_username.is_empty() || raw_password.is_empty() {
        return Err(credential_error("container.credentials cannot be empty"));
    }
    Ok((username, password))
}

fn service_credentials(
    service_id: &str,
    spec: &WorkflowContainerSpec,
    evaluator: &ExpressionEvaluator,
) -> Result<(String, String), RunnerError> {
    if spec.credentials.is_empty() {
        return Ok((String::new(), String::new()));
    }
    let wrap = |message: &str| RunnerError::Message {
        message: format!("failed to handle service {service_id} credentials: {message}"),
    };
    if spec.credentials.len() != 2 {
        return Err(wrap("invalid property count for key 'credentials:'"));
    }
    let username = evaluator.interpolate(
        spec.credentials
            .get("username")
            .map(String::as_str)
            .unwrap_or(""),
    );
    if username.is_empty() {
        return Err(wrap("failed to interpolate credentials.username"));
    }
    let password = evaluator.interpolate(
        spec.credentials
            .get("password")
            .map(String::as_str)
            .unwrap_or(""),
    );
    if password.is_empty() {
        return Err(wrap("failed to interpolate credentials.password"));
    }
    Ok((username, password))
}

fn check_workflow_volumes(key: &str, volumes: &[String]) -> Result<(), RunnerError> {
    for volume in volumes {
        if volume.contains(':') && (is_abs_host_path(volume) || volume.starts_with('/')) {
            return Err(RunnerError::Message {
                message: format!(
                    "{key}: host path volume \"{volume}\" is not allowed (pass --container-options-policy=allow to permit it)"
                ),
            });
        }
    }
    Ok(())
}

fn check_workflow_container_volumes(
    config: &Config,
    job: Option<&Job>,
    evaluator: &ExpressionEvaluator,
) -> Result<(bool, bool), RunnerError> {
    let restrict = match config.container_options_policy.as_str() {
        "" | "auto" => config.container_daemon_socket == "-",
        "restrict" => true,
        "allow" => false,
        other => {
            return Err(RunnerError::Message {
                message: format!(
                    "unknown container options policy \"{other}\", expected auto, restrict or allow"
                ),
            });
        }
    };
    if !restrict {
        return Ok((false, false));
    }
    let Some(job) = job else {
        return Ok((true, false));
    };
    for (service_id, spec) in &job.services {
        let volumes: Vec<String> = spec
            .volumes
            .iter()
            .map(|volume| evaluator.interpolate(volume))
            .collect();
        check_workflow_volumes(&format!("services.{service_id}.volumes"), &volumes)?;
    }
    let Some(container) = job.container() else {
        return Ok((true, false));
    };
    check_workflow_volumes("container.volumes", &container.volumes)?;
    Ok((true, true))
}

// --- Service planning and container lifecycle ---

struct ServicePlan {
    image: ImageRef,
    username: String,
    password: String,
    spec: ContainerSpec,
}

fn runner_arch(arch: &str) -> String {
    match arch {
        "x86_64" | "amd64" => "X64".to_owned(),
        "386" => "X86".to_owned(),
        "aarch64" | "arm64" => "ARM64".to_owned(),
        other => other.to_owned(),
    }
}

fn go_quote_list(values: &[String]) -> String {
    if values.is_empty() {
        return "[]".to_owned();
    }
    let quoted: Vec<String> = values.iter().map(|value| format!("{:?}", value)).collect();
    format!("[{}]", quoted.join(" "))
}

fn go_quote(value: &str) -> String {
    format!("{:?}", value)
}

pub(crate) fn log_pull(
    logger: &RunLogger,
    image: &str,
    platform: &str,
    username: &str,
    force_pull: bool,
) {
    logger.info(format!(
        "  \u{1f433}  docker pull image={image} platform={platform} username={username} forcePull={force_pull}"
    ));
}

pub(crate) fn log_create_or_run(
    logger: &RunLogger,
    verb: &str,
    image: &str,
    platform: &str,
    entrypoint: &[String],
    cmd: &[String],
    network: &str,
) {
    logger.info(format!(
        "  \u{1f433}  docker {verb} image={image} platform={platform} entrypoint={} cmd={} network={}",
        go_quote_list(entrypoint),
        go_quote_list(cmd),
        go_quote(network)
    ));
}

fn docker_config_dir(config: &Config) -> Option<PathBuf> {
    if let Some(dir) = config.process_env.get("DOCKER_CONFIG")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    let home = if cfg!(windows) {
        config
            .process_env
            .get("USERPROFILE")
            .or_else(|| config.process_env.get("HOME"))
    } else {
        config
            .process_env
            .get("HOME")
            .or_else(|| config.process_env.get("USERPROFILE"))
    };
    home.filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".docker"))
}

pub(crate) fn pull_auth(
    config: &Config,
    image: &str,
    username: &str,
    password: &str,
) -> Result<Option<RegistryAuth>, RunnerError> {
    let Some(dir) = docker_config_dir(config) else {
        if !username.is_empty() && !password.is_empty() {
            return Ok(Some(RegistryAuth {
                username: username.to_owned(),
                password: password.to_owned(),
                server_address: None,
            }));
        }
        return Ok(None);
    };
    let auth = act_container::image::resolve_pull_auth(
        &dir,
        image,
        (!username.is_empty()).then_some(username),
        (!password.is_empty()).then_some(password),
    )?;
    Ok(auth)
}

#[allow(clippy::too_many_arguments)]
async fn ensure_image(
    config: &Config,
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    logger: &RunLogger,
    image: &str,
    platform: Option<&Platform>,
    platform_text: &str,
    username: &str,
    password: &str,
    force_pull: bool,
) -> Result<(), RunnerError> {
    log_pull(logger, image, platform_text, username, force_pull);
    if config.dryrun {
        return Ok(());
    }
    let runtime = runtime.ok_or_else(|| RunnerError::Message {
        message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
    })?;
    let image_ref = ImageRef::new(image.to_owned())?;
    let auth = pull_auth(config, image, username, password)?;
    runtime
        .ensure_image(&EnsureImageRequest {
            image: image_ref,
            platform: platform.cloned(),
            force: force_pull,
            auth,
        })
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cleanup_stale(
    config: &Config,
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    logger: &RunLogger,
    job_name: &str,
    job_container_name: &ContainerName,
    service_names: &[ContainerName],
    network_name: &str,
    create_and_delete_network: bool,
) {
    if config.reuse_containers || config.dryrun {
        return;
    }
    let Some(runtime) = runtime else {
        return;
    };
    if let Ok(Some(id)) = runtime.find_container(job_container_name).await {
        let _ = runtime
            .remove_container(&id, &RemoveContainerRequest::default())
            .await;
    }
    if let Ok(volume) = VolumeName::new(job_container_name.as_str().to_owned()) {
        let _ = runtime.remove_volume(&volume, false).await;
    }
    if let Ok(volume) = VolumeName::new(format!("{}-env", job_container_name.as_str())) {
        let _ = runtime.remove_volume(&volume, false).await;
    }
    if !service_names.is_empty() {
        logger.info(format!("Cleaning up services for job {job_name}"));
        for service_name in service_names {
            if let Ok(Some(id)) = runtime.find_container(service_name).await {
                let _ = runtime
                    .remove_container(&id, &RemoveContainerRequest::default())
                    .await;
            }
        }
        if create_and_delete_network {
            logger.info(format!(
                "Cleaning up network for job {job_name}, and network name is: {network_name}"
            ));
            if let Ok(name) = NetworkName::new(network_name.to_owned()) {
                let _ = runtime.remove_network(&name).await;
            }
        }
    }
}

async fn create_container_if_needed(
    config: &Config,
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    spec: &ContainerSpec,
) -> Result<Option<ContainerId>, RunnerError> {
    if config.dryrun {
        return Ok(None);
    }
    let runtime = runtime.ok_or_else(|| RunnerError::Message {
        message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
    })?;
    let name = spec.name.as_ref().ok_or_else(|| RunnerError::Message {
        message: "container spec is missing a name".to_owned(),
    })?;
    if config.reuse_containers
        && let Some(existing) = runtime.find_container(name).await?
    {
        return Ok(Some(existing));
    }
    let id = runtime
        .create_container(spec)
        .await
        .map_err(|error| RunnerError::Message {
            message: match error {
                ContainerError::Daemon { message, .. } => {
                    format!("failed to create container: '{message}'")
                }
                other => format!("failed to create container: '{other}'"),
            },
        })?;
    Ok(Some(id))
}

async fn start_container_if_needed(
    config: &Config,
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    id: Option<&ContainerId>,
) -> Result<(), RunnerError> {
    if config.dryrun {
        return Ok(());
    }
    let runtime = runtime.ok_or_else(|| RunnerError::Message {
        message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
    })?;
    let Some(id) = id else {
        return Err(RunnerError::Message {
            message: "failed to start container: container was not created".to_owned(),
        });
    };
    if config.reuse_containers && runtime.inspect_container(id).await?.running {
        return Ok(());
    }
    runtime
        .start_container(id)
        .await
        .map_err(|error| RunnerError::Message {
            message: format!("failed to start container: {error}"),
        })?;
    Ok(())
}

async fn wait_for_service(
    runtime: &Arc<dyn ContainerRuntime>,
    service: &ServiceContainer,
) -> Result<(), RunnerError> {
    let Some(id) = &service.id else {
        return Err(RunnerError::Message {
            message: "service container failed to start".to_owned(),
        });
    };
    let started = Instant::now();
    let mut delay = Duration::from_secs(1);
    for attempt in 0..=31 {
        let health = runtime
            .inspect_container(id)
            .await
            .map(|info| info.health)
            .unwrap_or(Health::Unhealthy);
        if health != Health::Starting || attempt > 30 {
            if health == Health::Healthy {
                return Ok(());
            }
            break;
        }
        if started.elapsed() >= SERVICE_HEALTH_TIMEOUT {
            break;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(10));
    }
    Err(RunnerError::Message {
        message: "service container failed to start".to_owned(),
    })
}

async fn resolve_image_path(
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    image: &ImageRef,
    platform: Option<&Platform>,
) -> String {
    let Some(runtime) = runtime else {
        return DEFAULT_CONTAINER_PATH.to_owned();
    };
    match runtime.inspect_image(image, platform).await {
        Ok(Some(info)) => info
            .env
            .iter()
            .find_map(|entry| entry.strip_prefix("PATH="))
            .filter(|value| !value.is_empty())
            .unwrap_or(DEFAULT_CONTAINER_PATH)
            .to_owned(),
        _ => DEFAULT_CONTAINER_PATH.to_owned(),
    }
}

async fn read_container_id(
    runtime: &Arc<dyn ContainerRuntime>,
    id: &ContainerId,
    flag: &str,
) -> Option<i64> {
    let request = act_container::ExecRequest {
        command: vec!["id".to_owned(), flag.to_owned()],
        env: Vec::new(),
        user: None,
        working_dir: None,
        tty: false,
    };
    let output = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let captured = Arc::clone(&output);
    let sink = log_sink(move |_: LogStream, bytes: &[u8]| {
        if let Ok(mut buffer) = captured.lock() {
            buffer.extend_from_slice(bytes);
        }
    });
    let token = act_container::CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        runtime.exec(id, &request, &sink, &token),
    )
    .await;
    if !matches!(result, Ok(Ok(exit)) if exit.code() == 0) {
        return None;
    }
    let raw = output
        .lock()
        .map(|buffer| String::from_utf8_lossy(&buffer).trim().to_owned())
        .unwrap_or_default();
    raw.lines()
        .next()
        .and_then(|line| line.trim().parse::<i64>().ok())
}

pub(super) async fn chown_if_non_root(
    runtime: &Arc<dyn ContainerRuntime>,
    id: &ContainerId,
    logger: &RunLogger,
    path: &str,
) {
    let uid = read_container_id(runtime, id, "-u").await.unwrap_or(0);
    let gid = read_container_id(runtime, id, "-g").await.unwrap_or(0);
    if uid == 0 && gid == 0 {
        return;
    }
    let spec = format!("{uid}:{gid}");
    logger.info(format!(
        "  \u{1f433}  docker exec cmd=[chown -R {spec} {path}] user=0 workdir="
    ));
    let request = act_container::ExecRequest {
        command: vec!["chown".to_owned(), "-R".to_owned(), spec, path.to_owned()],
        env: Vec::new(),
        user: Some("0".to_owned()),
        working_dir: None,
        tty: false,
    };
    let sink = log_sink(|_: LogStream, _: &[u8]| {});
    let token = act_container::CancellationToken::new();
    let _ = tokio::time::timeout(
        Duration::from_secs(60),
        runtime.exec(id, &request, &sink, &token),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn initialize_node_tool(
    config: &Config,
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    logger: &RunLogger,
    container_id: Option<&ContainerId>,
    workspace: &str,
    image_path: &str,
) -> String {
    // Output is captured, not logged; only the docker exec info line is
    // visible.
    logger.info(
        "  \u{1f433}  docker exec cmd=[node --no-warnings -e console.log(process.execPath)] user= workdir=",
    );
    if config.dryrun {
        return "node".to_owned();
    }
    let (Some(runtime), Some(id)) = (runtime, container_id) else {
        return "node".to_owned();
    };
    let request = act_container::ExecRequest {
        command: vec![
            "node".to_owned(),
            "--no-warnings".to_owned(),
            "-e".to_owned(),
            "console.log(process.execPath)".to_owned(),
        ],
        env: vec![format!("PATH={image_path}")],
        user: None,
        working_dir: Some(workspace.to_owned()),
        tty: false,
    };
    let output = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let captured = Arc::clone(&output);
    let sink = log_sink(move |_: LogStream, bytes: &[u8]| {
        if let Ok(mut buffer) = captured.lock() {
            buffer.extend_from_slice(bytes);
        }
    });
    let token = act_container::CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        runtime.exec(id, &request, &sink, &token),
    )
    .await;
    let raw = output
        .lock()
        .map(|buffer| String::from_utf8_lossy(&buffer).trim().to_owned())
        .unwrap_or_default();
    if matches!(result, Ok(Ok(exit)) if exit.code() == 0)
        && !raw.contains('\r')
        && !raw.contains('\n')
        && !raw.is_empty()
    {
        raw
    } else {
        "node".to_owned()
    }
}

/// Creates and starts the job container, service containers, and network.
///
/// Handles credentials, platform image, mounts/binds, service pull/start order,
/// a dedicated network for services, runner file copy, health wait, and
/// node-tool probing.
///
/// # Errors
///
/// Returns [`RunnerError::Message`] or [`RunnerError::Container`] for
/// credential, configuration, pull, create, start, or service health failures.
#[allow(clippy::too_many_arguments)]
pub async fn start_job_container(
    rc: &mut RunContext,
    config: &Config,
    logger: &RunLogger,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    event_json: &str,
) -> Result<ContainerEnvironment, RunnerError> {
    let job = rc.job().cloned();
    let evaluator = rc.new_expression_evaluator();
    let (username, password) = handle_credentials(config, job.as_ref(), &evaluator)?;

    let image_text = rc.platform_image();
    logger.info(format!("\u{1f680}  Start image={image_text}"));
    let job_container_name_text = rc.job_container_name();
    let job_container_name = ContainerName::new(job_container_name_text.clone())?;
    let workspace = to_container_path(&config.workdir)?;
    let platform_text = config.container_architecture.clone();
    let platform = parse_container_platform(&platform_text)?;

    let daemon_arch = if !config.dryrun {
        match runtime.as_ref() {
            Some(runtime) => runtime
                .ping()
                .await
                .map(|info| runner_arch(&info.arch))
                .unwrap_or_default(),
            None => String::new(),
        }
    } else {
        String::new()
    };
    let env_list = vec![
        format!("RUNNER_TOOL_CACHE={RUNNER_TOOL_CACHE}"),
        "RUNNER_OS=Linux".to_owned(),
        format!("RUNNER_ARCH={daemon_arch}"),
        format!("RUNNER_TEMP={RUNNER_TEMP}"),
        "LANG=C.UTF-8".to_owned(),
    ];
    let runner_arch_value = daemon_arch.clone();

    let (restrict_services, restrict_job) =
        check_workflow_container_volumes(config, job.as_ref(), &evaluator)?;
    let (job_binds, job_mounts) =
        get_binds_and_mounts(config, job.as_ref(), &job_container_name_text, &workspace)?;

    let service_count = job.as_ref().map(|job| job.services.len()).unwrap_or(0);
    let job_id = rc
        .run
        .as_ref()
        .map(|run| run.job_id.clone())
        .unwrap_or_default();
    let (network_name, create_and_delete_network) = resolve_network_name(
        &job_id,
        &job_container_name_text,
        service_count > 0,
        &config.container_network_mode,
    );

    let job_container_image = job
        .as_ref()
        .and_then(Job::container)
        .map(|container| evaluator.interpolate(&container.image))
        .unwrap_or_default();
    let has_job_container_image = !job_container_image.is_empty();
    let job_network = job_container_network_mode(config, has_job_container_image, &network_name);
    logger.emit_with_extra(
        act_core::logging::LogLevel::Debug,
        format!("Starting job container with image '{image_text}'"),
        std::collections::BTreeMap::from([
            ("containerImage".to_owned(), serde_json::json!(image_text)),
            (
                "jobContainerImage".to_owned(),
                serde_json::json!(has_job_container_image),
            ),
            (
                "containerNetwork".to_owned(),
                serde_json::json!(job_network),
            ),
            ("serviceCount".to_owned(), serde_json::json!(service_count)),
        ]),
    );

    let service_plans = build_service_plans(
        &job,
        config,
        &evaluator,
        logger,
        &job_container_name_text,
        &workspace,
        &network_name,
        &platform,
        restrict_services,
    )?;
    let service_names: Vec<ContainerName> = service_plans
        .iter()
        .filter_map(|plan| plan.spec.name.clone())
        .collect();

    // Pull service images and the job image, clean stale resources, create the
    // network, then start services and the job container.
    for plan in &service_plans {
        ensure_image(
            config,
            runtime.as_ref(),
            logger,
            plan.image.as_str(),
            platform.as_ref(),
            &platform_text,
            &plan.username,
            &plan.password,
            config.force_pull,
        )
        .await?;
    }
    ensure_image(
        config,
        runtime.as_ref(),
        logger,
        &image_text,
        platform.as_ref(),
        &platform_text,
        &username,
        &password,
        config.force_pull,
    )
    .await?;

    cleanup_stale(
        config,
        runtime.as_ref(),
        logger,
        &rc.job_name,
        &job_container_name,
        &service_names,
        &network_name,
        create_and_delete_network,
    )
    .await;

    if create_and_delete_network && !config.dryrun {
        let runtime = runtime.as_ref().ok_or_else(|| RunnerError::Message {
            message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
        })?;
        runtime
            .create_network(&NetworkName::new(network_name.clone())?)
            .await?;
    }

    let mut started_services: Vec<ServiceContainer> = Vec::new();
    for plan in service_plans {
        // startServiceContainers calls c.Pull(false) before Create.
        ensure_image(
            config,
            runtime.as_ref(),
            logger,
            plan.image.as_str(),
            platform.as_ref(),
            &platform_text,
            &plan.username,
            &plan.password,
            false,
        )
        .await?;
        log_create_or_run(
            logger,
            "create",
            plan.image.as_str(),
            &platform_text,
            &[],
            &[],
            &network_name,
        );
        let id = create_container_if_needed(config, runtime.as_ref(), &plan.spec).await?;
        log_create_or_run(
            logger,
            "run",
            plan.image.as_str(),
            &platform_text,
            &[],
            &[],
            &network_name,
        );
        start_container_if_needed(config, runtime.as_ref(), id.as_ref()).await?;
        if !config.dryrun
            && let (Some(rt), Some(container_id)) = (runtime.as_ref(), id.as_ref())
        {
            chown_if_non_root(rt, container_id, logger, &workspace).await;
        }
        started_services.push(ServiceContainer { id });
    }

    let job_entrypoint = vec!["tail".to_owned(), "-f".to_owned(), "/dev/null".to_owned()];
    let job_options = match job.as_ref().and_then(Job::container) {
        Some(container) => evaluator.interpolate(&container.options),
        None => config.container_options.clone(),
    };
    let mut job_spec = ContainerSpec::new(ImageRef::new(image_text.clone())?);
    job_spec.name = Some(job_container_name.clone());
    job_spec.platform = platform.clone();
    job_spec.entrypoint = job_entrypoint.clone();
    job_spec.working_dir = Some(workspace.clone());
    job_spec.env = env_list;
    job_spec.binds = job_binds;
    job_spec.mounts = job_mounts;
    job_spec.network_mode = Some(job_network.clone());
    if !rc.name.is_empty() {
        job_spec.network_aliases = vec![rc.name.clone()];
    }
    job_spec.privileged = config.privileged;
    job_spec.userns_mode = (!config.userns_mode.is_empty()).then(|| config.userns_mode.clone());
    job_spec.cap_add = config.container_cap_add.clone();
    job_spec.cap_drop = config.container_cap_drop.clone();
    if !config.dryrun {
        apply_container_options(
            &mut job_spec,
            &job_options,
            restrict_job,
            &job_network,
            &config.container_cap_drop,
        )?;
    }

    log_create_or_run(
        logger,
        "create",
        &image_text,
        &platform_text,
        &job_spec.entrypoint,
        &job_spec.cmd,
        job_spec.network_mode.as_deref().unwrap_or(""),
    );
    let job_container_id = create_container_if_needed(config, runtime.as_ref(), &job_spec).await?;
    log_create_or_run(
        logger,
        "run",
        &image_text,
        &platform_text,
        &job_spec.entrypoint,
        &job_spec.cmd,
        job_spec.network_mode.as_deref().unwrap_or(""),
    );
    start_container_if_needed(config, runtime.as_ref(), job_container_id.as_ref()).await?;
    if !config.dryrun
        && let (Some(rt), Some(container_id)) = (runtime.as_ref(), job_container_id.as_ref())
    {
        chown_if_non_root(rt, container_id, logger, &workspace).await;
    }

    let env = ContainerEnvironment {
        runtime: runtime.clone(),
        job_container_id,
        job_container_name: job_container_name.clone(),
        workspace: workspace.clone(),
        act_path: CONTAINER_ACT_PATH.to_owned(),
        image: ImageRef::new(image_text.clone())?,
        platform: platform.clone(),
        image_path: String::new(),
        arch: runner_arch_value,
        service_containers: started_services.clone(),
        network_name: network_name.clone(),
        create_and_delete_network,
        dryrun: config.dryrun,
        node_tool_full_path: String::new(),
    };

    // Copy workflow/event.json and workflow/envs.txt into the act path.
    if !config.dryrun {
        let entries = vec![
            FileEntry::new("workflow/event.json", 0o644, event_json.as_bytes().to_vec()),
            FileEntry::new("workflow/envs.txt", 0o666, Vec::new()),
        ];
        let destination = format!("{CONTAINER_ACT_PATH}/");
        env.copy_files(&destination, &entries).await?;
    }

    // Wait for service containers after the job container is up.
    if !config.dryrun {
        let runtime = runtime.as_ref().ok_or_else(|| RunnerError::Message {
            message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
        })?;
        for service in &env.service_containers {
            wait_for_service(runtime, service).await?;
        }
    }

    let image_path = if config.dryrun {
        DEFAULT_CONTAINER_PATH.to_owned()
    } else {
        resolve_image_path(runtime.as_ref(), &env.image, env.platform.as_ref()).await
    };
    let node_tool_full_path = initialize_node_tool(
        config,
        runtime.as_ref(),
        logger,
        env.job_container_id.as_ref(),
        &workspace,
        &image_path,
    )
    .await;

    let mut env = env;
    env.image_path = image_path;
    env.service_containers = started_services;
    env.node_tool_full_path = node_tool_full_path;
    Ok(env)
}

#[allow(clippy::too_many_arguments)]
fn build_service_plans(
    job: &Option<Job>,
    config: &Config,
    evaluator: &ExpressionEvaluator,
    logger: &RunLogger,
    job_container_name: &str,
    workspace: &str,
    network_name: &str,
    platform: &Option<Platform>,
    restrict: bool,
) -> Result<Vec<ServicePlan>, RunnerError> {
    let mut plans = Vec::new();
    let Some(job) = job else {
        return Ok(plans);
    };
    for (service_id, spec) in &job.services {
        let (username, password) = service_credentials(service_id, spec, evaluator)?;
        let env: Vec<String> = spec
            .env
            .iter()
            .map(|(key, value)| format!("{key}={}", evaluator.interpolate(value)))
            .collect();
        let volumes: Vec<String> = spec
            .volumes
            .iter()
            .map(|volume| evaluator.interpolate(volume))
            .collect();
        let (mut binds, mut mounts) = get_service_binds_and_mounts(config, &volumes);
        let ports: Vec<String> = spec
            .ports
            .iter()
            .map(|port| evaluator.interpolate(port))
            .collect();
        let (exposed_ports, port_bindings) =
            parse_port_specs(&ports).map_err(|error| RunnerError::Message {
                message: format!("failed to parse service {service_id} ports: {error}"),
            })?;
        let image = evaluator.interpolate(&spec.image);
        if image.is_empty() {
            logger.info(format!(
                "The service '{service_id}' will not be started because the container definition has an empty image."
            ));
            continue;
        }
        let name = ContainerName::new(create_container_name(&[job_container_name, service_id]))?;
        let options = evaluator.interpolate(&spec.options);
        let mut container_spec = ContainerSpec::new(ImageRef::new(image.clone())?);
        container_spec.name = Some(name);
        container_spec.platform = platform.clone();
        container_spec.working_dir = Some(workspace.to_owned());
        container_spec.env = env;
        container_spec.binds = std::mem::take(&mut binds);
        container_spec.mounts = std::mem::take(&mut mounts);
        container_spec.network_mode = Some(network_name.to_owned());
        container_spec.network_aliases = vec![service_id.clone()];
        container_spec.exposed_ports = exposed_ports;
        container_spec.port_bindings = port_bindings;
        container_spec.privileged = config.privileged;
        container_spec.userns_mode =
            (!config.userns_mode.is_empty()).then(|| config.userns_mode.clone());
        container_spec.cap_add = config.container_cap_add.clone();
        container_spec.cap_drop = config.container_cap_drop.clone();
        if !config.dryrun {
            apply_container_options(
                &mut container_spec,
                &options,
                restrict,
                network_name,
                &config.container_cap_drop,
            )?;
        }
        plans.push(ServicePlan {
            image: ImageRef::new(image)?,
            username,
            password,
            spec: container_spec,
        });
    }
    Ok(plans)
}
