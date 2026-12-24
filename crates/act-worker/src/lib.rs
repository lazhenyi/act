//! Execution-node agent for the split scheduler/worker mode.
//!
//! A worker registers its capabilities with a scheduler, long-polls job leases,
//! materializes a per-attempt workspace, executes exactly one planned job
//! through [`act_runner::Runner`] without starting local artifact/cache
//! services, streams structured log events back, and reports completion.
//! Container operations stay local to the worker; run-scoped configuration and
//! secret values arrive through versioned [`act_protocol`] messages.

mod client;
mod execute;
mod sink;
mod stdio;
mod workspace;
pub use stdio::{StdioError, run_stdio, run_stdio_with_io};

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use act_container::ContainerRuntime;
use act_protocol::{PROTOCOL_VERSION, ProtocolVersionError, WorkerRegistration, ensure_version};
use thiserror::Error;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::client::{SchedulerClient, WorkerClientError};
use crate::execute::{report_completion, run_lease};

/// Errors returned when a worker cannot start or register.
#[derive(Debug, Error)]
pub enum WorkerError {
    /// Scheduler transport or rejection error.
    #[error(transparent)]
    Client(#[from] WorkerClientError),
    /// The scheduler speaks an incompatible protocol revision.
    #[error(transparent)]
    Protocol(#[from] ProtocolVersionError),
    /// TLS client configuration is invalid or inconsistent with the server URL.
    #[error("TLS configuration error: {0}")]
    Tls(String),
}

/// Operator-supplied worker node configuration.
///
/// These values stay node-local and are never sent by the scheduler. Run
/// options and secrets arrive separately in each job lease.
#[derive(Debug, Clone)]
pub struct WorkerOptions {
    /// Scheduler base URL (for example `http://192.168.1.10:8080`).
    pub server_url: String,
    /// Shared enrollment token used once for registration.
    pub enrollment_token: String,
    /// Stable worker identifier.
    pub worker_id: String,
    /// Worker binary version reported in registration.
    pub version: String,
    /// Extra labels matched against workflow `runs-on` values.
    pub labels: Vec<String>,
    /// Platform name to container image mapping local to this worker.
    pub platforms: BTreeMap<String, String>,
    /// Maximum concurrent job slots.
    pub capacity: u32,
    /// Root directory for per-attempt workspaces.
    pub workspace_root: PathBuf,
    /// Shared action cache directory.
    pub action_cache_dir: PathBuf,
    /// Keep attempt workspaces after completion for debugging.
    pub keep_workspaces: bool,
    /// PEM CA certificate or bundle used to verify the scheduler certificate.
    pub ca_cert_path: Option<PathBuf>,
    /// Expected SHA-256 fingerprint of the scheduler certificate in hex.
    ///
    /// Mutually exclusive with `ca_cert_path` and `insecure_tls`.
    pub tls_fingerprint: Option<String>,
    /// Explicitly accept any scheduler certificate; tests and trusted labs only.
    pub insecure_tls: bool,
    /// Daemon socket bind-mounted into job containers, or `-` to skip mounting.
    ///
    /// Defaults to `-` because remote/LAN workers normally mount no host
    /// daemon socket into job containers unless the operator opts in.
    pub container_daemon_socket: String,
}

impl WorkerOptions {
    /// Creates options with single-slot capacity and temporary directories.
    #[must_use]
    pub fn new(
        server_url: impl Into<String>,
        enrollment_token: impl Into<String>,
        worker_id: impl Into<String>,
    ) -> Self {
        let workspace_root = std::env::temp_dir().join("act-worker");
        Self {
            server_url: server_url.into(),
            enrollment_token: enrollment_token.into(),
            worker_id: worker_id.into(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            labels: Vec::new(),
            platforms: BTreeMap::new(),
            capacity: 1,
            action_cache_dir: workspace_root.join("action-cache"),
            workspace_root,
            keep_workspaces: false,
            ca_cert_path: None,
            tls_fingerprint: None,
            insecure_tls: false,
            container_daemon_socket: "-".to_owned(),
        }
    }
}

/// Execution-node agent.
pub struct Worker {
    options: WorkerOptions,
    runtime: Option<Arc<dyn ContainerRuntime>>,
}

impl Worker {
    /// Creates a worker from node-local options.
    #[must_use]
    pub fn new(options: WorkerOptions) -> Self {
        Self {
            options,
            runtime: None,
        }
    }

    /// Attaches a container runtime used for container jobs and services.
    #[must_use]
    pub fn with_container_runtime(mut self, runtime: Arc<dyn ContainerRuntime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    /// Returns the node-local options.
    #[must_use]
    pub fn options(&self) -> &WorkerOptions {
        &self.options
    }

    /// Registers with the scheduler and serves job leases until `shutdown` is
    /// cancelled.
    ///
    /// Running jobs are allowed to drain after cancellation is requested;
    /// new leases are not requested once shutdown begins.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError`] when registration or protocol negotiation fails.
    pub async fn run(&self, shutdown: CancellationToken) -> Result<(), WorkerError> {
        let tls_options_used = self.options.ca_cert_path.is_some()
            || self.options.tls_fingerprint.is_some()
            || self.options.insecure_tls;
        if tls_options_used && !self.options.server_url.starts_with("https://") {
            return Err(WorkerError::Tls(
                "TLS options require an https:// scheduler URL".to_owned(),
            ));
        }
        let tls = crate::client::ClientTls {
            ca_cert_path: self.options.ca_cert_path.clone(),
            tls_fingerprint: self.options.tls_fingerprint.clone(),
            insecure_tls: self.options.insecure_tls,
        };
        let client = SchedulerClient::with_tls(&self.options.server_url, &tls)?;
        let registration = WorkerRegistration {
            protocol_version: PROTOCOL_VERSION,
            worker_id: self.options.worker_id.clone(),
            version: self.options.version.clone(),
            hostname: hostname(),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            labels: self.options.labels.clone(),
            platforms: self.options.platforms.keys().cloned().collect(),
            capacity: self.options.capacity.max(1),
        };
        let registered = client
            .register(&self.options.enrollment_token, &registration)
            .await?;
        ensure_version(registered.protocol_version)?;
        let worker_token = registered.worker_token;
        let worker_id = registered.worker_id;
        let heartbeat_interval = Duration::from_millis(registered.heartbeat_interval_ms.max(50));
        let poll_timeout_ms = registered.poll_timeout_ms;

        let active: Arc<Mutex<HashMap<String, CancellationToken>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let heartbeat = spawn_heartbeat(
            client.clone(),
            worker_token.clone(),
            worker_id,
            heartbeat_interval,
            Arc::clone(&active),
            shutdown.clone(),
        );

        let capacity = self.options.capacity.max(1) as usize;
        let mut slots: JoinSet<()> = JoinSet::new();
        for _ in 0..capacity {
            slots.spawn(slot_loop(
                self.options.clone(),
                client.clone(),
                worker_token.clone(),
                active.clone(),
                self.runtime.clone(),
                poll_timeout_ms,
                shutdown.clone(),
            ));
        }
        while slots.join_next().await.is_some() {}

        // Slots exit only after the shutdown token fires; make sure the
        // heartbeat task is stopped even if registration returned early.
        heartbeat.abort();
        Ok(())
    }
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "unknown".to_owned())
}

fn spawn_heartbeat(
    client: SchedulerClient,
    worker_token: String,
    worker_id: String,
    interval: Duration,
    active: Arc<Mutex<HashMap<String, CancellationToken>>>,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    match client.heartbeat(&worker_token, &worker_id).await {
                        Ok(response) => {
                            for lease_id in response.cancelled_leases {
                                let token = active
                                    .lock()
                                    .ok()
                                    .and_then(|map| map.get(&lease_id).cloned());
                                if let Some(token) = token {
                                    token.cancel();
                                }
                            }
                        }
                        Err(error) => eprintln!("warning: heartbeat failed: {error}"),
                    }
                }
            }
        }
    })
}

async fn slot_loop(
    options: WorkerOptions,
    client: SchedulerClient,
    worker_token: String,
    active: Arc<Mutex<HashMap<String, CancellationToken>>>,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    poll_timeout_ms: u64,
    shutdown: CancellationToken,
) {
    loop {
        if shutdown.is_cancelled() {
            break;
        }
        let lease_result = tokio::select! {
            _ = shutdown.cancelled() => break,
            result = client.lease(&worker_token, poll_timeout_ms) => result,
        };
        match lease_result {
            Ok(Some(lease)) => {
                let job_cancel = CancellationToken::new();
                if let Ok(mut map) = active.lock() {
                    map.insert(lease.lease_id.clone(), job_cancel.clone());
                }
                let lease_done = CancellationToken::new();
                let renew = spawn_renew_loop(
                    client.clone(),
                    worker_token.clone(),
                    lease.lease_id.clone(),
                    lease.renew_after_ms,
                    job_cancel.clone(),
                    lease_done.clone(),
                );
                let completion =
                    run_lease(&options, &worker_token, runtime.clone(), &lease, job_cancel).await;
                lease_done.cancel();
                let _ = renew.await;
                if let Ok(mut map) = active.lock() {
                    map.remove(&lease.lease_id);
                }
                if let Err(error) =
                    report_completion(&client, &worker_token, &lease.lease_id, &completion).await
                {
                    eprintln!(
                        "warning: completion report failed for lease {}: {error}",
                        lease.lease_id
                    );
                }
            }
            Ok(None) => {}
            Err(error) => {
                if shutdown.is_cancelled() {
                    break;
                }
                eprintln!("warning: lease request failed: {error}");
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
}

fn spawn_renew_loop(
    client: SchedulerClient,
    worker_token: String,
    lease_id: String,
    renew_after_ms: u64,
    job_cancel: CancellationToken,
    done: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(renew_after_ms.max(50)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = done.cancelled() => break,
                _ = ticker.tick() => {
                    match client.renew(&worker_token, &lease_id).await {
                        Ok(response) => {
                            if response.cancelled {
                                job_cancel.cancel();
                            }
                        }
                        Err(WorkerClientError::Rejected { status, .. })
                            if status == reqwest::StatusCode::NOT_FOUND
                                || status == reqwest::StatusCode::CONFLICT =>
                        {
                            eprintln!(
                                "warning: lease {lease_id} is no longer valid ({status}); cancelling attempt"
                            );
                            job_cancel.cancel();
                            break;
                        }
                        Err(error) => eprintln!("warning: lease renew failed: {error}"),
                    }
                }
            }
        }
    })
}
