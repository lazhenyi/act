//! Cloud provider resolution, instance provisioning, and address readiness.

use super::*;

pub(super) async fn resolve_provider(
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

pub(super) async fn provision_host(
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

pub(super) async fn destroy_provisioned_result(
    app: &AppState,
    result: Result<Box<ProvisionedHost>, String>,
) {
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

pub(super) fn select_address(
    profile: &ProviderProfile,
    info: &InstanceInfo,
) -> Result<String, String> {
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

pub(super) async fn health_check_host(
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
