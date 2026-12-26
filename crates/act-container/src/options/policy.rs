//! Restricted-option safety policy checks for container host config patches.

use super::parse::{HostConfigPatch, RawContainerOptions};
use super::*;

/// Validates a `--device-cgroup-rule` value.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] when the value is not of the form
/// `[acb] major:minor [rwm]`.
pub fn validate_device_cgroup_rule(val: &str) -> Result<(), ContainerError> {
    let parts: Vec<&str> = val.split(' ').collect();
    let valid = parts.len() == 3
        && matches!(parts[0], "a" | "c" | "b")
        && {
            let mut pair = parts[1].split(':');
            let major = pair.next().unwrap_or_default();
            let minor = pair.next().unwrap_or_default();
            pair.next().is_none() && is_major_minor(major) && is_major_minor(minor)
        }
        && valid_device_mode(parts[2]);
    if !valid {
        return Err(ContainerError::Options(format!(
            "invalid device cgroup format '{val}'"
        )));
    }
    Ok(())
}

fn is_major_minor(value: &str) -> bool {
    value == "*" || (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
}

/// Parses a Docker memory size string into bytes (binary multiples).
///
/// Supports `b`, `k`, `m`, `g`, `t` suffixes with optional `b`/`ib`, matching
/// the forms accepted by Docker's `--memory` flag.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] for invalid values.
pub fn parse_memory_bytes(value: &str) -> Result<u64, ContainerError> {
    let trimmed = value.trim();
    let split = trimmed
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(trimmed.len());
    let (number, unit) = trimmed.split_at(split);
    if number.is_empty() {
        return Err(ContainerError::Options(format!(
            "invalid memory value: {value}"
        )));
    }
    let multiplier: u64 = match unit.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024_u64.pow(4),
        _ => {
            return Err(ContainerError::Options(format!(
                "invalid memory value: {value}"
            )));
        }
    };
    if let Ok(int) = number.parse::<u64>() {
        return int
            .checked_mul(multiplier)
            .ok_or_else(|| ContainerError::Options(format!("invalid memory value: {value}")));
    }
    let float: f64 = number
        .parse()
        .map_err(|_| ContainerError::Options(format!("invalid memory value: {value}")))?;
    if !float.is_finite() || float < 0.0 {
        return Err(ContainerError::Options(format!(
            "invalid memory value: {value}"
        )));
    }
    Ok((float * multiplier as f64).round() as u64)
}

/// Rejects options that would make act read host files while parsing.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] listing every offending option.
pub fn check_restricted_file_options(
    raw: &impl RestrictedFileOptions,
) -> Result<(), ContainerError> {
    let mut errors = Vec::new();
    if !raw.env_files().is_empty() {
        errors.push("--env-file reads a file on the host".to_owned());
    }
    if !raw.label_files().is_empty() {
        errors.push("--label-file reads a file on the host".to_owned());
    }
    for opt in raw.security_opts() {
        if !is_no_new_privileges(opt) {
            errors.push(format!(
                "--security-opt {opt:?} weakens container isolation"
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ContainerError::Options(errors.join("\n")))
    }
}

/// Access to the raw option lists needed by restricted file validation.
pub trait RestrictedFileOptions {
    /// `--env-file` values.
    fn env_files(&self) -> &[String];
    /// `--label-file` values.
    fn label_files(&self) -> &[String];
    /// `--security-opt` values.
    fn security_opts(&self) -> &[String];
}

impl RestrictedFileOptions for RawContainerOptions {
    fn env_files(&self) -> &[String] {
        &self.env_file
    }
    fn label_files(&self) -> &[String] {
        &self.label_file
    }
    fn security_opts(&self) -> &[String] {
        &self.security_opt
    }
}

/// Reports whether a `--security-opt` value only enables `no-new-privileges`.
pub fn is_no_new_privileges(opt: &str) -> bool {
    matches!(
        opt.to_ascii_lowercase().as_str(),
        "no-new-privileges" | "no-new-privileges=true" | "no-new-privileges:true"
    )
}

/// Rejects host config overrides that reach host resources or weaken isolation.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] listing every offending option.
pub fn check_restricted_host_config(
    host: &HostConfigPatch,
    network_mode: &str,
) -> Result<(), ContainerError> {
    let mut errors: Vec<String> = Vec::new();
    let mut reject = |msg: String| errors.push(msg);
    if host.privileged {
        reject("--privileged".to_owned());
    }
    if !host.cap_add.is_empty() {
        reject(format!("--cap-add {}", host.cap_add.join(",")));
    }
    if let Some(pid) = &host.pid_mode {
        reject(format!("--pid {pid}"));
    }
    if let Some(ipc) = &host.ipc_mode
        && !matches!(ipc.as_str(), "private" | "shareable" | "none")
    {
        reject(format!("--ipc {ipc}"));
    }
    if let Some(uts) = &host.uts_mode {
        reject(format!("--uts {uts}"));
    }
    if let Some(userns) = &host.userns_mode {
        reject(format!("--userns {userns}"));
    }
    if host.cgroupns_mode.as_deref() == Some("host") {
        reject("--cgroupns host".to_owned());
    }
    if let Some(parent) = &host.cgroup_parent {
        reject(format!("--cgroup-parent {parent}"));
    }
    if !host.devices.is_empty() {
        reject("--device".to_owned());
    }
    if !host.device_cgroup_rules.is_empty() {
        reject("--device-cgroup-rule".to_owned());
    }
    if !host.device_requests.is_empty() {
        reject("--gpus".to_owned());
    }
    if !host.volumes_from.is_empty() {
        reject(format!("--volumes-from {}", host.volumes_from.join(",")));
    }
    if let Some(mode) = &host.network_mode
        && !mode.is_empty()
        && mode != network_mode
        && (mode == "host" || mode.starts_with("container:"))
    {
        reject(format!("--network {mode}"));
    }
    for bind in &host.binds {
        if is_host_bind(bind) {
            reject(format!("host bind mount {bind:?}"));
        }
    }
    for mount in &host.mounts {
        if mount.typ == "bind" {
            let source = mount.source.as_deref().unwrap_or_default();
            reject(format!("--mount type=bind,source={source}"));
        } else if mount.typ == "volume"
            && (mount.volume_driver.is_some() || !mount.volume_opts.is_empty())
        {
            let target = mount.target.as_deref().unwrap_or_default();
            reject(format!("--mount volume driver options for {target}"));
        }
    }
    if host.masked_paths.is_some() || host.readonly_paths.is_some() {
        reject("--security-opt systempaths".to_owned());
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ContainerError::Options(errors.join("\n")))
    }
}

/// Reports whether a volume specification string is a host bind mount.
///
/// An anonymous volume (`/anonymous`) and a named volume (`data:/data`) are not
/// host binds, while absolute or relative host paths are.
pub fn is_host_bind(spec: &str) -> bool {
    match parse_volume_spec(spec) {
        None => true,
        Some(volume) => volume.is_bind,
    }
}

#[derive(Debug)]
struct ParsedVolumeSpec {
    is_bind: bool,
}

fn parse_volume_spec(spec: &str) -> Option<ParsedVolumeSpec> {
    if spec.is_empty() {
        return None;
    }
    let parts: Vec<&str> = spec.split(':').collect();
    match parts.len() {
        1 => Some(ParsedVolumeSpec { is_bind: false }),
        2 | 3 => {
            if parts[1].is_empty() {
                return None;
            }
            let source = parts[0];
            if source.is_empty() {
                return Some(ParsedVolumeSpec { is_bind: false });
            }
            let is_bind = source.starts_with('/')
                || source.starts_with('.')
                || source.starts_with('~')
                || source.starts_with('\\')
                || is_windows_drive_path(source);
            Some(ParsedVolumeSpec { is_bind })
        }
        _ => None,
    }
}

fn is_windows_drive_path(source: &str) -> bool {
    let bytes = source.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Keeps capability drops selected by the operator after merging options.
pub fn keep_operator_cap_drop(
    cap_add: &mut Vec<String>,
    cap_drop: &mut Vec<String>,
    operator_cap_drop: &[String],
) {
    if operator_cap_drop.is_empty() {
        return;
    }
    for drop in operator_cap_drop {
        if !cap_drop
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(drop))
        {
            cap_drop.push(drop.clone());
        }
    }
    cap_add.retain(|add| {
        !operator_cap_drop.iter().any(|drop| {
            normalize_cap(add).eq_ignore_ascii_case(&normalize_cap(drop))
                || drop.eq_ignore_ascii_case("ALL")
        })
    });
}

/// Normalizes a capability name for case-insensitive comparison.
pub fn normalize_cap(cap: &str) -> String {
    let upper = cap.to_ascii_uppercase();
    if upper == "ALL" {
        upper
    } else {
        upper.strip_prefix("CAP_").unwrap_or(&upper).to_owned()
    }
}
