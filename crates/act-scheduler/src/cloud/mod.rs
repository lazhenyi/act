//! Scheduler-driven cloud execution and host-pool orchestration.
//!
//! Cloud jobs are claimed in scheduler state with a fenced lease, provisioned
//! (on-demand) or borrowed from a scheduler-owned pool, executed through
//! `ssh <host> act-worker --stdio`, streamed into the normal masked log files,
//! and completed through the same lease machinery as HTTP workers.
use crate::api::AppState;
use crate::ssh;
use crate::state::{
    LeaseOpError, SchedulerState, Timing, WorkerRecord, dependencies_terminal, now_unix_ms,
};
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

mod execution;
mod jobs;
mod ledger;
mod provision;

#[cfg(test)]
mod tests;

use execution::*;
use jobs::*;
use ledger::*;
use provision::*;
