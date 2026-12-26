//! Control-plane scheduler for split CI scheduling and execution.
//!
//! The scheduler loads and plans workflows with the pure `act-workflow`
//! crate, persists run and job state, matches job `runs-on` labels to
//! registered workers, issues fenced leases with heartbeat-based expiry,
//! aggregates masked logs, and optionally hosts the centralized artifact and
//! cache services described by [`SharedServicesConfig`].

mod api;
mod client;
mod cloud;
mod services;
mod ssh;
mod state;
mod tls;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::api::{AppState, SchedulerSettings};
use crate::services::{RunningSharedServices, SharedRuntimeAccess};
use crate::state::{SchedulerState, now_unix_ms, random_id};

pub use crate::client::{SchedulerClient, SchedulerClientError, SchedulerClientTls};
pub use crate::services::SharedServicesConfig;
pub use crate::tls::SchedulerTls;

/// Errors returned when a scheduler instance cannot start.
#[derive(Debug, thiserror::Error)]
pub enum SchedulerError {
    /// Binding the control-plane listener failed.
    #[error("bind {addr}: {source}")]
    Bind {
        /// Requested bind address.
        addr: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Starting artifact or cache services failed.
    #[error("start shared services: {0}")]
    Services(String),
    /// Loading persisted state failed.
    #[error("load scheduler state: {0}")]
    State(String),
    /// Creating scheduler directories failed.
    #[error("prepare scheduler directories: {0}")]
    Directories(String),
    /// Loading TLS certificate or key files failed.
    #[error("configure TLS: {0}")]
    Tls(String),
    /// A non-loopback listener was requested without TLS or an explicit
    /// insecure override.
    #[error(
        "refusing to serve plaintext HTTP on non-loopback address {addr}; configure TLS or pass --insecure-http"
    )]
    InsecureHttpNotAllowed {
        /// Requested bind address.
        addr: String,
    },
}

/// Configuration for one scheduler node.
#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    /// Listener bind address (`host:port`; port `0` selects an ephemeral port).
    pub bind_addr: String,
    /// Directory for sanitized state snapshots and masked log files.
    pub state_dir: Option<PathBuf>,
    /// Shared token used to authenticate workers and admin clients.
    pub enrollment_token: String,
    /// Lease lifetime before a job is requeued.
    pub lease_ttl_ms: u64,
    /// Interval suggested to workers for lease renewal.
    pub lease_renew_ms: u64,
    /// Interval suggested to workers for heartbeats.
    pub heartbeat_interval_ms: u64,
    /// Maximum long-poll wait on the lease endpoint.
    pub poll_timeout_ms: u64,
    /// Interval of the lease-expiry housekeeping task.
    pub housekeeping_interval_ms: u64,
    /// Maximum attempts before an expired job is marked failed.
    pub max_attempts: u32,
    /// Optional TLS certificate and key enabling ``https://`` serving.
    pub tls: Option<SchedulerTls>,
    /// Explicitly permit plaintext HTTP on a non-loopback bind address.
    ///
    /// Defaults to `false`: non-loopback listeners must configure TLS unless
    /// the operator opts into insecure LAN HTTP for a trusted network.
    pub allow_insecure_http: bool,
    /// Centralized artifact and cache service configuration.
    pub services: SharedServicesConfig,
    /// Cloud provider profiles, host pools, and `runs-on` mappings.
    ///
    /// When `None`, only registered HTTP workers receive jobs and cloud-like
    /// labels are treated as ordinary worker labels.
    pub runner_config: Option<act_cloud::RunnerConfig>,
}

impl SchedulerConfig {
    /// Creates a configuration with LAN-safe default timings and no shared
    /// artifact or cache services enabled.
    #[must_use]
    pub fn new(bind_addr: impl Into<String>, enrollment_token: impl Into<String>) -> Self {
        Self {
            bind_addr: bind_addr.into(),
            state_dir: None,
            enrollment_token: enrollment_token.into(),
            lease_ttl_ms: 30_000,
            lease_renew_ms: 5_000,
            heartbeat_interval_ms: 5_000,
            poll_timeout_ms: 10_000,
            housekeeping_interval_ms: 1_000,
            max_attempts: 3,
            tls: None,
            allow_insecure_http: false,
            services: SharedServicesConfig::default(),
            runner_config: None,
        }
    }
}

/// Running scheduler node.
pub struct Scheduler {
    base_url: String,
    shutdown: CancellationToken,
    server: Option<JoinHandle<()>>,
    housekeeping: Option<JoinHandle<()>>,
    cloud: Option<JoinHandle<()>>,
    services: Option<RunningSharedServices>,
}

impl Scheduler {
    /// Starts the control-plane server and shared services.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerError`] when binding, state loading, directory
    /// creation, or service startup fails.
    pub async fn start(config: SchedulerConfig) -> Result<Self, SchedulerError> {
        if config.tls.is_none()
            && !config.allow_insecure_http
            && !tls::is_loopback_bind(&config.bind_addr)
        {
            return Err(SchedulerError::InsecureHttpNotAllowed {
                addr: config.bind_addr.clone(),
            });
        }
        let tls_acceptor = match &config.tls {
            Some(tls) => Some(tls::load_tls_acceptor(tls).map_err(SchedulerError::Tls)?),
            None => None,
        };
        let scheme = if tls_acceptor.is_some() {
            "https"
        } else {
            "http"
        };
        let listener = TcpListener::bind(&config.bind_addr)
            .await
            .map_err(|source| SchedulerError::Bind {
                addr: config.bind_addr.clone(),
                source,
            })?;
        let local_addr = listener
            .local_addr()
            .map_err(|source| SchedulerError::Bind {
                addr: config.bind_addr.clone(),
                source,
            })?;
        let services = RunningSharedServices::start(&config.services)
            .await
            .map_err(SchedulerError::Services)?;
        let runtime_access: Option<SharedRuntimeAccess> = services.access.clone();
        let loaded =
            SchedulerState::load(config.state_dir.as_deref()).map_err(SchedulerError::State)?;
        let logs_dir = match &config.state_dir {
            Some(dir) => dir.join("logs"),
            None => std::env::temp_dir().join(format!("act-scheduler-logs-{}", random_id())),
        };
        std::fs::create_dir_all(&logs_dir).map_err(|error| {
            SchedulerError::Directories(format!("create {}: {error}", logs_dir.display()))
        })?;
        let settings = SchedulerSettings {
            enrollment_token: config.enrollment_token.clone(),
            lease_ttl_ms: config.lease_ttl_ms,
            lease_renew_ms: config.lease_renew_ms,
            heartbeat_interval_ms: config.heartbeat_interval_ms,
            poll_timeout_ms: config.poll_timeout_ms,
            max_attempts: config.max_attempts,
            state_dir: config.state_dir.clone(),
        };
        let runner_config = config.runner_config.map(Arc::new);
        let app = Arc::new(AppState {
            settings,
            state: std::sync::Mutex::new(loaded),
            notify: tokio::sync::Notify::new(),
            logs_dir,
            runtime_access,
            runner_config: runner_config.clone(),
        });
        let shutdown = CancellationToken::new();
        let cloud = runner_config
            .map(|config| cloud::spawn_cloud_loop(Arc::clone(&app), config, shutdown.clone()));
        let server_shutdown = shutdown.clone();
        let server_app = Arc::clone(&app);
        let router = api::router(server_app);
        let server = match tls_acceptor {
            Some(acceptor) => {
                let listener = tls::TlsListener::new(listener, acceptor);
                tokio::spawn(async move {
                    let _ = axum::serve(listener, router)
                        .with_graceful_shutdown(async move { server_shutdown.cancelled().await })
                        .await;
                })
            }
            None => tokio::spawn(async move {
                let _ = axum::serve(listener, router)
                    .with_graceful_shutdown(async move { server_shutdown.cancelled().await })
                    .await;
            }),
        };
        let housekeeping = spawn_housekeeping(
            Arc::clone(&app),
            Duration::from_millis(config.housekeeping_interval_ms.max(10)),
            shutdown.clone(),
        );
        Ok(Self {
            base_url: format!("{scheme}://{local_addr}"),
            shutdown,
            server: Some(server),
            housekeeping: Some(housekeeping),
            cloud,
            services: Some(services),
        })
    }

    /// Returns the base URL workers and clients should use.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Stops the server, housekeeping task, and shared services.
    pub async fn shutdown(mut self) {
        self.shutdown.cancel();
        if let Some(server) = self.server.take() {
            let _ = server.await;
        }
        if let Some(housekeeping) = self.housekeeping.take() {
            let _ = housekeeping.await;
        }
        if let Some(cloud) = self.cloud.take() {
            let _ = cloud.await;
        }
        if let Some(services) = self.services.take() {
            services.shutdown().await;
        }
    }
}

fn spawn_housekeeping(
    app: Arc<AppState>,
    interval: Duration,
    shutdown: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    let timing = app.settings.timing();
                    let snapshot = {
                        let mut state = match app.state.lock() {
                            Ok(state) => state,
                            Err(_) => break,
                        };
                        if state.expire_leases(now_unix_ms(), &timing) {
                            Some(state.snapshot())
                        } else {
                            None
                        }
                    };
                    if let Some(snapshot) = snapshot {
                        app.persist(snapshot);
                        app.notify.notify_waiters();
                    }
                }
            }
        }
    })
}
