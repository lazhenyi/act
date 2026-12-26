//! Host path translation, bind/mount layout, and network/platform resolution.

use super::*;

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

pub(super) fn is_abs_host_path(value: &str) -> bool {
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
