//! Executes one leased job attempt on the worker and reports its result.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use act_container::ContainerRuntime;
use act_core::config::host_platform::HOST_PLATFORM_IMAGE;
use act_core::logging::EventSink;
use act_protocol::{JobCompletion, JobLease, JobResultKind, PROTOCOL_VERSION};
use act_runner::{Config, MaskRegistry, Runner, RuntimeEnvironment};
use act_workflow::parse_workflow;
use act_workflow::planner::{Plan, Run, Stage};
use tokio_util::sync::CancellationToken;

use crate::WorkerOptions;
use crate::client::{SchedulerClient, WorkerClientError};
use crate::sink::{LogFlusher, RemoteSink, SharedWriter, StdioFlusher};
use crate::workspace::{attempt_root, materialize};

/// Log transport used for one lease attempt.
pub(crate) enum LogOutput {
    /// HTTP log upload to the scheduler.
    Http { worker_token: String },
    /// Newline-delimited protocol frames over stdio.
    Stdio { writer: SharedWriter },
}

/// Runs one lease attempt and returns its completion report.
///
/// The returned completion is reported by the caller so that lease renewal and
/// log flushing finish before the scheduler marks the job terminal.
pub(crate) async fn run_lease(
    options: &WorkerOptions,
    worker_token: &str,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    lease: &JobLease,
    cancellation: CancellationToken,
) -> JobCompletion {
    run_lease_with_output(
        options,
        runtime,
        lease,
        cancellation,
        LogOutput::Http {
            worker_token: worker_token.to_owned(),
        },
    )
    .await
}

/// Runs one lease attempt using an explicit log output transport.
pub(crate) async fn run_lease_with_output(
    options: &WorkerOptions,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    lease: &JobLease,
    cancellation: CancellationToken,
    output: LogOutput,
) -> JobCompletion {
    let spec = &lease.job;
    let root = attempt_root(
        &options.workspace_root,
        &spec.run_id,
        &spec.job_key,
        lease.attempt,
    );
    let _ = fs::remove_dir_all(&root);
    let outcome = execute_inner(options, runtime, lease, cancellation, &root, output).await;
    if options.keep_workspaces {
        eprintln!("keeping attempt workspace at {}", root.display());
    } else if let Err(error) = fs::remove_dir_all(&root)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("warning: failed to clean {}: {error}", root.display());
    }
    match outcome {
        Ok(completion) => completion,
        Err(message) => JobCompletion {
            protocol_version: PROTOCOL_VERSION,
            lease_id: lease.lease_id.clone(),
            result: JobResultKind::Failure,
            outputs: BTreeMap::new(),
            message: Some(message),
        },
    }
}

async fn execute_inner(
    options: &WorkerOptions,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    lease: &JobLease,
    cancellation: CancellationToken,
    root: &std::path::Path,
    output: LogOutput,
) -> Result<JobCompletion, String> {
    let spec = &lease.job;

    // Build the workflow locally from the source snapshot; the scheduler is
    // the only authority on job ordering, so this plan contains exactly one
    // job while carrying completed dependency results for `needs`.
    let mut workflow = parse_workflow(&spec.workflow_source, false)
        .map_err(|error| format!("workflow parse failed: {error}"))?;
    workflow.file.clone_from(&spec.workflow_file);
    if workflow.name.is_empty() {
        workflow.name.clone_from(&spec.job_name);
    }
    for (job_id, completed) in &spec.completed_jobs {
        if let Some(job) = workflow.jobs.get_mut(job_id) {
            job.result = completed.result.clone();
            job.outputs = completed.outputs.clone();
        }
    }
    let workflow = Arc::new(workflow);
    let plan_run = Run {
        workflow,
        job_id: spec.job_id.clone(),
    };
    let mut plan = Plan {
        stages: vec![Stage {
            runs: vec![plan_run],
        }],
    };

    let workspace_dir = root.join("workspace");
    fs::create_dir_all(&workspace_dir)
        .map_err(|error| format!("create workspace {}: {error}", workspace_dir.display()))?;
    let workspace_spec = spec.options.workspace.clone();
    if let Some(workspace_spec) = workspace_spec {
        materialize(&workspace_spec, &workspace_dir)?;
    }
    let event_path = root.join("event.json");
    fs::write(&event_path, &spec.event_json)
        .map_err(|error| format!("write event file {}: {error}", event_path.display()))?;

    let config = build_config(options, lease, &workspace_dir, &event_path);
    let masks = config.masks.clone();
    let secrets: Vec<String> = spec.options.secrets.values().cloned().collect();

    let (sink, receiver) = RemoteSink::new(masks, secrets);
    let flusher = match output {
        LogOutput::Http { worker_token } => {
            let client = SchedulerClient::with_tls(
                &options.server_url,
                &crate::client::ClientTls {
                    ca_cert_path: options.ca_cert_path.clone(),
                    tls_fingerprint: options.tls_fingerprint.clone(),
                    insecure_tls: options.insecure_tls,
                },
            )
            .map_err(|error| format!("build HTTP client: {error}"))?;
            LeaseFlusher::Http(LogFlusher::spawn(
                receiver,
                client,
                worker_token,
                lease.lease_id.clone(),
            ))
        }
        LogOutput::Stdio { writer } => LeaseFlusher::Stdio(StdioFlusher::spawn(receiver, writer)),
    };
    let sink_trait: Arc<dyn EventSink> = sink.clone();

    let runner = Runner::new(config).map_err(|error| error.to_string())?;
    let runner = match runtime {
        Some(runtime) => runner.with_container_runtime(runtime),
        None => runner,
    };

    let run_result = runner
        .run_plan_without_services(&mut plan, sink_trait, cancellation.clone())
        .await;
    drop(sink);
    flusher.finish().await;

    let job = plan
        .stages
        .first()
        .and_then(|stage| stage.runs.first())
        .and_then(|run| run.workflow.jobs.get(&spec.job_id));
    let outputs = job.map(|job| job.outputs.clone()).unwrap_or_default();
    let workflow_result = job.map(|job| job.result.clone()).unwrap_or_default();

    let (result, message) = if cancellation.is_cancelled() {
        (JobResultKind::Cancelled, None)
    } else {
        match run_result {
            Ok(()) if workflow_result == "skipped" => (JobResultKind::Skipped, None),
            Ok(()) => (JobResultKind::Success, None),
            Err(error) => (JobResultKind::Failure, Some(error.to_string())),
        }
    };

    Ok(JobCompletion {
        protocol_version: PROTOCOL_VERSION,
        lease_id: lease.lease_id.clone(),
        result,
        outputs,
        message,
    })
}

enum LeaseFlusher {
    Http(LogFlusher),
    Stdio(StdioFlusher),
}

impl LeaseFlusher {
    async fn finish(self) {
        match self {
            Self::Http(flusher) => flusher.finish().await,
            Self::Stdio(flusher) => flusher.finish().await,
        }
    }
}

fn build_config(
    options: &WorkerOptions,
    lease: &JobLease,
    workspace_dir: &std::path::Path,
    event_path: &std::path::Path,
) -> Config {
    let spec = &lease.job;
    let run = &spec.options;
    let mut config = Config::default();
    config.actor.clone_from(&run.actor);
    config.workdir = workspace_dir.to_string_lossy().into_owned();
    config.event_name.clone_from(&spec.event_name);
    config.event_path = event_path.to_string_lossy().into_owned();
    config.default_branch = if run.default_branch.is_empty() {
        "master".to_owned()
    } else {
        run.default_branch.clone()
    };
    config.env.clone_from(&run.env);
    config.inputs.clone_from(&run.inputs);
    config.secrets.clone_from(&run.secrets);
    config
        .environment_secrets
        .clone_from(&run.environment_secrets);
    config
        .environment_variables
        .clone_from(&run.environment_variables);
    config.vars.clone_from(&run.vars);
    config.token.clone_from(&run.token);
    config.platforms.clone_from(&options.platforms);
    // A worker that advertises a runs-on label can execute that label on the
    // host unless the node explicitly maps it to a container image. This
    // mirrors `act -P <label>=-self-hosted` for distributed host workers.
    for label in &spec.labels {
        let key = label.to_ascii_lowercase();
        config
            .platforms
            .entry(key)
            .or_insert_with(|| HOST_PLATFORM_IMAGE.to_owned());
    }
    config.github_instance = if run.github_instance.is_empty() {
        "github.com".to_owned()
    } else {
        run.github_instance.clone()
    };
    config
        .replace_ghe_action_with_github_com
        .clone_from(&run.replace_ghe_action_with_github_com);
    config
        .replace_ghe_action_token_with_github_com
        .clone_from(&run.replace_ghe_action_token_with_github_com);
    config.remote_name = if run.remote_name.is_empty() {
        "origin".to_owned()
    } else {
        run.remote_name.clone()
    };
    config
        .container_daemon_socket
        .clone_from(&options.container_daemon_socket);
    config.log_output = true;
    config.insecure_secrets = false;
    config.matrix.clone_from(&run.matrix);
    config.concurrent_jobs = 1;
    config.auto_remove = false;
    config.dryrun = false;
    config.process_env = std::env::vars().collect();
    config.action_cache_dir = options.action_cache_dir.to_string_lossy().into_owned();
    config.masks = MaskRegistry::new();
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    if let Some(runtime_access) = &spec.runtime {
        config.runtime = RuntimeEnvironment {
            actions_runtime_url: (!runtime_access.artifact_url.is_empty())
                .then(|| runtime_access.artifact_url.clone()),
            actions_runtime_token: (!runtime_access.runtime_token.is_empty())
                .then(|| runtime_access.runtime_token.clone()),
            now_unix,
        };
        if !runtime_access.cache_url.is_empty() {
            config.env.insert(
                "ACTIONS_CACHE_URL".to_owned(),
                runtime_access.cache_url.clone(),
            );
        }
    } else {
        config.runtime = RuntimeEnvironment {
            actions_runtime_url: None,
            actions_runtime_token: None,
            now_unix,
        };
    }
    // Container options come from the worker node configuration; host jobs do
    // not read them. Keeping the defaults matches the local runner defaults.
    config
}

/// Sends the completion report with limited retries on transport failures.
pub(crate) async fn report_completion(
    client: &SchedulerClient,
    worker_token: &str,
    lease_id: &str,
    completion: &JobCompletion,
) -> Result<(), WorkerClientError> {
    let mut last_error = None;
    for attempt in 0..3 {
        match client.complete(worker_token, lease_id, completion).await {
            Ok(()) => return Ok(()),
            Err(error @ WorkerClientError::Rejected { .. }) => return Err(error),
            Err(error) => {
                last_error = Some(error);
                tokio::time::sleep(std::time::Duration::from_millis(150 * (attempt + 1))).await;
            }
        }
    }
    Err(last_error.unwrap_or(WorkerClientError::Timeout))
}
