//! Pure parsing of the `--container-options` string and its safety policy.
//!
//! Ports the option validation and restricted-option policy from
//! `pkg/container/docker_options_policy.go @9ae6f10` plus the pure helpers in
//! `pkg/container/docker_cli.go @9ae6f10` that the runner needs (`--device`,
//! `--security-opt`, logging/storage options, publish-option conversion).
//!
//! The full Docker CLI flag surface (health checks, ulimits, sysctls, etc.) is
//! intentionally reduced to the flags act exposes and the policy covers; the
//! unsupported remainder is recorded in `docs/porting/mapping.md`.

use std::collections::BTreeMap;
use std::io;

use crate::error::ContainerError;

/// Hint appended to restricted-option errors.
///
/// Mirrors `UnsafeOptionsHint` in `pkg/container/container_types.go @9ae6f10`.
pub const UNSAFE_OPTIONS_HINT: &str = "pass --container-options-policy=allow to permit it";

// --- shell-like splitting ---

/// Splits an option string into words with POSIX shell quoting rules.
///
/// Mirrors `shellquote.Split` in `pkg/container/docker_run.go @9ae6f10` for the quoting
/// forms act encounters: single quotes, double quotes, and backslash escapes.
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

// --- device helpers ---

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
/// Mirrors `parseDevice` in `pkg/container/docker_cli.go @9ae6f10`, extended with the
/// CDI qualified-name form exercised by `TestParseDevice`.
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
/// Mirrors `parseLinuxDevice` in `pkg/container/docker_cli.go @9ae6f10`.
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
/// Mirrors `validateDevice` in `pkg/container/docker_cli.go @9ae6f10`.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] with Go-compatible messages for
/// malformed Linux paths or unknown daemon OS values.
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
/// Mirrors `validateLinuxPath` in `pkg/container/docker_cli.go @9ae6f10`, including
/// POSIX `path.Clean` behavior.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] with the Go validation message.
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

/// POSIX `path.Clean` used by Go's device validation.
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

// --- option value helpers ---

/// Converts `key=value` list entries into a map, mirroring Docker's
/// `opts.ConvertKVStringsToMap`: entries without `=` map to an empty value and
/// later duplicates override earlier ones.
pub fn convert_kv_strings_to_map(values: &[String]) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for value in values {
        let (key, val) = match value.split_once('=') {
            Some((key, val)) => (key, val),
            None => (value.as_str(), ""),
        };
        result.insert(key.to_owned(), val.to_owned());
    }
    result
}

/// Parses `--log-opt` values for a logging driver.
///
/// Mirrors `parseLoggingOpts` in `pkg/container/docker_cli.go @9ae6f10`.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] when options are supplied for the
/// `none` logging driver.
pub fn parse_logging_opts(
    logging_driver: &str,
    logging_opts: &[String],
) -> Result<BTreeMap<String, String>, ContainerError> {
    let map = convert_kv_strings_to_map(logging_opts);
    if logging_driver == "none" && !logging_opts.is_empty() {
        return Err(ContainerError::Options(format!(
            "invalid logging opts for driver {logging_driver}"
        )));
    }
    Ok(map)
}

/// Validates and normalizes `--security-opt` values, reading seccomp profiles
/// through `read_file`.
///
/// Mirrors `parseSecurityOpts` in `pkg/container/docker_cli.go @9ae6f10`.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] for missing values, unreadable seccomp
/// profiles, or invalid seccomp JSON.
pub fn parse_security_opts_with_reader(
    security_opts: &[String],
    read_file: impl Fn(&str) -> io::Result<Vec<u8>>,
) -> Result<Vec<String>, ContainerError> {
    let mut result = Vec::with_capacity(security_opts.len());
    for opt in security_opts {
        let (k, v) = match opt.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => match opt.split_once(':') {
                Some((k, v)) => (k, Some(v)),
                None => (opt.as_str(), None),
            },
        };
        let has_value = v.is_some_and(|value| !value.is_empty());
        if (!has_value) && k != "no-new-privileges" {
            return Err(ContainerError::Options(format!(
                "invalid --security-opt: \"{opt}\""
            )));
        }
        if k == "seccomp" {
            let value = v.unwrap_or_default();
            match value {
                "builtin" | "unconfined" => result.push(opt.clone()),
                path => {
                    let bytes = read_file(path).map_err(|err| {
                        ContainerError::Options(format!(
                            "opening seccomp profile ({path}) failed: {err}"
                        ))
                    })?;
                    let value: serde_json::Value =
                        serde_json::from_slice(&bytes).map_err(|err| {
                            ContainerError::Options(format!(
                                "compacting json for seccomp profile ({path}) failed: {err}"
                            ))
                        })?;
                    let compact = serde_json::to_string(&value).map_err(|err| {
                        ContainerError::Options(format!(
                            "compacting json for seccomp profile ({path}) failed: {err}"
                        ))
                    })?;
                    result.push(format!("seccomp={compact}"));
                }
            }
        } else {
            result.push(opt.clone());
        }
    }
    Ok(result)
}

/// Validates and normalizes `--security-opt` values using the real filesystem.
///
/// # Errors
///
/// See [`parse_security_opts_with_reader`].
pub fn parse_security_opts(security_opts: &[String]) -> Result<Vec<String>, ContainerError> {
    parse_security_opts_with_reader(security_opts, |path| std::fs::read(path))
}

/// Separates `systempaths=unconfined` from the remaining security options.
///
/// Mirrors `parseSystemPaths` in `pkg/container/docker_cli.go @9ae6f10`. `None` means
/// the option was not present; `Some(vec![])` clears the daemon defaults.
pub fn parse_system_paths(
    security_opts: Vec<String>,
) -> (Vec<String>, Option<Vec<String>>, Option<Vec<String>>) {
    let mut filtered = Vec::with_capacity(security_opts.len());
    let mut masked = None;
    let mut readonly = None;
    for opt in security_opts {
        if opt == "systempaths=unconfined" {
            masked = Some(Vec::new());
            readonly = Some(Vec::new());
        } else {
            filtered.push(opt);
        }
    }
    (filtered, masked, readonly)
}

/// Parses `--storage-opt` entries into a map.
///
/// Mirrors `parseStorageOpts` in `pkg/container/docker_cli.go @9ae6f10`.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] when an entry has no `=`.
pub fn parse_storage_opts(
    storage_opts: &[String],
) -> Result<BTreeMap<String, String>, ContainerError> {
    let mut map = BTreeMap::new();
    for option in storage_opts {
        let Some((k, v)) = option.split_once('=') else {
            return Err(ContainerError::Options("invalid storage option".to_owned()));
        };
        map.insert(k.to_owned(), v.to_owned());
    }
    Ok(map)
}

/// Converts advanced publish syntax (`target=...,published=...`) to standard
/// `published:target/protocol` notation.
///
/// Mirrors `convertToStandardNotation` in `pkg/container/docker_cli.go @9ae6f10`.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] for malformed `name=value` pairs.
pub fn convert_to_standard_notation(ports: &[String]) -> Result<Vec<String>, ContainerError> {
    let mut result = Vec::new();
    for publish in ports {
        if publish.contains('=') {
            let mut params: BTreeMap<&str, &str> = BTreeMap::new();
            params.insert("protocol", "tcp");
            for param in publish.split(',') {
                let Some((k, v)) = param.split_once('=') else {
                    return Err(ContainerError::Options(format!(
                        "invalid publish opts format (should be name=value but got '{param}')"
                    )));
                };
                if k.is_empty() {
                    return Err(ContainerError::Options(format!(
                        "invalid publish opts format (should be name=value but got '{param}')"
                    )));
                }
                params.insert(k, v);
            }
            result.push(format!(
                "{}:{}/{}",
                params.get("published").copied().unwrap_or(""),
                params.get("target").copied().unwrap_or(""),
                params.get("protocol").copied().unwrap_or("tcp")
            ));
        } else {
            result.push(publish.clone());
        }
    }
    Ok(result)
}

// --- restricted option policy ---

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
struct RawContainerOptions {
    env_file: Vec<String>,
    label_file: Vec<String>,
    security_opt: Vec<String>,
    privileged: bool,
    cap_add: Vec<String>,
    cap_drop: Vec<String>,
    pid_mode: Option<String>,
    ipc_mode: Option<String>,
    uts_mode: Option<String>,
    userns_mode: Option<String>,
    cgroupns_mode: Option<String>,
    cgroup_parent: Option<String>,
    volumes: Vec<String>,
    mounts: Vec<MountSpec>,
    devices: Vec<String>,
    device_cgroup_rules: Vec<String>,
    gpus: Option<String>,
    volumes_from: Vec<String>,
    network_mode: Option<String>,
    tmpfs: Vec<String>,
    storage_opt: Vec<String>,
    log_driver: Option<String>,
    log_opts: Vec<String>,
    memory: Option<String>,
    cpus: Option<String>,
    user: Option<String>,
    hostname: Option<String>,
    working_dir: Option<String>,
    entrypoint: Option<String>,
    domainname: Option<String>,
    env: Vec<String>,
    labels: Vec<String>,
    published: Vec<String>,
    exposed: Vec<String>,
    health_cmd: Option<String>,
    health_interval: Option<String>,
    health_timeout: Option<String>,
    health_start_period: Option<String>,
    health_start_interval: Option<String>,
    health_retries: Option<String>,
    no_healthcheck: bool,
    readonly_rootfs: bool,
    init: bool,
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
/// Mirrors `mergeContainerConfigs` in `pkg/container/docker_run.go @9ae6f10`: the
/// network mode defaults to `base_network_mode`, the restricted policy checks
/// raw file options before materialization and host config afterwards, base
/// binds are preserved, and operator capability drops survive the merge.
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
        ..HostConfigPatch::default()
    };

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

/// Validates a `--device-cgroup-rule` value.
///
/// Mirrors `validateDeviceCgroupRule` in `pkg/container/docker_cli.go @9ae6f10`.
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
/// Mirrors `checkRestrictedFileOptions` in
/// `pkg/container/docker_options_policy.go @9ae6f10`.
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
/// Mirrors `checkRestrictedHostConfig` in
/// `pkg/container/docker_options_policy.go @9ae6f10`.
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
/// Mirrors `isHostBind` in `pkg/container/docker_options_policy.go @9ae6f10`, which
/// delegates to Docker's compose volume parser: an anonymous volume
/// (`/anonymous`) and a named volume (`data:/data`) are not host binds, while
/// absolute or relative host paths are.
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
///
/// Mirrors `keepOperatorCapDrop` in `pkg/container/docker_options_policy.go @9ae6f10`.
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
///
/// Mirrors `normalizeCap` in `pkg/container/docker_options_policy.go @9ae6f10`.
pub fn normalize_cap(cap: &str) -> String {
    let upper = cap.to_ascii_uppercase();
    if upper == "ALL" {
        upper
    } else {
        upper.strip_prefix("CAP_").unwrap_or(&upper).to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merge(
        options: &str,
        restrict: bool,
        cap_drop: &[String],
    ) -> Result<HostConfigPatch, ContainerError> {
        let base_binds = vec!["/var/run/docker.sock:/var/run/docker.sock".to_owned()];
        merge_container_options(&ContainerOptionMerge {
            options,
            restrict,
            base_network_mode: "act-network",
            base_binds: &base_binds,
            operator_cap_drop: cap_drop,
            server_os: "linux",
        })
    }

    #[test]
    fn shell_split_handles_quotes_and_escapes() {
        assert_eq!(
            shell_split("--health-cmd 'pg_isready' --device-cgroup-rule 'b 8:* rwm'").unwrap(),
            vec![
                "--health-cmd",
                "pg_isready",
                "--device-cgroup-rule",
                "b 8:* rwm"
            ]
        );
        assert_eq!(
            shell_split(r#"--entrypoint="sh -c" -e A="x y" --flag"#).unwrap(),
            vec!["--entrypoint=sh -c", "-e", "A=x y", "--flag"]
        );
        assert!(shell_split("--flag 'unterminated").is_err());
        assert!(shell_split("--flag \\").is_err());
    }

    #[test]
    fn restricted_container_options_rejected_matches_go() {
        let temp = tempfile::tempdir().unwrap();
        let env_file = temp.path().join("host.env");
        std::fs::write(&env_file, "SECRET=1\n").unwrap();
        let env_file = env_file.to_string_lossy().into_owned();
        let options = [
            "--privileged".to_owned(),
            "--cap-add SYS_ADMIN".to_owned(),
            "--pid host".to_owned(),
            "--pid container:other".to_owned(),
            "--ipc host".to_owned(),
            "--uts host".to_owned(),
            "--userns host".to_owned(),
            "--cgroupns host".to_owned(),
            "--cgroup-parent /".to_owned(),
            "--device /dev/sda".to_owned(),
            "--device-cgroup-rule 'b 8:* rwm'".to_owned(),
            "--gpus all".to_owned(),
            "-v /:/host".to_owned(),
            "--volume /etc:/etc:ro".to_owned(),
            "-v ./relative:/x".to_owned(),
            "--mount type=bind,source=/,target=/host".to_owned(),
            "--mount type=volume,source=v,target=/v,volume-driver=local,volume-opt=type=none,volume-opt=o=bind,volume-opt=device=/".to_owned(),
            "--volumes-from other".to_owned(),
            "--network host".to_owned(),
            format!("--env-file {env_file}"),
            format!("--label-file {env_file}"),
            "--security-opt seccomp=unconfined".to_owned(),
            format!("--security-opt seccomp={env_file}"),
            "--security-opt apparmor=unconfined".to_owned(),
            "--security-opt systempaths=unconfined".to_owned(),
            "--security-opt label=disable".to_owned(),
        ];
        for option in options {
            let err = merge(&option, true, &[]).unwrap_err();
            assert!(
                err.to_string().contains("--container-options-policy=allow"),
                "{option}: {err}"
            );
        }
    }

    #[test]
    fn restricted_container_options_allowed_matches_go() {
        let options = [
            "--cpus 2",
            "--memory 1g",
            "--user 1000",
            "--hostname svc",
            "--health-cmd 'pg_isready' --health-interval 10s",
            "-v data:/data",
            "-v /anonymous",
            "--mount type=volume,source=v,target=/v",
            "--tmpfs /run",
            "--security-opt no-new-privileges",
            "--cap-drop ALL",
            "--ipc shareable",
            "--network act-network",
            "-e FOO=bar",
        ];
        for option in options {
            merge(option, true, &[]).unwrap_or_else(|err| panic!("{option}: {err}"));
        }
    }

    #[test]
    fn unrestricted_container_options_keep_working_matches_go() {
        let host = merge("--privileged -v /tmp:/tmp", false, &[]).unwrap();
        assert!(host.privileged);
        assert!(host.binds.contains(&"/tmp:/tmp".to_owned()));
        assert!(
            host.binds
                .contains(&"/var/run/docker.sock:/var/run/docker.sock".to_owned())
        );
    }

    #[test]
    fn operator_cap_drop_survives_options_matches_go() {
        let operator = vec!["NET_RAW".to_owned(), "MKNOD".to_owned()];
        let host = merge(
            "--cap-drop CHOWN --cap-add NET_RAW --cap-add SYS_TIME",
            false,
            &operator,
        )
        .unwrap();
        let mut drops = host.cap_drop.clone();
        drops.sort();
        assert_eq!(drops, vec!["CHOWN", "MKNOD", "NET_RAW"]);
        assert_eq!(host.cap_add, vec!["SYS_TIME"]);

        let all = vec!["ALL".to_owned()];
        let host = merge("--cap-add CAP_NET_RAW", false, &all).unwrap();
        assert!(host.cap_add.is_empty());
        assert_eq!(host.cap_drop, vec!["ALL"]);
    }

    #[test]
    fn logging_opts_match_go_cases() {
        let err = parse_logging_opts("none", &["anything".to_owned()]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "container options error: invalid logging opts for driver none"
        );
        let map = parse_logging_opts("syslog", &["something".to_owned()]).unwrap();
        assert_eq!(map.len(), 1);
        assert_eq!(map.get("something").map(String::as_str), Some(""));
        let map = parse_logging_opts("json-file", &["max-size=10m".to_owned()]).unwrap();
        assert_eq!(map.get("max-size").map(String::as_str), Some("10m"));
    }

    #[test]
    fn validate_device_matches_go_cases() {
        let valid = [
            "/home",
            "/home:/home",
            "/home:/something/else",
            "/with space",
            "/home:/with space",
            "relative:/absolute-path",
            "hostPath:/containerPath:r",
            "/hostPath:/containerPath:rw",
            "/hostPath:/containerPath:mrw",
        ];
        for path in valid {
            validate_device(path, "linux").unwrap_or_else(|err| panic!("{path}: {err}"));
        }
        let invalid = [
            ("", "bad format for path: "),
            ("./", "./ is not an absolute path"),
            ("../", "../ is not an absolute path"),
            ("/:../", "../ is not an absolute path"),
            ("/:path", "path is not an absolute path"),
            (":", "bad format for path: :"),
            ("/tmp:", " is not an absolute path"),
            (":test", "bad format for path: :test"),
            (":/test", "bad format for path: :/test"),
            ("tmp:", " is not an absolute path"),
            (":test:", "bad format for path: :test:"),
            ("::", "bad format for path: ::"),
            (":::", "bad format for path: :::"),
            ("/tmp:::", "bad format for path: /tmp:::"),
            (":/tmp::", "bad format for path: :/tmp::"),
            ("path:ro", "ro is not an absolute path"),
            ("path:rr", "rr is not an absolute path"),
            ("a:/b:ro", "bad mode specified: ro"),
            ("a:/b:rr", "bad mode specified: rr"),
        ];
        for (path, expected) in invalid {
            let err = validate_device(path, "linux").unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("container options error: {expected}"),
                "input: {path}"
            );
        }
    }

    #[test]
    fn parse_device_matches_go_cases() {
        let cases = [
            (
                "/dev/snd",
                ParsedDevice::Mapping(DeviceMapping {
                    path_on_host: "/dev/snd".into(),
                    path_in_container: "/dev/snd".into(),
                    cgroup_permissions: "rwm".into(),
                }),
            ),
            (
                "/dev/snd:rw",
                ParsedDevice::Mapping(DeviceMapping {
                    path_on_host: "/dev/snd".into(),
                    path_in_container: "/dev/snd".into(),
                    cgroup_permissions: "rw".into(),
                }),
            ),
            (
                "/dev/snd:/something",
                ParsedDevice::Mapping(DeviceMapping {
                    path_on_host: "/dev/snd".into(),
                    path_in_container: "/something".into(),
                    cgroup_permissions: "rwm".into(),
                }),
            ),
            (
                "/dev/snd:/something:rw",
                ParsedDevice::Mapping(DeviceMapping {
                    path_on_host: "/dev/snd".into(),
                    path_in_container: "/something".into(),
                    cgroup_permissions: "rw".into(),
                }),
            ),
            (
                "vendor.com/class=name",
                ParsedDevice::Cdi(DeviceRequest {
                    driver: "cdi".into(),
                    device_ids: vec!["vendor.com/class=name".into()],
                }),
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_device(input, "linux").unwrap(), expected, "{input}");
        }
        let host = merge(
            "--device vendor.com/class=name --device /dev/snd:/something:rw",
            false,
            &[],
        )
        .unwrap();
        assert_eq!(host.devices.len(), 1);
        assert_eq!(host.device_requests.len(), 1);
    }

    #[test]
    fn parse_system_paths_matches_go_cases() {
        type SystemPathsCase = (
            Vec<String>,
            Vec<String>,
            Option<Vec<String>>,
            Option<Vec<String>>,
        );
        let cases: Vec<SystemPathsCase> = vec![
            (vec![], vec![], None, None),
            (
                vec![
                    "seccomp=unconfined".into(),
                    "apparmor=unconfined".into(),
                    "label=user:USER".into(),
                    "foo=bar".into(),
                ],
                vec![
                    "seccomp=unconfined".into(),
                    "apparmor=unconfined".into(),
                    "label=user:USER".into(),
                    "foo=bar".into(),
                ],
                None,
                None,
            ),
            (
                vec!["systempaths=unconfined".into()],
                vec![],
                Some(vec![]),
                Some(vec![]),
            ),
            (
                vec![
                    "foo=bar".into(),
                    "bar=baz".into(),
                    "systempaths=unconfined".into(),
                ],
                vec!["foo=bar".into(), "bar=baz".into()],
                Some(vec![]),
                Some(vec![]),
            ),
            (
                vec![
                    "foo=bar".into(),
                    "systempaths=unknown".into(),
                    "bar=baz".into(),
                ],
                vec![
                    "foo=bar".into(),
                    "systempaths=unknown".into(),
                    "bar=baz".into(),
                ],
                None,
                None,
            ),
        ];
        for (input, out, masked, readonly) in cases {
            let (filtered, got_masked, got_readonly) = parse_system_paths(input);
            assert_eq!(filtered, out);
            assert_eq!(got_masked, masked);
            assert_eq!(got_readonly, readonly);
        }
    }

    #[test]
    fn convert_to_standard_notation_matches_go_cases() {
        let valid: [(&str, &[&str]); 5] = [
            ("20:10/tcp", &["target=10,published=20"]),
            ("40:30", &["40:30"]),
            ("20:20 80:4444", &["20:20", "80:4444"]),
            (
                "1500:2500/tcp 1400:1300",
                &["target=2500,published=1500", "1400:1300"],
            ),
            (
                "1500:200/tcp 90:80/tcp",
                &["published=1500,target=200", "target=80,published=90"],
            ),
        ];
        for (expected, input) in valid {
            let input: Vec<String> = input.iter().map(|s| (*s).to_owned()).collect();
            let converted = convert_to_standard_notation(&input).unwrap();
            assert_eq!(converted.join(" "), expected, "input: {input:?}");
        }
        let invalid: [&[&str]; 3] = [
            &["published=1500,target:444"],
            &["published=1500,444"],
            &["published=1500,target,444"],
        ];
        for ports in invalid {
            let ports: Vec<String> = ports.iter().map(|s| (*s).to_owned()).collect();
            assert!(convert_to_standard_notation(&ports).is_err());
        }
    }

    #[test]
    fn security_opts_and_storage_opts() {
        let parsed = parse_security_opts_with_reader(
            &["no-new-privileges".into(), "seccomp=/profile.json".into()],
            |_| Ok(b"{ \"defaultAction\": \"SCMP_ACT_ERRNO\" }".to_vec()),
        )
        .unwrap();
        assert_eq!(parsed[0], "no-new-privileges");
        assert_eq!(parsed[1], "seccomp={\"defaultAction\":\"SCMP_ACT_ERRNO\"}");
        let err =
            parse_security_opts_with_reader(&["seccomp".into()], |_| Ok(Vec::new())).unwrap_err();
        assert!(err.to_string().contains("invalid --security-opt"));
        let opened = parse_security_opts_with_reader(&["seccomp=/missing".into()], |_| {
            Err(io::Error::new(io::ErrorKind::NotFound, "missing"))
        })
        .unwrap_err();
        assert!(opened.to_string().contains("opening seccomp profile"));

        let map = parse_storage_opts(&["size=1G".into()]).unwrap();
        assert_eq!(map.get("size").map(String::as_str), Some("1G"));
        assert_eq!(
            parse_storage_opts(&["bad".into()]).unwrap_err().to_string(),
            "container options error: invalid storage option"
        );
    }

    #[test]
    fn memory_and_cpus_parsing() {
        assert_eq!(parse_memory_bytes("1g").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_memory_bytes("512m").unwrap(), 512 * 1024 * 1024);
        assert_eq!(parse_memory_bytes("1024").unwrap(), 1024);
        assert!(parse_memory_bytes("abc").is_err());
        let host = merge("--cpus 2", false, &[]).unwrap();
        assert_eq!(host.nano_cpus, Some(2_000_000_000));
    }

    #[test]
    fn host_bind_classification_matches_compose_parser() {
        assert!(!is_host_bind("/anonymous"));
        assert!(!is_host_bind("data:/data"));
        assert!(is_host_bind("/:/host"));
        assert!(is_host_bind("/etc:/etc:ro"));
        assert!(is_host_bind("./relative:/x"));
        assert!(is_host_bind(""));
    }

    #[test]
    fn device_cgroup_rule_validation() {
        assert!(validate_device_cgroup_rule("b 8:* rwm").is_ok());
        assert!(validate_device_cgroup_rule("a *:* rwm").is_ok());
        assert!(validate_device_cgroup_rule("x 8:1 rwm").is_err());
        assert!(validate_device_cgroup_rule("b 8 rwm").is_err());
    }
}
