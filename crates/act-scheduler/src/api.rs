//! Axum HTTP surface for the scheduler control plane.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use act_protocol::{
    ErrorBody, HeartbeatRequest, HeartbeatResponse, JobCompletion, LeaseRequest, LeaseResponse,
    LogBatch, LogBatchResponse, PROTOCOL_VERSION, RenewRequest, RenewResponse, RunLogsResponse,
    RunStatusResponse, SubmitRunRequest, SubmitRunResponse, WorkerRegistration,
    WorkerRegistrationResponse, ensure_version,
};
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use tokio::sync::Notify;

use crate::services::SharedRuntimeAccess;
use crate::state::{
    LeaseOpError, SchedulerState, StateSnapshot, Timing, now_unix_ms, random_id, tokens_match,
};

/// Runtime configuration that service handlers need.
#[derive(Debug, Clone)]
pub(crate) struct SchedulerSettings {
    pub enrollment_token: String,
    pub lease_ttl_ms: u64,
    pub lease_renew_ms: u64,
    pub heartbeat_interval_ms: u64,
    pub poll_timeout_ms: u64,
    pub max_attempts: u32,
    pub state_dir: Option<std::path::PathBuf>,
}

impl SchedulerSettings {
    pub fn timing(&self) -> Timing {
        Timing {
            lease_ttl_ms: self.lease_ttl_ms,
            lease_renew_ms: self.lease_renew_ms,
            max_attempts: self.max_attempts,
        }
    }
}

/// Shared application state for all handlers.
pub(crate) struct AppState {
    pub settings: SchedulerSettings,
    pub state: Mutex<SchedulerState>,
    pub notify: Notify,
    pub logs_dir: std::path::PathBuf,
    pub runtime_access: Option<SharedRuntimeAccess>,
    pub runner_config: Option<std::sync::Arc<act_cloud::RunnerConfig>>,
}

impl AppState {
    fn lock(&self) -> Result<MutexGuard<'_, SchedulerState>, ApiError> {
        self.state
            .lock()
            .map_err(|_| ApiError::internal("scheduler state lock poisoned"))
    }

    /// Writes a snapshot to disk; callers must drop the state lock first.
    pub(crate) fn persist(&self, snapshot: StateSnapshot) {
        if let Err(error) = snapshot.save(self.settings.state_dir.as_deref()) {
            eprintln!("warning: failed to persist scheduler state: {error}");
        }
    }
}

/// API error rendered as a JSON body with an HTTP status.
#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: message.into(),
        }
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: message.into(),
        }
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

impl From<LeaseOpError> for ApiError {
    fn from(error: LeaseOpError) -> Self {
        match error {
            LeaseOpError::NotFound => Self::not_found("resource not found"),
            LeaseOpError::Forbidden => Self::forbidden("worker does not own this lease"),
            LeaseOpError::Conflict(message) => Self::conflict(message),
        }
    }
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    value.strip_prefix("Bearer ").map(str::to_owned)
}

fn require_admin(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    match bearer_token(headers) {
        Some(token) if tokens_match(&token, &state.settings.enrollment_token) => Ok(()),
        Some(_) => Err(ApiError::forbidden("admin token required")),
        None => Err(ApiError::unauthorized("missing bearer token")),
    }
}

fn require_worker(
    state: &AppState,
    headers: &HeaderMap,
    expected_worker: Option<&str>,
) -> Result<String, ApiError> {
    let Some(token) = bearer_token(headers) else {
        return Err(ApiError::unauthorized("missing bearer token"));
    };
    let guard = state.lock()?;
    let Some(worker_id) = guard.worker_for_token(&token).map(str::to_owned) else {
        return Err(ApiError::unauthorized("unknown worker token"));
    };
    drop(guard);
    if let Some(expected) = expected_worker
        && expected != worker_id
    {
        return Err(ApiError::forbidden("token belongs to another worker"));
    }
    Ok(worker_id)
}

fn check_protocol(version: u32) -> Result<(), ApiError> {
    ensure_version(version).map_err(|error| ApiError::bad_request(error.to_string()))
}

/// Builds the scheduler router.
pub(crate) fn router(app: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route("/api/v1/workers/register", post(register))
        .route("/api/v1/workers/{worker_id}/heartbeat", post(heartbeat))
        .route("/api/v1/jobs/lease", post(lease))
        .route("/api/v1/leases/{lease_id}/renew", post(renew))
        .route("/api/v1/leases/{lease_id}/logs", post(upload_logs))
        .route("/api/v1/leases/{lease_id}/complete", post(complete))
        .route("/api/v1/runs", post(submit_run))
        .route("/api/v1/runs/{run_id}", get(run_status))
        .route("/api/v1/runs/{run_id}/logs", get(run_logs))
        .route("/api/v1/runs/{run_id}/cancel", post(cancel_run))
        .with_state(app)
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "protocol_version": PROTOCOL_VERSION,
    }))
}

async fn register(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(registration): Json<WorkerRegistration>,
) -> Result<Json<WorkerRegistrationResponse>, ApiError> {
    require_admin(&app, &headers)?;
    check_protocol(registration.protocol_version)?;
    if registration.worker_id.trim().is_empty() {
        return Err(ApiError::bad_request("worker_id is required"));
    }
    let token = format!("{}{}", random_id(), random_id());
    let mut state = app.lock()?;
    state.register_worker(&registration, token.clone());
    let response = WorkerRegistrationResponse {
        worker_id: registration.worker_id.clone(),
        worker_token: token,
        protocol_version: PROTOCOL_VERSION,
        heartbeat_interval_ms: app.settings.heartbeat_interval_ms,
        lease_ttl_ms: app.settings.lease_ttl_ms,
        poll_timeout_ms: app.settings.poll_timeout_ms,
    };
    println!("worker registered: {}", registration.worker_id);
    Ok(Json(response))
}

async fn heartbeat(
    State(app): State<Arc<AppState>>,
    AxumPath(worker_id): AxumPath<String>,
    headers: HeaderMap,
    Json(request): Json<HeartbeatRequest>,
) -> Result<Json<HeartbeatResponse>, ApiError> {
    let authenticated = require_worker(&app, &headers, Some(&worker_id))?;
    check_protocol(request.protocol_version)?;
    let state = app.lock()?;
    let cancelled_leases = state.cancelled_leases_for(&authenticated);
    Ok(Json(HeartbeatResponse { cancelled_leases }))
}

async fn lease(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<LeaseRequest>,
) -> Result<Json<LeaseResponse>, ApiError> {
    let worker_id = require_worker(&app, &headers, None)?;
    check_protocol(request.protocol_version)?;
    let timing = app.settings.timing();
    let deadline = Instant::now() + Duration::from_millis(app.settings.poll_timeout_ms);
    loop {
        let notified = app.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let now = now_unix_ms();
        let (lease, snapshot) = {
            let mut state = app.lock()?;
            let expired = state.expire_leases(now, &timing);
            let lease = state.try_lease(&worker_id, &timing, app.runtime_access.as_ref(), now);
            let snapshot = if expired || lease.is_some() {
                Some(state.snapshot())
            } else {
                None
            };
            (lease, snapshot)
        };
        if let Some(snapshot) = snapshot {
            app.persist(snapshot);
        }
        if lease.is_some() {
            return Ok(Json(LeaseResponse { lease }));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Json(LeaseResponse { lease: None }));
        }
        tokio::select! {
            _ = notified => {}
            _ = tokio::time::sleep(remaining) => {
                return Ok(Json(LeaseResponse { lease: None }));
            }
        }
    }
}

async fn renew(
    State(app): State<Arc<AppState>>,
    AxumPath(lease_id): AxumPath<String>,
    headers: HeaderMap,
    Json(request): Json<RenewRequest>,
) -> Result<Json<RenewResponse>, ApiError> {
    let worker_id = require_worker(&app, &headers, None)?;
    check_protocol(request.protocol_version)?;
    let timing = app.settings.timing();
    let now = now_unix_ms();
    let (result, snapshot) = {
        let mut state = app.lock()?;
        let expired = state.expire_leases(now, &timing);
        let result = state.renew_lease(&worker_id, &lease_id, &timing, now);
        let snapshot = if expired {
            Some(state.snapshot())
        } else {
            None
        };
        (result, snapshot)
    };
    if let Some(snapshot) = snapshot {
        app.persist(snapshot);
    }
    let (cancelled, lease_expires_unix_ms) = result?;
    Ok(Json(RenewResponse {
        cancelled,
        lease_expires_unix_ms,
    }))
}

async fn upload_logs(
    State(app): State<Arc<AppState>>,
    AxumPath(lease_id): AxumPath<String>,
    headers: HeaderMap,
    Json(batch): Json<LogBatch>,
) -> Result<Json<LogBatchResponse>, ApiError> {
    let worker_id = require_worker(&app, &headers, None)?;
    check_protocol(batch.protocol_version)?;
    if batch.lease_id != lease_id {
        return Err(ApiError::bad_request("lease_id does not match path"));
    }
    let outcome = {
        let mut state = app.lock()?;
        state.accept_log_batch(&worker_id, &lease_id, batch.records, &app.logs_dir)?
    };
    if !outcome.accepted.is_empty() {
        append_logs(&outcome.log_path, &outcome.accepted)?;
    }
    Ok(Json(LogBatchResponse {
        accepted: outcome.accepted.len(),
        last_seq: outcome.last_seq,
    }))
}

fn append_logs(path: &Path, records: &[act_protocol::LogRecord]) -> Result<(), ApiError> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| ApiError::internal(format!("create log directory: {error}")))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| ApiError::internal(format!("open log file: {error}")))?;
    for record in records {
        let line = serde_json::to_string(record)
            .map_err(|error| ApiError::internal(format!("serialize log record: {error}")))?;
        writeln!(file, "{line}")
            .map_err(|error| ApiError::internal(format!("write log record: {error}")))?;
    }
    Ok(())
}

async fn complete(
    State(app): State<Arc<AppState>>,
    AxumPath(lease_id): AxumPath<String>,
    headers: HeaderMap,
    Json(completion): Json<JobCompletion>,
) -> Result<StatusCode, ApiError> {
    let worker_id = require_worker(&app, &headers, None)?;
    check_protocol(completion.protocol_version)?;
    if completion.lease_id != lease_id {
        return Err(ApiError::bad_request("lease_id does not match path"));
    }
    let snapshot = {
        let mut state = app.lock()?;
        state.complete_lease(&worker_id, &lease_id, &completion)?;
        state.snapshot()
    };
    app.persist(snapshot);
    app.notify.notify_waiters();
    Ok(StatusCode::NO_CONTENT)
}

async fn submit_run(
    State(app): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<SubmitRunRequest>,
) -> Result<Json<SubmitRunResponse>, ApiError> {
    require_admin(&app, &headers)?;
    check_protocol(request.protocol_version)?;
    let (run_id, job_count, snapshot) = {
        let mut state = app.lock()?;
        let result = match app.runner_config.as_deref() {
            Some(config) => state.submit_run_with_config(
                request.event_name,
                request.event_json,
                request.workflows,
                request.options,
                Some(config),
            ),
            None => state.submit_run(
                request.event_name,
                request.event_json,
                request.workflows,
                request.options,
            ),
        };
        let (run_id, count) = result.map_err(ApiError::bad_request)?;
        (run_id, count, state.snapshot())
    };
    app.persist(snapshot);
    app.notify.notify_waiters();
    Ok(Json(SubmitRunResponse { run_id, job_count }))
}

async fn run_status(
    State(app): State<Arc<AppState>>,
    AxumPath(run_id): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Json<RunStatusResponse>, ApiError> {
    require_admin(&app, &headers)?;
    let state = app.lock()?;
    Ok(Json(state.run_status(&run_id)?))
}

async fn run_logs(
    State(app): State<Arc<AppState>>,
    AxumPath(run_id): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Json<RunLogsResponse>, ApiError> {
    require_admin(&app, &headers)?;
    let state = app.lock()?;
    Ok(Json(state.run_logs(&run_id, &app.logs_dir)?))
}

async fn cancel_run(
    State(app): State<Arc<AppState>>,
    AxumPath(run_id): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Json<RunStatusResponse>, ApiError> {
    require_admin(&app, &headers)?;
    let (status, snapshot) = {
        let mut state = app.lock()?;
        let status = state.cancel_run(&run_id)?;
        (status, state.snapshot())
    };
    app.persist(snapshot);
    app.notify.notify_waiters();
    Ok(Json(status))
}
