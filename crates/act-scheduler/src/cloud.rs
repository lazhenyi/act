//! Scheduler-driven cloud execution and host-pool orchestration.
//!
//! Cloud jobs are claimed in scheduler state with a fenced lease, provisioned
//! (on-demand) or borrowed from a scheduler-owned pool, executed through
//! `ssh <host> act-worker --stdio`, streamed into the normal masked log files,
//! and completed through the same lease machinery as HTTP workers.
use crate::api::AppState;
use crate::ssh;
use crate::state::{LeaseOpError, SchedulerState, Timing, WorkerRecord, now_unix_ms};
use act_cloud::config::TargetMode;
use act_cloud::providers::{
    CloudProvider, InstanceInfo, InstanceState, ProvisionContext, create_provider,
};
use act_cloud::{ProviderCredentials, ProviderProfile, ResolvedJobTarget, RunnerConfig};
use act_protocol::{
    CompletedJob, JobCompletion, JobLease, JobResultKind, JobSpec, JobState, LogRecord,
    PROTOCOL_VERSION, RunState, StdioMessage,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

type ProviderCache = Arc<Mutex<HashMap<String, Arc<dyn CloudProvider>>>>;

/// Starts the background cloud executor loop for a scheduler instance.
pub(crate) fn spawn_cloud_loop(
    app: Arc<AppState>,
    config: Arc<RunnerConfig>,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut loop_state = CloudLoop::new(app, config, shutdown);
        loop_state.run().await;
    })
}

struct CloudLoop {
    app: Arc<AppState>,
    config: Arc<RunnerConfig>,
    shutdown: CancellationToken,
    cache: ProviderCache,
    pools: HashMap<String, Vec<PoolHost>>,
    active_on_demand: HashMap<String, usize>,
    tasks: JoinSet<CloudEvent>,
    next_host_id: u64,
}

#[derive(Clone)]
struct PoolHost {
    pool: String,
    instance_id: String,
    address: String,
    profile: ProviderProfile,
    provider: Option<Arc<dyn CloudProvider>>,
    state: PoolHostState,
    created_at: Instant,
    last_used: Instant,
    last_health: Instant,
    checking: bool,
    job_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolHostState {
    Provisioning,
    Ready,
    Busy,
    Deleting,
}

struct ProvisionedHost {
    info: InstanceInfo,
    address: String,
    profile: ProviderProfile,
    provider: Arc<dyn CloudProvider>,
}

enum CloudEvent {
    OnDemandFinished {
        target_key: String,
    },
    PoolProvisioned {
        pool: String,
        placeholder_id: String,
        result: Result<Box<ProvisionedHost>, String>,
    },
    PoolDestroyed {
        pool: String,
        host_id: String,
        error: Option<String>,
    },
    HealthChecked {
        pool: String,
        host_id: String,
        result: Result<(), String>,
    },
    PoolJobFinished {
        pool: String,
        host_id: String,
        healthy: bool,
    },
}

struct CandidateJob {
    run_id: String,
    job_key: String,
    target: ResolvedJobTarget,
}

const CLOUD_INSTANCE_DIR: &str = "cloud-instances";

/// One provisioned cloud instance recorded on disk until it is destroyed.
///
/// The ledger lets a restarted scheduler destroy instances that were still
/// live when the previous process stopped, instead of leaking billable cloud
/// resources. Only non-secret provider coordinates are stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedCloudInstance {
    instance_id: String,
    profile_kind: String,
    profile_name: String,
    region: String,
    zone: Option<String>,
    context: String,
}

fn cloud_instance_file(state_dir: &Path, instance_id: &str) -> PathBuf {
    let safe: String = instance_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    state_dir
        .join(CLOUD_INSTANCE_DIR)
        .join(format!("{safe}.json"))
}

fn record_cloud_instance(
    app: &AppState,
    profile: &ProviderProfile,
    instance_id: &str,
    context: &str,
) {
    let Some(state_dir) = app.settings.state_dir.as_deref() else {
        return;
    };
    let record = PersistedCloudInstance {
        instance_id: instance_id.to_owned(),
        profile_kind: profile.kind.as_str().to_owned(),
        profile_name: profile.name.clone(),
        region: profile.region.clone(),
        zone: profile.zone.clone(),
        context: context.to_owned(),
    };
    if let Err(error) = write_cloud_record(state_dir, &record) {
        eprintln!("warning: failed to record cloud instance {instance_id}: {error}");
    }
}

fn write_cloud_record(state_dir: &Path, record: &PersistedCloudInstance) -> Result<(), String> {
    let dir = state_dir.join(CLOUD_INSTANCE_DIR);
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let path = cloud_instance_file(state_dir, &record.instance_id);
    let temp = path.with_extension("json.tmp");
    let contents = serde_json::to_string_pretty(record).map_err(|error| error.to_string())?;
    if let Err(error) = std::fs::write(&temp, contents)
        .map_err(|error| error.to_string())
        .and_then(|()| std::fs::rename(&temp, &path).map_err(|error| error.to_string()))
    {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

fn remove_cloud_instance(state_dir: &Path, instance_id: &str) {
    let path = cloud_instance_file(state_dir, instance_id);
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("warning: failed to remove cloud instance record {instance_id}: {error}");
    }
}

fn load_cloud_instances(state_dir: &Path) -> Vec<PersistedCloudInstance> {
    let dir = state_dir.join(CLOUD_INSTANCE_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            eprintln!("warning: failed to read cloud instance ledger: {error}");
            return Vec::new();
        }
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        match std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<PersistedCloudInstance>(&text).ok())
        {
            Some(record) => records.push(record),
            None => eprintln!(
                "warning: ignoring unreadable cloud instance record {}",
                path.display()
            ),
        }
    }
    records
}

fn matching_profile<'a>(
    config: &'a RunnerConfig,
    record: &PersistedCloudInstance,
) -> Option<&'a ProviderProfile> {
    let matches = |profile: &ProviderProfile| {
        profile.kind.as_str() == record.profile_kind
            && profile.name == record.profile_name
            && profile.region == record.region
            && profile.zone == record.zone
    };
    config
        .providers
        .values()
        .find(|profile| matches(profile))
        .or_else(|| {
            config
                .pools
                .values()
                .map(|pool| &pool.profile)
                .find(|profile| matches(profile))
        })
        .or_else(|| {
            config
                .runs_on
                .values()
                .map(|target| &target.profile)
                .find(|profile| matches(profile))
        })
}

impl CloudLoop {
    fn new(app: Arc<AppState>, config: Arc<RunnerConfig>, shutdown: CancellationToken) -> Self {
        Self {
            app,
            config,
            shutdown,
            cache: Arc::new(Mutex::new(HashMap::new())),
            pools: HashMap::new(),
            active_on_demand: HashMap::new(),
            tasks: JoinSet::new(),
            next_host_id: 1,
        }
    }

    async fn run(&mut self) {
        self.reclaim_persisted_instances().await;
        let mut ticker = tokio::time::interval(Duration::from_millis(120));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => break,
                _ = ticker.tick() => self.tick().await,
                joined = self.tasks.join_next() => {
                    match joined {
                        Some(Ok(event)) => self.handle_event(event).await,
                        Some(Err(error)) => {
                            eprintln!("warning: cloud task failed: {error}");
                        }
                        None => {}
                    }
                }
            }
        }
        // Let in-flight tasks observe cancellation and finish destroy/completion
        // cleanup instead of aborting them while cloud instances are live.
        let drain = async {
            while let Some(joined) = self.tasks.join_next().await {
                if let Ok(event) = joined {
                    self.handle_event(event).await;
                }
            }
        };
        if tokio::time::timeout(Duration::from_secs(30), drain)
            .await
            .is_err()
        {
            self.tasks.abort_all();
            while self.tasks.join_next().await.is_some() {}
        }
        for (pool, hosts) in std::mem::take(&mut self.pools) {
            for host in hosts {
                if let (Some(provider), false) = (host.provider, host.instance_id.is_empty()) {
                    let destroyed = tokio::time::timeout(
                        Duration::from_secs(5),
                        provider.destroy(&host.profile, &host.instance_id),
                    )
                    .await;
                    if matches!(destroyed, Ok(Ok(())))
                        && let Some(state_dir) = self.app.settings.state_dir.as_deref()
                    {
                        remove_cloud_instance(state_dir, &host.instance_id);
                    }
                }
                let _ = pool;
            }
        }
    }

    async fn reclaim_persisted_instances(&mut self) {
        let Some(state_dir) = self.app.settings.state_dir.as_deref() else {
            return;
        };
        let records = load_cloud_instances(state_dir);
        for record in records {
            let Some(profile) = matching_profile(&self.config, &record).cloned() else {
                eprintln!(
                    "warning: cannot reclaim cloud instance {} (profile {} {} not in runner config)",
                    record.instance_id, record.profile_kind, record.profile_name
                );
                continue;
            };
            let provider = match resolve_provider(&self.cache, &profile).await {
                Ok(provider) => provider,
                Err(error) => {
                    eprintln!(
                        "warning: cannot resolve provider for cloud instance {}: {error}",
                        record.instance_id
                    );
                    continue;
                }
            };
            match provider.destroy(&profile, &record.instance_id).await {
                Ok(()) => remove_cloud_instance(state_dir, &record.instance_id),
                Err(error) => eprintln!(
                    "warning: failed to reclaim cloud instance {}: {error}",
                    record.instance_id
                ),
            }
        }
    }

    async fn tick(&mut self) {
        self.reconcile_pools().await;
        self.dispatch_jobs().await;
    }

    async fn reconcile_pools(&mut self) {
        let now = Instant::now();
        let mut actions: Vec<PoolAction> = Vec::new();
        for (pool_name, pool_config) in &self.config.pools {
            let pending_for_pool = self.pending_jobs_for_pool(pool_name);
            let hosts = self.pools.entry(pool_name.clone()).or_default();
            let live = hosts
                .iter()
                .filter(|host| {
                    matches!(
                        host.state,
                        PoolHostState::Provisioning | PoolHostState::Ready | PoolHostState::Busy
                    )
                })
                .count();
            let ready = hosts
                .iter()
                .filter(|host| host.state == PoolHostState::Ready)
                .count();
            let mut live = live;
            for host in hosts.iter_mut() {
                match host.state {
                    PoolHostState::Ready => {
                        if now.saturating_duration_since(host.created_at)
                            >= pool_config.max_lifetime
                        {
                            host.state = PoolHostState::Deleting;
                            live = live.saturating_sub(1);
                            actions.push(PoolAction::Destroy(host.clone()));
                        } else if !host.checking
                            && now.saturating_duration_since(host.last_health)
                                >= pool_config.health_check_interval
                        {
                            host.checking = true;
                            actions.push(PoolAction::HealthCheck(host.clone()));
                        } else if now.saturating_duration_since(host.last_used)
                            >= pool_config.idle_timeout
                            && live > pool_config.min_size
                        {
                            host.state = PoolHostState::Deleting;
                            live = live.saturating_sub(1);
                            actions.push(PoolAction::Destroy(host.clone()));
                        }
                    }
                    PoolHostState::Busy => {
                        if now.saturating_duration_since(host.created_at)
                            >= pool_config.max_lifetime
                        {
                            // Marked when the job returns; host stays busy until then.
                        }
                    }
                    PoolHostState::Provisioning | PoolHostState::Deleting => {}
                }
            }
            let desired = pool_config
                .min_size
                .max(pending_for_pool.min(pool_config.max_size));
            let target = desired.min(pool_config.max_size);
            while live < target {
                let placeholder_id = format!("pending-{}", self.next_host_id);
                self.next_host_id += 1;
                let profile = pool_config.profile.clone();
                let pool_name_owned = pool_name.clone();
                self.pools
                    .entry(pool_name.clone())
                    .or_default()
                    .push(PoolHost {
                        pool: pool_name.clone(),
                        instance_id: placeholder_id.clone(),
                        address: String::new(),
                        profile: profile.clone(),
                        provider: None,
                        state: PoolHostState::Provisioning,
                        created_at: now,
                        last_used: now,
                        last_health: now,
                        checking: false,
                        job_key: None,
                    });
                let cache = self.cache.clone();
                let app = self.app.clone();
                let shutdown = self.shutdown.clone();
                self.tasks.spawn(async move {
                    let result = tokio::spawn(async move {
                        provision_host(&app, &cache, &profile, &shutdown).await
                    })
                    .await;
                    let result = match result {
                        Ok(result) => result,
                        Err(error) => Err(format!("pool provisioning task failed: {error}")),
                    };
                    CloudEvent::PoolProvisioned {
                        pool: pool_name_owned,
                        placeholder_id,
                        result: result.map(Box::new),
                    }
                });
                live += 1;
            }
            let _ = ready;
        }
        for action in actions {
            self.spawn_pool_action(action);
        }
    }

    fn pending_jobs_for_pool(&self, pool: &str) -> usize {
        let Ok(state) = self.app.state.lock() else {
            return 0;
        };
        pending_cloud_jobs(&state)
            .iter()
            .filter(|candidate| {
                candidate.target.mode == TargetMode::Pool
                    && candidate.target.pool.as_deref() == Some(pool)
            })
            .count()
    }

    fn spawn_pool_action(&mut self, action: PoolAction) {
        match action {
            PoolAction::Destroy(host) => {
                let Some(provider) = host.provider.clone() else {
                    let pool = host.pool.clone();
                    let host_id = host.instance_id.clone();
                    self.tasks.spawn(async move {
                        CloudEvent::PoolDestroyed {
                            pool,
                            host_id,
                            error: None,
                        }
                    });
                    return;
                };
                let pool = host.pool.clone();
                let host_id = host.instance_id.clone();
                let profile = host.profile.clone();
                let app = Arc::clone(&self.app);
                self.tasks.spawn(async move {
                    let error = provider
                        .destroy(&profile, &host_id)
                        .await
                        .err()
                        .map(|error| error.to_string());
                    if error.is_none()
                        && let Some(state_dir) = app.settings.state_dir.as_deref()
                    {
                        remove_cloud_instance(state_dir, &host_id);
                    }
                    CloudEvent::PoolDestroyed {
                        pool,
                        host_id,
                        error,
                    }
                });
            }
            PoolAction::HealthCheck(host) => {
                let Some(provider) = host.provider.clone() else {
                    return;
                };
                let pool = host.pool.clone();
                let host_id = host.instance_id.clone();
                let address = host.address.clone();
                let profile = host.profile.clone();
                self.tasks.spawn(async move {
                    let result =
                        health_check_host(provider.as_ref(), &profile, &address, &host_id).await;
                    CloudEvent::HealthChecked {
                        pool,
                        host_id,
                        result,
                    }
                });
            }
        }
    }

    async fn dispatch_jobs(&mut self) {
        let candidates = {
            let Ok(state) = self.app.state.lock() else {
                return;
            };
            pending_cloud_jobs(&state)
        };
        let timing = self.app.settings.timing();
        for candidate in candidates {
            match candidate.target.mode {
                TargetMode::OnDemand => {
                    let key = candidate.target.mapping_label.clone();
                    let active = *self.active_on_demand.get(&key).unwrap_or(&0);
                    if active >= candidate.target.profile.limits.max_concurrent {
                        continue;
                    }
                    let worker_id = format!("cloud-on-demand-{}", self.next_host_id);
                    self.next_host_id += 1;
                    let Some(lease) = claim_cloud_job(
                        &self.app,
                        &candidate.run_id,
                        &candidate.job_key,
                        &worker_id,
                        &timing,
                        now_unix_ms(),
                    ) else {
                        continue;
                    };
                    *self.active_on_demand.entry(key.clone()).or_insert(0) += 1;
                    let app = self.app.clone();
                    let cache = self.cache.clone();
                    let target = candidate.target.clone();
                    let shutdown = self.shutdown.clone();
                    self.tasks.spawn(async move {
                        run_on_demand_job(app, cache, target, lease, worker_id, shutdown).await;
                        CloudEvent::OnDemandFinished { target_key: key }
                    });
                }
                TargetMode::Pool => {
                    let Some(pool_name) = candidate.target.pool.clone() else {
                        continue;
                    };
                    let host = self.pools.get_mut(&pool_name).and_then(|hosts| {
                        hosts
                            .iter_mut()
                            .find(|host| host.state == PoolHostState::Ready)
                    });
                    let Some(host) = host else {
                        continue;
                    };
                    let Some(provider) = host.provider.clone() else {
                        continue;
                    };
                    let worker_id = format!("cloud-pool-{}-{}", pool_name, self.next_host_id);
                    self.next_host_id += 1;
                    let Some(lease) = claim_cloud_job(
                        &self.app,
                        &candidate.run_id,
                        &candidate.job_key,
                        &worker_id,
                        &timing,
                        now_unix_ms(),
                    ) else {
                        continue;
                    };
                    host.state = PoolHostState::Busy;
                    host.job_key = Some(candidate.job_key.clone());
                    let host_id = host.instance_id.clone();
                    let address = host.address.clone();
                    let profile = host.profile.clone();
                    let app = self.app.clone();
                    let shutdown = self.shutdown.clone();
                    let pool = pool_name.clone();
                    self.tasks.spawn(async move {
                        let healthy = run_pool_job(
                            app,
                            provider,
                            pool.clone(),
                            host_id.clone(),
                            profile,
                            address,
                            lease,
                            worker_id,
                            shutdown,
                        )
                        .await;
                        CloudEvent::PoolJobFinished {
                            pool,
                            host_id,
                            healthy,
                        }
                    });
                }
            }
        }
    }

    async fn handle_event(&mut self, event: CloudEvent) {
        match event {
            CloudEvent::OnDemandFinished { target_key } => {
                if let Some(count) = self.active_on_demand.get_mut(&target_key) {
                    *count = count.saturating_sub(1);
                }
            }
            CloudEvent::PoolProvisioned {
                pool,
                placeholder_id,
                result,
            } => {
                let Some(host_index) = self.pools.get(&pool).and_then(|hosts| {
                    hosts
                        .iter()
                        .position(|host| host.instance_id == placeholder_id)
                }) else {
                    destroy_provisioned_result(&self.app, result).await;
                    return;
                };
                match result {
                    Ok(provisioned) => {
                        let Some(host) = self
                            .pools
                            .get_mut(&pool)
                            .and_then(|hosts| hosts.get_mut(host_index))
                        else {
                            destroy_provisioned_result(&self.app, Ok(provisioned)).await;
                            return;
                        };
                        let ProvisionedHost {
                            info,
                            address,
                            profile,
                            provider,
                        } = *provisioned;
                        host.instance_id = info.id;
                        host.address = address;
                        host.profile = profile;
                        host.provider = Some(provider);
                        host.state = PoolHostState::Ready;
                        host.created_at = Instant::now();
                        host.last_used = Instant::now();
                        host.last_health = Instant::now();
                    }
                    Err(error) => {
                        eprintln!("warning: failed to provision pool host {pool}: {error}");
                        if let Some(hosts) = self.pools.get_mut(&pool) {
                            hosts.retain(|item| item.instance_id != placeholder_id);
                        }
                    }
                }
            }
            CloudEvent::PoolDestroyed {
                pool,
                host_id,
                error,
            } => {
                if let Some(message) = error {
                    eprintln!("warning: failed to destroy pool host {pool}/{host_id}: {message}");
                }
                if let Some(hosts) = self.pools.get_mut(&pool) {
                    hosts.retain(|host| host.instance_id != host_id);
                }
            }
            CloudEvent::HealthChecked {
                pool,
                host_id,
                result,
            } => {
                let destroy = if let Some(hosts) = self.pools.get_mut(&pool) {
                    let host = hosts.iter_mut().find(|host| host.instance_id == host_id);
                    if let Some(host) = host {
                        host.checking = false;
                        match result {
                            Ok(()) => {
                                host.last_health = Instant::now();
                                None
                            }
                            Err(error) => {
                                eprintln!(
                                    "warning: pool host {pool}/{host_id} failed liveness check: {error}"
                                );
                                host.state = PoolHostState::Deleting;
                                Some(host.clone())
                            }
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(host) = destroy {
                    self.spawn_pool_action(PoolAction::Destroy(host));
                }
            }
            CloudEvent::PoolJobFinished {
                pool,
                host_id,
                healthy,
            } => {
                let destroy = if let Some(hosts) = self.pools.get_mut(&pool) {
                    if let Some(host) = hosts.iter_mut().find(|host| host.instance_id == host_id) {
                        host.job_key = None;
                        if healthy {
                            host.state = PoolHostState::Ready;
                            host.last_used = Instant::now();
                            host.last_health = Instant::now();
                            None
                        } else {
                            host.state = PoolHostState::Deleting;
                            Some(host.clone())
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(host) = destroy {
                    self.spawn_pool_action(PoolAction::Destroy(host));
                }
            }
        }
    }
}

enum PoolAction {
    Destroy(PoolHost),
    HealthCheck(PoolHost),
}

fn pending_cloud_jobs(state: &SchedulerState) -> Vec<CandidateJob> {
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
            let earlier_pending = run
                .jobs
                .iter()
                .any(|other| other.stage < job.stage && !other.state.is_terminal());
            if earlier_pending {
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

fn claim_cloud_job(
    app: &AppState,
    run_id: &str,
    job_key: &str,
    worker_id: &str,
    timing: &Timing,
    now: u64,
) -> Option<JobLease> {
    let mut state = app.state.lock().ok()?;
    let run = state.runs.get(run_id)?;
    if run.state != RunState::InProgress {
        return None;
    }
    let job = run.jobs.iter().find(|job| job.job_key == job_key)?;
    if job.state != JobState::Pending || job.cloud_target.is_none() {
        return None;
    }
    let earlier_pending = run
        .jobs
        .iter()
        .any(|other| other.stage < job.stage && !other.state.is_terminal());
    if earlier_pending {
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
    app.persist(&state);
    Some(JobLease {
        protocol_version: PROTOCOL_VERSION,
        lease_id,
        attempt,
        job: spec,
        lease_expires_unix_ms: expires,
        renew_after_ms: timing.lease_renew_ms.min(timing.lease_ttl_ms / 2).max(50),
    })
}

fn state_result_for(state: JobState) -> &'static str {
    match state {
        JobState::Success => "success",
        JobState::Failure => "failure",
        JobState::Skipped => "skipped",
        JobState::Cancelled => "cancelled",
        JobState::Pending | JobState::Leased => "running",
    }
}

fn rank_result(result: &str) -> u8 {
    match result {
        "failure" => 4,
        "cancelled" => 3,
        "skipped" => 2,
        "success" => 1,
        _ => 0,
    }
}

async fn resolve_provider(
    cache: &ProviderCache,
    profile: &ProviderProfile,
) -> Result<Arc<dyn CloudProvider>, String> {
    let key = format!("{}:{}", profile.kind.as_str(), profile.name);
    if let Some(provider) = cache.lock().await.get(&key) {
        return Ok(provider.clone());
    }
    let credentials = ProviderCredentials::resolve(profile.kind, &profile.credentials)
        .await
        .map_err(|error| error.to_string())?;
    let provider = create_provider(profile, &credentials).map_err(|error| error.to_string())?;
    cache.lock().await.insert(key, provider.clone());
    Ok(provider)
}

async fn provision_host(
    app: &AppState,
    cache: &ProviderCache,
    profile: &ProviderProfile,
    shutdown: &CancellationToken,
) -> Result<ProvisionedHost, String> {
    if shutdown.is_cancelled() {
        return Err("cancelled before provisioning pool host".to_owned());
    }
    let provider = resolve_provider(cache, profile).await?;
    let suffix = app
        .state
        .lock()
        .ok()
        .map(|state| state.next_job)
        .unwrap_or(0);
    let context = ProvisionContext {
        run_id: "pool".to_owned(),
        job_key: format!("{}-{}-{}", profile.name, suffix, now_unix_ms()),
        attempt: 1,
        instance_name: format!("act-{}-{}", profile.name, random_suffix()),
    };
    let created = provider
        .provision(profile, &context)
        .await
        .map_err(|error| error.to_string())?;
    record_cloud_instance(app, profile, &created.id, "pool");
    let prepared = {
        let provider = provider.clone();
        let profile = profile.clone();
        let instance_id = created.id.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            let info =
                wait_until_ready(provider.as_ref(), &profile, &instance_id, &shutdown).await?;
            let address = select_address(&profile, &info)?;
            Ok::<_, String>((info, address))
        })
        .await
        .unwrap_or_else(|error| Err(format!("pool readiness task failed: {error}")))
    };
    match prepared {
        Ok((info, address)) => Ok(ProvisionedHost {
            info,
            address,
            profile: profile.clone(),
            provider,
        }),
        Err(error) => {
            match provider.destroy(profile, &created.id).await {
                Ok(()) => {
                    if let Some(state_dir) = app.settings.state_dir.as_deref() {
                        remove_cloud_instance(state_dir, &created.id);
                    }
                }
                Err(destroy_error) => eprintln!(
                    "warning: failed to destroy failed pool instance {}: {destroy_error}",
                    created.id
                ),
            }
            Err(error)
        }
    }
}

async fn destroy_provisioned_result(app: &AppState, result: Result<Box<ProvisionedHost>, String>) {
    if let Ok(provisioned) = result {
        let instance_id = provisioned.info.id.clone();
        if provisioned
            .provider
            .destroy(&provisioned.profile, &instance_id)
            .await
            .is_ok()
            && let Some(state_dir) = app.settings.state_dir.as_deref()
        {
            remove_cloud_instance(state_dir, &instance_id);
        }
    }
}

async fn run_on_demand_job(
    app: Arc<AppState>,
    cache: ProviderCache,
    target: ResolvedJobTarget,
    lease: JobLease,
    worker_id: String,
    shutdown: CancellationToken,
) {
    let cancellation = CancellationToken::new();
    let monitor = spawn_lease_monitor(
        app.clone(),
        worker_id.clone(),
        lease.lease_id.clone(),
        lease.renew_after_ms,
        cancellation.clone(),
    );
    let shutdown_token = shutdown.clone();
    let cancel_on_shutdown = cancellation.clone();
    let shutdown_watcher = tokio::spawn(async move {
        shutdown_token.cancelled().await;
        cancel_on_shutdown.cancel();
    });
    let completion = match run_on_demand_inner(
        &app,
        &cache,
        &target.profile,
        &lease,
        &worker_id,
        &cancellation,
        &shutdown,
    )
    .await
    {
        Ok(completion) => completion,
        Err(error) => failure_completion(&lease, error),
    };
    finish_lease(&app, &worker_id, &lease, &completion).await;
    shutdown_watcher.abort();
    finish_monitor(monitor, &app, &worker_id).await;
}

async fn run_on_demand_inner(
    app: &Arc<AppState>,
    cache: &ProviderCache,
    profile: &ProviderProfile,
    lease: &JobLease,
    worker_id: &str,
    cancellation: &CancellationToken,
    shutdown: &CancellationToken,
) -> Result<JobCompletion, String> {
    let provider = resolve_provider(cache, profile).await?;
    let context = ProvisionContext {
        run_id: lease.job.run_id.clone(),
        job_key: lease.job.job_key.clone(),
        attempt: lease.attempt,
        instance_name: format!(
            "act-{}-{}-{}",
            lease.job.run_id, lease.job.job_key, lease.attempt
        ),
    };
    let created = provider
        .provision(profile, &context)
        .await
        .map_err(|error| error.to_string())?;
    record_cloud_instance(
        app,
        profile,
        &created.id,
        &format!(
            "run:{}:{}:{}",
            lease.job.run_id, lease.job.job_key, lease.attempt
        ),
    );
    let result = run_on_created_instance(
        app,
        provider.clone(),
        profile,
        &created.id,
        lease,
        worker_id,
        cancellation,
        shutdown,
    )
    .await;
    match provider.destroy(profile, &created.id).await {
        Ok(()) => {
            if let Some(state_dir) = app.settings.state_dir.as_deref() {
                remove_cloud_instance(state_dir, &created.id);
            }
        }
        Err(error) => eprintln!(
            "warning: failed to destroy on-demand instance {} for run {}/{}: {error}",
            created.id, lease.job.run_id, lease.job.job_key
        ),
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_on_created_instance(
    app: &Arc<AppState>,
    provider: Arc<dyn CloudProvider>,
    profile: &ProviderProfile,
    instance_id: &str,
    lease: &JobLease,
    worker_id: &str,
    cancellation: &CancellationToken,
    shutdown: &CancellationToken,
) -> Result<JobCompletion, String> {
    let info = wait_until_ready(provider.as_ref(), profile, instance_id, cancellation).await?;
    let address = select_address(profile, &info)?;
    let (completion, healthy) = run_ssh_job(
        app,
        worker_id,
        lease,
        profile,
        &address,
        cancellation.clone(),
        shutdown.clone(),
    )
    .await;
    if !healthy && completion.result != JobResultKind::Cancelled {
        return Err(completion
            .message
            .unwrap_or_else(|| "remote SSH execution failed".to_owned()));
    }
    Ok(completion)
}

#[allow(clippy::too_many_arguments)]
async fn run_pool_job(
    app: Arc<AppState>,
    provider: Arc<dyn CloudProvider>,
    pool: String,
    host_id: String,
    profile: ProviderProfile,
    address: String,
    lease: JobLease,
    worker_id: String,
    shutdown: CancellationToken,
) -> bool {
    let _ = &provider;
    let cancellation = CancellationToken::new();
    let monitor = spawn_lease_monitor(
        app.clone(),
        worker_id.clone(),
        lease.lease_id.clone(),
        lease.renew_after_ms,
        cancellation.clone(),
    );
    let shutdown_token = shutdown.clone();
    let cancel_on_shutdown = cancellation.clone();
    let shutdown_watcher = tokio::spawn(async move {
        shutdown_token.cancelled().await;
        cancel_on_shutdown.cancel();
    });
    let (completion, healthy) = run_ssh_job(
        &app,
        &worker_id,
        &lease,
        &profile,
        &address,
        cancellation.clone(),
        shutdown.clone(),
    )
    .await;
    finish_lease(&app, &worker_id, &lease, &completion).await;
    shutdown_watcher.abort();
    finish_monitor(monitor, &app, &worker_id).await;
    let _ = (pool, host_id);
    healthy
}

fn spawn_lease_monitor(
    app: Arc<AppState>,
    worker_id: String,
    lease_id: String,
    renew_after_ms: u64,
    cancellation: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(renew_after_ms.max(50)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = cancellation.cancelled() => break,
                _ = ticker.tick() => {
                    let timing = app.settings.timing();
                    let now = now_unix_ms();
                    let result = {
                        let Ok(mut state) = app.state.lock() else {
                            break;
                        };
                        let expired = state.expire_leases(now, &timing);
                        let result = state.renew_lease(&worker_id, &lease_id, &timing, now);
                        if expired || result.is_ok() {
                            app.persist(&state);
                        }
                        result
                    };
                    match result {
                        Ok((true, _)) => cancellation.cancel(),
                        Ok((false, _)) => {}
                        Err(LeaseOpError::NotFound | LeaseOpError::Forbidden | LeaseOpError::Conflict(_)) => {
                            cancellation.cancel();
                            break;
                        }
                    }
                }
            }
        }
    })
}

async fn finish_monitor(monitor: tokio::task::JoinHandle<()>, app: &AppState, worker_id: &str) {
    monitor.abort();
    let _ = monitor.await;
    if let Ok(mut state) = app.state.lock() {
        state.workers.remove(worker_id);
    }
}

async fn finish_lease(
    app: &AppState,
    worker_id: &str,
    lease: &JobLease,
    completion: &JobCompletion,
) {
    let changed = {
        let Ok(mut state) = app.state.lock() else {
            return;
        };
        match state.complete_lease(worker_id, &lease.lease_id, completion) {
            Ok(()) => {
                state.workers.remove(worker_id);
                app.persist(&state);
                true
            }
            Err(error) => {
                eprintln!(
                    "warning: failed to complete cloud lease {}: {error:?}",
                    lease.lease_id
                );
                false
            }
        }
    };
    if changed {
        app.notify.notify_waiters();
    }
}

fn failure_completion(lease: &JobLease, message: impl Into<String>) -> JobCompletion {
    JobCompletion {
        protocol_version: PROTOCOL_VERSION,
        lease_id: lease.lease_id.clone(),
        result: JobResultKind::Failure,
        outputs: BTreeMap::new(),
        message: Some(message.into()),
    }
}

fn cancelled_completion(lease: &JobLease) -> JobCompletion {
    JobCompletion {
        protocol_version: PROTOCOL_VERSION,
        lease_id: lease.lease_id.clone(),
        result: JobResultKind::Cancelled,
        outputs: BTreeMap::new(),
        message: None,
    }
}

async fn wait_until_ready(
    provider: &dyn CloudProvider,
    profile: &ProviderProfile,
    instance_id: &str,
    cancellation: &CancellationToken,
) -> Result<InstanceInfo, String> {
    let timeout = std::env::var("ACT_CLOUD_READY_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(300));
    let started = Instant::now();
    loop {
        if cancellation.is_cancelled() {
            return Err("cancelled before cloud host became ready".to_owned());
        }
        match provider.describe(profile, instance_id).await {
            Ok(info) => {
                if info.state == InstanceState::Failed {
                    return Err(format!("cloud instance {instance_id} entered failed state"));
                }
                if info.state == InstanceState::Running
                    && let Some(address) = select_address(profile, &info).ok()
                    && ssh::check_host(&profile.ssh, &address).await.is_ok()
                {
                    return Ok(info);
                }
            }
            Err(error) => {
                if started.elapsed() > timeout {
                    return Err(format!(
                        "timed out waiting for cloud instance {instance_id}: {error}"
                    ));
                }
            }
        }
        if started.elapsed() > timeout {
            return Err(format!(
                "timed out waiting for cloud instance {instance_id} to become SSH-ready"
            ));
        }
        tokio::select! {
            _ = cancellation.cancelled() => {
                return Err("cancelled before cloud host became ready".to_owned());
            }
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
    }
}

fn select_address(profile: &ProviderProfile, info: &InstanceInfo) -> Result<String, String> {
    if profile.network.public_ip {
        info.public_ip
            .clone()
            .filter(|address| !address.is_empty())
            .ok_or_else(|| format!("instance {} has no public IP address", info.id))
    } else {
        info.public_ip
            .clone()
            .or_else(|| info.private_ip.clone())
            .filter(|address| !address.is_empty())
            .ok_or_else(|| format!("instance {} has no reachable IP address", info.id))
    }
}

async fn health_check_host(
    provider: &dyn CloudProvider,
    profile: &ProviderProfile,
    address: &str,
    instance_id: &str,
) -> Result<(), String> {
    let info = provider
        .describe(profile, instance_id)
        .await
        .map_err(|error| error.to_string())?;
    if info.state != InstanceState::Running {
        return Err(format!("cloud instance is {:?}", info.state));
    }
    ssh::check_host(&profile.ssh, address).await
}

async fn run_ssh_job(
    app: &Arc<AppState>,
    worker_id: &str,
    lease: &JobLease,
    profile: &ProviderProfile,
    address: &str,
    cancellation: CancellationToken,
    shutdown: CancellationToken,
) -> (JobCompletion, bool) {
    let mut lease_copy = lease.clone();
    let tunnels = ssh::prepare_runtime_tunnels(
        &mut lease_copy,
        &profile.ssh,
        profile.network.reverse_tunnel,
    );
    let remote = ssh::remote_worker_command(&profile.ssh);
    let args = ssh::build_ssh_args(&profile.ssh, address, &tunnels, &remote);
    let mut command = Command::new(ssh::ssh_program());
    command.args(&args);
    command.stdin(std::process::Stdio::piped());
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    command.kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return (
                failure_completion(lease, format!("failed to start ssh to {address}: {error}")),
                false,
            );
        }
    };
    let mut stdin = child.stdin.take();
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = child.kill().await;
            return (
                failure_completion(lease, "ssh child has no stdout pipe".to_owned()),
                false,
            );
        }
    };
    let stderr = child.stderr.take();
    let stderr_buffer = Arc::new(Mutex::new(String::new()));
    let stderr_task = stderr.map(|stderr| {
        let buffer = stderr_buffer.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut guard = buffer.lock().await;
                if guard.len() < 4096 {
                    guard.push_str(&line);
                    guard.push('\n');
                }
            }
        })
    });
    let lease_line = match (StdioMessage::Lease {
        lease: Box::new(lease_copy),
    })
    .to_line()
    {
        Ok(line) => line,
        Err(error) => {
            let _ = child.kill().await;
            return (
                failure_completion(lease, format!("encode lease frame: {error}")),
                false,
            );
        }
    };
    if let Some(pipe) = stdin.as_mut()
        && let Err(error) = async {
            pipe.write_all(lease_line.as_bytes()).await?;
            pipe.flush().await
        }
        .await
    {
        let _ = child.kill().await;
        return (
            failure_completion(lease, format!("write lease frame to ssh: {error}")),
            false,
        );
    }

    let mut lines = BufReader::new(stdout).lines();
    let mut cancel_sent = false;
    let mut cancel_deadline: Option<Instant> = None;
    let mut remote_completion = false;
    let shutdown_token = shutdown.clone();
    let completion = loop {
        tokio::select! {
            line = lines.next_line() => {
                match line {
                    Ok(Some(line)) => match StdioMessage::from_line(&line) {
                        Ok(StdioMessage::Log { record }) => {
                            record_cloud_log(app, worker_id, &lease.lease_id, *record);
                        }
                        Ok(StdioMessage::Completion { completion }) => {
                            remote_completion = true;
                            break Some(*completion);
                        }
                        Ok(StdioMessage::Error { message }) => {
                            break Some(failure_completion(lease, format!("remote worker error: {message}")));
                        }
                        Ok(StdioMessage::Hello { .. }) => {}
                        Ok(_) => {}
                        Err(error) => {
                            break Some(failure_completion(lease, format!("invalid remote stdio frame: {error}")));
                        }
                    },
                    Ok(None) => break None,
                    Err(error) => {
                        break Some(failure_completion(lease, format!("read ssh stdout: {error}")));
                    }
                }
            }
            _ = cancellation.cancelled(), if !cancel_sent => {
                cancel_sent = true;
                cancel_deadline = Some(Instant::now() + Duration::from_secs(10));
                if let Some(pipe) = stdin.as_mut()
                    && let Ok(line) = StdioMessage::Cancel.to_line()
                {
                    let _ = pipe.write_all(line.as_bytes()).await;
                    let _ = pipe.flush().await;
                }
            }
            _ = shutdown_token.cancelled(), if !cancel_sent => {
                cancel_sent = true;
                cancel_deadline = Some(Instant::now() + Duration::from_secs(5));
                if let Some(pipe) = stdin.as_mut()
                    && let Ok(line) = StdioMessage::Cancel.to_line()
                {
                    let _ = pipe.write_all(line.as_bytes()).await;
                    let _ = pipe.flush().await;
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(200)), if cancel_deadline.is_some() => {
                if cancel_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    let _ = child.kill().await;
                    break Some(cancelled_completion(lease));
                }
            }
        }
    };
    drop(stdin);
    if let Some(task) = stderr_task {
        let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
    }
    let stderr_text = stderr_buffer.lock().await.clone();
    let healthy = remote_completion && !cancel_sent;
    let completion = match completion {
        Some(completion) => completion,
        None => {
            let status = child.wait().await.ok();
            let detail = if stderr_text.trim().is_empty() {
                format!("ssh exited without completion frame ({status:?})")
            } else {
                format!(
                    "remote worker exited without completion frame ({status:?}): {}",
                    stderr_text.trim()
                )
            };
            failure_completion(lease, detail)
        }
    };
    let _ = child.wait().await;
    (completion, healthy)
}

fn record_cloud_log(app: &AppState, worker_id: &str, lease_id: &str, record: LogRecord) {
    let outcome = {
        let Ok(mut state) = app.state.lock() else {
            return;
        };
        state.accept_log_batch(worker_id, lease_id, vec![record], &app.logs_dir)
    };
    if let Ok(outcome) = outcome
        && !outcome.accepted.is_empty()
        && let Err(error) = append_logs(&outcome.log_path, &outcome.accepted)
    {
        eprintln!("warning: failed to append cloud log: {error}");
    }
}

fn append_logs(path: &Path, records: &[LogRecord]) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create log directory: {error}"))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("open log file: {error}"))?;
    for record in records {
        let line = serde_json::to_string(record)
            .map_err(|error| format!("serialize log record: {error}"))?;
        writeln!(file, "{line}").map_err(|error| format!("write log record: {error}"))?;
    }
    Ok(())
}

fn random_suffix() -> String {
    format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos() & 0xffff_ffff)
            .unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(instance_id: &str) -> PersistedCloudInstance {
        PersistedCloudInstance {
            instance_id: instance_id.to_owned(),
            profile_kind: "aws".to_owned(),
            profile_name: "default".to_owned(),
            region: "us-east-1".to_owned(),
            zone: None,
            context: "pool".to_owned(),
        }
    }

    #[test]
    fn instance_ledger_round_trips_and_removes_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = record("i-123/abc");
        let second = record("i-456");
        write_cloud_record(dir.path(), &first).expect("write first");
        write_cloud_record(dir.path(), &second).expect("write second");
        let mut loaded = load_cloud_instances(dir.path());
        loaded.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].instance_id, "i-123/abc");
        assert_eq!(loaded[1].instance_id, "i-456");
        remove_cloud_instance(dir.path(), &first.instance_id);
        let loaded = load_cloud_instances(dir.path());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].instance_id, "i-456");
        assert!(!cloud_instance_file(dir.path(), "i-123/abc").exists());
    }

    #[test]
    fn empty_ledger_returns_no_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(load_cloud_instances(dir.path()).is_empty());
    }
}
