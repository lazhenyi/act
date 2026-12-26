//! Container option merging, mounts, and health-check translation.

use super::*;

fn convert_options_mounts(mounts: &[OptionMountSpec]) -> Result<Vec<Mount>, RunnerError> {
    let mut out = Vec::new();
    for mount in mounts {
        let target = mount.target.clone().ok_or_else(|| RunnerError::Message {
            message: "invalid --mount specification: target is required".to_owned(),
        })?;
        match mount.typ.as_str() {
            "bind" => {
                let source = mount.source.clone().ok_or_else(|| RunnerError::Message {
                    message: "invalid --mount specification: source is required for bind"
                        .to_owned(),
                })?;
                out.push(Mount::Bind {
                    source,
                    target,
                    read_only: false,
                });
            }
            "volume" => {
                out.push(Mount::Volume {
                    source: mount.source.clone().filter(|source| !source.is_empty()),
                    target,
                    read_only: false,
                });
            }
            "tmpfs" => {
                out.push(Mount::Tmpfs {
                    target,
                    options: None,
                });
            }
            other => {
                return Err(RunnerError::Message {
                    message: format!("invalid --mount specification: unsupported type '{other}'"),
                });
            }
        }
    }
    Ok(out)
}

/// Resolves whether workflow-supplied container options are restricted.
///
/// # Errors
///
/// Returns [`RunnerError::Message`] for an unknown policy value.
pub(crate) fn container_options_restricted(config: &Config) -> Result<bool, RunnerError> {
    match config.container_options_policy.as_str() {
        "" | "auto" => Ok(config.container_daemon_socket == "-"),
        "restrict" => Ok(true),
        "allow" => Ok(false),
        other => Err(RunnerError::Message {
            message: format!(
                "unknown container options policy \"{other}\", expected auto, restrict or allow"
            ),
        }),
    }
}

/// Applies parsed `--container-options` to a container spec.
///
/// Existing base binds and mounts are preserved, option-provided environment
/// and labels are additive, and explicit option values override base scalar
/// fields.
///
/// # Errors
///
/// Propagates option parsing, restricted-policy, and invalid-value errors.
pub(crate) fn apply_container_options(
    spec: &mut ContainerSpec,
    options: &str,
    restrict: bool,
    base_network_mode: &str,
    operator_cap_drop: &[String],
) -> Result<(), RunnerError> {
    if options.is_empty() {
        return Ok(());
    }
    let base_binds = spec.binds.clone();
    let patch = merge_container_options(&ContainerOptionMerge {
        options,
        restrict,
        base_network_mode,
        base_binds: &base_binds,
        operator_cap_drop,
        server_os: "linux",
    })?;
    if patch.privileged {
        spec.privileged = true;
    }
    if !patch.cap_add.is_empty() {
        spec.cap_add = patch.cap_add.clone();
    }
    if !patch.cap_drop.is_empty() {
        spec.cap_drop = patch.cap_drop.clone();
    }
    if let Some(userns) = &patch.userns_mode {
        spec.userns_mode = Some(userns.clone());
    }
    if let Some(mode) = &patch.network_mode {
        spec.network_mode = Some(mode.clone());
    }
    spec.binds = patch.binds.clone();
    if !patch.mounts.is_empty() {
        spec.mounts.extend(convert_options_mounts(&patch.mounts)?);
    }
    for (target, opts) in &patch.tmpfs {
        spec.mounts.push(Mount::Tmpfs {
            target: target.clone(),
            options: (!opts.is_empty()).then(|| opts.clone()),
        });
    }
    if let Some(entrypoint) = &patch.entrypoint {
        spec.entrypoint = vec![entrypoint.clone()];
    }
    if let Some(working_dir) = &patch.working_dir {
        spec.working_dir = Some(working_dir.clone());
    }
    if let Some(user) = &patch.user {
        spec.user = Some(user.clone());
    }
    if let Some(hostname) = &patch.hostname {
        spec.hostname = Some(hostname.clone());
    }
    if let Some(mode) = &patch.pid_mode {
        spec.pid_mode = Some(mode.clone());
    }
    if let Some(mode) = &patch.ipc_mode {
        spec.ipc_mode = Some(mode.clone());
    }
    if let Some(mode) = &patch.uts_mode {
        spec.uts_mode = Some(mode.clone());
    }
    if let Some(mode) = &patch.cgroupns_mode {
        spec.cgroupns_mode = Some(mode.clone());
    }
    if let Some(parent) = &patch.cgroup_parent {
        spec.cgroup_parent = Some(parent.clone());
    }
    if !patch.devices.is_empty() {
        spec.devices = patch.devices.clone();
    }
    if !patch.device_cgroup_rules.is_empty() {
        spec.device_cgroup_rules = patch.device_cgroup_rules.clone();
    }
    if !patch.device_requests.is_empty() {
        spec.device_requests = patch.device_requests.clone();
    }
    if !patch.volumes_from.is_empty() {
        spec.volumes_from = patch.volumes_from.clone();
    }
    if !patch.security_opt.is_empty() {
        spec.security_opt = patch.security_opt.clone();
    }
    if patch.masked_paths.is_some() {
        spec.masked_paths = patch.masked_paths.clone();
    }
    if patch.readonly_paths.is_some() {
        spec.readonly_paths = patch.readonly_paths.clone();
    }
    if !patch.storage_opt.is_empty() {
        spec.storage_opt = patch.storage_opt.clone();
    }
    if let Some(driver) = &patch.log_driver {
        spec.log_driver = Some(driver.clone());
    }
    if !patch.log_opts.is_empty() {
        spec.log_opts = patch.log_opts.clone();
    }
    if let Some(memory) = patch.memory_bytes {
        let memory = i64::try_from(memory).map_err(|_| RunnerError::Message {
            message: format!("memory limit is too large: {memory}"),
        })?;
        spec.memory_bytes = Some(memory);
    }
    if let Some(cpus) = patch.nano_cpus {
        spec.nano_cpus = Some(cpus);
    }
    if let Some(domainname) = &patch.domainname {
        spec.domainname = Some(domainname.clone());
    }
    if patch.readonly_rootfs {
        spec.readonly_rootfs = true;
    }
    if patch.init {
        spec.init = true;
    }
    if let Some(signal) = &patch.stop_signal {
        spec.stop_signal = Some(signal.clone());
    }
    if let Some(timeout) = patch.stop_timeout {
        spec.stop_timeout = Some(timeout);
    }
    if let Some(policy) = &patch.restart_policy {
        spec.restart_policy = Some(policy.clone());
    }
    spec.env.extend(patch.env.clone());
    for label in &patch.labels {
        let (key, value) = label
            .split_once('=')
            .map_or((label.as_str(), ""), |(key, value)| (key, value));
        spec.labels.insert(key.to_owned(), value.to_owned());
    }
    if !patch.published_ports.is_empty() {
        let standard =
            act_container::options::convert_to_standard_notation(&patch.published_ports)?;
        let (exposed, bindings) = parse_port_specs(&standard)?;
        for port in exposed {
            if !spec.exposed_ports.contains(&port) {
                spec.exposed_ports.push(port);
            }
        }
        for binding in bindings {
            if !binding.host_port.is_empty() {
                spec.port_bindings.push(binding);
            }
        }
    }
    if !patch.exposed_ports.is_empty() {
        for port in expand_exposed_ports(&patch.exposed_ports)? {
            if !spec.exposed_ports.contains(&port) {
                spec.exposed_ports.push(port);
            }
        }
    }
    if let Some(health) = build_health_check(&patch)? {
        spec.health_check = Some(health);
    }
    Ok(())
}

fn build_health_check(patch: &HostConfigPatch) -> Result<Option<HealthCheckSpec>, RunnerError> {
    let has_health = patch.health_cmd.is_some()
        || patch.health_interval.is_some()
        || patch.health_timeout.is_some()
        || patch.health_start_period.is_some()
        || patch.health_start_interval.is_some()
        || patch.health_retries.is_some()
        || patch.no_healthcheck;
    if !has_health {
        return Ok(None);
    }
    if patch.no_healthcheck && patch.health_cmd.is_some() {
        return Err(RunnerError::Message {
            message: "--no-healthcheck conflicts with --health-cmd".to_owned(),
        });
    }
    let test = if patch.no_healthcheck {
        vec!["NONE".to_owned()]
    } else if let Some(cmd) = &patch.health_cmd {
        vec!["CMD-SHELL".to_owned(), cmd.clone()]
    } else {
        Vec::new()
    };
    let duration = |value: &Option<String>, flag: &str| -> Result<Option<i64>, RunnerError> {
        value
            .as_deref()
            .map(|raw| parse_health_duration(raw, flag))
            .transpose()
    };
    let retries = patch
        .health_retries
        .as_deref()
        .map(|raw| {
            raw.trim().parse::<i64>().map_err(|_| RunnerError::Message {
                message: format!("invalid value for --health-retries: {raw}"),
            })
        })
        .transpose()?;
    if retries.is_some_and(|value| value < 0) {
        return Err(RunnerError::Message {
            message: "invalid value for --health-retries: must not be negative".to_owned(),
        });
    }
    Ok(Some(HealthCheckSpec {
        test,
        interval_ns: duration(&patch.health_interval, "--health-interval")?,
        timeout_ns: duration(&patch.health_timeout, "--health-timeout")?,
        retries,
        start_period_ns: duration(&patch.health_start_period, "--health-start-period")?,
        start_interval_ns: duration(&patch.health_start_interval, "--health-start-interval")?,
    }))
}

pub(super) fn parse_health_duration(raw: &str, flag: &str) -> Result<i64, RunnerError> {
    let text = raw.trim();
    let invalid = || RunnerError::Message {
        message: format!("invalid value for {flag}: {raw}"),
    };
    if text.is_empty() {
        return Err(invalid());
    }
    if let Ok(seconds) = text.parse::<f64>() {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(invalid());
        }
        return Ok((seconds * 1_000_000_000.0).round() as i64);
    }
    let mut total = 0.0_f64;
    let mut rest = text;
    while !rest.is_empty() {
        let number_len = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_digit() || *byte == b'.')
            .count();
        if number_len == 0 {
            return Err(invalid());
        }
        let value: f64 = rest[..number_len].parse().map_err(|_| invalid())?;
        rest = &rest[number_len..];
        let unit_len = rest
            .bytes()
            .take_while(|byte| !byte.is_ascii_digit() && *byte != b'.')
            .count();
        if unit_len == 0 {
            return Err(invalid());
        }
        let unit = &rest[..unit_len];
        rest = &rest[unit_len..];
        let multiplier = match unit {
            "ns" => 1.0,
            "us" | "µs" => 1_000.0,
            "ms" => 1_000_000.0,
            "s" => 1_000_000_000.0,
            "m" => 60_000_000_000.0,
            "h" => 3_600_000_000_000.0,
            _ => return Err(invalid()),
        };
        total += value * multiplier;
    }
    if !total.is_finite() || total < 0.0 {
        return Err(invalid());
    }
    Ok(total.round() as i64)
}
