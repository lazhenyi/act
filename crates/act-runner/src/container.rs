//! Container job and service-container lifecycle and configuration helpers.
//!
//! Daemon access goes through [`act_container::ContainerRuntime`]; this module
//! decides *what* to run and *how* to translate runner defaults.
//!
//! The Linux container environment constants are fixed: the act path is
//! `/var/run/act`, the workspace is the host workdir translated to a Linux
//! path, and `RUNNER_*` values use the defaults below.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use act_container::options::{
    ContainerOptionMerge, HostConfigPatch, MountSpec as OptionMountSpec, merge_container_options,
};
use act_container::{
    ContainerError, ContainerId, ContainerName, ContainerPath, ContainerRuntime, ContainerSpec,
    EnsureImageRequest, FileEntry, Health, HealthCheckSpec, ImageRef, LogStream, Mount,
    NetworkName, Platform, PortBinding, RegistryAuth, RemoveContainerRequest, VolumeName, log_sink,
};
use act_workflow::workflow::ContainerSpec as WorkflowContainerSpec;
use act_workflow::workflow::Job;

use crate::context::{Config, RunContext, create_container_name};
use crate::error::RunnerError;
use crate::expression::ExpressionEvaluator;
use crate::log::RunLogger;

// --- Linux container environment extensions ---

/// Act's runner files directory inside Linux containers.
pub const CONTAINER_ACT_PATH: &str = "/var/run/act";

/// Default path used when a container image exposes no `PATH` variable.
pub const DEFAULT_CONTAINER_PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Default daemon socket path used when no socket is configured.
pub const DEFAULT_DOCKER_SOCKET: &str = "/var/run/docker.sock";

const RUNNER_TOOL_CACHE: &str = "/opt/hostedtoolcache";
const RUNNER_TEMP: &str = "/tmp";
const SERVICE_HEALTH_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Translates a host workdir into the container-visible Linux path.
///
/// Absolute host paths are returned as-is on Unix; Windows drive paths map to
/// `/mnt/<drive>/...`; Linux-style paths passed on Windows are rejected.
///
/// # Errors
///
/// Returns [`RunnerError::Message`] when the path cannot be made absolute or is
/// a Linux path on Windows.
pub fn to_container_path(path: &str) -> Result<String, RunnerError> {
    if cfg!(windows) && path.contains('/') {
        return Err(RunnerError::Message {
            message: "You cannot specify linux style local paths (/mnt/etc) on Windows as it does not understand them.".to_owned(),
        });
    }
    let absolute = std::path::absolute(path).map_err(|error| RunnerError::Message {
        message: error.to_string(),
    })?;
    let text = absolute.to_string_lossy().into_owned();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    if cfg!(windows)
        && let Some(converted) = convert_windows_path(text)
    {
        return Ok(converted);
    }
    Ok(text.to_owned())
}

fn convert_windows_path(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    if bytes.len() < 4 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    if bytes[2] != b'\\' && bytes[2] != b'/' {
        return None;
    }
    let drive = (bytes[0] as char).to_ascii_lowercase();
    let rest = path[3..].replace('\\', "/");
    Some(format!("/mnt/{drive}/{rest}"))
}

/// Resolves the mount source path for the daemon socket bind.
///
/// Unknown schemes and named pipes mount the default socket, unix URIs mount
/// their path, and plain paths are used unchanged.
#[must_use]
pub fn get_docker_daemon_socket_mount_path(daemon_path: &str) -> String {
    if let Some(index) = daemon_path.find("://") {
        let scheme = &daemon_path[..index];
        if scheme.eq_ignore_ascii_case("npipe") {
            return DEFAULT_DOCKER_SOCKET.to_owned();
        }
        if scheme.eq_ignore_ascii_case("unix") {
            return daemon_path[index + 3..].to_owned();
        }
        let known_scheme = !scheme.is_empty() && scheme.chars().all(|ch| ch.is_ascii_alphabetic());
        if known_scheme {
            return DEFAULT_DOCKER_SOCKET.to_owned();
        }
    }
    daemon_path.to_owned()
}

fn socket_bind(daemon_socket: &str) -> Option<String> {
    let daemon_socket = if daemon_socket.is_empty() {
        DEFAULT_DOCKER_SOCKET
    } else {
        daemon_socket
    };
    if daemon_socket == "-" {
        return None;
    }
    let source = get_docker_daemon_socket_mount_path(daemon_socket);
    Some(format!("{source}:{DEFAULT_DOCKER_SOCKET}"))
}

fn is_abs_host_path(value: &str) -> bool {
    // Accept POSIX-style absolute bind sources on every platform because
    // Docker bind strings use paths from the daemon's host namespace.
    value.starts_with('/') || (cfg!(windows) && convert_windows_path(value).is_some())
}

enum VolumePlacement {
    Bind(String),
    Mount { source: String, target: String },
}

fn volume_placement(value: &str) -> VolumePlacement {
    // Strings without a colon or absolute host paths stay bind strings; other
    // strings split once into named-volume source and target.
    if !value.contains(':') || is_abs_host_path(value) {
        return VolumePlacement::Bind(value.to_owned());
    }
    let (source, target) = value.split_once(':').unwrap_or((value, ""));
    VolumePlacement::Mount {
        source: source.to_owned(),
        target: target.to_owned(),
    }
}

fn selinux_enabled() -> bool {
    // Checks whether SELinux is mounted and enforcing; presence of the
    // selinuxfs enforce file is the closest portable probe.
    Path::new("/sys/fs/selinux/enforce").exists()
}

/// Builds the job container's binds and mounts.
///
/// Includes the daemon socket bind, `act-toolcache` and `<name>-env` named
/// volumes, workflow container volumes, then either a `--bind` host bind or
/// the `<name>` workspace named volume.
///
/// # Errors
///
/// Currently infallible; the `Result` return type is kept for uniform error
/// handling by callers.
pub fn get_binds_and_mounts(
    config: &Config,
    job: Option<&Job>,
    job_container_name: &str,
    container_workspace: &str,
) -> Result<(Vec<String>, Vec<Mount>), RunnerError> {
    let mut binds = Vec::new();
    if let Some(bind) = socket_bind(&config.container_daemon_socket) {
        binds.push(bind);
    }
    let mut mounts = vec![
        Mount::Volume {
            source: Some("act-toolcache".to_owned()),
            target: RUNNER_TOOL_CACHE.to_owned(),
            read_only: false,
        },
        Mount::Volume {
            source: Some(format!("{job_container_name}-env")),
            target: CONTAINER_ACT_PATH.to_owned(),
            read_only: false,
        },
    ];
    if let Some(container) = job.and_then(Job::container) {
        for volume in &container.volumes {
            match volume_placement(volume) {
                VolumePlacement::Bind(bind) => binds.push(bind),
                VolumePlacement::Mount { source, target } => mounts.push(Mount::Volume {
                    source: Some(source),
                    target,
                    read_only: false,
                }),
            }
        }
    }
    if config.bind_workdir {
        let mut modifiers = String::new();
        if cfg!(target_os = "macos") {
            modifiers.push_str(":delegated");
        } else if selinux_enabled() {
            modifiers.push_str(":z");
        }
        binds.push(format!(
            "{}:{container_workspace}{modifiers}",
            config.workdir
        ));
    } else {
        mounts.push(Mount::Volume {
            source: Some(job_container_name.to_owned()),
            target: container_workspace.to_owned(),
            read_only: false,
        });
    }
    Ok((binds, mounts))
}

/// Builds a service container's binds and mounts.
///
/// Includes the daemon socket bind plus the service's interpolated volumes.
#[must_use]
pub fn get_service_binds_and_mounts(
    config: &Config,
    service_volumes: &[String],
) -> (Vec<String>, Vec<Mount>) {
    let mut binds = Vec::new();
    if let Some(bind) = socket_bind(&config.container_daemon_socket) {
        binds.push(bind);
    }
    let mut mounts = Vec::new();
    for volume in service_volumes {
        match volume_placement(volume) {
            VolumePlacement::Bind(bind) => binds.push(bind),
            VolumePlacement::Mount { source, target } => mounts.push(Mount::Volume {
                source: Some(source),
                target,
                read_only: false,
            }),
        }
    }
    (binds, mounts)
}

/// Chooses the network used by the job's containers.
///
/// Services create a dedicated bridge network, otherwise the configured network
/// mode (or `host`).
#[must_use]
pub fn resolve_network_name(
    job_id: &str,
    job_container_name: &str,
    has_services: bool,
    config_network_mode: &str,
) -> (String, bool) {
    if has_services {
        return (format!("{job_container_name}-{job_id}-network"), true);
    }
    if config_network_mode.is_empty() {
        ("host".to_owned(), false)
    } else {
        (config_network_mode.to_owned(), false)
    }
}

/// Resolves the job container's network mode.
#[must_use]
pub fn job_container_network_mode(
    config: &Config,
    has_job_container_image: bool,
    network_name: &str,
) -> String {
    let mut mode = config.container_network_mode.clone();
    if has_job_container_image {
        mode = network_name.to_owned();
    } else if mode.is_empty() {
        mode = "host".to_owned();
    }
    mode
}

/// Parses the `--container-architecture` value into a platform.
///
/// # Errors
///
/// Returns [`RunnerError::Message`] when the value does not split into
/// `os/arch`.
pub fn parse_container_platform(value: &str) -> Result<Option<Platform>, RunnerError> {
    if value.is_empty() {
        return Ok(None);
    }
    let Some((os, arch)) = value.split_once('/') else {
        return Err(RunnerError::Message {
            message: format!("incorrect container platform option '{value}'"),
        });
    };
    Ok(Some(Platform {
        os: os.to_owned(),
        arch: arch.to_owned(),
    }))
}

// --- port parsing ---

fn split_port_parts(raw: &str) -> (String, String, String) {
    let parts: Vec<&str> = raw.split(':').collect();
    match parts.len() {
        1 => (String::new(), String::new(), parts[0].to_owned()),
        2 => (String::new(), parts[0].to_owned(), parts[1].to_owned()),
        3 => (
            parts[0].to_owned(),
            parts[1].to_owned(),
            parts[2].to_owned(),
        ),
        len => (
            parts[..len - 2].join(":"),
            parts[len - 2].to_owned(),
            parts[len - 1].to_owned(),
        ),
    }
}

fn split_proto_port(raw: &str) -> (String, String) {
    let (port, proto) = raw
        .split_once('/')
        .map_or((raw, ""), |(port, proto)| (port, proto));
    if port.is_empty() {
        return (String::new(), String::new());
    }
    let proto = if proto.is_empty() { "tcp" } else { proto };
    (proto.to_owned(), port.to_owned())
}

fn validate_proto(proto: &str) -> Result<(), RunnerError> {
    match proto {
        "tcp" | "udp" | "sctp" => Ok(()),
        other => Err(RunnerError::Message {
            message: format!("invalid proto: {other}"),
        }),
    }
}

fn parse_port_range(value: &str) -> Result<(u16, u16), ()> {
    if let Some((start, end)) = value.split_once('-') {
        let start = start.parse::<u16>().map_err(|_| ())?;
        let end = end.parse::<u16>().map_err(|_| ())?;
        if end < start {
            return Err(());
        }
        Ok((start, end))
    } else {
        let port = value.parse::<u16>().map_err(|_| ())?;
        Ok((port, port))
    }
}

/// Parses Docker-style port specifications.
///
/// Accepts `[ip:][hostPort:]containerPort[/proto]`, including port ranges and
/// IPv6 host IPs in brackets.
///
/// # Errors
///
/// Returns [`RunnerError::Message`] with the corresponding error text for
/// invalid ports, protocols, IPs, or mismatched ranges.
pub fn parse_port_specs(ports: &[String]) -> Result<(Vec<String>, Vec<PortBinding>), RunnerError> {
    let mut exposed = Vec::new();
    let mut bindings = Vec::new();
    for raw_port in ports {
        let (mut ip, host_port, container_port_with_proto) = split_port_parts(raw_port);
        let (proto, container_port) = split_proto_port(&container_port_with_proto);
        let proto = proto.to_lowercase();
        validate_proto(&proto)?;
        if !ip.is_empty() && ip.starts_with('[') {
            let stripped = ip
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .ok_or_else(|| RunnerError::Message {
                    message: format!("invalid IP address {ip}: missing ']' in address"),
                })?;
            ip = stripped.to_owned();
        }
        if !ip.is_empty() && ip.parse::<IpAddr>().is_err() {
            return Err(RunnerError::Message {
                message: format!("invalid IP address: {ip}"),
            });
        }
        if container_port.is_empty() {
            return Err(RunnerError::Message {
                message: format!("no port specified: {raw_port}<empty>"),
            });
        }
        let (start_port, end_port) =
            parse_port_range(&container_port).map_err(|()| RunnerError::Message {
                message: format!("invalid containerPort: {container_port}"),
            })?;
        let mut host_range: Option<(u16, u16)> = None;
        if !host_port.is_empty() {
            let (start_host, end_host) =
                parse_port_range(&host_port).map_err(|()| RunnerError::Message {
                    message: format!("invalid hostPort: {host_port}"),
                })?;
            if (end_port - start_port) != (end_host - start_host) && end_port != start_port {
                return Err(RunnerError::Message {
                    message: format!(
                        "invalid ranges specified for container and host Ports: {container_port} and {host_port}"
                    ),
                });
            }
            host_range = Some((start_host, end_host));
        }
        let count = u32::from(end_port) - u32::from(start_port) + 1;
        for offset in 0..count {
            let container = format!("{}/{}", u32::from(start_port) + offset, proto);
            let host = match host_range {
                Some((start_host, end_host)) => {
                    let mut port = format!("{}", u32::from(start_host) + offset);
                    if count == 1 && start_host != end_host {
                        port.push_str(&format!("-{end_host}"));
                    }
                    port
                }
                None => String::new(),
            };
            if !exposed.contains(&container) {
                exposed.push(container.clone());
            }
            bindings.push(PortBinding {
                container_port: container,
                host_ip: (!ip.is_empty()).then(|| ip.clone()),
                host_port: host,
            });
        }
    }
    Ok((exposed, bindings))
}

fn expand_exposed_ports(ports: &[String]) -> Result<Vec<String>, RunnerError> {
    let mut exposed = Vec::new();
    for raw in ports {
        let (proto, port_range) = split_proto_port(raw);
        let proto = proto.to_lowercase();
        validate_proto(&proto)?;
        if port_range.is_empty() {
            return Err(RunnerError::Message {
                message: format!(
                    "invalid range format for --expose: no port specified: {raw}<empty>"
                ),
            });
        }
        let (start, end) = parse_port_range(&port_range).map_err(|()| RunnerError::Message {
            message: format!(
                "invalid range format for --expose: invalid containerPort: {port_range}"
            ),
        })?;
        for value in start..=end {
            let entry = format!("{value}/{proto}");
            if !exposed.contains(&entry) {
                exposed.push(entry);
            }
        }
    }
    Ok(exposed)
}

// --- credentials and options ---

fn handle_credentials(
    config: &Config,
    job: Option<&Job>,
    evaluator: &ExpressionEvaluator,
) -> Result<(String, String), RunnerError> {
    let mut username = config
        .secrets
        .get("DOCKER_USERNAME")
        .cloned()
        .unwrap_or_default();
    let mut password = config
        .secrets
        .get("DOCKER_PASSWORD")
        .cloned()
        .unwrap_or_default();
    let container = job.and_then(Job::container);
    let Some(container) = container else {
        return Ok((username, password));
    };
    if container.credentials.is_empty() {
        return Ok((username, password));
    }
    let credential_error = |message: &str| RunnerError::Message {
        message: format!("failed to handle credentials: {message}"),
    };
    if container.credentials.len() != 2 {
        return Err(credential_error(
            "invalid property count for key 'credentials:'",
        ));
    }
    let raw_username = container
        .credentials
        .get("username")
        .map(String::as_str)
        .unwrap_or("");
    let raw_password = container
        .credentials
        .get("password")
        .map(String::as_str)
        .unwrap_or("");
    username = evaluator.interpolate(raw_username);
    if username.is_empty() {
        return Err(credential_error(
            "failed to interpolate container.credentials.username",
        ));
    }
    password = evaluator.interpolate(raw_password);
    if password.is_empty() {
        return Err(credential_error(
            "failed to interpolate container.credentials.password",
        ));
    }
    if raw_username.is_empty() || raw_password.is_empty() {
        return Err(credential_error("container.credentials cannot be empty"));
    }
    Ok((username, password))
}

fn service_credentials(
    service_id: &str,
    spec: &WorkflowContainerSpec,
    evaluator: &ExpressionEvaluator,
) -> Result<(String, String), RunnerError> {
    if spec.credentials.is_empty() {
        return Ok((String::new(), String::new()));
    }
    let wrap = |message: &str| RunnerError::Message {
        message: format!("failed to handle service {service_id} credentials: {message}"),
    };
    if spec.credentials.len() != 2 {
        return Err(wrap("invalid property count for key 'credentials:'"));
    }
    let username = evaluator.interpolate(
        spec.credentials
            .get("username")
            .map(String::as_str)
            .unwrap_or(""),
    );
    if username.is_empty() {
        return Err(wrap("failed to interpolate credentials.username"));
    }
    let password = evaluator.interpolate(
        spec.credentials
            .get("password")
            .map(String::as_str)
            .unwrap_or(""),
    );
    if password.is_empty() {
        return Err(wrap("failed to interpolate credentials.password"));
    }
    Ok((username, password))
}

fn check_workflow_volumes(key: &str, volumes: &[String]) -> Result<(), RunnerError> {
    for volume in volumes {
        if volume.contains(':') && (is_abs_host_path(volume) || volume.starts_with('/')) {
            return Err(RunnerError::Message {
                message: format!(
                    "{key}: host path volume \"{volume}\" is not allowed (pass --container-options-policy=allow to permit it)"
                ),
            });
        }
    }
    Ok(())
}

fn check_workflow_container_volumes(
    config: &Config,
    job: Option<&Job>,
    evaluator: &ExpressionEvaluator,
) -> Result<(bool, bool), RunnerError> {
    let restrict = match config.container_options_policy.as_str() {
        "" | "auto" => config.container_daemon_socket == "-",
        "restrict" => true,
        "allow" => false,
        other => {
            return Err(RunnerError::Message {
                message: format!(
                    "unknown container options policy \"{other}\", expected auto, restrict or allow"
                ),
            });
        }
    };
    if !restrict {
        return Ok((false, false));
    }
    let Some(job) = job else {
        return Ok((true, false));
    };
    for (service_id, spec) in &job.services {
        let volumes: Vec<String> = spec
            .volumes
            .iter()
            .map(|volume| evaluator.interpolate(volume))
            .collect();
        check_workflow_volumes(&format!("services.{service_id}.volumes"), &volumes)?;
    }
    let Some(container) = job.container() else {
        return Ok((true, false));
    };
    check_workflow_volumes("container.volumes", &container.volumes)?;
    Ok((true, true))
}

fn options_unsupported(patch: &HostConfigPatch) -> Option<&'static str> {
    if patch.pid_mode.is_some() {
        return Some("--pid");
    }
    if patch.ipc_mode.is_some() {
        return Some("--ipc");
    }
    if patch.uts_mode.is_some() {
        return Some("--uts");
    }
    if patch.cgroupns_mode.is_some() {
        return Some("--cgroupns");
    }
    if patch.cgroup_parent.is_some() {
        return Some("--cgroup-parent");
    }
    if !patch.devices.is_empty() || !patch.device_cgroup_rules.is_empty() {
        return Some("--device");
    }
    if !patch.device_requests.is_empty() {
        return Some("--gpus");
    }
    if !patch.volumes_from.is_empty() {
        return Some("--volumes-from");
    }
    if !patch.security_opt.is_empty()
        || patch.masked_paths.is_some()
        || patch.readonly_paths.is_some()
    {
        return Some("--security-opt");
    }
    if !patch.storage_opt.is_empty() {
        return Some("--storage-opt");
    }
    if patch.log_driver.is_some() || !patch.log_opts.is_empty() {
        return Some("--log-driver/--log-opt");
    }
    if patch.memory_bytes.is_some() {
        return Some("--memory");
    }
    if patch.nano_cpus.is_some() {
        return Some("--cpus");
    }
    if patch.domainname.is_some() {
        return Some("--domainname");
    }
    if patch.readonly_rootfs {
        return Some("--read-only");
    }
    if patch.init {
        return Some("--init");
    }
    None
}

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

fn apply_container_options(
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
    if let Some(feature) = options_unsupported(&patch) {
        return Err(RunnerError::Message {
            message: format!(
                "container options {options:?} use {feature}, which is not supported for job containers yet"
            ),
        });
    }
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

fn parse_health_duration(raw: &str, flag: &str) -> Result<i64, RunnerError> {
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

// --- environment state and lifecycle ---

#[derive(Debug, Clone)]
struct ServiceContainer {
    id: Option<ContainerId>,
}

/// Container-mode environment for one job.
///
/// Owns the job container and service container identifiers plus the network
/// created for services, and forwards copy/exec operations to the runtime.
/// Dry-run environments carry no ids and skip all daemon operations.
#[derive(Clone)]
pub struct ContainerEnvironment {
    runtime: Option<Arc<dyn ContainerRuntime>>,
    job_container_id: Option<ContainerId>,
    job_container_name: ContainerName,
    workspace: String,
    act_path: String,
    image: ImageRef,
    platform: Option<Platform>,
    image_path: String,
    arch: String,
    service_containers: Vec<ServiceContainer>,
    network_name: String,
    create_and_delete_network: bool,
    dryrun: bool,
    node_tool_full_path: String,
}

impl ContainerEnvironment {
    /// Returns the act runner-files directory inside the container.
    #[must_use]
    pub fn act_path(&self) -> &str {
        &self.act_path
    }

    /// Returns the working directory inside the container.
    #[must_use]
    pub fn workspace(&self) -> &str {
        &self.workspace
    }

    /// Returns the job container identifier, if a container exists.
    #[must_use]
    pub fn job_container_id(&self) -> Option<&ContainerId> {
        self.job_container_id.as_ref()
    }

    /// Reports whether this environment is a dry-run placeholder.
    #[must_use]
    pub fn is_dry_run(&self) -> bool {
        self.dryrun
    }

    /// Returns the container `PATH` value resolved from the job image.
    #[must_use]
    pub fn image_path(&self) -> &str {
        &self.image_path
    }

    /// Returns the resolved `node` executable path inside the job container.
    #[must_use]
    pub fn node_tool_full_path(&self) -> &str {
        &self.node_tool_full_path
    }

    /// Returns the job container name.
    #[must_use]
    pub fn job_container_name(&self) -> &ContainerName {
        &self.job_container_name
    }

    /// Uploads a tar archive and extracts it into `destination`.
    ///
    /// # Errors
    ///
    /// Propagates container copy and archive errors.
    pub(crate) async fn copy_archive_to_dir(
        &self,
        destination: &str,
        archive: &[u8],
    ) -> Result<(), RunnerError> {
        if self.dryrun {
            return Ok(());
        }
        let runtime = self.require_runtime()?;
        let id = self.require_job_id()?;
        runtime
            .copy_archive_to_dir(id, &ContainerPath::new(destination)?, archive)
            .await?;
        Ok(())
    }

    /// Chowns `path` to the container user when that user is not root.
    ///
    /// Errors from the chown operation are ignored.
    pub(crate) async fn chown_path(&self, logger: &RunLogger, path: &str) {
        if self.dryrun {
            return;
        }
        if let (Some(runtime), Some(id)) = (self.runtime.as_ref(), self.job_container_id.as_ref()) {
            chown_if_non_root(runtime, id, logger, path).await;
        }
    }

    /// Downloads a container path's archive bytes.
    ///
    /// # Errors
    ///
    /// Propagates container download errors.
    pub(crate) async fn read_archive(&self, path: &str) -> Result<Vec<u8>, RunnerError> {
        let runtime = self.require_runtime()?;
        let id = self.require_job_id()?;
        Ok(runtime
            .copy_from_container(id, &ContainerPath::new(path)?)
            .await?)
    }

    /// Returns the `runner` expression context for a Linux container job.
    #[must_use]
    pub fn runner_context(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("os".to_owned(), "Linux".to_owned()),
            ("arch".to_owned(), self.arch.clone()),
            ("temp".to_owned(), RUNNER_TEMP.to_owned()),
            ("tool_cache".to_owned(), RUNNER_TOOL_CACHE.to_owned()),
        ])
    }

    pub(crate) fn runtime(&self) -> Option<&Arc<dyn ContainerRuntime>> {
        self.runtime.as_ref()
    }

    pub(crate) async fn copy_files(
        &self,
        destination: &str,
        entries: &[FileEntry],
    ) -> Result<(), RunnerError> {
        if self.dryrun {
            return Ok(());
        }
        let runtime = self.require_runtime()?;
        let id = self.require_job_id()?;
        runtime
            .copy_files(id, &ContainerPath::new(destination)?, entries)
            .await?;
        Ok(())
    }

    /// Downloads a container file and returns its text content.
    ///
    /// # Errors
    ///
    /// Propagates container download and archive extraction failures.
    pub(crate) async fn read_file_text(&self, path: &str) -> Result<String, RunnerError> {
        let runtime = self.require_runtime()?;
        let id = self.require_job_id()?;
        let archive = runtime
            .copy_from_container(id, &ContainerPath::new(path)?)
            .await?;
        let content = act_container::archive::read_first_file_from_tar(&archive)?;
        Ok(content)
    }

    /// Downloads a file, returning `Ok(None)` when the archive download fails.
    ///
    /// Tar extraction failures are propagated.
    pub(crate) async fn read_env_file_text(
        &self,
        path: &str,
    ) -> Result<Option<String>, RunnerError> {
        let runtime = self.require_runtime()?;
        let id = self.require_job_id()?;
        let archive = match runtime
            .copy_from_container(id, &ContainerPath::new(path)?)
            .await
        {
            Ok(archive) => archive,
            Err(_) => return Ok(None),
        };
        let content = act_container::archive::read_first_file_from_tar(&archive)?;
        Ok(Some(content))
    }

    fn require_runtime(&self) -> Result<&Arc<dyn ContainerRuntime>, RunnerError> {
        self.runtime.as_ref().ok_or_else(|| RunnerError::Message {
            message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
        })
    }

    fn require_job_id(&self) -> Result<&ContainerId, RunnerError> {
        self.job_container_id
            .as_ref()
            .ok_or_else(|| RunnerError::Message {
                message: "job container is not running".to_owned(),
            })
    }

    /// Removes the job container, its volumes, services, and network.
    ///
    /// `reuse` skips removal entirely.
    pub(crate) async fn cleanup(&self, logger: &RunLogger, job_name: &str, reuse: bool) {
        if reuse || self.dryrun {
            return;
        }
        let Some(runtime) = &self.runtime else {
            return;
        };
        if let Some(id) = &self.job_container_id
            && let Err(error) = runtime
                .remove_container(id, &RemoveContainerRequest::default())
                .await
        {
            logger.error(format!("failed to remove container: {error}"));
        }
        if let Ok(volume) = VolumeName::new(self.job_container_name.as_str().to_owned())
            && let Err(error) = runtime.remove_volume(&volume, false).await
        {
            logger.error(format!("Error while stop job container: {error}"));
        }
        if let Ok(volume) = VolumeName::new(format!("{}-env", self.job_container_name.as_str()))
            && let Err(error) = runtime.remove_volume(&volume, false).await
        {
            logger.error(format!("Error while stop job container: {error}"));
        }
        if !self.service_containers.is_empty() {
            logger.info(format!("Cleaning up services for job {job_name}"));
            for service in &self.service_containers {
                if let Some(id) = &service.id
                    && let Err(error) = runtime
                        .remove_container(id, &RemoveContainerRequest::default())
                        .await
                {
                    logger.error(format!("Error while cleaning services: {error}"));
                }
            }
            if self.create_and_delete_network {
                logger.info(format!(
                    "Cleaning up network for job {job_name}, and network name is: {}",
                    self.network_name
                ));
                if let Ok(name) = NetworkName::new(self.network_name.clone())
                    && let Err(error) = runtime.remove_network(&name).await
                {
                    logger.error(format!("Error while cleaning network: {error}"));
                }
            }
        }
    }
}

struct ServicePlan {
    image: ImageRef,
    username: String,
    password: String,
    spec: ContainerSpec,
}

fn runner_arch(arch: &str) -> String {
    match arch {
        "x86_64" | "amd64" => "X64".to_owned(),
        "386" => "X86".to_owned(),
        "aarch64" | "arm64" => "ARM64".to_owned(),
        other => other.to_owned(),
    }
}

fn go_quote_list(values: &[String]) -> String {
    if values.is_empty() {
        return "[]".to_owned();
    }
    let quoted: Vec<String> = values.iter().map(|value| format!("{:?}", value)).collect();
    format!("[{}]", quoted.join(" "))
}

fn go_quote(value: &str) -> String {
    format!("{:?}", value)
}

pub(crate) fn log_pull(
    logger: &RunLogger,
    image: &str,
    platform: &str,
    username: &str,
    force_pull: bool,
) {
    logger.info(format!(
        "  \u{1f433}  docker pull image={image} platform={platform} username={username} forcePull={force_pull}"
    ));
}

pub(crate) fn log_create_or_run(
    logger: &RunLogger,
    verb: &str,
    image: &str,
    platform: &str,
    entrypoint: &[String],
    cmd: &[String],
    network: &str,
) {
    logger.info(format!(
        "  \u{1f433}  docker {verb} image={image} platform={platform} entrypoint={} cmd={} network={}",
        go_quote_list(entrypoint),
        go_quote_list(cmd),
        go_quote(network)
    ));
}

fn docker_config_dir(config: &Config) -> Option<PathBuf> {
    if let Some(dir) = config.process_env.get("DOCKER_CONFIG")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    let home = if cfg!(windows) {
        config
            .process_env
            .get("USERPROFILE")
            .or_else(|| config.process_env.get("HOME"))
    } else {
        config
            .process_env
            .get("HOME")
            .or_else(|| config.process_env.get("USERPROFILE"))
    };
    home.filter(|value| !value.is_empty())
        .map(|home| PathBuf::from(home).join(".docker"))
}

pub(crate) fn pull_auth(
    config: &Config,
    image: &str,
    username: &str,
    password: &str,
) -> Result<Option<RegistryAuth>, RunnerError> {
    let Some(dir) = docker_config_dir(config) else {
        if !username.is_empty() && !password.is_empty() {
            return Ok(Some(RegistryAuth {
                username: username.to_owned(),
                password: password.to_owned(),
                server_address: None,
            }));
        }
        return Ok(None);
    };
    let auth = act_container::image::resolve_pull_auth(
        &dir,
        image,
        (!username.is_empty()).then_some(username),
        (!password.is_empty()).then_some(password),
    )?;
    Ok(auth)
}

#[allow(clippy::too_many_arguments)]
async fn ensure_image(
    config: &Config,
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    logger: &RunLogger,
    image: &str,
    platform: Option<&Platform>,
    platform_text: &str,
    username: &str,
    password: &str,
    force_pull: bool,
) -> Result<(), RunnerError> {
    log_pull(logger, image, platform_text, username, force_pull);
    if config.dryrun {
        return Ok(());
    }
    let runtime = runtime.ok_or_else(|| RunnerError::Message {
        message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
    })?;
    let image_ref = ImageRef::new(image.to_owned())?;
    let auth = pull_auth(config, image, username, password)?;
    runtime
        .ensure_image(&EnsureImageRequest {
            image: image_ref,
            platform: platform.cloned(),
            force: force_pull,
            auth,
        })
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cleanup_stale(
    config: &Config,
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    logger: &RunLogger,
    job_name: &str,
    job_container_name: &ContainerName,
    service_names: &[ContainerName],
    network_name: &str,
    create_and_delete_network: bool,
) {
    if config.reuse_containers || config.dryrun {
        return;
    }
    let Some(runtime) = runtime else {
        return;
    };
    if let Ok(Some(id)) = runtime.find_container(job_container_name).await {
        let _ = runtime
            .remove_container(&id, &RemoveContainerRequest::default())
            .await;
    }
    if let Ok(volume) = VolumeName::new(job_container_name.as_str().to_owned()) {
        let _ = runtime.remove_volume(&volume, false).await;
    }
    if let Ok(volume) = VolumeName::new(format!("{}-env", job_container_name.as_str())) {
        let _ = runtime.remove_volume(&volume, false).await;
    }
    if !service_names.is_empty() {
        logger.info(format!("Cleaning up services for job {job_name}"));
        for service_name in service_names {
            if let Ok(Some(id)) = runtime.find_container(service_name).await {
                let _ = runtime
                    .remove_container(&id, &RemoveContainerRequest::default())
                    .await;
            }
        }
        if create_and_delete_network {
            logger.info(format!(
                "Cleaning up network for job {job_name}, and network name is: {network_name}"
            ));
            if let Ok(name) = NetworkName::new(network_name.to_owned()) {
                let _ = runtime.remove_network(&name).await;
            }
        }
    }
}

async fn create_container_if_needed(
    config: &Config,
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    spec: &ContainerSpec,
) -> Result<Option<ContainerId>, RunnerError> {
    if config.dryrun {
        return Ok(None);
    }
    let runtime = runtime.ok_or_else(|| RunnerError::Message {
        message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
    })?;
    let name = spec.name.as_ref().ok_or_else(|| RunnerError::Message {
        message: "container spec is missing a name".to_owned(),
    })?;
    if config.reuse_containers
        && let Some(existing) = runtime.find_container(name).await?
    {
        return Ok(Some(existing));
    }
    let id = runtime
        .create_container(spec)
        .await
        .map_err(|error| RunnerError::Message {
            message: match error {
                ContainerError::Daemon { message, .. } => {
                    format!("failed to create container: '{message}'")
                }
                other => format!("failed to create container: '{other}'"),
            },
        })?;
    Ok(Some(id))
}

async fn start_container_if_needed(
    config: &Config,
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    id: Option<&ContainerId>,
) -> Result<(), RunnerError> {
    if config.dryrun {
        return Ok(());
    }
    let runtime = runtime.ok_or_else(|| RunnerError::Message {
        message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
    })?;
    let Some(id) = id else {
        return Err(RunnerError::Message {
            message: "failed to start container: container was not created".to_owned(),
        });
    };
    if config.reuse_containers && runtime.inspect_container(id).await?.running {
        return Ok(());
    }
    runtime
        .start_container(id)
        .await
        .map_err(|error| RunnerError::Message {
            message: format!("failed to start container: {error}"),
        })?;
    Ok(())
}

async fn wait_for_service(
    runtime: &Arc<dyn ContainerRuntime>,
    service: &ServiceContainer,
) -> Result<(), RunnerError> {
    let Some(id) = &service.id else {
        return Err(RunnerError::Message {
            message: "service container failed to start".to_owned(),
        });
    };
    let started = Instant::now();
    let mut delay = Duration::from_secs(1);
    for attempt in 0..=31 {
        let health = runtime
            .inspect_container(id)
            .await
            .map(|info| info.health)
            .unwrap_or(Health::Unhealthy);
        if health != Health::Starting || attempt > 30 {
            if health == Health::Healthy {
                return Ok(());
            }
            break;
        }
        if started.elapsed() >= SERVICE_HEALTH_TIMEOUT {
            break;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(10));
    }
    Err(RunnerError::Message {
        message: "service container failed to start".to_owned(),
    })
}

async fn resolve_image_path(
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    image: &ImageRef,
    platform: Option<&Platform>,
) -> String {
    let Some(runtime) = runtime else {
        return DEFAULT_CONTAINER_PATH.to_owned();
    };
    match runtime.inspect_image(image, platform).await {
        Ok(Some(info)) => info
            .env
            .iter()
            .find_map(|entry| entry.strip_prefix("PATH="))
            .filter(|value| !value.is_empty())
            .unwrap_or(DEFAULT_CONTAINER_PATH)
            .to_owned(),
        _ => DEFAULT_CONTAINER_PATH.to_owned(),
    }
}

async fn read_container_id(
    runtime: &Arc<dyn ContainerRuntime>,
    id: &ContainerId,
    flag: &str,
) -> Option<i64> {
    let request = act_container::ExecRequest {
        command: vec!["id".to_owned(), flag.to_owned()],
        env: Vec::new(),
        user: None,
        working_dir: None,
        tty: false,
    };
    let output = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let captured = Arc::clone(&output);
    let sink = log_sink(move |_: LogStream, bytes: &[u8]| {
        if let Ok(mut buffer) = captured.lock() {
            buffer.extend_from_slice(bytes);
        }
    });
    let token = act_container::CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        runtime.exec(id, &request, &sink, &token),
    )
    .await;
    if !matches!(result, Ok(Ok(exit)) if exit.code() == 0) {
        return None;
    }
    let raw = output
        .lock()
        .map(|buffer| String::from_utf8_lossy(&buffer).trim().to_owned())
        .unwrap_or_default();
    raw.lines()
        .next()
        .and_then(|line| line.trim().parse::<i64>().ok())
}

async fn chown_if_non_root(
    runtime: &Arc<dyn ContainerRuntime>,
    id: &ContainerId,
    logger: &RunLogger,
    path: &str,
) {
    let uid = read_container_id(runtime, id, "-u").await.unwrap_or(0);
    let gid = read_container_id(runtime, id, "-g").await.unwrap_or(0);
    if uid == 0 && gid == 0 {
        return;
    }
    let spec = format!("{uid}:{gid}");
    logger.info(format!(
        "  \u{1f433}  docker exec cmd=[chown -R {spec} {path}] user=0 workdir="
    ));
    let request = act_container::ExecRequest {
        command: vec!["chown".to_owned(), "-R".to_owned(), spec, path.to_owned()],
        env: Vec::new(),
        user: Some("0".to_owned()),
        working_dir: None,
        tty: false,
    };
    let sink = log_sink(|_: LogStream, _: &[u8]| {});
    let token = act_container::CancellationToken::new();
    let _ = tokio::time::timeout(
        Duration::from_secs(60),
        runtime.exec(id, &request, &sink, &token),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn initialize_node_tool(
    config: &Config,
    runtime: Option<&Arc<dyn ContainerRuntime>>,
    logger: &RunLogger,
    container_id: Option<&ContainerId>,
    workspace: &str,
    image_path: &str,
) -> String {
    // Output is captured, not logged; only the docker exec info line is
    // visible.
    logger.info(
        "  \u{1f433}  docker exec cmd=[node --no-warnings -e console.log(process.execPath)] user= workdir=",
    );
    if config.dryrun {
        return "node".to_owned();
    }
    let (Some(runtime), Some(id)) = (runtime, container_id) else {
        return "node".to_owned();
    };
    let request = act_container::ExecRequest {
        command: vec![
            "node".to_owned(),
            "--no-warnings".to_owned(),
            "-e".to_owned(),
            "console.log(process.execPath)".to_owned(),
        ],
        env: vec![format!("PATH={image_path}")],
        user: None,
        working_dir: Some(workspace.to_owned()),
        tty: false,
    };
    let output = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let captured = Arc::clone(&output);
    let sink = log_sink(move |_: LogStream, bytes: &[u8]| {
        if let Ok(mut buffer) = captured.lock() {
            buffer.extend_from_slice(bytes);
        }
    });
    let token = act_container::CancellationToken::new();
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        runtime.exec(id, &request, &sink, &token),
    )
    .await;
    let raw = output
        .lock()
        .map(|buffer| String::from_utf8_lossy(&buffer).trim().to_owned())
        .unwrap_or_default();
    if matches!(result, Ok(Ok(exit)) if exit.code() == 0)
        && !raw.contains('\r')
        && !raw.contains('\n')
        && !raw.is_empty()
    {
        raw
    } else {
        "node".to_owned()
    }
}

/// Creates and starts the job container, service containers, and network.
///
/// Handles credentials, platform image, mounts/binds, service pull/start order,
/// a dedicated network for services, runner file copy, health wait, and
/// node-tool probing.
///
/// # Errors
///
/// Returns [`RunnerError::Message`] or [`RunnerError::Container`] for
/// credential, configuration, pull, create, start, or service health failures.
#[allow(clippy::too_many_arguments)]
pub async fn start_job_container(
    rc: &mut RunContext,
    config: &Config,
    logger: &RunLogger,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    event_json: &str,
) -> Result<ContainerEnvironment, RunnerError> {
    let job = rc.job().cloned();
    let evaluator = rc.new_expression_evaluator();
    let (username, password) = handle_credentials(config, job.as_ref(), &evaluator)?;

    let image_text = rc.platform_image();
    logger.info(format!("\u{1f680}  Start image={image_text}"));
    let job_container_name_text = rc.job_container_name();
    let job_container_name = ContainerName::new(job_container_name_text.clone())?;
    let workspace = to_container_path(&config.workdir)?;
    let platform_text = config.container_architecture.clone();
    let platform = parse_container_platform(&platform_text)?;

    let daemon_arch = if !config.dryrun {
        match runtime.as_ref() {
            Some(runtime) => runtime
                .ping()
                .await
                .map(|info| runner_arch(&info.arch))
                .unwrap_or_default(),
            None => String::new(),
        }
    } else {
        String::new()
    };
    let env_list = vec![
        format!("RUNNER_TOOL_CACHE={RUNNER_TOOL_CACHE}"),
        "RUNNER_OS=Linux".to_owned(),
        format!("RUNNER_ARCH={daemon_arch}"),
        format!("RUNNER_TEMP={RUNNER_TEMP}"),
        "LANG=C.UTF-8".to_owned(),
    ];
    let runner_arch_value = daemon_arch.clone();

    let (restrict_services, restrict_job) =
        check_workflow_container_volumes(config, job.as_ref(), &evaluator)?;
    let (job_binds, job_mounts) =
        get_binds_and_mounts(config, job.as_ref(), &job_container_name_text, &workspace)?;

    let service_count = job.as_ref().map(|job| job.services.len()).unwrap_or(0);
    let job_id = rc
        .run
        .as_ref()
        .map(|run| run.job_id.clone())
        .unwrap_or_default();
    let (network_name, create_and_delete_network) = resolve_network_name(
        &job_id,
        &job_container_name_text,
        service_count > 0,
        &config.container_network_mode,
    );

    let job_container_image = job
        .as_ref()
        .and_then(Job::container)
        .map(|container| evaluator.interpolate(&container.image))
        .unwrap_or_default();
    let has_job_container_image = !job_container_image.is_empty();
    let job_network = job_container_network_mode(config, has_job_container_image, &network_name);

    let service_plans = build_service_plans(
        &job,
        config,
        &evaluator,
        logger,
        &job_container_name_text,
        &workspace,
        &network_name,
        &platform,
        restrict_services,
    )?;
    let service_names: Vec<ContainerName> = service_plans
        .iter()
        .filter_map(|plan| plan.spec.name.clone())
        .collect();

    // Pull service images and the job image, clean stale resources, create the
    // network, then start services and the job container.
    for plan in &service_plans {
        ensure_image(
            config,
            runtime.as_ref(),
            logger,
            plan.image.as_str(),
            platform.as_ref(),
            &platform_text,
            &plan.username,
            &plan.password,
            config.force_pull,
        )
        .await?;
    }
    ensure_image(
        config,
        runtime.as_ref(),
        logger,
        &image_text,
        platform.as_ref(),
        &platform_text,
        &username,
        &password,
        config.force_pull,
    )
    .await?;

    cleanup_stale(
        config,
        runtime.as_ref(),
        logger,
        &rc.job_name,
        &job_container_name,
        &service_names,
        &network_name,
        create_and_delete_network,
    )
    .await;

    if create_and_delete_network && !config.dryrun {
        let runtime = runtime.as_ref().ok_or_else(|| RunnerError::Message {
            message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
        })?;
        runtime
            .create_network(&NetworkName::new(network_name.clone())?)
            .await?;
    }

    let mut started_services: Vec<ServiceContainer> = Vec::new();
    for plan in service_plans {
        // startServiceContainers calls c.Pull(false) before Create.
        ensure_image(
            config,
            runtime.as_ref(),
            logger,
            plan.image.as_str(),
            platform.as_ref(),
            &platform_text,
            &plan.username,
            &plan.password,
            false,
        )
        .await?;
        log_create_or_run(
            logger,
            "create",
            plan.image.as_str(),
            &platform_text,
            &[],
            &[],
            &network_name,
        );
        let id = create_container_if_needed(config, runtime.as_ref(), &plan.spec).await?;
        log_create_or_run(
            logger,
            "run",
            plan.image.as_str(),
            &platform_text,
            &[],
            &[],
            &network_name,
        );
        start_container_if_needed(config, runtime.as_ref(), id.as_ref()).await?;
        if !config.dryrun
            && let (Some(rt), Some(container_id)) = (runtime.as_ref(), id.as_ref())
        {
            chown_if_non_root(rt, container_id, logger, &workspace).await;
        }
        started_services.push(ServiceContainer { id });
    }

    let job_entrypoint = vec!["tail".to_owned(), "-f".to_owned(), "/dev/null".to_owned()];
    let job_options = match job.as_ref().and_then(Job::container) {
        Some(container) => evaluator.interpolate(&container.options),
        None => config.container_options.clone(),
    };
    let mut job_spec = ContainerSpec::new(ImageRef::new(image_text.clone())?);
    job_spec.name = Some(job_container_name.clone());
    job_spec.platform = platform.clone();
    job_spec.entrypoint = job_entrypoint.clone();
    job_spec.working_dir = Some(workspace.clone());
    job_spec.env = env_list;
    job_spec.binds = job_binds;
    job_spec.mounts = job_mounts;
    job_spec.network_mode = Some(job_network.clone());
    if !rc.name.is_empty() {
        job_spec.network_aliases = vec![rc.name.clone()];
    }
    job_spec.privileged = config.privileged;
    job_spec.userns_mode = (!config.userns_mode.is_empty()).then(|| config.userns_mode.clone());
    job_spec.cap_add = config.container_cap_add.clone();
    job_spec.cap_drop = config.container_cap_drop.clone();
    if !config.dryrun {
        apply_container_options(
            &mut job_spec,
            &job_options,
            restrict_job,
            &job_network,
            &config.container_cap_drop,
        )?;
    }

    log_create_or_run(
        logger,
        "create",
        &image_text,
        &platform_text,
        &job_spec.entrypoint,
        &job_spec.cmd,
        job_spec.network_mode.as_deref().unwrap_or(""),
    );
    let job_container_id = create_container_if_needed(config, runtime.as_ref(), &job_spec).await?;
    log_create_or_run(
        logger,
        "run",
        &image_text,
        &platform_text,
        &job_spec.entrypoint,
        &job_spec.cmd,
        job_spec.network_mode.as_deref().unwrap_or(""),
    );
    start_container_if_needed(config, runtime.as_ref(), job_container_id.as_ref()).await?;
    if !config.dryrun
        && let (Some(rt), Some(container_id)) = (runtime.as_ref(), job_container_id.as_ref())
    {
        chown_if_non_root(rt, container_id, logger, &workspace).await;
    }

    let env = ContainerEnvironment {
        runtime: runtime.clone(),
        job_container_id,
        job_container_name: job_container_name.clone(),
        workspace: workspace.clone(),
        act_path: CONTAINER_ACT_PATH.to_owned(),
        image: ImageRef::new(image_text.clone())?,
        platform: platform.clone(),
        image_path: String::new(),
        arch: runner_arch_value,
        service_containers: started_services.clone(),
        network_name: network_name.clone(),
        create_and_delete_network,
        dryrun: config.dryrun,
        node_tool_full_path: String::new(),
    };

    // Copy workflow/event.json and workflow/envs.txt into the act path.
    if !config.dryrun {
        let entries = vec![
            FileEntry::new("workflow/event.json", 0o644, event_json.as_bytes().to_vec()),
            FileEntry::new("workflow/envs.txt", 0o666, Vec::new()),
        ];
        let destination = format!("{CONTAINER_ACT_PATH}/");
        env.copy_files(&destination, &entries).await?;
    }

    // Wait for service containers after the job container is up.
    if !config.dryrun {
        let runtime = runtime.as_ref().ok_or_else(|| RunnerError::Message {
            message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
        })?;
        for service in &env.service_containers {
            wait_for_service(runtime, service).await?;
        }
    }

    let image_path = if config.dryrun {
        DEFAULT_CONTAINER_PATH.to_owned()
    } else {
        resolve_image_path(runtime.as_ref(), &env.image, env.platform.as_ref()).await
    };
    let node_tool_full_path = initialize_node_tool(
        config,
        runtime.as_ref(),
        logger,
        env.job_container_id.as_ref(),
        &workspace,
        &image_path,
    )
    .await;

    let mut env = env;
    env.image_path = image_path;
    env.service_containers = started_services;
    env.node_tool_full_path = node_tool_full_path;
    Ok(env)
}

#[allow(clippy::too_many_arguments)]
fn build_service_plans(
    job: &Option<Job>,
    config: &Config,
    evaluator: &ExpressionEvaluator,
    logger: &RunLogger,
    job_container_name: &str,
    workspace: &str,
    network_name: &str,
    platform: &Option<Platform>,
    restrict: bool,
) -> Result<Vec<ServicePlan>, RunnerError> {
    let mut plans = Vec::new();
    let Some(job) = job else {
        return Ok(plans);
    };
    for (service_id, spec) in &job.services {
        let (username, password) = service_credentials(service_id, spec, evaluator)?;
        let env: Vec<String> = spec
            .env
            .iter()
            .map(|(key, value)| format!("{key}={}", evaluator.interpolate(value)))
            .collect();
        let volumes: Vec<String> = spec
            .volumes
            .iter()
            .map(|volume| evaluator.interpolate(volume))
            .collect();
        let (mut binds, mut mounts) = get_service_binds_and_mounts(config, &volumes);
        let ports: Vec<String> = spec
            .ports
            .iter()
            .map(|port| evaluator.interpolate(port))
            .collect();
        let (exposed_ports, port_bindings) =
            parse_port_specs(&ports).map_err(|error| RunnerError::Message {
                message: format!("failed to parse service {service_id} ports: {error}"),
            })?;
        let image = evaluator.interpolate(&spec.image);
        if image.is_empty() {
            logger.info(format!(
                "The service '{service_id}' will not be started because the container definition has an empty image."
            ));
            continue;
        }
        let name = ContainerName::new(create_container_name(&[job_container_name, service_id]))?;
        let options = evaluator.interpolate(&spec.options);
        let mut container_spec = ContainerSpec::new(ImageRef::new(image.clone())?);
        container_spec.name = Some(name);
        container_spec.platform = platform.clone();
        container_spec.working_dir = Some(workspace.to_owned());
        container_spec.env = env;
        container_spec.binds = std::mem::take(&mut binds);
        container_spec.mounts = std::mem::take(&mut mounts);
        container_spec.network_mode = Some(network_name.to_owned());
        container_spec.network_aliases = vec![service_id.clone()];
        container_spec.exposed_ports = exposed_ports;
        container_spec.port_bindings = port_bindings;
        container_spec.privileged = config.privileged;
        container_spec.userns_mode =
            (!config.userns_mode.is_empty()).then(|| config.userns_mode.clone());
        container_spec.cap_add = config.container_cap_add.clone();
        container_spec.cap_drop = config.container_cap_drop.clone();
        if !config.dryrun {
            apply_container_options(
                &mut container_spec,
                &options,
                restrict,
                network_name,
                &config.container_cap_drop,
            )?;
        }
        plans.push(ServicePlan {
            image: ImageRef::new(image)?,
            username,
            password,
            spec: container_spec,
        });
    }
    Ok(plans)
}

#[cfg(test)]
mod health_tests {
    use super::parse_health_duration;

    #[test]
    fn parses_go_style_health_durations() {
        assert_eq!(
            parse_health_duration("5s", "--health-interval").unwrap(),
            5_000_000_000
        );
        assert_eq!(
            parse_health_duration("1m30s", "--health-interval").unwrap(),
            90_000_000_000
        );
        assert_eq!(
            parse_health_duration("500ms", "--health-timeout").unwrap(),
            500_000_000
        );
        assert_eq!(
            parse_health_duration("2", "--health-interval").unwrap(),
            2_000_000_000
        );
        assert!(parse_health_duration("bogus", "--health-interval").is_err());
    }
}
