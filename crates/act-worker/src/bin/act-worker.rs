//! `act-worker` binary entry point.
//!
//! Parses node-local options, optionally connects to a Docker-compatible
//! daemon, and runs the worker loop until Ctrl-C.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use act_container::{BollardRuntime, ContainerRuntime, DEFAULT_TIMEOUT};
use act_worker::{Worker, WorkerOptions};
use tokio_util::sync::CancellationToken;

const USAGE: &str = "\
Usage: act-worker --server URL --token TOKEN [options]
       act-worker --stdio [options]

Options:
  --stdio                   Execute one lease from stdin/stdout (SSH mode)
  --server URL              Scheduler base URL (required without --stdio)
  --token TOKEN             Shared enrollment token (required without --stdio)
  --token-file PATH         Read the enrollment token from a file instead
                            (or set ACT_ENROLLMENT_TOKEN)
  --worker-id ID            Stable worker identifier (default: act-worker)
  --label LABEL             Extra capability label (repeatable)
  --platform NAME=IMAGE     Platform mapping for container jobs (repeatable)
  --capacity N              Maximum concurrent jobs (default: 1)
  --workspace-root PATH     Root for per-attempt workspaces
  --action-cache-dir PATH   Shared action cache directory
  --keep-workspaces         Keep attempt workspaces for debugging
  --docker-host URI         Docker-compatible daemon URI
  --ca-cert PATH            PEM CA certificate/bundle for scheduler TLS
  --tls-fingerprint HEX     Pinned SHA-256 fingerprint of scheduler certificate
  --insecure-tls            Accept any scheduler certificate (lab/test only)
  --container-daemon-socket URI  Mount daemon socket into job containers
                                 (`-` disables mounting; default: -)
  -h, --help                Print this help
  -V, --version             Print the version";

struct Args {
    server: Option<String>,
    token: Option<String>,
    stdio: bool,
    worker_id: String,
    labels: Vec<String>,
    platforms: Vec<String>,
    capacity: u32,
    workspace_root: PathBuf,
    action_cache_dir: Option<PathBuf>,
    keep_workspaces: bool,
    docker_host: Option<String>,
    ca_cert_path: Option<PathBuf>,
    tls_fingerprint: Option<String>,
    insecure_tls: bool,
    container_daemon_socket: String,
}

fn resolve_worker_token(
    direct: Option<String>,
    file: Option<PathBuf>,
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
    if let Ok(token) = std::env::var("ACT_ENROLLMENT_TOKEN") {
        let token = token.trim();
        if !token.is_empty() {
            return Ok(Some(token.to_owned()));
        }
    }
    Ok(None)
}

fn parse_args() -> Result<Args, String> {
    let mut server = None;
    let mut token = None;
    let mut token_file = None;
    let mut stdio = false;
    let mut worker_id = "act-worker".to_owned();
    let mut labels = Vec::new();
    let mut platforms = Vec::new();
    let mut capacity = 1_u32;
    let mut workspace_root = std::env::temp_dir().join("act-worker");
    let mut action_cache_dir = None;
    let mut keep_workspaces = false;
    let mut docker_host = None;
    let mut ca_cert_path = None;
    let mut tls_fingerprint = None;
    let mut insecure_tls = false;
    let mut container_daemon_socket = "-".to_owned();
    let mut args = std::env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            std::process::exit(0);
        }
        if arg == "-V" || arg == "--version" {
            println!("act-worker {}", env!("CARGO_PKG_VERSION"));
            std::process::exit(0);
        }
        let (key, inline) = match arg.split_once('=') {
            Some((key, value)) => (key.to_owned(), Some(value.to_owned())),
            None => (arg.clone(), None),
        };
        let mut take_value = |name: &str| -> Result<String, String> {
            if let Some(value) = inline.clone() {
                Ok(value)
            } else {
                args.next()
                    .ok_or_else(|| format!("missing value for {name}"))
            }
        };
        match key.as_str() {
            "--stdio" => stdio = true,
            "--server" => server = Some(take_value("--server")?),
            "--token" => token = Some(take_value("--token")?),
            "--token-file" => token_file = Some(PathBuf::from(take_value("--token-file")?)),
            "--worker-id" => worker_id = take_value("--worker-id")?,
            "--label" => labels.push(take_value("--label")?),
            "--platform" => platforms.push(take_value("--platform")?),
            "--capacity" => {
                capacity = take_value("--capacity")?
                    .parse::<u32>()
                    .map_err(|error| format!("invalid --capacity: {error}"))?;
            }
            "--workspace-root" => workspace_root = PathBuf::from(take_value("--workspace-root")?),
            "--action-cache-dir" => {
                action_cache_dir = Some(PathBuf::from(take_value("--action-cache-dir")?));
            }
            "--keep-workspaces" => keep_workspaces = true,
            "--docker-host" => docker_host = Some(take_value("--docker-host")?),
            "--ca-cert" => ca_cert_path = Some(PathBuf::from(take_value("--ca-cert")?)),
            "--tls-fingerprint" => tls_fingerprint = Some(take_value("--tls-fingerprint")?),
            "--insecure-tls" => insecure_tls = true,
            "--container-daemon-socket" => {
                container_daemon_socket = take_value("--container-daemon-socket")?;
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if !stdio && server.is_none() {
        return Err("--server is required unless --stdio is set".to_owned());
    }
    let token = resolve_worker_token(token, token_file)?;
    if !stdio && token.is_none() {
        return Err(
            "--token, --token-file or ACT_ENROLLMENT_TOKEN is required unless --stdio is set"
                .to_owned(),
        );
    }
    Ok(Args {
        server,
        token,
        stdio,
        worker_id,
        labels,
        platforms,
        capacity,
        workspace_root,
        action_cache_dir,
        keep_workspaces,
        docker_host,
        ca_cert_path,
        tls_fingerprint,
        insecure_tls,
        container_daemon_socket,
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let mut platforms = BTreeMap::new();
    for entry in &args.platforms {
        match entry.split_once('=') {
            Some((key, image)) if !key.is_empty() => {
                platforms.insert(key.to_owned(), image.to_owned());
            }
            _ => {
                eprintln!("invalid --platform value {entry:?}; expected NAME=IMAGE");
                return ExitCode::from(2);
            }
        }
    }
    let mut options = WorkerOptions::new(
        args.server.unwrap_or_default(),
        args.token.unwrap_or_default(),
        args.worker_id,
    );
    options.labels = args.labels;
    options.platforms = platforms;
    options.capacity = args.capacity.max(1);
    options.workspace_root = args.workspace_root;
    options.action_cache_dir = args
        .action_cache_dir
        .unwrap_or_else(|| options.workspace_root.join("action-cache"));
    options.keep_workspaces = args.keep_workspaces;
    options.ca_cert_path = args.ca_cert_path;
    options.tls_fingerprint = args.tls_fingerprint;
    options.insecure_tls = args.insecure_tls;
    options.container_daemon_socket = args.container_daemon_socket;

    let mut runtime: Option<Arc<dyn ContainerRuntime>> = None;
    if let Some(host) = args.docker_host {
        match BollardRuntime::connect(&host, DEFAULT_TIMEOUT) {
            Ok(connected) => {
                runtime = Some(Arc::new(connected) as Arc<dyn ContainerRuntime>);
                let _ = &runtime;
            }
            Err(error) => {
                eprintln!("failed to connect to Docker daemon at {host}: {error}");
                return ExitCode::from(1);
            }
        }
    }

    if args.stdio {
        return match act_worker::run_stdio(&options, runtime).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("act-worker --stdio failed: {error}");
                ExitCode::from(1)
            }
        };
    }
    let mut worker = Worker::new(options);
    if let Some(runtime) = runtime {
        worker = worker.with_container_runtime(runtime);
    }
    let shutdown = CancellationToken::new();
    let signal_token = shutdown.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        signal_token.cancel();
    });

    match worker.run(shutdown).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("act-worker failed: {error}");
            ExitCode::from(1)
        }
    }
}
