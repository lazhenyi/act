//! Device, CDI, and Linux device-path validation helpers.

use super::*;

/// Device mapping sent to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceMapping {
    /// Device path on the host.
    pub path_on_host: String,
    /// Device path inside the container.
    pub path_in_container: String,
    /// Cgroup permissions (`r`, `w`, `m` subset).
    pub cgroup_permissions: String,
}

/// CDI device request sent to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRequest {
    /// Device driver, `cdi` for device requests.
    pub driver: String,
    /// Qualified device names.
    pub device_ids: Vec<String>,
}

/// Result of parsing one `--device` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedDevice {
    /// A classic host device mapping.
    Mapping(DeviceMapping),
    /// A CDI request (`vendor.com/class=name`).
    Cdi(DeviceRequest),
}

/// Parses a `--device` value for the given daemon OS.
///
/// Supports the CDI qualified-name form (`vendor.com/class=name`).
///
/// # Errors
///
/// Returns [`ContainerError::Options`] for unknown daemon OS values or
/// malformed Linux device specifications.
pub fn parse_device(device: &str, server_os: &str) -> Result<ParsedDevice, ContainerError> {
    if is_cdi_qualified_name(device) {
        return Ok(ParsedDevice::Cdi(DeviceRequest {
            driver: "cdi".to_owned(),
            device_ids: vec![device.to_owned()],
        }));
    }
    match server_os {
        "linux" => parse_linux_device(device).map(ParsedDevice::Mapping),
        "windows" => Ok(ParsedDevice::Mapping(DeviceMapping {
            path_on_host: device.to_owned(),
            path_in_container: String::new(),
            cgroup_permissions: String::new(),
        })),
        other => Err(ContainerError::Options(format!(
            "unknown server OS: {other}"
        ))),
    }
}

/// Reports whether a device string is a CDI qualified name.
pub fn is_cdi_qualified_name(device: &str) -> bool {
    device.contains('/') && device.contains('=') && !device.starts_with('/')
}

/// Parses a Linux device mapping string.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] when more than three colon-separated
/// parts are present.
pub fn parse_linux_device(device: &str) -> Result<DeviceMapping, ContainerError> {
    let parts: Vec<&str> = device.splitn(4, ':').collect();
    let (src, dst, permissions) = match parts.len() {
        3 => {
            if valid_device_mode(parts[1]) {
                (parts[0].to_owned(), String::new(), parts[1].to_owned())
            } else {
                (
                    parts[0].to_owned(),
                    parts[1].to_owned(),
                    parts[2].to_owned(),
                )
            }
        }
        2 => {
            if valid_device_mode(parts[1]) {
                (parts[0].to_owned(), String::new(), parts[1].to_owned())
            } else {
                (parts[0].to_owned(), parts[1].to_owned(), "rwm".to_owned())
            }
        }
        1 => (parts[0].to_owned(), String::new(), "rwm".to_owned()),
        _ => {
            return Err(ContainerError::Options(format!(
                "invalid device specification: {device}"
            )));
        }
    };
    let dst = if dst.is_empty() { src.clone() } else { dst };
    Ok(DeviceMapping {
        path_on_host: src,
        path_in_container: dst,
        cgroup_permissions: permissions,
    })
}

/// Validates a device mode string (`r`, `w`, `m` combined without repeats).
pub fn valid_device_mode(mode: &str) -> bool {
    if mode.is_empty() {
        return false;
    }
    let mut seen = [false; 3];
    for ch in mode.chars() {
        let idx = match ch {
            'r' => 0,
            'w' => 1,
            'm' => 2,
            _ => return false,
        };
        if seen[idx] {
            return false;
        }
        seen[idx] = true;
    }
    true
}

/// Validates a `--device` value for the given daemon OS.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] for malformed Linux paths or unknown
/// daemon OS values.
pub fn validate_device(val: &str, server_os: &str) -> Result<String, ContainerError> {
    match server_os {
        "linux" => validate_linux_path(val, valid_device_mode),
        "windows" => Ok(val.to_owned()),
        other => Err(ContainerError::Options(format!(
            "unknown server OS: {other}"
        ))),
    }
}

/// Validates a Linux `[host-dir:]container-path[:mode]` value.
///
/// Applies POSIX-style path normalization.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] describing the validation failure.
pub fn validate_linux_path(
    val: &str,
    validator: impl Fn(&str) -> bool,
) -> Result<String, ContainerError> {
    if val.matches(':').count() > 2 {
        return Err(ContainerError::Options(format!(
            "bad format for path: {val}"
        )));
    }
    let split: Vec<&str> = val.splitn(3, ':').collect();
    if split[0].is_empty() {
        return Err(ContainerError::Options(format!(
            "bad format for path: {val}"
        )));
    }
    let container_path: &str;
    let clean_val: String;
    match split.len() {
        1 => {
            container_path = split[0];
            clean_val = posix_clean(container_path);
        }
        2 => {
            if validator(split[1]) {
                container_path = split[0];
                clean_val = format!("{}:{}", posix_clean(container_path), split[1]);
            } else {
                container_path = split[1];
                clean_val = format!("{}:{}", split[0], posix_clean(container_path));
            }
        }
        3 => {
            container_path = split[1];
            if !validator(split[2]) {
                return Err(ContainerError::Options(format!(
                    "bad mode specified: {}",
                    split[2]
                )));
            }
            clean_val = format!("{}:{}:{}", split[0], container_path, split[2]);
        }
        _ => unreachable!("splitn(3) yields at most three parts"),
    }
    if !container_path.starts_with('/') {
        return Err(ContainerError::Options(format!(
            "{container_path} is not an absolute path"
        )));
    }
    Ok(clean_val)
}

/// POSIX-style path cleaning used by device validation.
fn posix_clean(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if let Some(last) = parts.last()
                    && *last != ".."
                {
                    parts.pop();
                    continue;
                }
                if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if absolute {
        if joined.is_empty() {
            "/".to_owned()
        } else {
            format!("/{joined}")
        }
    } else if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    }
}
