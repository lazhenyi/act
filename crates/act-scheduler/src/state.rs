//! In-memory scheduling state and its sanitized persistence snapshot.
//!
//! Secrets and workflow payloads are never written to disk; a restart marks
//! unfinished jobs as failed instead of resuming them without sensitive data.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use act_protocol::{
    CompletedJob, JobCompletion, JobLease, JobResultKind, JobSpec, JobState, JobStatusView,
    LogRecord, PROTOCOL_VERSION, RunLogsResponse, RunOptions, RunState, RunStatusResponse,
    WorkerRegistration,
};
use act_workflow::{WorkflowPlanner, parse_workflow};
use serde::{Deserialize, Serialize};

use crate::services::SharedRuntimeAccess;

/// Compares two bearer tokens without short-circuiting on the first mismatch.
pub(crate) fn tokens_match(provided: &str, expected: &str) -> bool {
    let provided = provided.as_bytes();
    let expected = expected.as_bytes();
    let mut diff = provided.len() ^ expected.len();
    let len = provided.len().max(expected.len());
    for index in 0..len {
        let left = provided.get(index).copied().unwrap_or(0);
        let right = expected.get(index).copied().unwrap_or(0);
        diff |= usize::from(left ^ right);
    }
    diff == 0
}

/// Current Unix time in milliseconds.
pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

/// Internal errors from lease operations, mapped to HTTP statuses by the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LeaseOpError {
    /// Unknown lease id.
    NotFound,
    /// Worker does not own the lease.
    Forbidden,
    /// Lease is no longer active for the requested operation.
    Conflict(String),
}

/// One scheduled job inside a run.
#[derive(Debug, Clone)]
pub(crate) struct JobRecord {
    pub job_key: String,
    pub job_id: String,
    pub job_name: String,
    pub stage: usize,
    /// Workflow job ids this job depends on, scoped to `workflow_file`.
    pub needs: Vec<String>,
    pub workflow_file: String,
    pub workflow_source: String,
    pub labels: Vec<String>,
    pub state: JobState,
    pub attempt: u32,
    pub worker_id: Option<String>,
    pub lease_id: Option<String>,
    pub lease_expires_unix_ms: u64,
    pub outputs: BTreeMap<String, String>,
    pub message: Option<String>,
    pub last_log_seq: u64,
    /// Per-combination matrix filter sent to the worker so exactly one
    /// matrix member is executed for this scheduled job.
    pub matrix_filter: BTreeMap<String, BTreeMap<String, bool>>,
    /// Resolved cloud target when the job must run through a cloud/SSH executor.
    pub cloud_target: Option<act_cloud::ResolvedJobTarget>,
}

impl JobRecord {
    fn status_view(&self) -> JobStatusView {
        JobStatusView {
            job_key: self.job_key.clone(),
            job_id: self.job_id.clone(),
            job_name: self.job_name.clone(),
            stage: self.stage,
            state: self.state,
            attempt: self.attempt,
            worker_id: self.worker_id.clone(),
            labels: self.labels.clone(),
            outputs: self.outputs.clone(),
            message: self.message.clone(),
        }
    }
}

/// One submitted run.
#[derive(Debug, Clone)]
pub(crate) struct RunRecord {
    pub run_id: String,
    pub event_name: String,
    pub event_json: String,
    pub options: RunOptions,
    pub cancelled: bool,
    pub state: RunState,
    pub jobs: Vec<JobRecord>,
}

impl RunRecord {
    fn job_mut(&mut self, job_key: &str) -> Option<&mut JobRecord> {
        self.jobs.iter_mut().find(|job| job.job_key == job_key)
    }

    fn recompute_state(&mut self) {
        if self.cancelled {
            self.state = RunState::Cancelled;
            return;
        }
        if self.jobs.iter().any(|job| !job.state.is_terminal()) {
            self.state = RunState::InProgress;
            return;
        }
        if self.jobs.iter().any(|job| job.state == JobState::Failure) {
            self.state = RunState::Failure;
        } else if self.jobs.iter().any(|job| job.state == JobState::Cancelled) {
            self.state = RunState::Cancelled;
        } else {
            self.state = RunState::Success;
        }
    }
}

/// One registered worker.
#[derive(Debug, Clone)]
pub(crate) struct WorkerRecord {
    pub os: String,
    pub arch: String,
    pub labels: Vec<String>,
    pub platforms: Vec<String>,
    pub capacity: u32,
    pub active_leases: BTreeSet<String>,
}

impl WorkerRecord {
    fn matches(&self, required: &[String]) -> bool {
        let mut capability: BTreeSet<String> = BTreeSet::new();
        capability.insert(self.os.to_ascii_lowercase());
        capability.insert(self.arch.to_ascii_lowercase());
        for label in &self.labels {
            capability.insert(label.to_ascii_lowercase());
        }
        for platform in &self.platforms {
            capability.insert(platform.to_ascii_lowercase());
        }
        required
            .iter()
            .all(|label| capability.contains(&label.to_ascii_lowercase()))
    }
}

/// Scheduler runtime configuration that affects lease timing.
#[derive(Debug, Clone)]
pub(crate) struct Timing {
    pub lease_ttl_ms: u64,
    pub lease_renew_ms: u64,
    pub max_attempts: u32,
}

/// Complete scheduler state.
#[derive(Debug)]
pub(crate) struct SchedulerState {
    pub runs: BTreeMap<String, RunRecord>,
    pub workers: BTreeMap<String, WorkerRecord>,
    pub tokens: BTreeMap<String, String>,
    pub leases: BTreeMap<String, (String, String)>,
    pub next_run: u64,
    pub next_job: u64,
    pub next_lease: u64,
    pub instance_id: String,
}

/// Sanitized persisted job record.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedJob {
    job_key: String,
    job_id: String,
    job_name: String,
    stage: usize,
    #[serde(default)]
    needs: Vec<String>,
    workflow_file: String,
    labels: Vec<String>,
    state: JobState,
    attempt: u32,
    worker_id: Option<String>,
    outputs: BTreeMap<String, String>,
    message: Option<String>,
}

/// Sanitized persisted run record.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedRun {
    run_id: String,
    event_name: String,
    state: RunState,
    jobs: Vec<PersistedJob>,
}

/// Persisted snapshot containing no secrets, options, or workflow source.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedState {
    next_run: u64,
    runs: Vec<PersistedRun>,
}

/// Immutable, already-sanitized persistence snapshot detached from live state.
///
/// Callers build it while holding the scheduler state lock, then release the
/// lock before calling [`StateSnapshot::save`], so neither JSON serialization
/// nor file I/O blocks request handling.
#[derive(Debug, Clone)]
pub(crate) struct StateSnapshot {
    persisted: PersistedState,
}

impl StateSnapshot {
    /// Writes the snapshot atomically to `state.json` under `state_dir`.
    pub fn save(&self, state_dir: Option<&Path>) -> Result<(), String> {
        let Some(dir) = state_dir else {
            return Ok(());
        };
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("create {}: {error}", dir.display()))?;
        let path = dir.join("state.json");
        let temp = dir.join("state.json.tmp");
        let contents = serde_json::to_string_pretty(&self.persisted)
            .map_err(|error| format!("serialize state: {error}"))?;
        std::fs::write(&temp, contents)
            .map_err(|error| format!("write {}: {error}", temp.display()))?;
        std::fs::rename(&temp, &path)
            .map_err(|error| format!("rename {}: {error}", path.display()))?;
        Ok(())
    }
}

/// Result of accepting a log batch.
pub(crate) struct LogBatchOutcome {
    pub accepted: Vec<LogRecord>,
    pub last_seq: u64,
    pub log_path: PathBuf,
}

impl SchedulerState {
    pub fn new(instance_id: String) -> Self {
        Self {
            runs: BTreeMap::new(),
            workers: BTreeMap::new(),
            tokens: BTreeMap::new(),
            leases: BTreeMap::new(),
            next_run: 1,
            next_job: 1,
            next_lease: 1,
            instance_id,
        }
    }

    /// Loads a sanitized snapshot, marking unfinished jobs failed.
    pub fn load(state_dir: Option<&Path>) -> Result<Self, String> {
        let mut state = Self::new(random_id());
        let Some(dir) = state_dir else {
            return Ok(state);
        };
        let path = dir.join("state.json");
        let contents = match std::fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(state),
            Err(error) => return Err(format!("read {}: {error}", path.display())),
        };
        let persisted: PersistedState =
            serde_json::from_str(&contents).map_err(|error| format!("parse state: {error}"))?;
        state.next_run = persisted.next_run.max(1);
        for run in persisted.runs {
            let mut record = RunRecord {
                run_id: run.run_id,
                event_name: run.event_name,
                event_json: "{}".to_owned(),
                options: RunOptions::default(),
                cancelled: run.state == RunState::Cancelled,
                state: run.state,
                jobs: Vec::new(),
            };
            for job in run.jobs {
                let interrupted = !job.state.is_terminal();
                record.jobs.push(JobRecord {
                    job_key: job.job_key,
                    job_id: job.job_id,
                    job_name: job.job_name,
                    stage: job.stage,
                    needs: job.needs,
                    workflow_file: job.workflow_file,
                    workflow_source: String::new(),
                    labels: job.labels,
                    state: if interrupted {
                        JobState::Failure
                    } else {
                        job.state
                    },
                    attempt: job.attempt,
                    worker_id: job.worker_id,
                    lease_id: None,
                    lease_expires_unix_ms: 0,
                    outputs: job.outputs,
                    message: if interrupted {
                        Some("scheduler restarted before job completed".to_owned())
                    } else {
                        job.message
                    },
                    last_log_seq: 0,
                    matrix_filter: BTreeMap::new(),
                    cloud_target: None,
                });
            }
            record.recompute_state();
            if let Ok(id) = record.run_id.parse::<u64>()
                && id >= state.next_run
            {
                state.next_run = id + 1;
            }
            state.runs.insert(record.run_id.clone(), record);
        }
        Ok(state)
    }

    /// Builds a sanitized persistence snapshot without touching the filesystem.
    pub fn snapshot(&self) -> StateSnapshot {
        // Defense in depth: every persisted string is masked with the owning
        // run's secrets, even if an in-memory record somehow holds a raw value.
        StateSnapshot {
            persisted: PersistedState {
                next_run: self.next_run,
                runs: self
                    .runs
                    .values()
                    .map(|run| {
                        let secrets = run_secret_values(&run.options);
                        let mask = |value: &str| mask_secret(value, &secrets);
                        PersistedRun {
                            run_id: run.run_id.clone(),
                            event_name: mask(&run.event_name),
                            state: run.state,
                            jobs: run
                                .jobs
                                .iter()
                                .map(|job| PersistedJob {
                                    job_key: job.job_key.clone(),
                                    job_id: mask(&job.job_id),
                                    job_name: mask(&job.job_name),
                                    stage: job.stage,
                                    needs: job.needs.iter().map(|need| mask(need)).collect(),
                                    workflow_file: mask(&job.workflow_file),
                                    labels: job.labels.iter().map(|label| mask(label)).collect(),
                                    state: job.state,
                                    attempt: job.attempt,
                                    worker_id: job.worker_id.as_deref().map(mask),
                                    outputs: mask_outputs(&job.outputs, &secrets),
                                    message: job.message.as_deref().map(mask),
                                })
                                .collect(),
                        }
                    })
                    .collect(),
            },
        }
    }

    /// Writes a sanitized snapshot atomically.
    // Callers on the request path snapshot under the lock and persist after
    // releasing it; this convenience wrapper remains for tests and tooling.
    #[allow(dead_code)]
    pub fn save(&self, state_dir: Option<&Path>) -> Result<(), String> {
        self.snapshot().save(state_dir)
    }

    /// Registers or updates a worker and returns its token.
    pub fn register_worker(
        &mut self,
        registration: &WorkerRegistration,
        token: String,
    ) -> WorkerRecord {
        let record = WorkerRecord {
            os: registration.os.clone(),
            arch: registration.arch.clone(),
            labels: registration.labels.clone(),
            platforms: registration.platforms.clone(),
            capacity: registration.capacity.max(1),
            active_leases: BTreeSet::new(),
        };
        if let Some(existing) = self.workers.get(&registration.worker_id) {
            for lease in &existing.active_leases {
                self.leases.remove(lease);
            }
        }
        self.tokens.insert(token, registration.worker_id.clone());
        self.workers
            .insert(registration.worker_id.clone(), record.clone());
        record
    }

    /// Looks up the worker id owning a bearer token.
    pub fn worker_for_token(&self, token: &str) -> Option<&str> {
        self.tokens
            .iter()
            .find(|(candidate, _)| tokens_match(token, candidate))
            .map(|(_, worker_id)| worker_id.as_str())
    }

    /// Expires leases whose deadline passed.
    pub fn expire_leases(&mut self, now: u64, timing: &Timing) -> bool {
        let mut changed = false;
        let lease_ids: Vec<String> = self.leases.keys().cloned().collect();
        for lease_id in lease_ids {
            let Some((run_id, job_key)) = self.leases.get(&lease_id).cloned() else {
                continue;
            };
            let Some(run) = self.runs.get_mut(&run_id) else {
                self.leases.remove(&lease_id);
                continue;
            };
            let cancelled_run = run.cancelled;
            let Some(job) = run.job_mut(&job_key) else {
                self.leases.remove(&lease_id);
                continue;
            };
            if job.lease_expires_unix_ms > now {
                continue;
            }
            changed = true;
            self.leases.remove(&lease_id);
            let departed_worker = job.worker_id.clone();
            job.lease_id = None;
            job.lease_expires_unix_ms = 0;
            if cancelled_run {
                job.state = JobState::Cancelled;
            } else if job.attempt >= timing.max_attempts {
                job.state = JobState::Failure;
                job.message = Some(format!(
                    "lease expired after {} attempts",
                    timing.max_attempts
                ));
            } else {
                job.state = JobState::Pending;
                job.worker_id = None;
            }
            if let Some(worker_id) = departed_worker
                && let Some(worker) = self.workers.get_mut(&worker_id)
            {
                worker.active_leases.remove(&lease_id);
            }
            run.recompute_state();
        }
        changed
    }

    /// Assigns the next ready job to `worker_id`, if one is available.
    pub fn try_lease(
        &mut self,
        worker_id: &str,
        timing: &Timing,
        runtime: Option<&SharedRuntimeAccess>,
        now: u64,
    ) -> Option<JobLease> {
        let capacity = self.workers.get(worker_id)?.capacity as usize;
        let active = self.workers.get(worker_id)?.active_leases.len();
        if active >= capacity {
            return None;
        }
        let worker = self.workers.get(worker_id)?.clone();
        let mut selected: Option<(String, String)> = None;
        for (run_id, run) in &self.runs {
            if run.state != RunState::InProgress {
                continue;
            }
            for job in &run.jobs {
                if job.state != JobState::Pending {
                    continue;
                }
                if !dependencies_terminal(run, job) {
                    continue;
                }
                if job.cloud_target.is_some() {
                    continue;
                }
                if !worker.matches(&job.labels) {
                    continue;
                }
                selected = Some((run_id.clone(), job.job_key.clone()));
                break;
            }
            if selected.is_some() {
                break;
            }
        }
        let (run_id, job_key) = selected?;
        let lease_id = format!("lease-{}-{}", self.instance_id, self.next_lease);
        self.next_lease += 1;
        let attempt;
        let completed_jobs;
        let spec;
        {
            let run = self.runs.get(&run_id)?;
            let job = run.jobs.iter().find(|job| job.job_key == job_key)?;
            attempt = job.attempt + 1;
            let mut completed: BTreeMap<String, CompletedJob> = BTreeMap::new();
            for other in &run.jobs {
                if !other.state.is_terminal() {
                    continue;
                }
                let entry = completed.entry(other.job_id.clone()).or_default();
                entry.result = merge_completed_result(&entry.result, state_result(other.state));
                for (key, value) in &other.outputs {
                    entry.outputs.insert(key.clone(), value.clone());
                }
            }
            completed_jobs = completed;
            let mut options = run.options.clone();
            options.matrix = job.matrix_filter.clone();
            spec = JobSpec {
                protocol_version: PROTOCOL_VERSION,
                run_id: run.run_id.clone(),
                job_key: job.job_key.clone(),
                job_id: job.job_id.clone(),
                job_name: job.job_name.clone(),
                workflow_file: job.workflow_file.clone(),
                workflow_source: job.workflow_source.clone(),
                event_name: run.event_name.clone(),
                event_json: if run.event_json.is_empty() {
                    "{}".to_owned()
                } else {
                    run.event_json.clone()
                },
                options,
                runtime: runtime.map(|access| access.for_run(&run_id, now)),
                completed_jobs,
                labels: job.labels.clone(),
                timeout_ms: None,
            };
        }
        let expires = now + timing.lease_ttl_ms;
        {
            let run = self.runs.get_mut(&run_id)?;
            let job = run.job_mut(&job_key)?;
            job.state = JobState::Leased;
            job.attempt = attempt;
            job.worker_id = Some(worker_id.to_owned());
            job.lease_id = Some(lease_id.clone());
            job.lease_expires_unix_ms = expires;
        }
        if let Some(worker) = self.workers.get_mut(worker_id) {
            worker.active_leases.insert(lease_id.clone());
        }
        self.leases.insert(lease_id.clone(), (run_id, job_key));
        Some(JobLease {
            protocol_version: PROTOCOL_VERSION,
            lease_id,
            attempt,
            job: spec,
            lease_expires_unix_ms: expires,
            renew_after_ms: timing.lease_renew_ms.min(timing.lease_ttl_ms / 2).max(50),
        })
    }

    /// Renews an active lease owned by `worker_id`.
    pub fn renew_lease(
        &mut self,
        worker_id: &str,
        lease_id: &str,
        timing: &Timing,
        now: u64,
    ) -> Result<(bool, u64), LeaseOpError> {
        let (run_id, job_key) = self
            .leases
            .get(lease_id)
            .cloned()
            .ok_or(LeaseOpError::NotFound)?;
        let run = self.runs.get_mut(&run_id).ok_or(LeaseOpError::NotFound)?;
        let cancelled_run = run.cancelled;
        let job = run.job_mut(&job_key).ok_or(LeaseOpError::NotFound)?;
        if job.worker_id.as_deref() != Some(worker_id) {
            return Err(LeaseOpError::Forbidden);
        }
        if job.state != JobState::Leased || job.lease_id.as_deref() != Some(lease_id) {
            return Err(LeaseOpError::Conflict(
                "lease is no longer active".to_owned(),
            ));
        }
        if job.lease_expires_unix_ms <= now {
            return Err(LeaseOpError::Conflict("lease expired".to_owned()));
        }
        let expires = now + timing.lease_ttl_ms;
        job.lease_expires_unix_ms = expires;
        Ok((cancelled_run, expires))
    }

    /// Returns active lease ids for a cancelled run owned by `worker_id`.
    pub fn cancelled_leases_for(&self, worker_id: &str) -> Vec<String> {
        let Some(worker) = self.workers.get(worker_id) else {
            return Vec::new();
        };
        let mut result = Vec::new();
        for lease_id in &worker.active_leases {
            if let Some((run_id, _)) = self.leases.get(lease_id)
                && let Some(run) = self.runs.get(run_id)
                && run.cancelled
            {
                result.push(lease_id.clone());
            }
        }
        result
    }

    /// Validates a lease for logging and returns (run_id, job_key).
    pub fn lease_target(
        &self,
        worker_id: &str,
        lease_id: &str,
    ) -> Result<(String, String), LeaseOpError> {
        let (run_id, job_key) = self
            .leases
            .get(lease_id)
            .cloned()
            .ok_or(LeaseOpError::NotFound)?;
        let run = self.runs.get(&run_id).ok_or(LeaseOpError::NotFound)?;
        let job = run
            .jobs
            .iter()
            .find(|job| job.job_key == job_key)
            .ok_or(LeaseOpError::NotFound)?;
        if job.worker_id.as_deref() != Some(worker_id) {
            return Err(LeaseOpError::Forbidden);
        }
        if job.state != JobState::Leased || job.lease_id.as_deref() != Some(lease_id) {
            return Err(LeaseOpError::Conflict(
                "lease is no longer active".to_owned(),
            ));
        }
        Ok((run_id, job_key))
    }

    /// Masks, filters, and records one log batch.
    pub fn accept_log_batch(
        &mut self,
        worker_id: &str,
        lease_id: &str,
        records: Vec<LogRecord>,
        logs_dir: &Path,
    ) -> Result<LogBatchOutcome, LeaseOpError> {
        let (run_id, job_key) = self.lease_target(worker_id, lease_id)?;
        let run = self.runs.get_mut(&run_id).ok_or(LeaseOpError::NotFound)?;
        let secret_values = run_secret_values(&run.options);
        let job = run.job_mut(&job_key).ok_or(LeaseOpError::NotFound)?;
        let mut accepted = Vec::new();
        for mut record in records {
            if record.seq <= job.last_log_seq {
                continue;
            }
            mask_record(&mut record, &secret_values);
            job.last_log_seq = record.seq;
            accepted.push(record);
        }
        let log_path = logs_dir
            .join(&run_id)
            .join(format!("{}-attempt-{}.jsonl", job_key, job.attempt));
        Ok(LogBatchOutcome {
            last_seq: job.last_log_seq,
            accepted,
            log_path,
        })
    }

    /// Completes an active lease.
    pub fn complete_lease(
        &mut self,
        worker_id: &str,
        lease_id: &str,
        completion: &JobCompletion,
    ) -> Result<(), LeaseOpError> {
        let (run_id, job_key) = self
            .leases
            .get(lease_id)
            .cloned()
            .ok_or(LeaseOpError::NotFound)?;
        let run = self.runs.get_mut(&run_id).ok_or(LeaseOpError::NotFound)?;
        let secrets = run_secret_values(&run.options);
        let job = run.job_mut(&job_key).ok_or(LeaseOpError::NotFound)?;
        if job.worker_id.as_deref() != Some(worker_id) {
            return Err(LeaseOpError::Forbidden);
        }
        if job.state != JobState::Leased || job.lease_id.as_deref() != Some(lease_id) {
            return Err(LeaseOpError::Conflict(
                "lease already completed or expired".to_owned(),
            ));
        }
        job.state = match completion.result {
            JobResultKind::Success => JobState::Success,
            JobResultKind::Failure => JobState::Failure,
            JobResultKind::Skipped => JobState::Skipped,
            JobResultKind::Cancelled => JobState::Cancelled,
        };
        job.outputs = mask_outputs(&completion.outputs, &secrets);
        job.message = completion
            .message
            .as_deref()
            .map(|message| mask_secret(message, &secrets));
        job.lease_id = None;
        job.lease_expires_unix_ms = 0;
        self.leases.remove(lease_id);
        if let Some(worker) = self.workers.get_mut(worker_id) {
            worker.active_leases.remove(lease_id);
        }
        let cancelled = run.cancelled;
        if cancelled {
            run.state = RunState::Cancelled;
        } else {
            run.recompute_state();
        }
        Ok(())
    }

    /// Cancels a run and all pending jobs.
    pub fn cancel_run(&mut self, run_id: &str) -> Result<RunStatusResponse, LeaseOpError> {
        let run = self.runs.get_mut(run_id).ok_or(LeaseOpError::NotFound)?;
        run.cancelled = true;
        for job in &mut run.jobs {
            if job.state == JobState::Pending {
                job.state = JobState::Cancelled;
            }
        }
        run.state = RunState::Cancelled;
        Ok(run_status(run))
    }

    /// Builds the status response for one run.
    pub fn run_status(&self, run_id: &str) -> Result<RunStatusResponse, LeaseOpError> {
        let run = self.runs.get(run_id).ok_or(LeaseOpError::NotFound)?;
        Ok(run_status(run))
    }

    /// Collects newline-delimited JSON logs for a run.
    pub fn run_logs(&self, run_id: &str, logs_dir: &Path) -> Result<RunLogsResponse, LeaseOpError> {
        self.runs.get(run_id).ok_or(LeaseOpError::NotFound)?;
        let dir = logs_dir.join(run_id);
        let mut logs = String::new();
        let mut entries: Vec<PathBuf> = match std::fs::read_dir(&dir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect(),
            Err(_) => Vec::new(),
        };
        entries.sort();
        for path in entries {
            if let Ok(contents) = std::fs::read_to_string(path) {
                logs.push_str(&contents);
                if !logs.ends_with('\n') && !logs.is_empty() {
                    logs.push('\n');
                }
            }
        }
        Ok(RunLogsResponse { logs })
    }

    /// Returns the jobs that must run before finalizing a run.
    pub fn submit_run(
        &mut self,
        event_name: String,
        event_json: String,
        workflows: Vec<act_protocol::WorkflowFile>,
        options: RunOptions,
    ) -> Result<(String, usize), String> {
        self.submit_run_with_config(event_name, event_json, workflows, options, None)
    }

    /// Plans and stores a run, resolving cloud `runs-on` mappings when a
    /// runner configuration is supplied.
    ///
    /// # Errors
    ///
    /// Returns an error when the workflow is invalid or a cloud label is not
    /// supported by the configured provider profiles.
    pub fn submit_run_with_config(
        &mut self,
        event_name: String,
        event_json: String,
        workflows: Vec<act_protocol::WorkflowFile>,
        options: RunOptions,
        runner_config: Option<&act_cloud::RunnerConfig>,
    ) -> Result<(String, usize), String> {
        let mut parsed = Vec::new();
        let mut sources: BTreeMap<String, String> = BTreeMap::new();
        for file in &workflows {
            let mut workflow = parse_workflow(&file.content, false)
                .map_err(|error| format!("invalid workflow {}: {error}", file.path))?;
            workflow.file.clone_from(&file.path);
            if workflow.name.is_empty() {
                workflow.name.clone_from(&file.path);
            }
            workflow
                .validate_job_names()
                .map_err(|error| format!("invalid workflow {}: {error}", file.path))?;
            sources.insert(file.path.clone(), file.content.clone());
            parsed.push(workflow);
        }
        let planner = WorkflowPlanner::new(parsed);
        let (plan, planner_error) = if event_name.is_empty() {
            planner.plan_all()
        } else {
            planner.plan_event(&event_name)
        };
        if let Some(error) = planner_error {
            return Err(error.to_string());
        }
        if plan.stages.is_empty() {
            return Err(format!("no jobs matched event {event_name:?}"));
        }
        let run_id = self.next_run.to_string();
        self.next_run += 1;
        let expression_config = expression_config(&options, &event_name);
        let mut jobs = Vec::new();
        for (stage_index, stage) in plan.stages.iter().enumerate() {
            for run in &stage.runs {
                let workflow_file = run.workflow.file.clone();
                let workflow_source = sources.get(&workflow_file).cloned().unwrap_or_default();
                let raw_labels = run.job().map(|job| job.runs_on()).unwrap_or_default();
                let base_name = run.name();
                let mut job = run.job().map(|job| job.into_owned()).unwrap_or_default();
                let needs = job.needs();
                let raw_combos = match job.matrixes() {
                    Ok(combos) if !combos.is_empty() => combos,
                    _ => vec![BTreeMap::new()],
                };
                let selected = act_runner::select_matrixes(&raw_combos, &options.matrix);
                let fallback = vec![BTreeMap::new()];
                let combos: Vec<BTreeMap<String, act_workflow::RawValue>> = if selected.is_empty() {
                    fallback
                } else {
                    selected
                };
                for combo in combos {
                    let job_key = format!("job-{}", self.next_job);
                    self.next_job += 1;
                    let labels = act_runner::evaluate_runs_on_labels(
                        &expression_config,
                        &run.workflow,
                        &run.job_id,
                        &combo,
                        &event_json,
                    );
                    let labels = if labels.is_empty() {
                        raw_labels.clone()
                    } else {
                        labels
                    };
                    let cloud_target = match runner_config {
                        Some(config) => config
                            .resolve_labels(&labels)
                            .map_err(|error| error.to_string())?,
                        None => None,
                    };
                    let matrix_filter: BTreeMap<String, BTreeMap<String, bool>> = combo
                        .iter()
                        .map(|(key, value)| {
                            (
                                key.clone(),
                                BTreeMap::from([(act_runner::matrix_filter_key(value), true)]),
                            )
                        })
                        .collect();
                    let combo_label = combo
                        .iter()
                        .map(|(key, value)| {
                            format!("{key}={}", act_runner::matrix_filter_key(value))
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    let job_name = if combo_label.is_empty() {
                        base_name.clone()
                    } else {
                        format!("{base_name} ({combo_label})")
                    };
                    jobs.push(JobRecord {
                        job_key,
                        job_id: run.job_id.clone(),
                        job_name,
                        stage: stage_index,
                        needs: needs.clone(),
                        workflow_file: workflow_file.clone(),
                        workflow_source: workflow_source.clone(),
                        labels,
                        state: JobState::Pending,
                        attempt: 0,
                        worker_id: None,
                        lease_id: None,
                        lease_expires_unix_ms: 0,
                        outputs: BTreeMap::new(),
                        message: None,
                        last_log_seq: 0,
                        matrix_filter,
                        cloud_target,
                    });
                }
            }
        }
        let count = jobs.len();
        let record = RunRecord {
            run_id: run_id.clone(),
            event_name,
            event_json,
            options,
            cancelled: false,
            state: RunState::InProgress,
            jobs,
        };
        self.runs.insert(run_id.clone(), record);
        Ok((run_id, count))
    }
}

/// Returns whether every dependency of `job` is terminal.
///
/// Each entry in [`JobRecord::needs`] is a workflow job id scoped to the same
/// workflow file. A depended-on workflow job may be expanded into several
/// matrix jobs, so all matching jobs in the run must be terminal before
/// dependents become ready. Jobs with no `needs` are ready immediately.
pub(crate) fn dependencies_terminal(run: &RunRecord, job: &JobRecord) -> bool {
    job.needs.iter().all(|need| {
        run.jobs
            .iter()
            .filter(|other| other.workflow_file == job.workflow_file && other.job_id == *need)
            .all(|other| other.state.is_terminal())
    })
}

/// Collects every secret value that must be redacted for a run.
fn run_secret_values(options: &RunOptions) -> Vec<String> {
    let mut values: Vec<String> = options
        .secrets
        .values()
        .chain(
            options
                .environment_secrets
                .values()
                .flat_map(BTreeMap::values),
        )
        .cloned()
        .collect();
    for extra in [
        &options.token,
        &options.replace_ghe_action_token_with_github_com,
    ] {
        if !extra.is_empty() {
            values.push(extra.clone());
        }
    }
    values
}
/// Masks secret occurrences in one string.
fn mask_secret(value: &str, secrets: &[String]) -> String {
    act_core::mask::mask_values(value, secrets, &[])
}
/// Masks secret occurrences in job output values, keeping keys intact.
fn mask_outputs(
    outputs: &BTreeMap<String, String>,
    secrets: &[String],
) -> BTreeMap<String, String> {
    outputs
        .iter()
        .map(|(key, value)| (key.clone(), mask_secret(value, secrets)))
        .collect()
}
fn mask_record(record: &mut LogRecord, secrets: &[String]) {
    let mask = |value: &str| mask_secret(value, secrets);
    record.message = mask(&record.message);
    record.job = record.job.as_deref().map(mask);
    record.job_id = record.job_id.as_deref().map(mask);
    record.step = record.step.as_deref().map(mask);
    record.step_id = record.step_id.iter().map(|value| mask(value)).collect();
    record.stage = record.stage.as_deref().map(mask);
    if let Some(matrix) = record.matrix.as_mut() {
        for value in matrix.values_mut() {
            act_core::mask::mask_json_value(value, secrets, &[]);
        }
    }
    for value in record.extra.values_mut() {
        act_core::mask::mask_json_value(value, secrets, &[]);
    }
}

fn run_status(run: &RunRecord) -> RunStatusResponse {
    let mut jobs: Vec<&JobRecord> = run.jobs.iter().collect();
    jobs.sort_by_key(|job| (job.stage, job.job_key.clone()));
    RunStatusResponse {
        run_id: run.run_id.clone(),
        state: run.state,
        jobs: jobs.into_iter().map(JobRecord::status_view).collect(),
    }
}

fn expression_config(options: &RunOptions, event_name: &str) -> act_runner::Config {
    let mut config = act_runner::Config::default();
    config.actor.clone_from(&options.actor);
    config.event_name = event_name.to_owned();
    config.default_branch = if options.default_branch.is_empty() {
        "master".to_owned()
    } else {
        options.default_branch.clone()
    };
    config.env.clone_from(&options.env);
    config.inputs.clone_from(&options.inputs);
    config.secrets.clone_from(&options.secrets);
    config
        .environment_secrets
        .clone_from(&options.environment_secrets);
    config
        .environment_variables
        .clone_from(&options.environment_variables);
    config.vars.clone_from(&options.vars);
    config.token.clone_from(&options.token);
    config.github_instance = if options.github_instance.is_empty() {
        "github.com".to_owned()
    } else {
        options.github_instance.clone()
    };
    config
        .replace_ghe_action_with_github_com
        .clone_from(&options.replace_ghe_action_with_github_com);
    config
        .replace_ghe_action_token_with_github_com
        .clone_from(&options.replace_ghe_action_token_with_github_com);
    config.remote_name = if options.remote_name.is_empty() {
        "origin".to_owned()
    } else {
        options.remote_name.clone()
    };
    config.masks = act_runner::MaskRegistry::new();
    config
}

fn merge_completed_result(existing: &str, incoming: &str) -> String {
    fn rank(result: &str) -> u8 {
        match result {
            "failure" => 4,
            "cancelled" => 3,
            "skipped" => 2,
            "success" => 1,
            _ => 0,
        }
    }
    if rank(incoming) > rank(existing) {
        incoming.to_owned()
    } else {
        existing.to_owned()
    }
}

fn state_result(state: JobState) -> &'static str {
    match state {
        JobState::Success => "success",
        JobState::Failure => "failure",
        JobState::Skipped => "skipped",
        JobState::Cancelled => "cancelled",
        JobState::Pending | JobState::Leased => "running",
    }
}

/// Generates a short random lowercase hex identifier.
pub(crate) fn random_id() -> String {
    let mut bytes = [0_u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        let now = now_unix_ms();
        bytes.copy_from_slice(&now.to_le_bytes());
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_comparison_accepts_only_exact_matches() {
        assert!(tokens_match("secret-token", "secret-token"));
        assert!(!tokens_match("secret-token", "secret-tokeN"));
        assert!(!tokens_match("secret-token", "secret-token-longer"));
        assert!(!tokens_match("", "x"));
    }

    fn timing() -> Timing {
        Timing {
            lease_ttl_ms: 1000,
            lease_renew_ms: 250,
            max_attempts: 2,
        }
    }

    fn registration(id: &str, labels: &[&str]) -> WorkerRegistration {
        WorkerRegistration {
            protocol_version: PROTOCOL_VERSION,
            worker_id: id.to_owned(),
            version: "test".to_owned(),
            hostname: "host".to_owned(),
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
            platforms: Vec::new(),
            capacity: 1,
        }
    }

    fn workflow() -> act_protocol::WorkflowFile {
        act_protocol::WorkflowFile {
            path: "ci.yml".to_owned(),
            content: "name: CI\non: push\njobs:\n  build:\n    runs-on: linux\n    steps:\n      - run: echo hi\n"
                .to_owned(),
        }
    }

    #[test]
    fn lease_matches_labels_and_requeues_after_expiry() {
        let mut state = SchedulerState::new("inst".to_owned());
        state.register_worker(&registration("w1", &["linux"]), "tok".to_owned());
        let (run_id, count) = state
            .submit_run(
                "push".to_owned(),
                "{}".to_owned(),
                vec![workflow()],
                RunOptions::default(),
            )
            .expect("submit");
        assert_eq!(count, 1);
        let lease = state.try_lease("w1", &timing(), None, 1000).expect("lease");
        assert_eq!(lease.job.run_id, run_id);
        assert_eq!(lease.attempt, 1);
        // Capacity one blocks another lease.
        assert!(state.try_lease("w1", &timing(), None, 1000).is_none());
        assert!(state.expire_leases(2001, &timing()));
        let status = state.run_status(&run_id).expect("status");
        assert_eq!(status.jobs[0].state, JobState::Pending);
        let second = state
            .try_lease("w1", &timing(), None, 2002)
            .expect("second lease");
        assert_eq!(second.attempt, 2);
        assert!(state.expire_leases(3003, &timing()));
        let status = state.run_status(&run_id).expect("status");
        assert_eq!(status.jobs[0].state, JobState::Failure);
    }

    #[test]
    fn wrong_worker_cannot_complete_lease() {
        let mut state = SchedulerState::new("inst".to_owned());
        state.register_worker(&registration("w1", &["linux"]), "t1".to_owned());
        state.register_worker(&registration("w2", &["linux"]), "t2".to_owned());
        state
            .submit_run(
                "push".to_owned(),
                "{}".to_owned(),
                vec![workflow()],
                RunOptions::default(),
            )
            .expect("submit");
        let lease = state.try_lease("w1", &timing(), None, 1000).expect("lease");
        let completion = JobCompletion {
            protocol_version: PROTOCOL_VERSION,
            lease_id: lease.lease_id.clone(),
            result: JobResultKind::Success,
            outputs: BTreeMap::new(),
            message: None,
        };
        assert_eq!(
            state.complete_lease("w2", &lease.lease_id, &completion),
            Err(LeaseOpError::Forbidden)
        );
        assert!(
            state
                .complete_lease("w1", &lease.lease_id, &completion)
                .is_ok()
        );
        let status = state.run_status("1").expect("status");
        assert_eq!(status.state, RunState::Success);
    }

    #[test]
    fn cancel_flags_active_leases_for_renew_and_heartbeat() {
        let mut state = SchedulerState::new("inst".to_owned());
        state.register_worker(&registration("w1", &["linux"]), "t1".to_owned());
        let (run_id, _) = state
            .submit_run(
                "push".to_owned(),
                "{}".to_owned(),
                vec![workflow()],
                RunOptions::default(),
            )
            .expect("submit");
        let lease = state.try_lease("w1", &timing(), None, 1000).expect("lease");
        state.cancel_run(&run_id).expect("cancel");
        assert_eq!(
            state.cancelled_leases_for("w1"),
            vec![lease.lease_id.clone()]
        );
        let (cancelled, _) = state
            .renew_lease("w1", &lease.lease_id, &timing(), 1200)
            .expect("renew");
        assert!(cancelled);
        let completion = JobCompletion {
            protocol_version: PROTOCOL_VERSION,
            lease_id: lease.lease_id.clone(),
            result: JobResultKind::Cancelled,
            outputs: BTreeMap::new(),
            message: None,
        };
        state
            .complete_lease("w1", &lease.lease_id, &completion)
            .expect("complete");
        assert_eq!(
            state.run_status(&run_id).expect("status").state,
            RunState::Cancelled
        );
    }

    #[test]
    fn cloud_jobs_require_config_and_skip_http_workers() {
        let config = act_cloud::RunnerConfig::parse(
            r#"
providers:
  aliyun-cn:
    kind: aliyun
    region: cn-hangzhou
    image: ubuntu_22_04
    vswitch_id: vsw-1
    security_group_id: sg-1
    ssh:
      user: root
      public_key: "ssh-ed25519 AAAA test"
"#,
        )
        .expect("runner config");
        let workflow = act_protocol::WorkflowFile {
            path: ".github/workflows/ci.yml".to_owned(),
            content: "on: push\njobs:\n  build:\n    runs-on: aliyun.ecs.cn-hangzhou.ecs.g6.large\n    steps:\n      - run: echo hi\n".to_owned(),
        };
        let mut state = SchedulerState::new("inst".to_owned());
        state.register_worker(
            &registration("w1", &["linux", "aliyun.ecs.cn-hangzhou.ecs.g6.large"]),
            "tok".to_owned(),
        );
        let (run_id, count) = state
            .submit_run_with_config(
                "push".to_owned(),
                "{}".to_owned(),
                vec![workflow],
                RunOptions::default(),
                Some(&config),
            )
            .expect("submit cloud job");
        assert_eq!(count, 1);
        assert!(state.try_lease("w1", &timing(), None, 1000).is_none());
        let status = state.run_status(&run_id).expect("status");
        assert_eq!(status.jobs[0].state, JobState::Pending);

        let bad = act_protocol::WorkflowFile {
            path: ".github/workflows/bad.yml".to_owned(),
            content: "on: push\njobs:\n  bad:\n    runs-on: aliyun.oss.cn-hangzhou.standard\n    steps:\n      - run: echo hi\n".to_owned(),
        };
        assert!(
            state
                .submit_run_with_config(
                    "push".to_owned(),
                    "{}".to_owned(),
                    vec![bad],
                    RunOptions::default(),
                    Some(&config),
                )
                .is_err()
        );
    }

    #[test]
    fn snapshot_omits_secrets() {
        let dir = tempfile::tempdir().expect("dir");
        let mut state = SchedulerState::new("inst".to_owned());
        let options = RunOptions {
            secrets: BTreeMap::from([("TOKEN".to_owned(), "super-secret-value".to_owned())]),
            ..RunOptions::default()
        };
        state
            .submit_run(
                "push".to_owned(),
                "{}".to_owned(),
                vec![workflow()],
                options,
            )
            .expect("submit");
        state.save(Some(dir.path())).expect("save");
        let raw = std::fs::read_to_string(dir.path().join("state.json")).expect("read");
        assert!(!raw.contains("super-secret-value"));
        let loaded = SchedulerState::load(Some(dir.path())).expect("load");
        assert_eq!(
            loaded.run_status("1").expect("status").state,
            RunState::Failure
        );
    }
    #[test]
    fn completion_masks_secret_outputs_and_message() {
        const SECRET_MARKER: &str = "synthetic-secret-marker-7f3c9a";
        const ENV_MARKER: &str = "synthetic-env-marker-4b2d1e";
        const TOKEN_MARKER: &str = "synthetic-token-marker-9c8a60";
        const REPLACE_MARKER: &str = "synthetic-replace-marker-1a2b3c";
        let dir = tempfile::tempdir().expect("dir");
        let mut state = SchedulerState::new("inst".to_owned());
        state.register_worker(&registration("w1", &["linux"]), "worker-tok".to_owned());
        let options = RunOptions {
            secrets: BTreeMap::from([("TOKEN".to_owned(), SECRET_MARKER.to_owned())]),
            environment_secrets: BTreeMap::from([(
                "prod".to_owned(),
                BTreeMap::from([("API_KEY".to_owned(), ENV_MARKER.to_owned())]),
            )]),
            token: TOKEN_MARKER.to_owned(),
            replace_ghe_action_token_with_github_com: REPLACE_MARKER.to_owned(),
            ..RunOptions::default()
        };
        state
            .submit_run(
                "push".to_owned(),
                "{}".to_owned(),
                vec![workflow()],
                options,
            )
            .expect("submit");
        let lease = state.try_lease("w1", &timing(), None, 1000).expect("lease");
        let completion = JobCompletion {
            protocol_version: PROTOCOL_VERSION,
            lease_id: lease.lease_id.clone(),
            result: JobResultKind::Failure,
            outputs: BTreeMap::from([
                ("masked".to_owned(), format!("value={SECRET_MARKER}")),
                ("plain".to_owned(), "visible-output".to_owned()),
            ]),
            message: Some(format!(
                "failed with {ENV_MARKER} and {TOKEN_MARKER} and {REPLACE_MARKER}"
            )),
        };
        state
            .complete_lease("w1", &lease.lease_id, &completion)
            .expect("complete");
        let status = state.run_status("1").expect("status");
        assert_eq!(
            status.jobs[0].outputs.get("masked").map(String::as_str),
            Some("value=***")
        );
        assert_eq!(
            status.jobs[0].outputs.get("plain").map(String::as_str),
            Some("visible-output")
        );
        assert_eq!(
            status.jobs[0].message.as_deref(),
            Some("failed with *** and *** and ***")
        );
        state.save(Some(dir.path())).expect("save");
        let raw = std::fs::read_to_string(dir.path().join("state.json")).expect("read");
        for marker in [SECRET_MARKER, ENV_MARKER, TOKEN_MARKER, REPLACE_MARKER] {
            assert!(!raw.contains(marker), "state.json leaked {marker}");
        }
        assert!(raw.contains("value=***"));
        assert!(raw.contains("visible-output"));
        assert!(raw.contains("failed with *** and *** and ***"));
    }
    #[test]
    fn save_masks_secret_leaks_without_mutating_memory() {
        const MARKER: &str = "synthetic-leak-marker-5d6e7f";
        let dir = tempfile::tempdir().expect("dir");
        let mut state = SchedulerState::new("inst".to_owned());
        state.register_worker(&registration("w1", &["linux"]), "worker-tok".to_owned());
        let options = RunOptions {
            secrets: BTreeMap::from([("TOKEN".to_owned(), MARKER.to_owned())]),
            ..RunOptions::default()
        };
        let (run_id, _) = state
            .submit_run(
                "push".to_owned(),
                "{}".to_owned(),
                vec![workflow()],
                options,
            )
            .expect("submit");
        let lease = state.try_lease("w1", &timing(), None, 1000).expect("lease");
        let completion = JobCompletion {
            protocol_version: PROTOCOL_VERSION,
            lease_id: lease.lease_id.clone(),
            result: JobResultKind::Success,
            outputs: BTreeMap::new(),
            message: None,
        };
        state
            .complete_lease("w1", &lease.lease_id, &completion)
            .expect("complete");
        let run = state.runs.get_mut(&run_id).expect("run");
        let job = &mut run.jobs[0];
        job.outputs
            .insert("raw".to_owned(), format!("prefix-{MARKER}"));
        job.message = Some(MARKER.to_owned());
        job.job_name = format!("job-{MARKER}");
        job.workflow_file = format!("path/{MARKER}.yml");
        job.labels.push(MARKER.to_owned());
        state.save(Some(dir.path())).expect("save");
        let raw = std::fs::read_to_string(dir.path().join("state.json")).expect("read");
        assert!(!raw.contains(MARKER), "state.json leaked the secret");
        assert!(raw.contains("prefix-***"));
        let in_memory = &state.runs.get(&run_id).expect("run").jobs[0];
        let expected_raw = format!("prefix-{MARKER}");
        assert_eq!(
            in_memory.outputs.get("raw").map(String::as_str),
            Some(expected_raw.as_str())
        );
        assert_eq!(in_memory.message.as_deref(), Some(MARKER));
        let loaded = SchedulerState::load(Some(dir.path())).expect("load");
        let loaded_job = &loaded.runs.get(&run_id).expect("loaded run").jobs[0];
        assert_eq!(
            loaded_job.outputs.get("raw").map(String::as_str),
            Some("prefix-***")
        );
        assert_eq!(loaded_job.message.as_deref(), Some("***"));
        assert_eq!(loaded_job.job_name, "job-***");
        assert_eq!(loaded_job.workflow_file, "path/***.yml");
        assert!(loaded_job.labels.contains(&"***".to_owned()));
    }

    #[test]
    fn snapshot_preserves_masked_content_and_saves_reloadable_state() {
        const MARKER: &str = "synthetic-snapshot-marker-2f8b1c";
        let dir = tempfile::tempdir().expect("dir");
        let mut state = SchedulerState::new("inst".to_owned());
        state.register_worker(&registration("w1", &["linux"]), "worker-tok".to_owned());
        let options = RunOptions {
            secrets: BTreeMap::from([("TOKEN".to_owned(), MARKER.to_owned())]),
            ..RunOptions::default()
        };
        let (run_id, _) = state
            .submit_run(
                "push".to_owned(),
                "{}".to_owned(),
                vec![workflow()],
                options,
            )
            .expect("submit");
        let lease = state.try_lease("w1", &timing(), None, 1000).expect("lease");
        let done = completion(&lease.lease_id, JobResultKind::Success);
        state
            .complete_lease("w1", &lease.lease_id, &done)
            .expect("complete");
        {
            let run = state.runs.get_mut(&run_id).expect("run");
            let job = &mut run.jobs[0];
            job.outputs
                .insert("raw".to_owned(), format!("value-{MARKER}"));
            job.message = Some(format!("message-{MARKER}"));
        }
        let snapshot = state.snapshot();
        let serialized = serde_json::to_string(&snapshot.persisted).expect("serialize");
        assert!(!serialized.contains(MARKER), "snapshot leaked the secret");
        assert!(serialized.contains("value-***"));
        assert!(serialized.contains("message-***"));
        snapshot.save(Some(dir.path())).expect("save");
        let raw = std::fs::read_to_string(dir.path().join("state.json")).expect("read");
        assert!(!raw.contains(MARKER), "state.json leaked the secret");
        let loaded = SchedulerState::load(Some(dir.path())).expect("load");
        let loaded_job = &loaded.runs.get(&run_id).expect("loaded run").jobs[0];
        assert_eq!(
            loaded_job.outputs.get("raw").map(String::as_str),
            Some("value-***")
        );
        assert_eq!(loaded_job.message.as_deref(), Some("message-***"));
    }

    fn completion(lease_id: &str, result: JobResultKind) -> JobCompletion {
        JobCompletion {
            protocol_version: PROTOCOL_VERSION,
            lease_id: lease_id.to_owned(),
            result,
            outputs: BTreeMap::new(),
            message: None,
        }
    }

    fn dag_workflow() -> act_protocol::WorkflowFile {
        act_protocol::WorkflowFile {
            path: "ci.yml".to_owned(),
            content: "name: CI\non: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo a\n  b:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo b\n  c:\n    needs: a\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo c\n"
                .to_owned(),
        }
    }

    fn chain_workflow() -> act_protocol::WorkflowFile {
        act_protocol::WorkflowFile {
            path: "ci.yml".to_owned(),
            content: "name: CI\non: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo a\n  c:\n    needs: a\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo c\n"
                .to_owned(),
        }
    }

    fn matrix_dependency_workflow() -> act_protocol::WorkflowFile {
        act_protocol::WorkflowFile {
            path: "ci.yml".to_owned(),
            content: "name: CI\non: push\njobs:\n  a:\n    strategy:\n      matrix:\n        v: [1, 2]\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo a\n  c:\n    needs: a\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo c\n"
                .to_owned(),
        }
    }

    #[test]
    fn dependency_ready_schedules_without_stage_barrier() {
        let mut state = SchedulerState::new("inst".to_owned());
        for (worker_id, token) in [("w1", "t1"), ("w2", "t2"), ("w3", "t3")] {
            state.register_worker(
                &registration(worker_id, &["ubuntu-latest"]),
                token.to_owned(),
            );
        }
        let (run_id, count) = state
            .submit_run(
                "push".to_owned(),
                "{}".to_owned(),
                vec![dag_workflow()],
                RunOptions::default(),
            )
            .expect("submit");
        assert_eq!(count, 3);

        let lease_a = state
            .try_lease("w1", &timing(), None, 1000)
            .expect("lease a");
        assert_eq!(lease_a.job.job_id, "a");
        let lease_b = state
            .try_lease("w2", &timing(), None, 1000)
            .expect("lease b");
        assert_eq!(lease_b.job.job_id, "b");
        // C depends on A, which is still leased, so no worker may lease it.
        assert!(state.try_lease("w3", &timing(), None, 1000).is_none());

        state
            .complete_lease(
                "w1",
                &lease_a.lease_id,
                &completion(&lease_a.lease_id, JobResultKind::Success),
            )
            .expect("complete a");
        // A is terminal while B is still leased; C is ready without waiting
        // for B, which the old stage barrier would have blocked.
        let lease_c = state
            .try_lease("w3", &timing(), None, 1000)
            .expect("lease c");
        assert_eq!(lease_c.job.job_id, "c");

        state
            .complete_lease(
                "w2",
                &lease_b.lease_id,
                &completion(&lease_b.lease_id, JobResultKind::Success),
            )
            .expect("complete b");
        assert_eq!(
            state.run_status(&run_id).expect("status").state,
            RunState::InProgress
        );
        state
            .complete_lease(
                "w3",
                &lease_c.lease_id,
                &completion(&lease_c.lease_id, JobResultKind::Success),
            )
            .expect("complete c");
        assert_eq!(
            state.run_status(&run_id).expect("status").state,
            RunState::Success
        );
    }

    #[test]
    fn dependency_failure_or_skip_unblocks_dependents() {
        for (result, expected, rank) in [
            (JobResultKind::Failure, "failure", "failure"),
            (JobResultKind::Skipped, "skipped", "skipped"),
        ] {
            let mut state = SchedulerState::new("inst".to_owned());
            state.register_worker(&registration("w1", &["ubuntu-latest"]), "t1".to_owned());
            state.register_worker(&registration("w2", &["ubuntu-latest"]), "t2".to_owned());
            let (run_id, _) = state
                .submit_run(
                    "push".to_owned(),
                    "{}".to_owned(),
                    vec![chain_workflow()],
                    RunOptions::default(),
                )
                .expect("submit");
            let lease_a = state
                .try_lease("w1", &timing(), None, 1000)
                .expect("lease a");
            assert_eq!(lease_a.job.job_id, "a");
            // C blocks while its dependency A is not terminal.
            assert!(state.try_lease("w2", &timing(), None, 1000).is_none());
            state
                .complete_lease(
                    "w1",
                    &lease_a.lease_id,
                    &completion(&lease_a.lease_id, result),
                )
                .expect("complete a");
            let lease_c = state
                .try_lease("w2", &timing(), None, 1000)
                .expect("lease c");
            assert_eq!(lease_c.job.job_id, "c");
            let dependency = lease_c
                .job
                .completed_jobs
                .get("a")
                .expect("dependency result propagated");
            assert_eq!(dependency.result, rank);
            assert_eq!(
                state.run_status(&run_id).expect("status").state,
                RunState::InProgress
            );
            state
                .complete_lease(
                    "w2",
                    &lease_c.lease_id,
                    &completion(&lease_c.lease_id, JobResultKind::Success),
                )
                .expect("complete c");
            let expected_run_state = if expected == "failure" {
                RunState::Failure
            } else {
                RunState::Success
            };
            assert_eq!(
                state.run_status(&run_id).expect("status").state,
                expected_run_state
            );
        }
    }

    #[test]
    fn matrix_dependency_requires_all_combinations_terminal() {
        let mut state = SchedulerState::new("inst".to_owned());
        for (worker_id, token) in [("w1", "t1"), ("w2", "t2"), ("w3", "t3")] {
            state.register_worker(
                &registration(worker_id, &["ubuntu-latest"]),
                token.to_owned(),
            );
        }
        let (_, count) = state
            .submit_run(
                "push".to_owned(),
                "{}".to_owned(),
                vec![matrix_dependency_workflow()],
                RunOptions::default(),
            )
            .expect("submit");
        assert_eq!(count, 3);

        let first = state
            .try_lease("w1", &timing(), None, 1000)
            .expect("lease a1");
        let second = state
            .try_lease("w2", &timing(), None, 1000)
            .expect("lease a2");
        assert_eq!(first.job.job_id, "a");
        assert_eq!(second.job.job_id, "a");
        assert_ne!(first.job.job_key, second.job.job_key);
        assert!(state.try_lease("w3", &timing(), None, 1000).is_none());

        state
            .complete_lease(
                "w1",
                &first.lease_id,
                &completion(&first.lease_id, JobResultKind::Success),
            )
            .expect("complete a1");
        // One matrix combination of A is still leased, so C stays blocked.
        assert!(state.try_lease("w1", &timing(), None, 1000).is_none());

        state
            .complete_lease(
                "w2",
                &second.lease_id,
                &completion(&second.lease_id, JobResultKind::Success),
            )
            .expect("complete a2");
        let lease_c = state
            .try_lease("w3", &timing(), None, 1000)
            .expect("lease c");
        assert_eq!(lease_c.job.job_id, "c");
    }
}
