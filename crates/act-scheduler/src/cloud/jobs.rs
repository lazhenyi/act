//! Cloud job selection, claiming, and result ranking helpers.

use super::*;

pub(super) fn pending_cloud_jobs(state: &SchedulerState) -> Vec<CandidateJob> {
    let mut result = Vec::new();
    for run in state.runs.values() {
        if run.state != RunState::InProgress {
            continue;
        }
        for job in &run.jobs {
            if job.state != JobState::Pending {
                continue;
            }
            let Some(target) = job.cloud_target.clone() else {
                continue;
            };
            if !dependencies_terminal(run, job) {
                continue;
            }
            result.push(CandidateJob {
                run_id: run.run_id.clone(),
                job_key: job.job_key.clone(),
                target,
            });
        }
    }
    result
}

pub(super) fn claim_cloud_job(
    app: &AppState,
    run_id: &str,
    job_key: &str,
    worker_id: &str,
    timing: &Timing,
    now: u64,
) -> Option<JobLease> {
    let (lease, snapshot) = {
        let mut state = app.state.lock().ok()?;
        let run = state.runs.get(run_id)?;
        if run.state != RunState::InProgress {
            return None;
        }
        let job = run.jobs.iter().find(|job| job.job_key == job_key)?;
        if job.state != JobState::Pending || job.cloud_target.is_none() {
            return None;
        }
        if !dependencies_terminal(run, job) {
            return None;
        }
        let attempt = job.attempt + 1;
        let mut completed: BTreeMap<String, CompletedJob> = BTreeMap::new();
        for other in &run.jobs {
            if !other.state.is_terminal() {
                continue;
            }
            let entry = completed.entry(other.job_id.clone()).or_default();
            let incoming = state_result_for(other.state);
            if rank_result(incoming) > rank_result(&entry.result) {
                entry.result = incoming.to_owned();
            }
            for (key, value) in &other.outputs {
                entry.outputs.insert(key.clone(), value.clone());
            }
        }
        let mut options = run.options.clone();
        options.matrix = job.matrix_filter.clone();
        let spec = JobSpec {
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
            runtime: app
                .runtime_access
                .as_ref()
                .map(|access| access.for_run(run_id, now)),
            completed_jobs: completed,
            labels: job.labels.clone(),
            timeout_ms: None,
        };
        let lease_id = format!("lease-{}-{}", state.instance_id, state.next_lease);
        state.next_lease += 1;
        let expires = now + timing.lease_ttl_ms;
        {
            let run = state.runs.get_mut(run_id)?;
            let job = run.jobs.iter_mut().find(|job| job.job_key == job_key)?;
            job.state = JobState::Leased;
            job.attempt = attempt;
            job.worker_id = Some(worker_id.to_owned());
            job.lease_id = Some(lease_id.clone());
            job.lease_expires_unix_ms = expires;
        }
        state.workers.insert(
            worker_id.to_owned(),
            WorkerRecord {
                os: "cloud".to_owned(),
                arch: String::new(),
                labels: spec.labels.clone(),
                platforms: Vec::new(),
                capacity: 1,
                active_leases: std::iter::once(lease_id.clone()).collect(),
            },
        );
        state
            .leases
            .insert(lease_id.clone(), (run_id.to_owned(), job_key.to_owned()));
        let lease = JobLease {
            protocol_version: PROTOCOL_VERSION,
            lease_id,
            attempt,
            job: spec,
            lease_expires_unix_ms: expires,
            renew_after_ms: timing.lease_renew_ms.min(timing.lease_ttl_ms / 2).max(50),
        };
        let snapshot = state.snapshot();
        (lease, snapshot)
    };
    app.persist(snapshot);
    Some(lease)
}

pub(super) fn state_result_for(state: JobState) -> &'static str {
    match state {
        JobState::Success => "success",
        JobState::Failure => "failure",
        JobState::Skipped => "skipped",
        JobState::Cancelled => "cancelled",
        JobState::Pending | JobState::Leased => "running",
    }
}

pub(super) fn rank_result(result: &str) -> u8 {
    match result {
        "failure" => 4,
        "cancelled" => 3,
        "skipped" => 2,
        "success" => 1,
        _ => 0,
    }
}
