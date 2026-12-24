//! `act-scheduler` binary: control-plane server and run client subcommands.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use act_protocol::{
    PROTOCOL_VERSION, RunOptions, RunState, SubmitRunRequest, WorkflowFile, WorkspaceSpec,
};
use act_scheduler::{
    Scheduler, SchedulerClient, SchedulerClientTls, SchedulerConfig, SchedulerTls,
    SharedServicesConfig,
};

const USAGE: &str = "\
Usage: act-scheduler <command> [options]

Commands:
  serve     Start the scheduler control plane
  submit    Submit workflows for planning and execution
  status    Print run status as JSON
  logs      Print masked logs for a run
  cancel    Cancel a run

Run `act-scheduler <command> --help` for command options.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        println!("{USAGE}");
        return ExitCode::from(2);
    };
    let rest = &args[1..];
    match command {
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        "-V" | "--version" => {
            println!("act-scheduler {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "serve" => run_serve(rest),
        "submit" => run_client_command(rest, ClientCommand::Submit),
        "status" => run_client_command(rest, ClientCommand::Status),
        "logs" => run_client_command(rest, ClientCommand::Logs),
        "cancel" => run_client_command(rest, ClientCommand::Cancel),
        other => {
            eprintln!("unknown command {other}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn take_value(
    args: &[String],
    index: &mut usize,
    inline: Option<&str>,
    name: &str,
) -> Result<String, String> {
    if let Some(value) = inline {
        return Ok(value.to_owned());
    }
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("missing value for {name}"))
}

fn split_arg(arg: &str) -> (String, Option<&str>) {
    match arg.split_once('=') {
        Some((key, value)) => (key.to_owned(), Some(value)),
        None => (arg.to_owned(), None),
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("build tokio runtime: {error}"))
}

// --- serve ---

struct ServeArgs {
    config: SchedulerConfig,
    state_dir: PathBuf,
    enrollment_token: Option<String>,
}

fn parse_serve(args: &[String]) -> Result<ServeArgs, String> {
    let mut bind = "0.0.0.0:8080".to_owned();
    let mut state_dir = PathBuf::from(".act-scheduler-data");
    let mut enrollment_token = None;
    let mut enrollment_token_file = None;
    let mut lease_ttl_ms = 30_000_u64;
    let mut heartbeat_interval_ms = 5_000_u64;
    let mut poll_timeout_ms = 10_000_u64;
    let mut max_attempts = 3_u32;
    let mut services = SharedServicesConfig::default();
    let mut auth_key_file: Option<PathBuf> = None;
    let mut tls_cert: Option<PathBuf> = None;
    let mut tls_key: Option<PathBuf> = None;
    let mut insecure_http = false;
    let mut runners_config: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-h" || arg == "--help" {
            println!(
                "Usage: act-scheduler serve [--bind ADDR] [--state-dir DIR]\n\
                 [--enrollment-token TOKEN | --enrollment-token-file FILE | ACT_ENROLLMENT_TOKEN env]\n\
                 [--artifact-server-path DIR] [--artifact-server-addr ADDR] [--artifact-server-port PORT]\n\
                 [--artifact-server-external-url URL] [--cache-server-path DIR] [--cache-server-addr ADDR]\n\
                 [--cache-server-port PORT] [--cache-server-external-url URL] [--runtime-auth-key-file FILE]\n\
                 [--runners-config FILE] [--tls-cert FILE --tls-key FILE] [--insecure-http]"
            );
            std::process::exit(0);
        }
        let (key, inline) = split_arg(arg);
        match key.as_str() {
            "--bind" => bind = take_value(args, &mut i, inline, "--bind")?,
            "--state-dir" => {
                state_dir = PathBuf::from(take_value(args, &mut i, inline, "--state-dir")?)
            }
            "--enrollment-token" => {
                enrollment_token = Some(take_value(args, &mut i, inline, "--enrollment-token")?);
            }
            "--enrollment-token-file" => {
                enrollment_token_file = Some(PathBuf::from(take_value(
                    args,
                    &mut i,
                    inline,
                    "--enrollment-token-file",
                )?));
            }
            "--lease-ttl-ms" => {
                lease_ttl_ms = take_value(args, &mut i, inline, "--lease-ttl-ms")?
                    .parse()
                    .map_err(|error| format!("invalid --lease-ttl-ms: {error}"))?;
            }
            "--heartbeat-interval-ms" => {
                heartbeat_interval_ms =
                    take_value(args, &mut i, inline, "--heartbeat-interval-ms")?
                        .parse()
                        .map_err(|error| format!("invalid --heartbeat-interval-ms: {error}"))?;
            }
            "--poll-timeout-ms" => {
                poll_timeout_ms = take_value(args, &mut i, inline, "--poll-timeout-ms")?
                    .parse()
                    .map_err(|error| format!("invalid --poll-timeout-ms: {error}"))?;
            }
            "--max-attempts" => {
                max_attempts = take_value(args, &mut i, inline, "--max-attempts")?
                    .parse()
                    .map_err(|error| format!("invalid --max-attempts: {error}"))?;
            }
            "--artifact-server-path" => {
                services.artifact_server_path = Some(PathBuf::from(take_value(
                    args,
                    &mut i,
                    inline,
                    "--artifact-server-path",
                )?));
            }
            "--artifact-server-addr" => {
                services.artifact_server_addr =
                    take_value(args, &mut i, inline, "--artifact-server-addr")?;
            }
            "--artifact-server-port" => {
                services.artifact_server_port =
                    take_value(args, &mut i, inline, "--artifact-server-port")?;
            }
            "--artifact-server-external-url" => {
                services.artifact_server_external_url =
                    take_value(args, &mut i, inline, "--artifact-server-external-url")?;
            }
            "--cache-server-path" => {
                services.cache_server_path = Some(PathBuf::from(take_value(
                    args,
                    &mut i,
                    inline,
                    "--cache-server-path",
                )?));
            }
            "--cache-server-addr" => {
                services.cache_server_addr =
                    take_value(args, &mut i, inline, "--cache-server-addr")?;
            }
            "--cache-server-port" => {
                services.cache_server_port =
                    take_value(args, &mut i, inline, "--cache-server-port")?
                        .parse()
                        .map_err(|error| format!("invalid --cache-server-port: {error}"))?;
            }
            "--cache-server-external-url" => {
                services.cache_server_external_url =
                    take_value(args, &mut i, inline, "--cache-server-external-url")?;
            }
            "--runtime-auth-key-file" => {
                auth_key_file = Some(PathBuf::from(take_value(
                    args,
                    &mut i,
                    inline,
                    "--runtime-auth-key-file",
                )?));
            }
            "--tls-cert" => {
                tls_cert = Some(PathBuf::from(take_value(
                    args,
                    &mut i,
                    inline,
                    "--tls-cert",
                )?));
            }
            "--tls-key" => {
                tls_key = Some(PathBuf::from(take_value(
                    args,
                    &mut i,
                    inline,
                    "--tls-key",
                )?));
            }
            "--runners-config" => {
                runners_config = Some(PathBuf::from(take_value(
                    args,
                    &mut i,
                    inline,
                    "--runners-config",
                )?));
            }
            "--insecure-http" => insecure_http = true,
            other => return Err(format!("unknown serve argument {other}")),
        }
        i += 1;
    }
    if let Some(path) = auth_key_file {
        services.runtime_auth_key = load_or_create_auth_key(&path)?;
    }
    let tls = match (tls_cert, tls_key) {
        (Some(cert_path), Some(key_path)) => Some(SchedulerTls {
            cert_path,
            key_path,
        }),
        (None, None) => None,
        _ => return Err("--tls-cert and --tls-key must be provided together".to_owned()),
    };
    let mut config = SchedulerConfig::new(bind, enrollment_token.clone().unwrap_or_default());
    config.state_dir = Some(state_dir.clone());
    config.tls = tls;
    config.allow_insecure_http = insecure_http;
    config.lease_ttl_ms = lease_ttl_ms;
    config.heartbeat_interval_ms = heartbeat_interval_ms;
    config.poll_timeout_ms = poll_timeout_ms;
    config.max_attempts = max_attempts;
    config.services = services;
    if let Some(path) = runners_config {
        let runner_config = act_cloud::RunnerConfig::load(&path)
            .map_err(|error| format!("load runners config {}: {error}", path.display()))?;
        config.runner_config = Some(runner_config);
    }
    let enrollment_token = resolve_token(
        enrollment_token,
        enrollment_token_file,
        "ACT_ENROLLMENT_TOKEN",
    )?;
    Ok(ServeArgs {
        config,
        state_dir,
        enrollment_token,
    })
}

fn resolve_token(
    direct: Option<String>,
    file: Option<PathBuf>,
    env_name: &str,
) -> Result<Option<String>, String> {
    if let Some(token) = direct.filter(|value| !value.is_empty()) {
        return Ok(Some(token));
    }
    if let Some(path) = file {
        let raw = std::fs::read_to_string(&path)
            .map_err(|error| format!("read token file {}: {error}", path.display()))?;
        let token = raw.trim();
        if token.is_empty() {
            return Err(format!("token file {} is empty", path.display()));
        }
        return Ok(Some(token.to_owned()));
    }
    if let Ok(token) = std::env::var(env_name) {
        let token = token.trim();
        if !token.is_empty() {
            return Ok(Some(token.to_owned()));
        }
    }
    Ok(None)
}

fn load_or_create_auth_key(path: &Path) -> Result<Vec<u8>, String> {
    if let Ok(bytes) = std::fs::read(path) {
        if bytes.is_empty() {
            return Err(format!("runtime auth key file {} is empty", path.display()));
        }
        return Ok(bytes);
    }
    let key = act_artifacts::new_auth_key().map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    std::fs::write(path, &key)
        .map_err(|error| format!("write runtime auth key {}: {error}", path.display()))?;
    Ok(key)
}

fn run_serve(args: &[String]) -> ExitCode {
    let parsed = match parse_serve(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(1);
        }
    };
    runtime.block_on(async move {
        let generated = parsed.enrollment_token.is_none();
        let token = parsed
            .enrollment_token
            .unwrap_or_else(|| format!("act-{}", random_token()));
        let mut config = parsed.config;
        config.enrollment_token.clone_from(&token);
        match Scheduler::start(config).await {
            Ok(scheduler) => {
                println!("act-scheduler listening on {}", scheduler.base_url());
                println!("state dir: {}", parsed.state_dir.display());
                if generated {
                    println!("enrollment token: {token}");
                }
                let _ = tokio::signal::ctrl_c().await;
                scheduler.shutdown().await;
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("act-scheduler failed to start: {error}");
                ExitCode::from(1)
            }
        }
    })
}

fn random_token() -> String {
    let mut bytes = [0_u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// --- client commands ---

#[derive(Debug, Clone, Copy)]
enum ClientCommand {
    Submit,
    Status,
    Logs,
    Cancel,
}

struct ClientArgs {
    server: String,
    token: String,
    run_id: Option<String>,
    request: Option<SubmitRunRequest>,
    wait: bool,
    tls: SchedulerClientTls,
}

fn parse_pairs(values: Vec<String>) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for value in values {
        let (key, item) = value
            .split_once('=')
            .ok_or_else(|| format!("expected KEY=VALUE, got {value:?}"))?;
        map.insert(key.to_owned(), item.to_owned());
    }
    Ok(map)
}

fn collect_workflow_files(path: &Path, output: &mut Vec<WorkflowFile>) -> Result<(), String> {
    let metadata =
        std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if metadata.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
            .map_err(|error| format!("{}: {error}", path.display()))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        for entry in entries {
            let is_dir = entry.is_dir();
            let is_workflow = entry
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext, "yml" | "yaml"));
            if is_dir || is_workflow {
                collect_workflow_files(&entry, output)?;
            }
        }
        return Ok(());
    }
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "workflow.yml".to_owned());
    output.push(WorkflowFile {
        path: name,
        content,
    });
    Ok(())
}

fn parse_client(command: ClientCommand, args: &[String]) -> Result<ClientArgs, String> {
    let mut server = "http://127.0.0.1:8080".to_owned();
    let mut token = String::new();
    let mut token_file = None;
    let mut run_id = None;
    let mut wait = false;
    let mut workflows = Vec::new();
    let mut event_name = "push".to_owned();
    let mut event_json = String::from("{}");
    let mut options = RunOptions::default();
    let mut envs = Vec::new();
    let mut inputs = Vec::new();
    let mut secrets = Vec::new();
    let mut vars = Vec::new();
    let mut workspace_path = None;
    let mut repo_url = None;
    let mut git_sha = String::new();
    let mut git_ref = String::new();
    let mut git_token = String::new();
    let mut tls = SchedulerClientTls::default();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-h" || arg == "--help" {
            println!(
                "Usage: act-scheduler {cmd} [--server URL]\n\
                 [--token TOKEN | --token-file FILE | ACT_SCHEDULER_TOKEN env] ...\n\
                 submit options: --workflow PATH... --event NAME --event-json JSON --actor ACTOR\n\
                 --repository OWNER/REPO --default-branch BRANCH --env K=V --secret K=V --var K=V\n\
                 --input K=V --github-token TOKEN --workspace-path DIR --repo-url URL --git-sha SHA\n\
                 --git-ref REF --git-token TOKEN --wait\n\
                 TLS options: --ca-cert FILE --tls-fingerprint HEX --insecure-tls",
                cmd = match command {
                    ClientCommand::Submit => "submit",
                    ClientCommand::Status => "status",
                    ClientCommand::Logs => "logs",
                    ClientCommand::Cancel => "cancel",
                }
            );
            std::process::exit(0);
        }
        let (key, inline) = split_arg(arg);
        match key.as_str() {
            "--server" => server = take_value(args, &mut i, inline, "--server")?,
            "--token" => token = take_value(args, &mut i, inline, "--token")?,
            "--token-file" => {
                token_file = Some(PathBuf::from(take_value(
                    args,
                    &mut i,
                    inline,
                    "--token-file",
                )?));
            }
            "--run-id" => run_id = Some(take_value(args, &mut i, inline, "--run-id")?),
            "--workflow" => {
                let path = PathBuf::from(take_value(args, &mut i, inline, "--workflow")?);
                collect_workflow_files(&path, &mut workflows)?;
            }
            "--event" => event_name = take_value(args, &mut i, inline, "--event")?,
            "--event-json" => event_json = take_value(args, &mut i, inline, "--event-json")?,
            "--actor" => options.actor = take_value(args, &mut i, inline, "--actor")?,
            "--repository" => {
                options.repository = take_value(args, &mut i, inline, "--repository")?
            }
            "--default-branch" => {
                options.default_branch = take_value(args, &mut i, inline, "--default-branch")?;
            }
            "--github-token" => options.token = take_value(args, &mut i, inline, "--github-token")?,
            "--github-instance" => {
                options.github_instance = take_value(args, &mut i, inline, "--github-instance")?;
            }
            "--env" => envs.push(take_value(args, &mut i, inline, "--env")?),
            "--secret" => secrets.push(take_value(args, &mut i, inline, "--secret")?),
            "--var" => vars.push(take_value(args, &mut i, inline, "--var")?),
            "--input" => inputs.push(take_value(args, &mut i, inline, "--input")?),
            "--workspace-path" => {
                workspace_path = Some(take_value(args, &mut i, inline, "--workspace-path")?);
            }
            "--repo-url" => repo_url = Some(take_value(args, &mut i, inline, "--repo-url")?),
            "--git-sha" => git_sha = take_value(args, &mut i, inline, "--git-sha")?,
            "--git-ref" => git_ref = take_value(args, &mut i, inline, "--git-ref")?,
            "--git-token" => git_token = take_value(args, &mut i, inline, "--git-token")?,
            "--ca-cert" => {
                tls.ca_cert_path = Some(PathBuf::from(take_value(
                    args,
                    &mut i,
                    inline,
                    "--ca-cert",
                )?));
            }
            "--tls-fingerprint" => {
                tls.tls_fingerprint = Some(take_value(args, &mut i, inline, "--tls-fingerprint")?);
            }
            "--insecure-tls" => tls.insecure_tls = true,
            "--wait" => wait = true,
            other => return Err(format!("unknown argument {other}")),
        }
        i += 1;
    }
    let token = resolve_token(
        (!token.is_empty()).then_some(token),
        token_file,
        "ACT_SCHEDULER_TOKEN",
    )?
    .ok_or_else(|| "--token, --token-file or ACT_SCHEDULER_TOKEN is required".to_owned())?;
    options.env = parse_pairs(envs)?;
    options.inputs = parse_pairs(inputs)?;
    options.secrets = parse_pairs(secrets)?;
    options.vars = parse_pairs(vars)?;
    if let Some(path) = repo_url {
        options.workspace = Some(WorkspaceSpec::Git {
            url: path,
            sha: git_sha,
            ref_name: git_ref,
            token: git_token,
        });
    } else if let Some(path) = workspace_path {
        options.workspace = Some(WorkspaceSpec::LocalPath { path });
    }
    let request = if matches!(command, ClientCommand::Submit) {
        if workflows.is_empty() {
            return Err("at least one --workflow is required".to_owned());
        }
        if run_id.is_none() {
            run_id = Some(String::new());
        }
        Some(SubmitRunRequest {
            protocol_version: PROTOCOL_VERSION,
            event_name,
            event_json,
            workflows,
            options,
        })
    } else {
        None
    };
    if !matches!(command, ClientCommand::Submit) && run_id.as_deref().unwrap_or("").is_empty() {
        return Err("--run-id is required".to_owned());
    }
    Ok(ClientArgs {
        server,
        token,
        run_id,
        request,
        wait,
        tls,
    })
}

fn run_client_command(args: &[String], command: ClientCommand) -> ExitCode {
    let parsed = match parse_client(command, args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    let runtime = match runtime() {
        Ok(runtime) => runtime,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(1);
        }
    };
    runtime.block_on(async move {
        let client = match SchedulerClient::with_tls(&parsed.server, parsed.token, &parsed.tls) {
            Ok(client) => client,
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::from(1);
            }
        };
        let result: Result<String, String> = match command {
            ClientCommand::Submit => {
                let Some(request) = parsed.request else {
                    eprintln!("missing submit request");
                    return ExitCode::from(2);
                };
                let response = client
                    .submit(&request)
                    .await
                    .map_err(|error| error.to_string());
                match response {
                    Ok(response) => {
                        if parsed.wait {
                            wait_for_run(&client, &response.run_id).await
                        } else {
                            Ok(format!(
                                "run_id={} jobs={}",
                                response.run_id, response.job_count
                            ))
                        }
                    }
                    Err(error) => Err(error),
                }
            }
            ClientCommand::Status => {
                let run_id = parsed.run_id.unwrap_or_default();
                client
                    .status(&run_id)
                    .await
                    .map(|status| serde_json::to_string_pretty(&status).unwrap_or_default())
                    .map_err(|error| error.to_string())
            }
            ClientCommand::Logs => {
                let run_id = parsed.run_id.unwrap_or_default();
                client
                    .logs(&run_id)
                    .await
                    .map(|logs| logs.logs)
                    .map_err(|error| error.to_string())
            }
            ClientCommand::Cancel => {
                let run_id = parsed.run_id.unwrap_or_default();
                client
                    .cancel(&run_id)
                    .await
                    .map(|status| serde_json::to_string_pretty(&status).unwrap_or_default())
                    .map_err(|error| error.to_string())
            }
        };
        match result {
            Ok(output) => {
                print!("{output}");
                if !output.ends_with('\n') {
                    println!();
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::from(1)
            }
        }
    })
}

async fn wait_for_run(client: &SchedulerClient, run_id: &str) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        let status = match client.status(run_id).await {
            Ok(status) => status,
            Err(error) => return Err(error.to_string()),
        };
        if status.state != RunState::InProgress {
            let rendered = serde_json::to_string_pretty(&status).unwrap_or_default();
            return match status.state {
                RunState::Success => Ok(rendered),
                RunState::Failure | RunState::Cancelled => {
                    eprintln!("{rendered}");
                    Err(format!("run ended with {:?}", status.state))
                }
                RunState::InProgress => Ok(rendered),
            };
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("timed out waiting for run {run_id}"));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
