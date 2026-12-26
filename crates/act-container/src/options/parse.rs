//! Parsing of `--container-options` into a mergeable host config patch.
//!
//! Owns shell-style word splitting, raw option extraction, mount parsing,
//! and materialization of [`HostConfigPatch`].

use crate::types::RestartPolicySpec;

use super::*;

/// Splits an option string into words with POSIX shell quoting rules.
///
/// Handles the quoting forms act encounters: single quotes, double quotes, and
/// backslash escapes.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] for unterminated quotes or a trailing
/// backslash.
pub fn shell_split(input: &str) -> Result<Vec<String>, ContainerError> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        closed = true;
                        break;
                    }
                    current.push(inner);
                }
                if !closed {
                    return Err(ContainerError::Options(format!(
                        "Cannot split container options: '{input}': unterminated single quote"
                    )));
                }
            }
            '"' => {
                in_word = true;
                let mut closed = false;
                while let Some(inner) = chars.next() {
                    if inner == '"' {
                        closed = true;
                        break;
                    }
                    if inner == '\\' {
                        match chars.peek().copied() {
                            Some(next @ ('"' | '\\' | '$' | '`' | '\n')) => {
                                chars.next();
                                if next != '\n' {
                                    current.push(next);
                                }
                            }
                            Some(_) => current.push('\\'),
                            None => {
                                return Err(ContainerError::Options(format!(
                                    "Cannot split container options: '{input}': trailing backslash"
                                )));
                            }
                        }
                    } else {
                        current.push(inner);
                    }
                }
                if !closed {
                    return Err(ContainerError::Options(format!(
                        "Cannot split container options: '{input}': unterminated double quote"
                    )));
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some(next) => current.push(next),
                    None => {
                        return Err(ContainerError::Options(format!(
                            "Cannot split container options: '{input}': trailing backslash"
                        )));
                    }
                }
            }
            other => {
                in_word = true;
                current.push(other);
            }
        }
    }
    if in_word {
        words.push(current);
    }
    Ok(words)
}

/// Parsed `--mount` value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MountSpec {
    /// Mount type (`bind`, `volume`, `tmpfs`, ...).
    pub typ: String,
    /// Mount source.
    pub source: Option<String>,
    /// Mount target inside the container.
    pub target: Option<String>,
    /// Volume driver.
    pub volume_driver: Option<String>,
    /// Volume driver options as `key=value` pairs.
    pub volume_opts: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct RawContainerOptions {
    pub(super) env_file: Vec<String>,
    pub(super) label_file: Vec<String>,
    pub(super) security_opt: Vec<String>,
    pub(super) privileged: bool,
    pub(super) cap_add: Vec<String>,
    pub(super) cap_drop: Vec<String>,
    pub(super) pid_mode: Option<String>,
    pub(super) ipc_mode: Option<String>,
    pub(super) uts_mode: Option<String>,
    pub(super) userns_mode: Option<String>,
    pub(super) cgroupns_mode: Option<String>,
    pub(super) cgroup_parent: Option<String>,
    pub(super) volumes: Vec<String>,
    pub(super) mounts: Vec<MountSpec>,
    pub(super) devices: Vec<String>,
    pub(super) device_cgroup_rules: Vec<String>,
    pub(super) gpus: Option<String>,
    pub(super) volumes_from: Vec<String>,
    pub(super) network_mode: Option<String>,
    pub(super) tmpfs: Vec<String>,
    pub(super) storage_opt: Vec<String>,
    pub(super) log_driver: Option<String>,
    pub(super) log_opts: Vec<String>,
    pub(super) memory: Option<String>,
    pub(super) cpus: Option<String>,
    pub(super) user: Option<String>,
    pub(super) hostname: Option<String>,
    pub(super) working_dir: Option<String>,
    pub(super) entrypoint: Option<String>,
    pub(super) domainname: Option<String>,
    pub(super) env: Vec<String>,
    pub(super) labels: Vec<String>,
    pub(super) published: Vec<String>,
    pub(super) exposed: Vec<String>,
    pub(super) health_cmd: Option<String>,
    pub(super) health_interval: Option<String>,
    pub(super) health_timeout: Option<String>,
    pub(super) health_start_period: Option<String>,
    pub(super) health_start_interval: Option<String>,
    pub(super) health_retries: Option<String>,
    pub(super) no_healthcheck: bool,
    pub(super) readonly_rootfs: bool,
    pub(super) init: bool,
    pub(super) stop_signal: Option<String>,
    pub(super) stop_timeout: Option<String>,
    pub(super) restart_policy: Option<String>,
}

/// Merged host configuration produced from `--container-options`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostConfigPatch {
    /// Run privileged.
    pub privileged: bool,
    /// Added capabilities.
    pub cap_add: Vec<String>,
    /// Dropped capabilities.
    pub cap_drop: Vec<String>,
    /// PID namespace mode.
    pub pid_mode: Option<String>,
    /// IPC namespace mode.
    pub ipc_mode: Option<String>,
    /// UTS namespace mode.
    pub uts_mode: Option<String>,
    /// User namespace mode.
    pub userns_mode: Option<String>,
    /// cgroup namespace mode.
    pub cgroupns_mode: Option<String>,
    /// Parent cgroup.
    pub cgroup_parent: Option<String>,
    /// Device mappings.
    pub devices: Vec<DeviceMapping>,
    /// Device cgroup rules.
    pub device_cgroup_rules: Vec<String>,
    /// CDI/GPU device requests.
    pub device_requests: Vec<DeviceRequest>,
    /// Volumes inherited from other containers.
    pub volumes_from: Vec<String>,
    /// Network mode after merging.
    pub network_mode: Option<String>,
    /// Bind/volume specification strings.
    pub binds: Vec<String>,
    /// Structured mounts.
    pub mounts: Vec<MountSpec>,
    /// Raw security options after validation.
    pub security_opt: Vec<String>,
    /// Masked paths when `systempaths=unconfined` was requested.
    pub masked_paths: Option<Vec<String>>,
    /// Readonly paths when `systempaths=unconfined` was requested.
    pub readonly_paths: Option<Vec<String>>,
    /// tmpfs mounts.
    pub tmpfs: Vec<(String, String)>,
    /// Storage driver options.
    pub storage_opt: BTreeMap<String, String>,
    /// Logging driver.
    pub log_driver: Option<String>,
    /// Logging options.
    pub log_opts: BTreeMap<String, String>,
    /// Memory limit in bytes.
    pub memory_bytes: Option<u64>,
    /// CPU limit in nano-CPUs.
    pub nano_cpus: Option<i64>,
    /// Container user override.
    pub user: Option<String>,
    /// Container hostname override.
    pub hostname: Option<String>,
    /// Working directory override.
    pub working_dir: Option<String>,
    /// Entrypoint override.
    pub entrypoint: Option<String>,
    /// Domain name override.
    pub domainname: Option<String>,
    /// Environment additions.
    pub env: Vec<String>,
    /// Label additions.
    pub labels: Vec<String>,
    /// Published port entries.
    pub published_ports: Vec<String>,
    /// Exposed ports.
    pub exposed_ports: Vec<String>,
    /// Health command.
    pub health_cmd: Option<String>,
    /// Health interval.
    pub health_interval: Option<String>,
    /// Health timeout.
    pub health_timeout: Option<String>,
    /// Health start period.
    pub health_start_period: Option<String>,
    /// Health start interval.
    pub health_start_interval: Option<String>,
    /// Health retries.
    pub health_retries: Option<String>,
    /// Disable the image health check.
    pub no_healthcheck: bool,
    /// Read-only root filesystem.
    pub readonly_rootfs: bool,
    /// Run an init process.
    pub init: bool,
    /// Signal sent to stop the container.
    pub stop_signal: Option<String>,
    /// Seconds to wait before killing the container.
    pub stop_timeout: Option<i64>,
    /// Container restart policy.
    pub restart_policy: Option<RestartPolicySpec>,
}

impl HostConfigPatch {
    /// Returns whether any bind specification points at host storage.
    pub fn has_host_bind(&self) -> bool {
        self.binds.iter().any(|bind| is_host_bind(bind))
    }
}

/// Inputs to [`merge_container_options`].
#[derive(Debug, Clone, Copy)]
pub struct ContainerOptionMerge<'a> {
    /// Raw `--container-options` string.
    pub options: &'a str,
    /// Reject options that reach host resources or weaken isolation.
    pub restrict: bool,
    /// Network mode act selected for the container.
    pub base_network_mode: &'a str,
    /// Existing operator-provided bind strings.
    pub base_binds: &'a [String],
    /// Operator-provided `--container-cap-drop` capabilities.
    pub operator_cap_drop: &'a [String],
    /// Daemon operating system (`linux` or `windows`).
    pub server_os: &'a str,
}

/// Parses and merges a `--container-options` string into host config overrides.
///
/// The network mode defaults to `base_network_mode`, the restricted policy
/// checks raw file options before materialization and host config afterwards,
/// base binds are preserved, and operator capability drops survive the merge.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] for parse failures, policy rejections
/// (wrapped with [`UNSAFE_OPTIONS_HINT`]), and invalid option values.
pub fn merge_container_options(
    merge: &ContainerOptionMerge<'_>,
) -> Result<HostConfigPatch, ContainerError> {
    let mut raw = parse_raw_container_options(merge.options)?;
    if raw.network_mode.is_none() {
        raw.network_mode = Some(merge.base_network_mode.to_owned());
    }
    if merge.restrict {
        check_restricted_file_options(&raw).map_err(|err| restrict_error(merge.options, err))?;
    }
    let mut host = materialize_options(&raw, merge.server_os)?;
    if merge.restrict {
        check_restricted_host_config(&host, merge.base_network_mode)
            .map_err(|err| restrict_error(merge.options, err))?;
    }

    let raw_binds = std::mem::take(&mut host.binds);
    let mut binds = merge.base_binds.to_vec();
    binds.extend(raw_binds);
    host.binds = binds;

    let mut cap_drop = if host.cap_drop.is_empty() {
        merge.operator_cap_drop.to_vec()
    } else {
        std::mem::take(&mut host.cap_drop)
    };
    let mut cap_add = std::mem::take(&mut host.cap_add);
    keep_operator_cap_drop(&mut cap_add, &mut cap_drop, merge.operator_cap_drop);
    host.cap_add = cap_add;
    host.cap_drop = cap_drop;

    Ok(host)
}

fn restrict_error(options: &str, source: ContainerError) -> ContainerError {
    ContainerError::Options(format!(
        "container options {options:?} are not allowed ({UNSAFE_OPTIONS_HINT}): {source}"
    ))
}

fn parse_raw_container_options(options: &str) -> Result<RawContainerOptions, ContainerError> {
    let mut raw = RawContainerOptions::default();
    let words = shell_split(options)?;
    let mut i = 0;
    while i < words.len() {
        let word = &words[i];
        i += 1;
        if word == "--" {
            break;
        }
        if !word.starts_with('-') || word == "-" {
            return Err(ContainerError::Options(format!(
                "Cannot parse container options: unexpected argument '{word}'"
            )));
        }
        let (flag, inline_value) = if let Some(rest) = word.strip_prefix("--") {
            match rest.split_once('=') {
                Some((name, value)) => (format!("--{name}"), Some(value.to_owned())),
                None => (word.clone(), None),
            }
        } else if let Some(rest) = word.strip_prefix('-') {
            if let Some((name, value)) = rest.split_once('=') {
                (format!("-{name}"), Some(value.to_owned()))
            } else if rest.len() > 1 {
                (format!("-{rest}"), None)
            } else {
                (word.clone(), None)
            }
        } else {
            unreachable!("flag prefix checked above")
        };

        let take_value = |inline: Option<String>, words: &[String], i: &mut usize| {
            if let Some(value) = inline {
                return Ok(value);
            }
            let Some(value) = words.get(*i) else {
                return Err(ContainerError::Options(format!(
                    "flag needs an argument: {flag}"
                )));
            };
            *i += 1;
            Ok(value.clone())
        };

        match flag.as_str() {
            "--privileged" => raw.privileged = true,
            "--no-healthcheck" => raw.no_healthcheck = true,
            "--read-only" => raw.readonly_rootfs = true,
            "--init" => raw.init = true,
            "--stop-signal" => raw.stop_signal = Some(take_value(inline_value, &words, &mut i)?),
            "--stop-timeout" => raw.stop_timeout = Some(take_value(inline_value, &words, &mut i)?),
            "--restart" => raw.restart_policy = Some(take_value(inline_value, &words, &mut i)?),
            "--cap-add" => raw.cap_add.push(take_value(inline_value, &words, &mut i)?),
            "--cap-drop" => raw.cap_drop.push(take_value(inline_value, &words, &mut i)?),
            "--pid" => raw.pid_mode = Some(take_value(inline_value, &words, &mut i)?),
            "--ipc" => raw.ipc_mode = Some(take_value(inline_value, &words, &mut i)?),
            "--uts" => raw.uts_mode = Some(take_value(inline_value, &words, &mut i)?),
            "--userns" => raw.userns_mode = Some(take_value(inline_value, &words, &mut i)?),
            "--cgroupns" => raw.cgroupns_mode = Some(take_value(inline_value, &words, &mut i)?),
            "--cgroup-parent" => {
                raw.cgroup_parent = Some(take_value(inline_value, &words, &mut i)?)
            }
            "--volume" | "-v" => raw.volumes.push(take_value(inline_value, &words, &mut i)?),
            "--mount" => {
                let value = take_value(inline_value, &words, &mut i)?;
                raw.mounts.push(parse_mount_spec(&value)?);
            }
            "--device" => raw.devices.push(take_value(inline_value, &words, &mut i)?),
            "--device-cgroup-rule" => {
                raw.device_cgroup_rules
                    .push(take_value(inline_value, &words, &mut i)?)
            }
            "--gpus" => raw.gpus = Some(take_value(inline_value, &words, &mut i)?),
            "--volumes-from" => raw
                .volumes_from
                .push(take_value(inline_value, &words, &mut i)?),
            "--network" => raw.network_mode = Some(take_value(inline_value, &words, &mut i)?),
            "--env-file" => raw.env_file.push(take_value(inline_value, &words, &mut i)?),
            "--label-file" => raw
                .label_file
                .push(take_value(inline_value, &words, &mut i)?),
            "--security-opt" => raw
                .security_opt
                .push(take_value(inline_value, &words, &mut i)?),
            "--tmpfs" => raw.tmpfs.push(take_value(inline_value, &words, &mut i)?),
            "--storage-opt" => raw
                .storage_opt
                .push(take_value(inline_value, &words, &mut i)?),
            "--log-driver" => raw.log_driver = Some(take_value(inline_value, &words, &mut i)?),
            "--log-opt" => raw.log_opts.push(take_value(inline_value, &words, &mut i)?),
            "--memory" | "-m" => raw.memory = Some(take_value(inline_value, &words, &mut i)?),
            "--cpus" => raw.cpus = Some(take_value(inline_value, &words, &mut i)?),
            "--user" | "-u" => raw.user = Some(take_value(inline_value, &words, &mut i)?),
            "--hostname" | "-h" => raw.hostname = Some(take_value(inline_value, &words, &mut i)?),
            "--working-dir" | "-w" => {
                raw.working_dir = Some(take_value(inline_value, &words, &mut i)?);
            }
            "--entrypoint" => raw.entrypoint = Some(take_value(inline_value, &words, &mut i)?),
            "--domainname" => raw.domainname = Some(take_value(inline_value, &words, &mut i)?),
            "--env" | "-e" => raw.env.push(take_value(inline_value, &words, &mut i)?),
            "--label" | "-l" => raw.labels.push(take_value(inline_value, &words, &mut i)?),
            "--publish" | "-p" => raw
                .published
                .push(take_value(inline_value, &words, &mut i)?),
            "--expose" => raw.exposed.push(take_value(inline_value, &words, &mut i)?),
            "--health-cmd" => raw.health_cmd = Some(take_value(inline_value, &words, &mut i)?),
            "--health-interval" => {
                raw.health_interval = Some(take_value(inline_value, &words, &mut i)?);
            }
            "--health-timeout" => {
                raw.health_timeout = Some(take_value(inline_value, &words, &mut i)?);
            }
            "--health-start-period" => {
                raw.health_start_period = Some(take_value(inline_value, &words, &mut i)?);
            }
            "--health-start-interval" => {
                raw.health_start_interval = Some(take_value(inline_value, &words, &mut i)?);
            }
            "--health-retries" => {
                raw.health_retries = Some(take_value(inline_value, &words, &mut i)?);
            }
            other => {
                return Err(ContainerError::Options(format!(
                    "Cannot parse container options: unknown flag: {other}"
                )));
            }
        }
    }
    Ok(raw)
}

fn parse_mount_spec(value: &str) -> Result<MountSpec, ContainerError> {
    let mut spec = MountSpec::default();
    for field in value.split(',') {
        let Some((key, val)) = field.split_once('=') else {
            return Err(ContainerError::Options(format!(
                "invalid --mount specification: invalid field code '{field}'"
            )));
        };
        match key.trim() {
            "type" => spec.typ = val.trim().to_owned(),
            "source" | "src" => spec.source = Some(val.trim().to_owned()),
            "target" | "destination" | "dst" => spec.target = Some(val.trim().to_owned()),
            "volume-driver" => spec.volume_driver = Some(val.trim().to_owned()),
            "volume-opt" => {
                let (k, v) = val.split_once('=').ok_or_else(|| {
                    ContainerError::Options(format!(
                        "invalid --mount specification: invalid volume-opt '{val}'"
                    ))
                })?;
                spec.volume_opts.push((k.to_owned(), v.to_owned()));
            }
            "readonly" | "ro" => {
                if val.eq_ignore_ascii_case("true") || val == "1" {
                    spec.typ = spec.typ.clone();
                }
            }
            other => {
                return Err(ContainerError::Options(format!(
                    "invalid --mount specification: unknown field '{other}'"
                )));
            }
        }
    }
    if spec.typ.is_empty() {
        spec.typ = "volume".to_owned();
    }
    Ok(spec)
}

fn materialize_options(
    raw: &RawContainerOptions,
    server_os: &str,
) -> Result<HostConfigPatch, ContainerError> {
    let mut host = HostConfigPatch {
        privileged: raw.privileged,
        cap_add: raw.cap_add.clone(),
        cap_drop: raw.cap_drop.clone(),
        pid_mode: raw.pid_mode.clone(),
        ipc_mode: raw.ipc_mode.clone(),
        uts_mode: raw.uts_mode.clone(),
        userns_mode: raw.userns_mode.clone(),
        cgroupns_mode: raw.cgroupns_mode.clone(),
        cgroup_parent: raw.cgroup_parent.clone(),
        volumes_from: raw.volumes_from.clone(),
        network_mode: raw.network_mode.clone(),
        binds: raw.volumes.clone(),
        mounts: raw.mounts.clone(),
        tmpfs: raw
            .tmpfs
            .iter()
            .map(|entry| {
                let (path, options) = match entry.split_once(':') {
                    Some((path, options)) => (path.to_owned(), options.to_owned()),
                    None => (entry.clone(), String::new()),
                };
                (path, options)
            })
            .collect(),
        log_driver: raw.log_driver.clone(),
        user: raw.user.clone(),
        hostname: raw.hostname.clone(),
        working_dir: raw.working_dir.clone(),
        entrypoint: raw.entrypoint.clone(),
        domainname: raw.domainname.clone(),
        env: raw.env.clone(),
        labels: raw.labels.clone(),
        published_ports: raw.published.clone(),
        exposed_ports: raw.exposed.clone(),
        health_cmd: raw.health_cmd.clone(),
        health_interval: raw.health_interval.clone(),
        health_timeout: raw.health_timeout.clone(),
        health_start_period: raw.health_start_period.clone(),
        health_start_interval: raw.health_start_interval.clone(),
        health_retries: raw.health_retries.clone(),
        no_healthcheck: raw.no_healthcheck,
        readonly_rootfs: raw.readonly_rootfs,
        init: raw.init,
        stop_signal: raw
            .stop_signal
            .as_deref()
            .map(parse_stop_signal)
            .transpose()?,
        stop_timeout: raw
            .stop_timeout
            .as_deref()
            .map(parse_stop_timeout)
            .transpose()?,
        restart_policy: raw
            .restart_policy
            .as_deref()
            .map(parse_restart_policy)
            .transpose()?,
        ..HostConfigPatch::default()
    };

    if let Some(mode) = &raw.cgroupns_mode
        && !matches!(mode.as_str(), "" | "private" | "host")
    {
        return Err(ContainerError::Options(format!(
            "invalid value for --cgroupns: {mode}"
        )));
    }

    for device in &raw.devices {
        if is_cdi_qualified_name(device) {
            host.device_requests.push(DeviceRequest {
                driver: "cdi".to_owned(),
                device_ids: vec![device.clone()],
            });
            continue;
        }
        validate_device(device, server_os)?;
        match parse_device(device, server_os)? {
            ParsedDevice::Mapping(mapping) => host.devices.push(mapping),
            ParsedDevice::Cdi(request) => host.device_requests.push(request),
        }
    }
    if let Some(gpus) = &raw.gpus {
        host.device_requests.push(DeviceRequest {
            driver: String::new(),
            device_ids: vec![gpus.clone()],
        });
    }
    for rule in &raw.device_cgroup_rules {
        validate_device_cgroup_rule(rule)?;
        host.device_cgroup_rules.push(rule.clone());
    }
    if !raw.security_opt.is_empty() {
        let parsed = parse_security_opts(&raw.security_opt)?;
        let (filtered, masked, readonly) = parse_system_paths(parsed);
        host.security_opt = filtered;
        host.masked_paths = masked;
        host.readonly_paths = readonly;
    }
    if !raw.storage_opt.is_empty() {
        host.storage_opt = parse_storage_opts(&raw.storage_opt)?;
    }
    if let Some(driver) = &raw.log_driver {
        host.log_opts = parse_logging_opts(driver, &raw.log_opts)?;
    } else if !raw.log_opts.is_empty() {
        host.log_opts = parse_logging_opts("", &raw.log_opts)?;
    }
    if let Some(memory) = &raw.memory {
        host.memory_bytes = Some(parse_memory_bytes(memory)?);
    }
    if let Some(cpus) = &raw.cpus {
        let value: f64 = cpus
            .parse()
            .map_err(|_| ContainerError::Options(format!("invalid value for --cpus: {cpus}")))?;
        if !value.is_finite() || value < 0.0 {
            return Err(ContainerError::Options(format!(
                "invalid value for --cpus: {cpus}"
            )));
        }
        host.nano_cpus = Some((value * 1_000_000_000.0).round() as i64);
    }
    Ok(host)
}
