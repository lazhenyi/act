//! Job execution over SSH and lease monitoring for cloud workers.

use super::*;

pub(super) async fn run_on_demand_job(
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

pub(super) async fn run_on_demand_inner(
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
pub(super) async fn run_on_created_instance(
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
pub(super) async fn run_pool_job(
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

pub(super) fn spawn_lease_monitor(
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
                    let (result, snapshot) = {
                        let Ok(mut state) = app.state.lock() else {
                            break;
                        };
                        let expired = state.expire_leases(now, &timing);
                        let result = state.renew_lease(&worker_id, &lease_id, &timing, now);
                        let snapshot = if expired || result.is_ok() {
                            Some(state.snapshot())
                        } else {
                            None
                        };
                        (result, snapshot)
                    };
                    if let Some(snapshot) = snapshot {
                        app.persist(snapshot);
                    }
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

pub(super) async fn finish_monitor(
    monitor: tokio::task::JoinHandle<()>,
    app: &AppState,
    worker_id: &str,
) {
    monitor.abort();
    let _ = monitor.await;
    if let Ok(mut state) = app.state.lock() {
        state.workers.remove(worker_id);
    }
}

pub(super) async fn finish_lease(
    app: &AppState,
    worker_id: &str,
    lease: &JobLease,
    completion: &JobCompletion,
) {
    let snapshot = {
        let Ok(mut state) = app.state.lock() else {
            return;
        };
        match state.complete_lease(worker_id, &lease.lease_id, completion) {
            Ok(()) => {
                state.workers.remove(worker_id);
                Some(state.snapshot())
            }
            Err(error) => {
                eprintln!(
                    "warning: failed to complete cloud lease {}: {error:?}",
                    lease.lease_id
                );
                None
            }
        }
    };
    if let Some(snapshot) = snapshot {
        app.persist(snapshot);
        app.notify.notify_waiters();
    }
}

pub(super) fn failure_completion(lease: &JobLease, message: impl Into<String>) -> JobCompletion {
    JobCompletion {
        protocol_version: PROTOCOL_VERSION,
        lease_id: lease.lease_id.clone(),
        result: JobResultKind::Failure,
        outputs: BTreeMap::new(),
        message: Some(message.into()),
    }
}

pub(super) fn cancelled_completion(lease: &JobLease) -> JobCompletion {
    JobCompletion {
        protocol_version: PROTOCOL_VERSION,
        lease_id: lease.lease_id.clone(),
        result: JobResultKind::Cancelled,
        outputs: BTreeMap::new(),
        message: None,
    }
}

pub(super) async fn wait_until_ready(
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

pub(super) async fn run_ssh_job(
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

pub(super) fn record_cloud_log(app: &AppState, worker_id: &str, lease_id: &str, record: LogRecord) {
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

pub(super) fn append_logs(path: &Path, records: &[LogRecord]) -> Result<(), String> {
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

pub(super) fn random_suffix() -> String {
    format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos() & 0xffff_ffff)
            .unwrap_or_default()
    )
}
