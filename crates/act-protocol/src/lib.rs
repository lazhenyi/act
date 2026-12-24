//! Versioned wire types shared by the scheduler and worker nodes.
//!
//! This crate is pure data: it performs no I/O and depends only on serde.
//! Both the scheduler and worker crates depend on it, keeping the HTTP
//! contract independent from the internal workflow and runner models.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Protocol revision understood by both scheduler and worker.
///
/// Increment this whenever a wire type changes incompatibly.
pub const PROTOCOL_VERSION: u32 = 1;

/// Error returned when a peer speaks an unsupported protocol revision.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unsupported protocol version {found}; this build supports {supported}")]
pub struct ProtocolVersionError {
    /// Revision sent by the peer.
    pub found: u32,
    /// Revision supported by this build.
    pub supported: u32,
}

/// Validates a peer's protocol revision.
///
/// # Errors
///
/// Returns [`ProtocolVersionError`] when `version` does not equal
/// [`PROTOCOL_VERSION`].
pub fn ensure_version(version: u32) -> Result<(), ProtocolVersionError> {
    if version == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(ProtocolVersionError {
            found: version,
            supported: PROTOCOL_VERSION,
        })
    }
}

/// Source file of a workflow submitted to the scheduler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowFile {
    /// Path relative to the repository's workflow directory.
    pub path: String,
    /// Raw YAML source text.
    pub content: String,
}

/// Repository workspace materialization instructions for a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceSpec {
    /// Clone or fetch a git repository at a commit.
    Git {
        /// Repository URL reachable by workers.
        url: String,
        /// Commit SHA to check out; when empty `ref_name` is used.
        #[serde(default)]
        sha: String,
        /// Branch or tag to check out when `sha` is empty.
        #[serde(default)]
        ref_name: String,
        /// Optional short-lived credential for private repositories.
        #[serde(default)]
        token: String,
    },
    /// Copy a directory that workers can already access.
    LocalPath {
        /// Absolute or worker-relative source directory.
        path: String,
    },
}

/// Run-scoped configuration shared by every job in a submitted run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOptions {
    /// User that triggered the event (`github.actor`).
    #[serde(default)]
    pub actor: String,
    /// Default branch for `github.ref` fallbacks.
    #[serde(default)]
    pub default_branch: String,
    /// Repository slug (`owner/repo`).
    #[serde(default)]
    pub repository: String,
    /// Environment variables (`env` context).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Manual workflow inputs.
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    /// Secret values; never persisted by the scheduler.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    /// Deployment-environment secret values.
    #[serde(default)]
    pub environment_secrets: BTreeMap<String, BTreeMap<String, String>>,
    /// Deployment-environment variable values.
    #[serde(default)]
    pub environment_variables: BTreeMap<String, BTreeMap<String, String>>,
    /// Repository variables.
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    /// GitHub token exposed as `github.token`.
    #[serde(default)]
    pub token: String,
    /// GitHub host used for `github.server_url`.
    #[serde(default)]
    pub github_instance: String,
    /// Action repositories fetched from github.com instead of a GHES host.
    #[serde(default)]
    pub replace_ghe_action_with_github_com: Vec<String>,
    /// Token used for replacement fetches.
    #[serde(default)]
    pub replace_ghe_action_token_with_github_com: String,
    /// Git remote name used for repository discovery.
    #[serde(default)]
    pub remote_name: String,
    /// Matrix inclusion filters keyed by dimension.
    #[serde(default)]
    pub matrix: BTreeMap<String, BTreeMap<String, bool>>,
    /// Workspace materialization instructions; `None` runs in an empty directory.
    #[serde(default)]
    pub workspace: Option<WorkspaceSpec>,
}

/// Artifact and cache endpoints injected into a job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeAccess {
    /// Base URL advertised to jobs as `ACTIONS_RUNTIME_URL`.
    pub artifact_url: String,
    /// Base URL advertised to jobs as `ACTIONS_CACHE_URL`.
    pub cache_url: String,
    /// Short-lived signed runtime token for artifact and cache access.
    pub runtime_token: String,
}

/// Result and outputs of a dependency job already completed by another worker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedJob {
    /// Terminal result (`success`, `failure`, `skipped`, `cancelled`).
    pub result: String,
    /// Job outputs map exposed through `needs.<job>.outputs`.
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
}

/// Complete description of one job delivered to a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSpec {
    /// Protocol revision this job was produced with.
    pub protocol_version: u32,
    /// Run that owns the job.
    pub run_id: String,
    /// Scheduler-unique job key within the run.
    pub job_key: String,
    /// Job id as written in the workflow YAML.
    pub job_id: String,
    /// Display name of the job.
    pub job_name: String,
    /// Workflow source path (used for `github.workflow`).
    pub workflow_file: String,
    /// Raw YAML source of the workflow that owns this job.
    pub workflow_source: String,
    /// Triggering event name.
    pub event_name: String,
    /// Raw JSON event payload.
    pub event_json: String,
    /// Run-scoped options and secrets.
    pub options: RunOptions,
    /// Runtime endpoints and token for artifact/cache services.
    #[serde(default)]
    pub runtime: Option<RuntimeAccess>,
    /// Completed dependency results keyed by workflow job id.
    #[serde(default)]
    pub completed_jobs: BTreeMap<String, CompletedJob>,
    /// Required runner labels derived from `runs-on`.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Optional job timeout in milliseconds enforced by the scheduler.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Worker capability report sent during registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRegistration {
    /// Protocol revision spoken by the worker.
    pub protocol_version: u32,
    /// Stable worker identifier chosen by the operator.
    pub worker_id: String,
    /// Worker binary version.
    pub version: String,
    /// Host name reported for diagnostics.
    pub hostname: String,
    /// Operating system label (`linux`, `windows`, `macos`).
    pub os: String,
    /// CPU architecture label (`x86_64`, `aarch64`, ...).
    pub arch: String,
    /// Custom labels matched against `runs-on`.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Platform names (for example `ubuntu-latest`) this worker can serve.
    #[serde(default)]
    pub platforms: Vec<String>,
    /// Maximum concurrent jobs.
    pub capacity: u32,
}

/// Scheduler response to a successful worker registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRegistrationResponse {
    /// Assigned worker id.
    pub worker_id: String,
    /// Token to present as a Bearer credential on later requests.
    pub worker_token: String,
    /// Protocol revision used by the scheduler.
    pub protocol_version: u32,
    /// How often the worker should send heartbeats.
    pub heartbeat_interval_ms: u64,
    /// Default lease lifetime.
    pub lease_ttl_ms: u64,
    /// Maximum long-poll wait for a lease.
    pub poll_timeout_ms: u64,
}

/// Request for one job lease (long-poll when no job is ready).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRequest {
    /// Protocol revision spoken by the worker.
    pub protocol_version: u32,
}

/// Long-poll response; `lease` is `None` when nothing was available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseResponse {
    /// Leased job, when one was assigned.
    pub lease: Option<JobLease>,
}

/// Assignment of one job attempt to a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLease {
    /// Protocol revision.
    pub protocol_version: u32,
    /// Fencing identifier for this lease.
    pub lease_id: String,
    /// Attempt number, starting at 1.
    pub attempt: u32,
    /// Job payload.
    pub job: JobSpec,
    /// Lease expiry in scheduler Unix milliseconds.
    pub lease_expires_unix_ms: u64,
    /// Suggested renew interval in milliseconds.
    pub renew_after_ms: u64,
}

/// Lease renewal request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewRequest {
    /// Protocol revision.
    pub protocol_version: u32,
}

/// Lease renewal response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewResponse {
    /// Whether cancellation was requested for this job.
    pub cancelled: bool,
    /// Refreshed lease expiry in scheduler Unix milliseconds.
    pub lease_expires_unix_ms: u64,
}

/// Worker heartbeat request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatRequest {
    /// Protocol revision.
    pub protocol_version: u32,
}

/// Worker heartbeat response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatResponse {
    /// Leases whose jobs have been cancelled by the scheduler.
    pub cancelled_leases: Vec<String>,
}

/// One structured log record sent from a worker to the scheduler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    /// Monotonic per-attempt sequence number assigned by the worker.
    pub seq: u64,
    /// RFC 3339 event timestamp.
    pub timestamp: String,
    /// Log level name.
    pub level: String,
    /// Human-readable message before scheduler-side masking.
    pub message: String,
    /// Job display name.
    #[serde(default)]
    pub job: Option<String>,
    /// Job id.
    #[serde(default)]
    pub job_id: Option<String>,
    /// Step name.
    #[serde(default)]
    pub step: Option<String>,
    /// Nested composite step identifiers.
    #[serde(default)]
    pub step_id: Vec<String>,
    /// Stage label.
    #[serde(default)]
    pub stage: Option<String>,
    /// Matrix combination.
    #[serde(default)]
    pub matrix: Option<BTreeMap<String, serde_json::Value>>,
    /// Whether this event came from a dry run.
    #[serde(default)]
    pub dryrun: bool,
    /// Whether the message is raw step output.
    #[serde(default)]
    pub raw_output: bool,
    /// Additional structured fields.
    #[serde(default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Batch of log records for one attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogBatch {
    /// Protocol revision.
    pub protocol_version: u32,
    /// Lease that owns the attempt.
    pub lease_id: String,
    /// Ordered records; duplicates are ignored using `seq`.
    pub records: Vec<LogRecord>,
}

/// Acknowledgement of a log batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogBatchResponse {
    /// Number of newly stored records.
    pub accepted: usize,
    /// Highest stored sequence number.
    pub last_seq: u64,
}

/// Terminal result of a job attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobResultKind {
    /// All matrix members succeeded.
    Success,
    /// At least one matrix member failed or setup failed.
    Failure,
    /// The job was skipped by its `if` condition.
    Skipped,
    /// The job was cancelled before completion.
    Cancelled,
}

impl JobResultKind {
    /// Returns the lowercase result name persisted in state and logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Job completion report sent by a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCompletion {
    /// Protocol revision.
    pub protocol_version: u32,
    /// Lease being completed.
    pub lease_id: String,
    /// Terminal result.
    pub result: JobResultKind,
    /// Outputs published by the job.
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
    /// Optional diagnostic message for failures.
    #[serde(default)]
    pub message: Option<String>,
}

/// Newline-delimited JSON frame used by `act-worker --stdio` over SSH.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StdioMessage {
    /// Worker handshake sent before job output.
    Hello {
        /// Protocol revision spoken by the worker.
        protocol_version: u32,
        /// Worker identifier or job key.
        worker_id: String,
    },
    /// Scheduler assignment containing one job lease.
    Lease {
        /// Job lease to execute.
        lease: Box<JobLease>,
    },
    /// One structured log record produced by the worker.
    Log {
        /// Log record payload.
        record: Box<LogRecord>,
    },
    /// Scheduler request to cancel the running attempt.
    Cancel,
    /// Terminal completion report produced after all log frames.
    Completion {
        /// Completion payload.
        completion: Box<JobCompletion>,
    },
    /// Protocol or worker error before completion.
    Error {
        /// Human-readable error message.
        message: String,
    },
}
impl StdioMessage {
    /// Decodes one newline-delimited JSON frame.
    ///
    /// # Errors
    ///
    /// Returns `serde_json::Error` when the line is not a valid frame.
    pub fn from_line(line: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(line.trim())
    }

    /// Encodes this frame as one JSON line including a trailing newline.
    ///
    /// # Errors
    ///
    /// Returns `serde_json::Error` when serialization fails.
    pub fn to_line(&self) -> Result<String, serde_json::Error> {
        let mut line = serde_json::to_string(self)?;
        line.push('\n');
        Ok(line)
    }
}
/// Submission request accepted by the scheduler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitRunRequest {
    /// Protocol revision.
    pub protocol_version: u32,
    /// Triggering event name.
    pub event_name: String,
    /// Raw event payload JSON; `{}` when absent.
    #[serde(default)]
    pub event_json: String,
    /// Workflow files available for planning.
    pub workflows: Vec<WorkflowFile>,
    /// Run-scoped options, secrets, and workspace source.
    #[serde(default)]
    pub options: RunOptions,
}

/// Submission acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitRunResponse {
    /// Assigned run id.
    pub run_id: String,
    /// Number of planned jobs.
    pub job_count: usize,
}

/// Lifecycle state of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Jobs have not all reached a terminal state.
    InProgress,
    /// Every job succeeded or was skipped.
    Success,
    /// At least one job failed.
    Failure,
    /// The run was cancelled.
    Cancelled,
}

/// Lifecycle state of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// Waiting for a matching worker or for earlier stages.
    Pending,
    /// Leased to a worker and executing.
    Leased,
    /// Completed successfully.
    Success,
    /// Completed with a failure.
    Failure,
    /// Skipped by its `if` condition.
    Skipped,
    /// Cancelled by the user or scheduler.
    Cancelled,
}

impl JobState {
    /// Returns true when the job will not transition again.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Success | Self::Failure | Self::Skipped | Self::Cancelled
        )
    }
}

/// Job summary returned by the run status endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobStatusView {
    /// Scheduler-unique job key.
    pub job_key: String,
    /// Workflow job id.
    pub job_id: String,
    /// Job display name.
    pub job_name: String,
    /// Stage index in the dependency plan.
    pub stage: usize,
    /// Current job state.
    pub state: JobState,
    /// Number of attempts started.
    pub attempt: u32,
    /// Worker that holds or held the lease.
    #[serde(default)]
    pub worker_id: Option<String>,
    /// Required labels.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Outputs published on success.
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
    /// Failure diagnostic when present.
    #[serde(default)]
    pub message: Option<String>,
}

/// Run status returned by `GET /api/v1/runs/{run_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStatusResponse {
    /// Run id.
    pub run_id: String,
    /// Aggregate run state.
    pub state: RunState,
    /// Jobs ordered by stage and job key.
    pub jobs: Vec<JobStatusView>,
}

/// Captured logs returned by `GET /api/v1/runs/{run_id}/logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLogsResponse {
    /// Newline-delimited JSON log records.
    pub logs: String,
}

/// Generic error body returned by scheduler endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// Human-readable error description.
    pub error: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdio_messages_round_trip_newline_json() {
        let message = StdioMessage::Cancel;
        let line = message.to_line().expect("encode");
        assert!(line.ends_with('\n'));
        assert_eq!(StdioMessage::from_line(&line).expect("decode"), message);
        let error = StdioMessage::Error {
            message: "boom".to_owned(),
        };
        let line = error.to_line().expect("encode");
        assert_eq!(StdioMessage::from_line(&line).expect("decode"), error);
    }
    #[test]
    fn version_check_accepts_current_and_rejects_other() {
        assert!(ensure_version(PROTOCOL_VERSION).is_ok());
        let error = ensure_version(PROTOCOL_VERSION + 1).expect_err("mismatch");
        assert_eq!(error.found, PROTOCOL_VERSION + 1);
        assert_eq!(error.supported, PROTOCOL_VERSION);
    }

    #[test]
    fn job_spec_round_trips_json() {
        let spec = JobSpec {
            protocol_version: PROTOCOL_VERSION,
            run_id: "run-1".to_owned(),
            job_key: "job-1".to_owned(),
            job_id: "build".to_owned(),
            job_name: "Build".to_owned(),
            workflow_file: "ci.yml".to_owned(),
            workflow_source: "on: push\njobs:\n  build:\n    runs-on: linux\n    steps: []\n"
                .to_owned(),
            event_name: "push".to_owned(),
            event_json: "{}".to_owned(),
            options: RunOptions {
                workspace: Some(WorkspaceSpec::Git {
                    url: "https://example.invalid/repo.git".to_owned(),
                    sha: "abc123".to_owned(),
                    ref_name: String::new(),
                    token: String::new(),
                }),
                ..RunOptions::default()
            },
            runtime: Some(RuntimeAccess {
                artifact_url: "http://127.0.0.1:9000/".to_owned(),
                cache_url: "http://127.0.0.1:9001/".to_owned(),
                runtime_token: "token".to_owned(),
            }),
            completed_jobs: BTreeMap::from([(
                "test".to_owned(),
                CompletedJob {
                    result: "success".to_owned(),
                    outputs: BTreeMap::from([("version".to_owned(), "1".to_owned())]),
                },
            )]),
            labels: vec!["linux".to_owned()],
            timeout_ms: Some(60_000),
        };
        let json = serde_json::to_string(&spec).expect("serialize");
        let decoded: JobSpec = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, spec);
    }

    #[test]
    fn workspace_spec_uses_kind_tag() {
        let spec = WorkspaceSpec::LocalPath {
            path: "/tmp/repo".to_owned(),
        };
        let value = serde_json::to_value(&spec).expect("serialize");
        assert_eq!(value["kind"], "local_path");
        let decoded: WorkspaceSpec = serde_json::from_value(value).expect("deserialize");
        assert_eq!(decoded, spec);
    }
}
