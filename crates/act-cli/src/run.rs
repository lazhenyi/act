//! Minimal workflow run path for the `act` binary.
//!
//! Mirrors the non-container portions of `cmd/root.go:newRunCommand`
//! (`cmd/root.go:369-720 @9ae6f10`): workflow loading through the S06 loader,
//! event/job planning, runner configuration assembly, event rendering, and
//! exit-status reporting. Docker connection setup, artifact/cache services,
//! `.env`/YAML project files, interactive secret prompts, and interactive
//! image selection are deferred.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use act_container::{
    BollardRuntime, ContainerRuntime, DEFAULT_TIMEOUT, socket::COMMON_SOCKET_LOCATIONS,
    socket::get_socket_and_host,
};
use act_core::logging::{EventSink, LogEvent, LogLevel};
use act_runner::{Config, MaskRegistry, Runner, RuntimeEnvironment};
use act_workflow::PlannerError;
use act_workflow::planner::Plan;
use clap::ArgMatches;
use clap::parser::ValueSource;

use crate::format::{JsonFormatter, TextFormatter};
use crate::options::{RuntimeDefaults, get_bool, get_event, get_int, get_string, get_string_array};
use crate::workflow_loader::load_workflow_planner;

/// Reports whether any planned job declares service containers.
///
/// Mirrors `planHasServiceContainers` (`cmd/root.go:732-751 @9ae6f10`).
fn plan_has_service_containers(plan: &Plan) -> bool {
    plan.stages.iter().any(|stage| {
        stage
            .runs
            .iter()
            .any(|run| run.job().is_some_and(|job| !job.services.is_empty()))
    })
}

struct CliEventSink {
    json: bool,
    verbose: bool,
    log_prefix_job_id: bool,
    secrets: Vec<String>,
    masks: MaskRegistry,
    insecure_secrets: bool,
}

impl EventSink for CliEventSink {
    fn emit(&self, event: &LogEvent) {
        if !self.verbose && matches!(event.level, LogLevel::Debug | LogLevel::Trace) {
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
                .format(event)
        } else {
            TextFormatter::new(self.log_prefix_job_id)
                .with_masks(secrets, masks)
                .format(event)
        };
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(rendered.as_bytes());
        let _ = stdout.flush();
    }
}

fn string_arg(matches: &ArgMatches, name: &str) -> String {
    get_string(matches, name).unwrap_or_default()
}

fn resolve_from(workdir: &Path, path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        path.to_owned()
    } else {
        workdir.join(candidate).to_string_lossy().into_owned()
    }
}

fn parse_envs(values: &[String]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for entry in values {
        match entry.split_once('=') {
            Some((key, value)) => {
                env.insert(key.to_owned(), value.to_owned());
            }
            None => {
                env.insert(entry.clone(), String::new());
            }
        }
    }
    env
}

fn parse_secrets_or_vars(
    values: &[String],
    process_env: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    let mut secrets = BTreeMap::new();
    for entry in values {
        let (key, value) = match entry.split_once('=') {
            Some((key, value)) => (key.to_uppercase(), value.to_owned()),
            None => {
                let key = entry.to_uppercase();
                match process_env.get(&key) {
                    Some(value) if !value.is_empty() => (key, value.clone()),
                    _ => {
                        return Err(format!(
                            "Provide value for '{key}' (interactive secret prompting is not implemented yet)"
                        ));
                    }
                }
            }
        };
        secrets.insert(key, value);
    }
    Ok(secrets)
}

fn parse_matrix(values: &[String]) -> Result<BTreeMap<String, BTreeMap<String, bool>>, String> {
    let mut matrixes: BTreeMap<String, BTreeMap<String, bool>> = BTreeMap::new();
    for entry in values {
        let Some((key, value)) = entry.split_once(':') else {
            return Err(format!("Invalid matrix format. Failed to parse {entry}"));
        };
        matrixes
            .entry(key.to_owned())
            .or_default()
            .insert(value.to_owned(), true);
    }
    Ok(matrixes)
}

fn parse_platforms(values: &[String]) -> BTreeMap<String, String> {
    let mut platforms: BTreeMap<String, String> = BTreeMap::from([
        ("ubuntu-latest".to_owned(), "node:16-buster-slim".to_owned()),
        (
            "ubuntu-22.04".to_owned(),
            "node:16-bullseye-slim".to_owned(),
        ),
        ("ubuntu-20.04".to_owned(), "node:16-buster-slim".to_owned()),
        ("ubuntu-18.04".to_owned(), "node:16-buster-slim".to_owned()),
    ]);
    for entry in values {
        let parts: Vec<&str> = entry.split('=').collect();
        if parts.len() == 2 {
            platforms.insert(parts[0].to_lowercase(), parts[1].to_owned());
        }
    }
    platforms
}

/// Executes the configured workflow run for the parsed CLI arguments.
///
/// # Errors
///
/// Returns a user-facing diagnostic for invalid flags/files, planner errors,
/// or workflow execution failures.
pub(crate) fn execute(matches: &ArgMatches, defaults: &RuntimeDefaults) -> Result<(), String> {
    let directory = string_arg(matches, "directory");
    let workdir = std::path::absolute(if directory.is_empty() {
        PathBuf::from(".")
    } else {
        PathBuf::from(&directory)
    })
    .map_err(|error| error.to_string())?;
    let workflows_arg = string_arg(matches, "workflows");
    let workflows_path = resolve_from(&workdir, &workflows_arg);
    let planner = load_workflow_planner(
        &workflows_path,
        get_bool(matches, "no-recurse"),
        get_bool(matches, "strict"),
    )
    .map_err(|error| error.to_string())?;

    let events = planner.get_events();
    let job_id = string_arg(matches, "job");
    let event_arg = get_event(matches);
    let event_name = if let Some(event) = &event_arg {
        event.clone()
    } else if (events.len() == 1 || get_bool(matches, "detect-event"))
        && events.first().is_some_and(|event| !event.is_empty())
    {
        events[0].clone()
    } else {
        "push".to_owned()
    };

    let (mut plan, planner_error): (Plan, Option<PlannerError>) = if !job_id.is_empty() {
        planner.plan_job(&job_id)
    } else {
        planner.plan_event(&event_name)
    };
    let mut planner_message: Option<String> = planner_error.map(|error| error.to_string());
    if plan.stages.is_empty() {
        planner_message = Some("Could not find any stages to run. View the valid jobs with `act --list`. Use `act --help` to find how to filter by Job ID/Workflow/Event Name".to_owned());
    }
    if plan.stages.is_empty() && planner_message.is_some() {
        return Err(planner_message.unwrap_or_default());
    }

    let process_env: BTreeMap<String, String> = std::env::vars().collect();
    let envs = parse_envs(&get_string_array(matches, "env"));
    let inputs = parse_envs(&get_string_array(matches, "input"));
    let secrets = parse_secrets_or_vars(&get_string_array(matches, "secret"), &process_env)?;
    let vars = parse_secrets_or_vars(&get_string_array(matches, "var"), &process_env)?;
    let matrix = parse_matrix(&get_string_array(matches, "matrix"))?;
    let platforms = parse_platforms(&get_string_array(matches, "platform"));
    let token = secrets
        .get("GITHUB_TOKEN")
        .cloned()
        .or_else(|| {
            process_env
                .get("GITHUB_TOKEN")
                .filter(|value| !value.is_empty())
                .cloned()
        })
        .unwrap_or_default();
    let event_path = resolve_from(&workdir, &string_arg(matches, "eventpath"));
    let masks = MaskRegistry::new();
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

    // Mirrors cmd/root.go:405-412 @9ae6f10: resolve the daemon socket/host
    // pair and expose the resolved socket URI to the runner.
    let requested_socket = string_arg(matches, "container-daemon-socket");
    let env_lookup = |key: &str| process_env.get(key).cloned();
    let exists = |path: &str| Path::new(path).exists();
    let (container_daemon_socket, container_runtime): (String, Option<Arc<dyn ContainerRuntime>>) =
        match get_socket_and_host(
            &requested_socket,
            &env_lookup,
            &exists,
            COMMON_SOCKET_LOCATIONS,
        ) {
            Ok(resolved) => {
                let runtime = if resolved.host.is_empty() {
                    None
                } else {
                    BollardRuntime::connect(&resolved.host, DEFAULT_TIMEOUT)
                        .ok()
                        .map(|runtime| Arc::new(runtime) as Arc<dyn ContainerRuntime>)
                };
                (resolved.socket, runtime)
            }
            Err(_) => (requested_socket, None),
        };
    let force_pull = !get_bool(matches, "action-offline-mode") && get_bool(matches, "pull");

    // Mirrors prepareArtifactServer (cmd/root.go:719-730 @9ae6f10): an absent
    // artifact path leaves the server unconfigured; otherwise a fresh auth key
    // is generated and the bind address depends on the plan and network.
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

    // Go's flag default falls back to the outbound address; `"<nil>"` is the
    // CLI-surface placeholder when no outbound route exists, so pass an empty
    // address to let the cache server report its own resolution error.
    let mut cache_server_addr = string_arg(matches, "cache-server-addr");
    if cache_server_addr == "<nil>" {
        cache_server_addr.clear();
    }
    let cache_server_path = string_arg(matches, "cache-server-path");
    let cache_server_external_url = string_arg(matches, "cache-server-external-url");
    let cache_server_port = matches
        .get_one::<u16>("cache-server-port")
        .copied()
        .unwrap_or(0);
    let no_cache_server = get_bool(matches, "no-cache-server");

    let config = Config {
        actor: string_arg(matches, "actor"),
        workdir: workdir.to_string_lossy().into_owned(),
        event_name,
        event_path,
        default_branch: string_arg(matches, "defaultbranch"),
        env: envs,
        inputs,
        secrets: secrets.clone(),
        vars,
        token,
        platforms,
        github_instance: string_arg(matches, "github-instance"),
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
        masks: masks.clone(),
        bind_workdir: get_bool(matches, "bind"),
        force_pull,
        reuse_containers: get_bool(matches, "reuse"),
        container_architecture: string_arg(matches, "container-architecture"),
        container_daemon_socket,
        container_network_mode: string_arg(matches, "network"),
        privileged: get_bool(matches, "privileged"),
        userns_mode: string_arg(matches, "userns"),
        container_cap_add: get_string_array(matches, "container-cap-add"),
        container_cap_drop: get_string_array(matches, "container-cap-drop"),
        container_options: string_arg(matches, "container-options"),
        container_options_policy: string_arg(matches, "container-options-policy"),
        action_offline_mode: get_bool(matches, "action-offline-mode"),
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
        cache_server_path,
        cache_server_external_url,
        cache_server_addr,
        cache_server_port,
        no_cache_server,
    };
    let secret_values: Vec<String> = if insecure_secrets {
        Vec::new()
    } else {
        secrets.values().cloned().collect()
    };
    let sink = Arc::new(CliEventSink {
        json,
        verbose,
        log_prefix_job_id,
        secrets: secret_values,
        masks: masks.clone(),
        insecure_secrets,
    });
    let mut runner = Runner::new(config).map_err(|error| error.to_string())?;
    if let Some(container_runtime) = container_runtime {
        runner = runner.with_container_runtime(container_runtime);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let result = runtime.block_on(runner.run_plan(&mut plan, sink));
    match result {
        Err(error) => Err(error.to_string()),
        Ok(()) => match planner_message {
            Some(message) => Err(message),
            None => Ok(()),
        },
    }
}
