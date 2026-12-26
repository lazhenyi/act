//! Workflow run path.
//!
//! After the early operations handled in `main`, this module performs Docker
//! socket resolution and diagnostics, project file loading (`.env`, `.input`,
//! `.secrets`, `.vars`), GitHub token lookup, matrix parsing, workflow
//! planning, `--validate`/`--list`/`--graph` short-circuits, platform survey,
//! runner configuration assembly, and the `--watch` loop.

use std::collections::{BTreeMap, HashMap};
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use act_container::{
    BollardRuntime, ContainerError, ContainerRuntime, DEFAULT_TIMEOUT,
    socket::{COMMON_SOCKET_LOCATIONS, get_socket_and_host},
};
use act_core::config::paths::{PlatformOs, config_home_dir, config_locations, user_home_dir};
use act_core::config::values::{parse_envs, parse_matrix, platforms_with_defaults};
use act_core::logging::{EventSink, LogEvent, LogLevel};
use act_runner::{Config, MaskRegistry, Runner, RuntimeEnvironment};
use act_workflow::planner::Plan;
use clap::ArgMatches;
use clap::parser::ValueSource;
use tokio_util::sync::CancellationToken;

use crate::error::CliError;
use crate::format::{JsonFormatter, TextFormatter};
use crate::graph::draw_graph;
use crate::list::print_list;
use crate::logging::RootLogger;
use crate::options::{RuntimeDefaults, get_bool, get_event, get_int, get_string, get_string_array};
use crate::project_files::{read_project_envs, resolve_input_path, resolve_workdir};
use crate::secrets::{TerminalPasswordReader, go_matrix_debug, resolve_secret_values};
use crate::watch::watch_and_run;
use crate::workflow_loader::{LoadError, load_workflow_planner_with_logger};

/// Reports whether any planned job declares service containers.
fn plan_has_service_containers(plan: &Plan) -> bool {
    plan.stages.iter().any(|stage| {
        stage
            .runs
            .iter()
            .any(|run| run.job().is_some_and(|job| !job.services.is_empty()))
    })
}

// Job log colors: blue, yellow, green, magenta, red, gray, cyan. The color
// counter increments before indexing, so the first job gets index 1 (yellow)
// and the seventh gets index 0 (blue).
const JOB_COLORS: [u8; 7] = [34, 33, 32, 35, 31, 37, 36];

struct CliEventSink {
    json: bool,
    verbose: bool,
    log_prefix_job_id: bool,
    secrets: Vec<String>,
    masks: MaskRegistry,
    insecure_secrets: bool,
    colored: bool,
    logger: RootLogger,
    colors: Mutex<HashMap<String, u8>>,
    next_color: AtomicU32,
}

impl CliEventSink {
    fn job_color(&self, event: &LogEvent) -> u8 {
        let key = event
            .job_id
            .as_deref()
            .or(event.job.as_deref())
            .unwrap_or("")
            .to_owned();
        if let Ok(mut colors) = self.colors.lock() {
            if let Some(color) = colors.get(&key) {
                return *color;
            }
            let next = self.next_color.fetch_add(1, Ordering::SeqCst) + 1;
            let color = JOB_COLORS[(next as usize) % JOB_COLORS.len()];
            colors.insert(key, color);
            return color;
        }
        JOB_COLORS[1]
    }
}

fn is_root_event(event: &LogEvent) -> bool {
    event.job.is_none()
        && event.job_id.is_none()
        && event.step.is_none()
        && event.stage.is_none()
        && event.matrix.is_none()
        && event.step_id.is_empty()
        && !event.raw_output
}

fn job_is_colored() -> bool {
    let mut colored = std::io::stdout().is_terminal();
    match std::env::var("CLICOLOR_FORCE") {
        Ok(force) if force != "0" => colored = true,
        Ok(_) => colored = false,
        Err(_) => {
            if std::env::var("CLICOLOR").is_ok_and(|value| value == "0") {
                colored = false;
            }
        }
    }
    colored
}

impl EventSink for CliEventSink {
    fn emit(&self, event: &LogEvent) {
        if matches!(event.level, LogLevel::Debug) && !self.verbose {
            return;
        }
        if event.level == LogLevel::Trace {
            return;
        }
        if is_root_event(event) {
            self.logger.emit_event(event);
            return;
        }
        let (secrets, masks) = if self.insecure_secrets {
            (Vec::new(), Vec::new())
        } else {
            (self.secrets.clone(), self.masks.snapshot())
        };
        let rendered = if self.json {
            JsonFormatter::new()
                .with_masks(secrets, masks)
                .with_local_time(true)
                .format(event)
        } else {
            let mut formatter =
                TextFormatter::new(self.log_prefix_job_id).with_masks(secrets, masks);
            if self.colored {
                formatter = formatter.with_color(self.job_color(event));
            }
            formatter.format(event)
        };
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(rendered.as_bytes());
        let _ = stdout.flush();
    }
}

fn string_arg(matches: &ArgMatches, name: &str) -> String {
    get_string(matches, name).unwrap_or_default()
}

fn gh_token() -> String {
    let output = std::process::Command::new("gh")
        .args(["auth", "token"])
        .output();
    match output {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .to_owned(),
        _ => String::new(),
    }
}

struct LoadedInputs {
    envs: BTreeMap<String, String>,
    inputs: BTreeMap<String, String>,
    secrets: BTreeMap<String, String>,
    vars: BTreeMap<String, String>,
}

fn load_input_data(
    matches: &ArgMatches,
    workdir: &Path,
    process_env: &BTreeMap<String, String>,
    logger: &RootLogger,
) -> Result<LoadedInputs, CliError> {
    let env_path = resolve_input_path(workdir, &string_arg(matches, "env-file"));
    logger.debug(format!("Loading environment from {}", env_path.display()));
    let mut envs = parse_envs(&get_string_array(matches, "env"));
    read_project_envs(workdir, &env_path, &mut envs, false, logger)?;

    let input_path = resolve_input_path(workdir, &string_arg(matches, "input-file"));
    logger.debug(format!(
        "Loading action inputs from {}",
        input_path.display()
    ));
    let mut inputs = parse_envs(&get_string_array(matches, "input"));
    read_project_envs(workdir, &input_path, &mut inputs, false, logger)?;

    let secret_path = resolve_input_path(workdir, &string_arg(matches, "secret-file"));
    logger.debug(format!("Loading secrets from {}", secret_path.display()));
    let lookup = |key: &str| process_env.get(key).cloned();
    let mut reader = TerminalPasswordReader;
    let mut secrets = resolve_secret_values(
        &get_string_array(matches, "secret"),
        &lookup,
        logger,
        &mut reader,
    )?;
    read_project_envs(workdir, &secret_path, &mut secrets, true, logger)?;
    if !secrets.contains_key("GITHUB_TOKEN") {
        let token = gh_token();
        secrets.insert("GITHUB_TOKEN".to_owned(), token);
    }

    let var_path = resolve_input_path(workdir, &string_arg(matches, "var-file"));
    logger.debug(format!("Loading vars from {}", var_path.display()));
    let mut vars = resolve_secret_values(
        &get_string_array(matches, "var"),
        &lookup,
        logger,
        &mut reader,
    )?;
    read_project_envs(workdir, &var_path, &mut vars, false, logger)?;

    Ok(LoadedInputs {
        envs,
        inputs,
        secrets,
        vars,
    })
}

fn go_io_error(path: &Path, error: &std::io::Error) -> String {
    let raw = error.raw_os_error();
    if cfg!(windows) {
        let message = if error.kind() == std::io::ErrorKind::NotFound {
            if raw == Some(3) {
                "The system cannot find the path specified."
            } else {
                "The system cannot find the file specified."
            }
        } else {
            let text = error.to_string();
            let cleaned = text.split(" (os error").next().unwrap_or(&text);
            return format!("GetFileAttributesEx {}: {cleaned}", path.display());
        };
        format!("GetFileAttributesEx {}: {message}", path.display())
    } else {
        let message = match error.kind() {
            std::io::ErrorKind::NotFound => "no such file or directory",
            std::io::ErrorKind::PermissionDenied => "permission denied",
            _ => {
                let text = error.to_string();
                return format!(
                    "stat {}: {}",
                    path.display(),
                    text.split(" (os error").next().unwrap_or(&text)
                );
            }
        };
        format!("stat {}: {message}", path.display())
    }
}

fn load_planner(
    workflows_path: &Path,
    no_recurse: bool,
    strict: bool,
    logger: &RootLogger,
) -> Result<act_workflow::WorkflowPlanner, CliError> {
    load_workflow_planner_with_logger(workflows_path, no_recurse, strict, Some(logger)).map_err(
        |error| match &error {
            LoadError::Io(io_error) => CliError::Message(go_io_error(workflows_path, io_error)),
            _ => CliError::Message(error.to_string()),
        },
    )
}

fn survey_question(actrc: &Path) -> String {
    format!(
        "Please choose the default image you want to use with act:\n  - Large size image: ca. 17GB download + 53.1GB storage, you will need 75GB of free disk space, snapshots of GitHub Hosted Runners without snap and pulled docker images\n  - Medium size image: ~500MB, includes only necessary tools to bootstrap actions and aims to be compatible with most actions\n  - Micro size image: <200MB, contains only NodeJS required to bootstrap actions, doesn't work with all actions\n\nDefault image and other options can be changed manually in {} (please refer to https://nektosact.com/usage/index.html?highlight=configur#configuration-file for additional information about file structure)",
        actrc.display()
    )
}

fn default_image_survey(actrc: &Path, logger: &RootLogger) -> Result<Vec<String>, CliError> {
    use std::io::BufRead;
    println!("? {}", survey_question(actrc));
    println!("  Large");
    println!("> Medium");
    println!("  Micro");
    let _ = std::io::stdout().flush();
    if !std::io::stdin().is_terminal() {
        logger.fatal(if cfg!(windows) {
            "Incorrect function."
        } else {
            "inappropriate ioctl for device"
        });
        return Err(CliError::Exit1);
    }
    let mut answer = String::new();
    let _ = std::io::stdin().lock().read_line(&mut answer);
    let option = match answer.trim().to_ascii_lowercase().as_str() {
        "large" | "l" | "1" => {
            "-P ubuntu-latest=catthehacker/ubuntu:full-latest\n-P ubuntu-22.04=catthehacker/ubuntu:full-22.04\n-P ubuntu-20.04=catthehacker/ubuntu:full-20.04\n-P ubuntu-18.04=catthehacker/ubuntu:full-18.04\n"
        }
        "micro" | "m" | "3" => {
            "-P ubuntu-latest=node:16-buster-slim\n-P ubuntu-22.04=node:16-bullseye-slim\n-P ubuntu-20.04=node:16-buster-slim\n-P ubuntu-18.04=node:16-buster-slim\n"
        }
        _ => {
            "-P ubuntu-latest=catthehacker/ubuntu:act-latest\n-P ubuntu-22.04=catthehacker/ubuntu:act-22.04\n-P ubuntu-20.04=catthehacker/ubuntu:act-20.04\n-P ubuntu-18.04=catthehacker/ubuntu:act-18.04\n"
        }
    };
    if let Some(parent) = actrc.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(error) = std::fs::write(actrc, option) {
        logger.fatal(error.to_string());
        return Err(CliError::Exit1);
    }
    Ok(option
        .lines()
        .filter_map(|line| line.split_once(' ').map(|(_, value)| value.to_owned()))
        .collect())
}

fn socket_error_message(error: &ContainerError) -> String {
    match error {
        ContainerError::InvalidArgument { message } => message.clone(),
        other => other.to_string(),
    }
}

fn log_socket_resolution(
    process_env: &BTreeMap<String, String>,
    requested_socket: &str,
    resolved: Option<&act_container::socket::SocketAndHost>,
    logger: &RootLogger,
) {
    if requested_socket.is_empty() {
        if let Some(resolved) = resolved {
            if resolved.host.is_empty() {
                logger.debug(format!(
                    "Defaulting container socket to default '{}'",
                    resolved.socket
                ));
            } else {
                logger.debug("Defaulting container socket to DOCKER_HOST");
            }
        } else {
            logger.debug("Defaulting container socket to default ''");
        }
        return;
    }
    if let Some(resolved) = resolved {
        if !resolved.socket.is_empty()
            && !act_container::socket::is_docker_host_uri(&resolved.socket)
            && resolved.socket != "-"
        {
            logger.debug(format!(
                "DOCKER_HOST is set, but socket is invalid '{}'",
                resolved.socket
            ));
        } else if resolved.host == resolved.socket && !process_env.contains_key("DOCKER_HOST") {
            logger.debug(format!(
                "Setting DOCKER_HOST to container socket '{}'",
                resolved.socket
            ));
        }
    }
}

/// Executes the configured run/validate/list/graph/watch operation.
///
/// # Errors
///
/// Returns [`CliError::Message`] for failures reported by `main` (planner,
/// validation, runner errors) and [`CliError::Exit1`] after already logging a
/// fatal diagnostic.
pub(crate) fn execute(
    matches: &ArgMatches,
    defaults: &RuntimeDefaults,
    logger: &RootLogger,
) -> Result<(), CliError> {
    let directory = string_arg(matches, "directory");
    let workdir = resolve_workdir(&directory, logger)?;
    let mut process_env: BTreeMap<String, String> = std::env::vars().collect();

    logger.debug("Handling container host and socket");
    let requested_socket = string_arg(matches, "container-daemon-socket");
    let env_lookup = |key: &str| process_env.get(key).cloned();
    // Use symlink metadata so a dangling symlink still counts as a discovered
    // socket.
    let exists = |path: &str| std::fs::symlink_metadata(path).is_ok();
    let resolution = get_socket_and_host(
        &requested_socket,
        &env_lookup,
        &exists,
        COMMON_SOCKET_LOCATIONS,
    );
    match &resolution {
        Ok(resolved) => {
            log_socket_resolution(&process_env, &requested_socket, Some(resolved), logger);
            logger.info(format!(
                "Using docker host '{}', and daemon socket '{}'",
                resolved.host, resolved.socket
            ));
        }
        Err(error) => {
            log_socket_resolution(&process_env, &requested_socket, None, logger);
            logger.warn(format!(
                "Couldn't get a valid docker connection: {}",
                socket_error_message(error)
            ));
        }
    }
    let (container_daemon_socket, container_runtime): (String, Option<Arc<dyn ContainerRuntime>>) =
        match resolution {
            Ok(resolved) => {
                process_env.insert("DOCKER_HOST".to_owned(), resolved.host.clone());
                let runtime = if resolved.host.is_empty() {
                    None
                } else {
                    BollardRuntime::connect(&resolved.host, DEFAULT_TIMEOUT)
                        .ok()
                        .map(|runtime| Arc::new(runtime) as Arc<dyn ContainerRuntime>)
                };
                (resolved.socket, runtime)
            }
            Err(_) => (requested_socket.clone(), None),
        };

    if cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && string_arg(matches, "container-architecture").is_empty()
    {
        logger.warn(" \u{26a0} You are using Apple M-series chip and you have not specified container architecture, you might encounter issues while running act. If so, try running it with '--container-architecture linux/amd64'. \u{26a0} ");
    }

    let inputs = load_input_data(matches, &workdir, &process_env, logger)?;
    let matrix = match parse_matrix(&get_string_array(matches, "matrix")).map(|parsed| {
        parsed
            .into_iter()
            .map(|(key, values)| {
                (
                    key,
                    values
                        .into_iter()
                        .map(|value| (value, true))
                        .collect::<BTreeMap<String, bool>>(),
                )
            })
            .collect::<BTreeMap<String, BTreeMap<String, bool>>>()
    }) {
        Ok(matrix) => matrix,
        Err(error) => {
            logger.fatal(error.to_string());
            return Err(CliError::Exit1);
        }
    };
    logger.debug(format!(
        "Evaluated matrix inclusions: {}",
        go_matrix_debug(&matrix)
    ));

    let forge = crate::forge::resolve_forge(matches, Some(logger))?;
    let workflows_path = crate::forge::resolve_workflow_path(matches, &workdir, forge);
    let planner = load_planner(
        &workflows_path,
        get_bool(matches, "no-recurse"),
        get_bool(matches, "strict"),
        logger,
    )?;

    let job_id = string_arg(matches, "job");
    if get_bool(matches, "validate") {
        return Ok(());
    }
    let events = planner.get_events();
    let event_arg = get_event(matches);
    let detect_event = get_bool(matches, "detect-event");

    let filter_event_name = if let Some(event) = &event_arg {
        logger.debug(format!(
            "Using first passed in arguments event for filtering: {event}"
        ));
        Some(event.clone())
    } else if detect_event && events.first().is_some_and(|event| !event.is_empty()) {
        logger.debug(format!(
            "Using first detected workflow event for filtering: {}",
            events[0]
        ));
        Some(events[0].clone())
    } else {
        None
    };

    let (filter_plan, mut planner_message): (Plan, Option<String>) = if !job_id.is_empty() {
        logger.debug(format!("Preparing plan with a job: {job_id}"));
        let (plan, error) = planner.plan_job(&job_id);
        (plan, error.map(|error| error.to_string()))
    } else if let Some(event) = &filter_event_name {
        logger.debug(format!("Preparing plan for a event: {event}"));
        let (plan, error) = planner.plan_event(event);
        (plan, error.map(|error| error.to_string()))
    } else {
        logger.debug("Preparing plan with all jobs");
        let (plan, error) = planner.plan_all();
        (plan, error.map(|error| error.to_string()))
    };
    if get_bool(matches, "list") {
        print_list(&filter_plan)?;
        return planner_message.map_or(Ok(()), |message| {
            logger.warn(&message);
            Err(CliError::Message(message))
        });
    }
    if get_bool(matches, "graph") {
        draw_graph(&filter_plan)?;
        return planner_message.map_or(Ok(()), |message| {
            logger.warn(&message);
            Err(CliError::Message(message))
        });
    }

    let event_name = if let Some(event) = &event_arg {
        logger.debug(format!("Using first passed in arguments event: {event}"));
        event.clone()
    } else if events.len() == 1 && !events[0].is_empty() {
        logger.debug(format!(
            "Using the only detected workflow event: {}",
            events[0]
        ));
        events[0].clone()
    } else if detect_event && events.first().is_some_and(|event| !event.is_empty()) {
        logger.debug(format!(
            "Using first detected workflow event: {}",
            events[0]
        ));
        events[0].clone()
    } else {
        logger.debug("Using default workflow event: push");
        "push".to_owned()
    };

    let (mut plan, plan_error): (Plan, Option<String>) = if !job_id.is_empty() {
        logger.debug(format!("Planning job: {job_id}"));
        let (plan, error) = planner.plan_job(&job_id);
        (plan, error.map(|error| error.to_string()))
    } else {
        logger.debug(format!("Planning filtered jobs for event: {event_name}"));
        let event_path = resolve_input_path(&workdir, &string_arg(matches, "eventpath"));
        let trigger = crate::trigger_context::build_trigger_context(
            Path::new(&workdir),
            &event_name,
            Path::new(&event_path),
        )
        .map_err(CliError::Message)?;
        let (plan, filter_errors, graph_errors) = planner.plan_event_filtered(&trigger);
        if !filter_errors.is_empty() {
            let messages: Vec<String> = filter_errors.iter().map(ToString::to_string).collect();
            return Err(CliError::Message(messages.join("; ")));
        }
        let graph_messages: Vec<String> = graph_errors.iter().map(ToString::to_string).collect();
        (
            plan,
            (!graph_messages.is_empty()).then(|| graph_messages.join("; ")),
        )
    };
    planner_message = plan_error;
    if plan.stages.is_empty() {
        planner_message = Some("Could not find any stages to run. View the valid jobs with `act --list`. Use `act --help` to find how to filter by Job ID/Workflow/Event Name".to_owned());
    }
    if plan.stages.is_empty() && planner_message.is_some() {
        return Err(CliError::Message(planner_message.unwrap_or_default()));
    }

    let default_branch = string_arg(matches, "defaultbranch");

    let platform_values = get_string_array(matches, "platform");
    let platforms = if platform_values.is_empty() {
        let home =
            user_home_dir(PlatformOs::CURRENT, &|key| std::env::var(key).ok()).unwrap_or_default();
        let config_home =
            config_home_dir(PlatformOs::CURRENT, &home, &|key| std::env::var(key).ok());
        let locations = config_locations(&home, Some(&config_home));
        let platforms = default_image_survey(&locations[0], logger)?;
        platforms_with_defaults(&platforms)
    } else {
        platforms_with_defaults(&platform_values)
    };

    let deprecation_warning = |name: &str, options: &str| {
        logger.warn(format!(
            "--{name} is deprecated and will be removed soon, please switch to cli: `--container-options \"{options}\"` or `.actrc`: `--container-options {options}`."
        ));
    };
    if get_bool(matches, "privileged") {
        deprecation_warning("privileged", "--privileged");
    }
    let userns = string_arg(matches, "userns");
    if !userns.is_empty() {
        deprecation_warning("userns", &format!("--userns={userns}"));
    }
    let cap_add = get_string_array(matches, "container-cap-add");
    if !cap_add.is_empty() {
        deprecation_warning("container-cap-add", &format!("--cap-add={cap_add:?}"));
    }
    let cap_drop = get_string_array(matches, "container-cap-drop");
    if !cap_drop.is_empty() {
        deprecation_warning("container-cap-drop", &format!("--cap-drop={cap_drop:?}"));
    }

    let force_pull = !get_bool(matches, "action-offline-mode") && get_bool(matches, "pull");
    let artifact_server_path = string_arg(matches, "artifact-server-path");
    let requested_artifact_addr = string_arg(matches, "artifact-server-addr");
    let explicit_artifact_addr =
        matches.value_source("artifact-server-addr") == Some(ValueSource::CommandLine);
    let (artifact_server_addr, artifact_server_auth_key) = if artifact_server_path.is_empty() {
        (requested_artifact_addr, Vec::new())
    } else {
        let key = act_artifacts::new_auth_key().map_err(|error| error.to_string())?;
        let addr = act_artifacts::listen_address(
            act_artifacts::current_goos(),
            &string_arg(matches, "network"),
            plan_has_service_containers(&plan),
            &requested_artifact_addr,
            explicit_artifact_addr,
        );
        (addr, key)
    };

    let mut cache_server_addr = string_arg(matches, "cache-server-addr");
    if cache_server_addr == "<nil>" {
        cache_server_addr.clear();
    }
    let token = inputs
        .secrets
        .get("GITHUB_TOKEN")
        .cloned()
        .unwrap_or_default();
    let dryrun = get_bool(matches, "dryrun");
    let quiet = get_bool(matches, "quiet");
    let json = get_bool(matches, "json");
    let verbose = get_bool(matches, "verbose");
    let log_prefix_job_id = get_bool(matches, "log-prefix-job-id");
    let insecure_secrets = get_bool(matches, "insecure-secrets");
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    let action_cache_dir = get_string(matches, "action-cache-path")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| defaults.action_cache_path.clone());
    let config = Config {
        actor: string_arg(matches, "actor"),
        workdir: workdir.to_string_lossy().into_owned(),
        event_name,
        event_path: resolve_input_path(&workdir, &string_arg(matches, "eventpath"))
            .to_string_lossy()
            .into_owned(),
        default_branch,
        env: inputs.envs,
        inputs: inputs.inputs,
        secrets: inputs.secrets.clone(),
        environment_secrets: BTreeMap::new(),
        environment_variables: BTreeMap::new(),
        permission_ceiling: None,
        vars: inputs.vars,
        token,
        platforms,
        github_instance: string_arg(matches, "github-instance"),
        forge,
        replace_ghe_action_with_github_com: get_string_array(
            matches,
            "replace-ghe-action-with-github-com",
        ),
        replace_ghe_action_token_with_github_com: string_arg(
            matches,
            "replace-ghe-action-token-with-github-com",
        ),
        replace_ghe_action_github_com_url: String::new(),
        remote_name: string_arg(matches, "remote-name"),
        log_output: !quiet,
        insecure_secrets,
        matrix,
        concurrent_jobs: get_int(matches, "concurrent-jobs"),
        auto_remove: get_bool(matches, "rm"),
        dryrun,
        process_env,
        runtime: RuntimeEnvironment::from_process(now_unix),
        action_cache_dir,
        masks: MaskRegistry::new(),
        bind_workdir: get_bool(matches, "bind"),
        force_pull,
        reuse_containers: get_bool(matches, "reuse"),
        container_architecture: string_arg(matches, "container-architecture"),
        container_daemon_socket,
        container_network_mode: string_arg(matches, "network"),
        privileged: get_bool(matches, "privileged"),
        userns_mode: userns,
        container_cap_add: cap_add,
        container_cap_drop: cap_drop,
        container_options: string_arg(matches, "container-options"),
        container_options_policy: string_arg(matches, "container-options-policy"),
        action_offline_mode: get_bool(matches, "action-offline-mode"),
        use_new_action_cache: get_bool(matches, "use-new-action-cache"),
        force_rebuild: get_bool(matches, "rebuild"),
        use_gitignore: get_bool(matches, "use-gitignore"),
        no_skip_checkout: get_bool(matches, "no-skip-checkout"),
        local_repositories: get_string_array(matches, "local-repository")
            .iter()
            .map(|entry| {
                let (key, value) = entry.split_once('=').unwrap_or((entry.as_str(), ""));
                (key.to_owned(), value.to_owned())
            })
            .collect(),
        artifact_server_path,
        artifact_server_addr,
        artifact_server_port: string_arg(matches, "artifact-server-port"),
        artifact_server_auth_key,
        artifact_server_external_url: string_arg(matches, "artifact-server-external-url"),
        artifact_server_storage: crate::storage_options::storage_from_values(
            &string_arg(matches, "artifact-server-storage"),
            &string_arg(matches, "artifact-server-storage-config"),
            &string_arg(matches, "artifact-server-storage-mode"),
            &string_arg(matches, "artifact-server-storage-prefix"),
        )?,
        cache_server_path: string_arg(matches, "cache-server-path"),
        cache_server_external_url: string_arg(matches, "cache-server-external-url"),
        cache_server_addr,
        cache_server_port: matches
            .get_one::<u16>("cache-server-port")
            .copied()
            .unwrap_or(0),
        no_cache_server: get_bool(matches, "no-cache-server"),
        cache_server_storage: crate::storage_options::storage_from_values(
            &string_arg(matches, "cache-server-storage"),
            &string_arg(matches, "cache-server-storage-config"),
            &string_arg(matches, "cache-server-storage-mode"),
            &string_arg(matches, "cache-server-storage-prefix"),
        )?,
        cache_server_retention: crate::storage_options::retention_from_values(
            &string_arg(matches, "cache-server-max-size"),
            get_int(matches, "cache-server-max-entries"),
            &string_arg(matches, "cache-server-keep-used"),
            &string_arg(matches, "cache-server-keep-unused"),
            &string_arg(matches, "cache-server-keep-temp"),
            &string_arg(matches, "cache-server-keep-old"),
            &string_arg(matches, "cache-server-gc-interval"),
        )?,
    };
    let secret_values: Vec<String> = if insecure_secrets {
        Vec::new()
    } else {
        inputs.secrets.values().cloned().collect()
    };
    let sink = Arc::new(CliEventSink {
        json,
        verbose,
        log_prefix_job_id,
        secrets: secret_values,
        masks: config.masks.clone(),
        insecure_secrets,
        colored: job_is_colored(),
        logger: logger.clone(),
        colors: Mutex::new(HashMap::new()),
        next_color: AtomicU32::new(0),
    });
    let runner = Runner::new(config).map_err(|error| error.to_string())?;
    let runner = match container_runtime {
        Some(runtime) => runner.with_container_runtime(runtime),
        None => runner,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    if get_bool(matches, "watch") {
        let runner = Arc::new(runner);
        let sink = Arc::clone(&sink);
        let template = plan.clone();
        let result = runtime.block_on(watch_and_run(
            logger,
            CancellationToken::new(),
            move |token| {
                let runner = Arc::clone(&runner);
                let sink = Arc::clone(&sink);
                let mut attempt = template.clone();
                async move {
                    runner
                        .run_plan_with_cancellation(&mut attempt, sink, token)
                        .await
                        .map_err(|error| CliError::Message(error.to_string()))
                }
            },
        ));
        return match result {
            Err(error) => Err(error),
            Ok(()) => planner_message.map_or(Ok(()), |message| Err(CliError::Message(message))),
        };
    }
    let result = runtime.block_on(runner.run_plan(&mut plan, sink));
    match result {
        Err(error) => Err(CliError::Message(error.to_string())),
        Ok(()) => planner_message.map_or(Ok(()), |message| Err(CliError::Message(message))),
    }
}

#[cfg(test)]
mod tests {
    use super::{go_io_error, socket_error_message};
    use act_container::ContainerError;
    use std::path::Path;

    #[test]
    fn invalid_argument_socket_message_has_no_prefix() {
        let error =
            ContainerError::invalid_argument("no DOCKER_HOST and an invalid container socket ''");
        assert_eq!(
            socket_error_message(&error),
            "no DOCKER_HOST and an invalid container socket ''"
        );
    }

    #[test]
    fn job_color_palette_and_seven_job_cycle_match_go() {
        use std::collections::HashMap;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicU32;

        use act_core::logging::{LogEvent, LogLevel, Timestamp};
        use act_runner::MaskRegistry;

        use super::{CliEventSink, JOB_COLORS, RootLogger};

        assert_eq!(JOB_COLORS, [34, 33, 32, 35, 31, 37, 36]);
        let sink = CliEventSink {
            json: false,
            verbose: false,
            log_prefix_job_id: false,
            secrets: Vec::new(),
            masks: MaskRegistry::new(),
            insecure_secrets: false,
            colored: true,
            logger: RootLogger::with_colored(false, false, false),
            colors: Mutex::new(HashMap::new()),
            next_color: AtomicU32::new(0),
        };
        let mut assigned = Vec::new();
        for index in 1..=8 {
            let mut event = LogEvent::new(Timestamp::now(), LogLevel::Info, "x");
            event.job_id = Some(format!("a{index}"));
            assigned.push(sink.job_color(&event));
        }
        // The color counter starts at 0 and increments before indexing
        // colors = [34, 33, 32, 35, 31, 37, 36].
        assert_eq!(assigned, vec![33, 32, 35, 31, 37, 36, 34, 33]);

        // Existing jobs keep their assigned color.
        let mut repeat = LogEvent::new(Timestamp::now(), LogLevel::Info, "x");
        repeat.job_id = Some("a7".to_owned());
        assert_eq!(sink.job_color(&repeat), 34);
    }

    #[test]
    fn plan_has_service_containers_matches_go() {
        use act_workflow::{WorkflowPlanner, parse_workflow};

        let with_services = "name: x\non: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    services:\n      db:\n        image: postgres\n    steps:\n      - run: echo\n";
        let mut workflow = parse_workflow(with_services, false).expect("workflow");
        workflow.file = "x.yml".to_owned();
        workflow.name = "x".to_owned();
        let planner = WorkflowPlanner::new(vec![workflow]);
        let (plan, _) = planner.plan_event("push");
        assert!(super::plan_has_service_containers(&plan));

        let without = "name: x\non: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n";
        let mut workflow = parse_workflow(without, false).expect("workflow");
        workflow.file = "x.yml".to_owned();
        workflow.name = "x".to_owned();
        let planner = WorkflowPlanner::new(vec![workflow]);
        let (plan, _) = planner.plan_event("push");
        assert!(!super::plan_has_service_containers(&plan));
        assert!(!super::plan_has_service_containers(
            &act_workflow::planner::Plan::default()
        ));
    }

    #[test]
    fn missing_path_error_uses_go_style_prefix() {
        let error = std::fs::metadata("definitely-missing-act-s14-file").expect_err("missing");
        let text = go_io_error(Path::new("/tmp/definitely-missing"), &error);
        if cfg!(windows) {
            assert!(text.starts_with("GetFileAttributesEx "));
        } else {
            assert_eq!(
                text,
                "stat /tmp/definitely-missing: no such file or directory"
            );
        }
    }
}
