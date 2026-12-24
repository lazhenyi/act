//! Strict runner configuration for cloud `runs-on` mappings and host pools.
//!
//! Configuration is loaded from YAML, resolved with inheritance/overrides, and
//! validated against per-provider option allowlists before the scheduler
//! starts. Any field unsupported by the final `kind` is rejected immediately.
use crate::CloudError;
use crate::credentials::{CredentialConfig, CredentialSource};
use crate::target::{CloudLabel, parse_cloud_label};
use act_workflow::yaml::{RawValue, parse_yaml_value};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

/// Configuration validation error with a user-facing location message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(String);

impl ConfigError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// Returns the human-readable configuration error message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.0
    }
}

/// Supported cloud provider families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProviderKind {
    /// Alibaba Cloud ECS.
    Aliyun,
    /// Amazon EC2.
    Aws,
    /// Google Compute Engine.
    Gcp,
    /// Tencent Cloud CVM.
    Tencent,
}

impl ProviderKind {
    /// Returns the lowercase provider kind used in configuration and labels.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Aliyun => "aliyun",
            Self::Aws => "aws",
            Self::Gcp => "gcp",
            Self::Tencent => "tencent",
        }
    }

    /// Parses a provider kind name.
    ///
    /// # Errors
    ///
    /// Returns an error for unsupported provider names.
    pub fn parse(input: &str) -> Result<Self, ConfigError> {
        match input.trim().to_ascii_lowercase().as_str() {
            "aliyun" | "alibaba" | "alibaba-cloud" => Ok(Self::Aliyun),
            "aws" | "amazon" | "ec2" => Ok(Self::Aws),
            "gcp" | "google" | "google-cloud" => Ok(Self::Gcp),
            "tencent" | "tencentcloud" | "cvm" => Ok(Self::Tencent),
            other => Err(ConfigError::new(format!(
                "unsupported provider kind {other:?}; expected aliyun, aws, gcp, or tencent"
            ))),
        }
    }

    /// Returns the configuration keys accepted for this provider kind.
    fn allowed_keys(self) -> &'static [&'static str] {
        match self {
            Self::Aliyun => &[
                "kind",
                "region",
                "zone",
                "image",
                "instance_type",
                "credentials",
                "ssh",
                "labels",
                "limits",
                "network",
                "tags",
                "user_data",
                "vswitch_id",
                "security_group_id",
                "key_pair_name",
                "internet_max_bandwidth_out",
                "system_disk_category",
            ],
            Self::Aws => &[
                "kind",
                "region",
                "zone",
                "image",
                "instance_type",
                "credentials",
                "ssh",
                "labels",
                "limits",
                "network",
                "tags",
                "user_data",
                "subnet_id",
                "security_group_ids",
                "key_name",
                "associate_public_ip_address",
                "iam_instance_profile",
                "volume_type",
                "volume_size",
            ],
            Self::Gcp => &[
                "kind",
                "region",
                "zone",
                "image",
                "instance_type",
                "credentials",
                "ssh",
                "labels",
                "limits",
                "network",
                "tags",
                "user_data",
                "project",
                "network_name",
                "subnetwork",
                "service_account_email",
                "image_project",
            ],
            Self::Tencent => &[
                "kind",
                "region",
                "zone",
                "image",
                "instance_type",
                "credentials",
                "ssh",
                "labels",
                "limits",
                "network",
                "tags",
                "user_data",
                "vpc_id",
                "subnet_id",
                "security_group_ids",
                "key_id",
                "internet_max_bandwidth_out",
                "internet_charge_type",
                "system_disk_type",
            ],
        }
    }
}

/// SSH host-key checking policy passed to OpenSSH.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyChecking {
    /// Put new host keys in known_hosts, reject changed keys.
    AcceptNew,
    /// Require a matching entry in known_hosts.
    Strict,
    /// Disable host-key verification (tests/trusted labs only).
    Off,
}

impl HostKeyChecking {
    fn parse(input: &str) -> Result<Self, ConfigError> {
        match input.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "accept-new" | "acceptnew" => Ok(Self::AcceptNew),
            "strict" | "yes" => Ok(Self::Strict),
            "off" | "no" => Ok(Self::Off),
            other => Err(ConfigError::new(format!(
                "unsupported ssh host_key_checking {other:?}; expected accept-new, strict, or off"
            ))),
        }
    }

    /// Returns the OpenSSH `StrictHostKeyChecking` value.
    #[must_use]
    pub const fn openssh_value(self) -> &'static str {
        match self {
            Self::AcceptNew => "accept-new",
            Self::Strict => "yes",
            Self::Off => "no",
        }
    }
}

/// SSH connection and remote worker invocation settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshConfig {
    /// Remote login user.
    pub user: String,
    /// SSH port.
    pub port: u16,
    /// Private key path for OpenSSH `-i`.
    pub key_file: Option<String>,
    /// Public key text injected through cloud-init for cloud instances.
    pub public_key: Option<String>,
    /// Optional custom known_hosts path.
    pub known_hosts_file: Option<String>,
    /// Host-key checking policy.
    pub host_key_checking: HostKeyChecking,
    /// Additional OpenSSH `-o` options, without the `-o` prefix.
    pub extra_options: Vec<String>,
    /// Remote worker executable path.
    pub worker_command: String,
    /// Remote workspace root.
    pub workspace_root: String,
    /// Optional remote action cache directory.
    pub action_cache_dir: Option<String>,
    /// Optional remote Docker daemon URI for container jobs.
    pub docker_host: Option<String>,
    /// Optional cloud-init bootstrap command appended after key setup.
    pub bootstrap_command: Option<String>,
}

impl Default for SshConfig {
    fn default() -> Self {
        Self {
            user: "root".to_owned(),
            port: 22,
            key_file: None,
            public_key: None,
            known_hosts_file: None,
            host_key_checking: HostKeyChecking::AcceptNew,
            extra_options: Vec::new(),
            worker_command: "act-worker".to_owned(),
            workspace_root: "/var/lib/act-worker".to_owned(),
            action_cache_dir: None,
            docker_host: None,
            bootstrap_command: None,
        }
    }
}

impl SshConfig {
    fn from_value(value: &Value, path: &str) -> Result<Self, ConfigError> {
        let Some(obj) = as_object(value, path)? else {
            return Ok(Self::default());
        };
        check_keys(
            obj,
            path,
            &[
                "user",
                "port",
                "key_file",
                "public_key",
                "known_hosts_file",
                "host_key_checking",
                "extra_options",
                "worker_command",
                "workspace_root",
                "action_cache_dir",
                "docker_host",
                "bootstrap_command",
            ],
        )?;
        let mut config = Self::default();
        if let Some(user) = opt_str(obj, "user", path)? {
            config.user = user;
        }
        if let Some(port) = opt_str(obj, "port", path)? {
            config.port = port
                .parse::<u16>()
                .map_err(|error| ConfigError::new(format!("{path}.port: invalid port: {error}")))?;
            if config.port == 0 {
                return Err(ConfigError::new(format!("{path}.port must not be 0")));
            }
        }
        config.key_file = opt_str(obj, "key_file", path)?;
        config.public_key = opt_str(obj, "public_key", path)?;
        config.known_hosts_file = opt_str(obj, "known_hosts_file", path)?;
        if let Some(mode) = opt_str(obj, "host_key_checking", path)? {
            config.host_key_checking = HostKeyChecking::parse(&mode)
                .map_err(|error| ConfigError::new(format!("{path}.host_key_checking: {error}")))?;
        }
        config.extra_options = opt_string_list(obj, "extra_options", path)?.unwrap_or_default();
        config.worker_command =
            opt_str(obj, "worker_command", path)?.unwrap_or_else(|| config.worker_command.clone());
        config.workspace_root =
            opt_str(obj, "workspace_root", path)?.unwrap_or_else(|| config.workspace_root.clone());
        config.action_cache_dir = opt_str(obj, "action_cache_dir", path)?;
        config.docker_host = opt_str(obj, "docker_host", path)?;
        config.bootstrap_command = opt_str(obj, "bootstrap_command", path)?;
        Ok(config)
    }
}

/// Network behaviour of a cloud execution target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkConfig {
    /// Allocate/associate a public address for SSH and outbound access.
    pub public_ip: bool,
    /// Forward scheduler artifact/cache ports through SSH reverse tunnels.
    pub reverse_tunnel: bool,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            public_ip: true,
            reverse_tunnel: false,
        }
    }
}

impl NetworkConfig {
    fn from_value(value: &Value, path: &str) -> Result<Self, ConfigError> {
        let Some(obj) = as_object(value, path)? else {
            return Ok(Self::default());
        };
        check_keys(obj, path, &["public_ip", "reverse_tunnel"])?;
        Ok(Self {
            public_ip: opt_bool(obj, "public_ip", path)?.unwrap_or(true),
            reverse_tunnel: opt_bool(obj, "reverse_tunnel", path)?.unwrap_or(false),
        })
    }
}

/// Per-target concurrency and lifetime limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Maximum concurrent instances or active jobs.
    pub max_concurrent: usize,
    /// Maximum instance lifetime before recycling.
    pub max_lifetime: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_concurrent: 4,
            max_lifetime: Duration::from_secs(7200),
        }
    }
}

impl Limits {
    fn from_value(value: &Value, path: &str) -> Result<Self, ConfigError> {
        let Some(obj) = as_object(value, path)? else {
            return Ok(Self::default());
        };
        check_keys(obj, path, &["max_concurrent", "max_lifetime"])?;
        let max_concurrent = match opt_str(obj, "max_concurrent", path)? {
            Some(raw) => raw
                .parse::<usize>()
                .map_err(|error| ConfigError::new(format!("{path}.max_concurrent: {error}")))?,
            None => 4,
        };
        if max_concurrent == 0 {
            return Err(ConfigError::new(format!(
                "{path}.max_concurrent must be > 0"
            )));
        }
        let max_lifetime = match opt_str(obj, "max_lifetime", path)? {
            Some(raw) => parse_duration(&raw, &format!("{path}.max_lifetime"))?,
            None => Duration::from_secs(7200),
        };
        Ok(Self {
            max_concurrent,
            max_lifetime,
        })
    }
}

/// Provider-specific options for Aliyun ECS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliyunOptions {
    /// VSwitch id for the instance.
    pub vswitch_id: String,
    /// Security group id.
    pub security_group_id: String,
    /// Existing key pair name; optional when SSH public key injection is used.
    pub key_pair_name: Option<String>,
    /// Public bandwidth in Mbps; zero disables a public IPv4 address.
    pub internet_max_bandwidth_out: u32,
    /// Optional system disk category.
    pub system_disk_category: Option<String>,
}

/// Provider-specific options for AWS EC2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsOptions {
    /// Subnet id.
    pub subnet_id: Option<String>,
    /// Security group ids.
    pub security_group_ids: Vec<String>,
    /// Existing EC2 key pair name.
    pub key_name: Option<String>,
    /// Whether to request a public IPv4 address.
    pub associate_public_ip_address: bool,
    /// Optional instance profile name.
    pub iam_instance_profile: Option<String>,
    /// Optional EBS volume type.
    pub volume_type: Option<String>,
    /// Optional root volume size in GiB.
    pub volume_size: Option<u32>,
}

/// Provider-specific options for Google Compute Engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcpOptions {
    /// GCP project id.
    pub project: String,
    /// VPC network name.
    pub network_name: String,
    /// Optional subnetwork name.
    pub subnetwork: Option<String>,
    /// Optional service account email.
    pub service_account_email: Option<String>,
    /// Project containing the source image when different from `project`.
    pub image_project: Option<String>,
}

/// Provider-specific options for Tencent Cloud CVM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TencentOptions {
    /// VPC id.
    pub vpc_id: String,
    /// Subnet id.
    pub subnet_id: String,
    /// Security group ids.
    pub security_group_ids: Vec<String>,
    /// Existing key pair id.
    pub key_id: Option<String>,
    /// Public bandwidth in Mbps.
    pub internet_max_bandwidth_out: u32,
    /// Public network charge type.
    pub internet_charge_type: String,
    /// Optional system disk type.
    pub system_disk_type: Option<String>,
}

/// Typed provider options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderOptions {
    /// Aliyun ECS options.
    Aliyun(AliyunOptions),
    /// AWS EC2 options.
    Aws(AwsOptions),
    /// GCP Compute options.
    Gcp(GcpOptions),
    /// Tencent CVM options.
    Tencent(TencentOptions),
}

/// Fully resolved provider profile used to provision instances.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProfile {
    /// Profile name from configuration (or mapping name for inline targets).
    pub name: String,
    /// Provider family.
    pub kind: ProviderKind,
    /// Region (or zone for GCP labels).
    pub region: String,
    /// Optional explicit zone overrides region for zonal providers.
    pub zone: Option<String>,
    /// Instance specification.
    pub instance_type: String,
    /// Provider image id/name or GCP source image.
    pub image: String,
    /// Credential resolution settings.
    pub credentials: CredentialConfig,
    /// SSH settings.
    pub ssh: SshConfig,
    /// Extra labels advertised by provisioned hosts.
    pub labels: Vec<String>,
    /// Concurrency and lifetime limits.
    pub limits: Limits,
    /// Network and tunnel settings.
    pub network: NetworkConfig,
    /// Provider-specific validation result.
    pub options: ProviderOptions,
    /// Cloud-init or startup script appended to generated user data.
    pub user_data: Option<String>,
    /// Resource tags applied to created instances.
    pub tags: BTreeMap<String, String>,
}

/// Execution mode for a resolved target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetMode {
    /// Create and destroy one instance per job attempt.
    OnDemand,
    /// Use a scheduler-owned pool of persistent instances.
    Pool,
}

/// Resolved `runs-on` mapping target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedJobTarget {
    /// Mapping key that selected this target.
    pub mapping_label: String,
    /// Provider settings including overrides.
    pub profile: ProviderProfile,
    /// On-demand or pool execution.
    pub mode: TargetMode,
    /// Pool name when `mode` is [`TargetMode::Pool`].
    pub pool: Option<String>,
    /// Whether a mapping explicitly set `instance_type` and must keep it over
    /// the type encoded in a cloud `runs-on` label.
    pub instance_type_overridden: bool,
}

/// Resolved host-pool configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPool {
    /// Pool name.
    pub name: String,
    /// Provider profile with pool-level overrides applied.
    pub profile: ProviderProfile,
    /// Minimum ready/provisioning hosts.
    pub min_size: usize,
    /// Maximum hosts.
    pub max_size: usize,
    /// Idle host retirement timeout.
    pub idle_timeout: Duration,
    /// Interval between liveness checks for idle hosts.
    pub health_check_interval: Duration,
    /// Maximum host age before replacement.
    pub max_lifetime: Duration,
}

/// Root runner configuration loaded by the scheduler.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunnerConfig {
    /// Named provider profiles.
    pub providers: BTreeMap<String, ProviderProfile>,
    /// Named host pools.
    pub pools: BTreeMap<String, ResolvedPool>,
    /// Exact and wildcard `runs-on` mappings.
    pub runs_on: BTreeMap<String, ResolvedJobTarget>,
}

impl RunnerConfig {
    /// Loads and validates a YAML runner configuration file.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the file cannot be read, YAML/JSON is
    /// malformed, a mapping references a missing profile/pool, or an option is
    /// unsupported by the resolved provider kind.
    pub fn load(path: &std::path::Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| ConfigError::new(format!("read {}: {error}", path.display())))?;
        Self::parse(&text)
            .map_err(|error| ConfigError::new(format!("{}: {}", path.display(), error.0)))
    }

    /// Parses and validates a YAML runner configuration string.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] for malformed configuration or unsupported
    /// provider-specific options.
    pub fn parse(input: &str) -> Result<Self, ConfigError> {
        let raw = parse_yaml_value(input)
            .map_err(|error| ConfigError::new(format!("parse runner YAML: {error}")))?;
        let value = raw_to_json(raw);
        let Some(root) = value.as_object() else {
            return Err(ConfigError::new(
                "runner configuration root must be a mapping",
            ));
        };
        check_keys(
            root,
            "config",
            &["version", "providers", "pools", "runs-on"],
        )?;
        if let Some(version) = root.get("version") {
            let version = json_scalar_string(version)
                .ok_or_else(|| ConfigError::new("config.version must be a scalar"))?;
            if version != "1" {
                return Err(ConfigError::new(format!(
                    "unsupported runner configuration version {version:?}; expected 1"
                )));
            }
        }
        let providers_value = root
            .get("providers")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let providers_obj = providers_value
            .as_object()
            .ok_or_else(|| ConfigError::new("config.providers must be a mapping"))?;
        let mut providers = BTreeMap::new();
        for (name, value) in providers_obj {
            let path = format!("providers.{name}");
            let obj = value
                .as_object()
                .ok_or_else(|| ConfigError::new(format!("{path} must be a mapping")))?;
            let profile = parse_provider_profile(name, obj, &path)?;
            providers.insert(name.clone(), profile);
        }
        let pools_value = root
            .get("pools")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let pools_obj = pools_value
            .as_object()
            .ok_or_else(|| ConfigError::new("config.pools must be a mapping"))?;
        let mut pools = BTreeMap::new();
        for (name, value) in pools_obj {
            let path = format!("pools.{name}");
            let obj = value
                .as_object()
                .ok_or_else(|| ConfigError::new(format!("{path} must be a mapping")))?;
            let pool = parse_pool(name, obj, &providers, &path)?;
            pools.insert(name.clone(), pool);
        }
        let runs_on_value = root
            .get("runs-on")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let runs_on_obj = runs_on_value
            .as_object()
            .ok_or_else(|| ConfigError::new("config.runs-on must be a mapping"))?;
        let mut runs_on = BTreeMap::new();
        for key in runs_on_obj.keys() {
            let mut stack = Vec::new();
            let target = resolve_mapping(key, runs_on_obj, &providers, &pools, &mut stack)
                .map_err(|error| ConfigError::new(format!("runs-on.{key}: {}", error.0)))?;
            runs_on.insert(key.clone(), target);
        }
        Ok(Self {
            providers,
            pools,
            runs_on,
        })
    }

    /// Resolves evaluated `runs-on` labels to a cloud target when one matches.
    ///
    /// Returns `Ok(None)` when every label is a regular worker label. Known
    /// cloud provider prefixes with invalid or unsupported targets return an
    /// error instead of falling back to a worker.
    ///
    /// # Errors
    ///
    /// Returns [`CloudError::Target`] when a label selects an unsupported
    /// provider/service/region, when references are missing, or when more
    /// than one cloud target is present.
    pub fn resolve_labels(
        &self,
        labels: &[String],
    ) -> Result<Option<ResolvedJobTarget>, CloudError> {
        let mut found: Option<ResolvedJobTarget> = None;
        for label in labels {
            let trimmed = label.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(target) = self.resolve_label(trimmed)? {
                if found.is_some() {
                    return Err(CloudError::Target(format!(
                        "multiple cloud runs-on targets in labels {labels:?}; only one cloud target is supported per job"
                    )));
                }
                found = Some(target);
            }
        }
        Ok(found)
    }

    fn resolve_label(&self, label: &str) -> Result<Option<ResolvedJobTarget>, CloudError> {
        if let Some(target) = self.runs_on.get(label).or_else(|| {
            self.runs_on
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(label))
                .map(|(_, target)| target)
        }) {
            return Ok(Some(self.apply_label_grammar(target.clone(), label)?));
        }
        if let Some(mapping) = self
            .runs_on
            .iter()
            .filter_map(|(key, target)| key.strip_suffix('*').map(|prefix| (prefix, target)))
            .find(|(prefix, _)| {
                label
                    .to_ascii_lowercase()
                    .starts_with(&prefix.to_ascii_lowercase())
            })
            .map(|(_, target)| target.clone())
        {
            return Ok(Some(self.apply_label_grammar(mapping, label)?));
        }
        let Some(parsed) = parse_cloud_label(label)? else {
            return Ok(None);
        };
        let matching_providers: Vec<&ProviderProfile> = self
            .providers
            .values()
            .filter(|profile| {
                profile.kind == parsed.kind && profile_matches_region(profile, &parsed)
            })
            .collect();
        let profile = match matching_providers.as_slice() {
            [only] => (*only).clone(),
            [] => {
                return Err(CloudError::Target(format!(
                    "no provider profile for {} region {:?} supports runs-on label {label:?}",
                    parsed.kind.as_str(),
                    parsed.region
                )));
            }
            _ => {
                return Err(CloudError::Target(format!(
                    "multiple provider profiles match runs-on label {label:?}; add an explicit runs-on mapping"
                )));
            }
        };
        let target = ResolvedJobTarget {
            mapping_label: label.to_owned(),
            profile: apply_parsed_label(profile, &parsed),
            mode: TargetMode::OnDemand,
            pool: None,
            instance_type_overridden: false,
        };
        Ok(Some(target))
    }

    fn apply_label_grammar(
        &self,
        target: ResolvedJobTarget,
        label: &str,
    ) -> Result<ResolvedJobTarget, CloudError> {
        match parse_cloud_label(label)? {
            Some(parsed) => {
                let mut target = target;
                if target.profile.kind != parsed.kind {
                    return Err(CloudError::Target(format!(
                        "runs-on mapping {:?} targets provider kind \"{}\" but label {label:?} names \"{}\"",
                        target.mapping_label,
                        target.profile.kind.as_str(),
                        parsed.kind.as_str()
                    )));
                }
                if target.instance_type_overridden {
                    if target.profile.kind == ProviderKind::Gcp && target.profile.zone.is_none() {
                        target.profile.zone = Some(parsed.region.clone());
                    }
                } else {
                    target.profile = apply_parsed_label(target.profile, &parsed);
                }
                Ok(target)
            }
            None => Ok(target),
        }
    }
}

fn profile_matches_region(profile: &ProviderProfile, parsed: &CloudLabel) -> bool {
    if profile.region.eq_ignore_ascii_case(&parsed.region) {
        return true;
    }
    profile
        .zone
        .as_deref()
        .is_some_and(|zone| zone.eq_ignore_ascii_case(&parsed.region))
}

fn apply_parsed_label(mut profile: ProviderProfile, parsed: &CloudLabel) -> ProviderProfile {
    if profile.kind == ProviderKind::Gcp {
        profile.zone = Some(parsed.region.clone());
    } else if !profile.region.eq_ignore_ascii_case(&parsed.region) {
        profile.region = parsed.region.clone();
    }
    if !parsed.instance_type.is_empty() {
        profile.instance_type = parsed.instance_type.clone();
    }
    profile
}

fn parse_provider_profile(
    name: &str,
    obj: &Map<String, Value>,
    path: &str,
) -> Result<ProviderProfile, ConfigError> {
    let kind_raw = obj
        .get("kind")
        .ok_or_else(|| ConfigError::new(format!("{path}.kind is required")))?;
    let kind_text = json_scalar_string(kind_raw)
        .ok_or_else(|| ConfigError::new(format!("{path}.kind must be a string")))?;
    let kind = ProviderKind::parse(&kind_text)
        .map_err(|error| ConfigError::new(format!("{path}.kind: {}", error.0)))?;
    let allowed = kind.allowed_keys();
    check_keys(obj, path, allowed)?;
    parse_profile_fields(name, kind, obj, path)
}

fn parse_profile_fields(
    name: &str,
    kind: ProviderKind,
    obj: &Map<String, Value>,
    path: &str,
) -> Result<ProviderProfile, ConfigError> {
    let _ = ProviderKind::Aliyun.allowed_keys();
    let region = opt_str(obj, "region", path)?
        .ok_or_else(|| ConfigError::new(format!("{path}.region is required")))?;
    let zone = opt_str(obj, "zone", path)?;
    let image = opt_str(obj, "image", path)?.ok_or_else(|| {
        ConfigError::new(format!("{path}.image is required for {}", kind.as_str()))
    })?;
    let instance_type = opt_str(obj, "instance_type", path)?;
    let credentials = parse_credentials(obj.get("credentials"), &format!("{path}.credentials"))?;
    let ssh = SshConfig::from_value(
        obj.get("ssh").unwrap_or(&Value::Null),
        &format!("{path}.ssh"),
    )?;
    let labels = opt_string_list(obj, "labels", path)?.unwrap_or_default();
    let limits = Limits::from_value(
        obj.get("limits").unwrap_or(&Value::Null),
        &format!("{path}.limits"),
    )?;
    let network = NetworkConfig::from_value(
        obj.get("network").unwrap_or(&Value::Null),
        &format!("{path}.network"),
    )?;
    let user_data = opt_str(obj, "user_data", path)?;
    let tags = parse_tags(obj.get("tags"), &format!("{path}.tags"))?;
    let options = match kind {
        ProviderKind::Aliyun => ProviderOptions::Aliyun(parse_aliyun(obj, path)?),
        ProviderKind::Aws => ProviderOptions::Aws(parse_aws(obj, path)?),
        ProviderKind::Gcp => ProviderOptions::Gcp(parse_gcp(obj, path)?),
        ProviderKind::Tencent => ProviderOptions::Tencent(parse_tencent(obj, path)?),
    };
    Ok(ProviderProfile {
        name: name.to_owned(),
        kind,
        region,
        zone,
        instance_type: instance_type.unwrap_or_default(),
        image,
        credentials,
        ssh,
        labels,
        limits,
        network,
        options,
        user_data,
        tags,
    })
}

fn parse_credentials(value: Option<&Value>, path: &str) -> Result<CredentialConfig, ConfigError> {
    let Some(value) = value else {
        return Ok(CredentialConfig::default());
    };
    if value.is_null() {
        return Ok(CredentialConfig::default());
    }
    let obj = value
        .as_object()
        .ok_or_else(|| ConfigError::new(format!("{path} must be a mapping")))?;
    check_keys(obj, path, &["source", "profile"])?;
    let source = match opt_str(obj, "source", path)? {
        Some(raw) => Some(
            CredentialSource::parse(&raw)
                .map_err(|error| ConfigError::new(format!("{path}.source: {error}")))?,
        ),
        None => None,
    };
    let profile = opt_str(obj, "profile", path)?;
    Ok(CredentialConfig { source, profile })
}

fn parse_tags(value: Option<&Value>, path: &str) -> Result<BTreeMap<String, String>, ConfigError> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    if value.is_null() {
        return Ok(BTreeMap::new());
    }
    let obj = value
        .as_object()
        .ok_or_else(|| ConfigError::new(format!("{path} must be a mapping")))?;
    let mut tags = BTreeMap::new();
    for (key, value) in obj {
        let text = json_scalar_string(value)
            .ok_or_else(|| ConfigError::new(format!("{path}.{key} must be a scalar")))?;
        tags.insert(key.clone(), text);
    }
    Ok(tags)
}

fn parse_aliyun(obj: &Map<String, Value>, path: &str) -> Result<AliyunOptions, ConfigError> {
    Ok(AliyunOptions {
        vswitch_id: opt_str(obj, "vswitch_id", path)?
            .ok_or_else(|| ConfigError::new(format!("{path}.vswitch_id is required for aliyun")))?,
        security_group_id: opt_str(obj, "security_group_id", path)?.ok_or_else(|| {
            ConfigError::new(format!("{path}.security_group_id is required for aliyun"))
        })?,
        key_pair_name: opt_str(obj, "key_pair_name", path)?,
        internet_max_bandwidth_out: parse_u32_default(
            opt_str(obj, "internet_max_bandwidth_out", path)?,
            10,
            &format!("{path}.internet_max_bandwidth_out"),
        )?,
        system_disk_category: opt_str(obj, "system_disk_category", path)?,
    })
}

fn parse_aws(obj: &Map<String, Value>, path: &str) -> Result<AwsOptions, ConfigError> {
    Ok(AwsOptions {
        subnet_id: opt_str(obj, "subnet_id", path)?,
        security_group_ids: opt_string_list(obj, "security_group_ids", path)?.unwrap_or_default(),
        key_name: opt_str(obj, "key_name", path)?,
        associate_public_ip_address: opt_bool(obj, "associate_public_ip_address", path)?
            .unwrap_or(true),
        iam_instance_profile: opt_str(obj, "iam_instance_profile", path)?,
        volume_type: opt_str(obj, "volume_type", path)?,
        volume_size: match opt_str(obj, "volume_size", path)? {
            Some(raw) => Some(
                raw.parse::<u32>()
                    .map_err(|error| ConfigError::new(format!("{path}.volume_size: {error}")))?,
            ),
            None => None,
        },
    })
}

fn parse_gcp(obj: &Map<String, Value>, path: &str) -> Result<GcpOptions, ConfigError> {
    Ok(GcpOptions {
        project: opt_str(obj, "project", path)?
            .ok_or_else(|| ConfigError::new(format!("{path}.project is required for gcp")))?,
        network_name: opt_str(obj, "network_name", path)?.unwrap_or_else(|| "default".to_owned()),
        subnetwork: opt_str(obj, "subnetwork", path)?,
        service_account_email: opt_str(obj, "service_account_email", path)?,
        image_project: opt_str(obj, "image_project", path)?,
    })
}

fn parse_tencent(obj: &Map<String, Value>, path: &str) -> Result<TencentOptions, ConfigError> {
    let security_group_ids = opt_string_list(obj, "security_group_ids", path)?.unwrap_or_default();
    if security_group_ids.is_empty() {
        return Err(ConfigError::new(format!(
            "{path}.security_group_ids must contain at least one security group for tencent"
        )));
    }
    Ok(TencentOptions {
        vpc_id: opt_str(obj, "vpc_id", path)?
            .ok_or_else(|| ConfigError::new(format!("{path}.vpc_id is required for tencent")))?,
        subnet_id: opt_str(obj, "subnet_id", path)?
            .ok_or_else(|| ConfigError::new(format!("{path}.subnet_id is required for tencent")))?,
        security_group_ids,
        key_id: opt_str(obj, "key_id", path)?,
        internet_max_bandwidth_out: parse_u32_default(
            opt_str(obj, "internet_max_bandwidth_out", path)?,
            10,
            &format!("{path}.internet_max_bandwidth_out"),
        )?,
        internet_charge_type: opt_str(obj, "internet_charge_type", path)?
            .unwrap_or_else(|| "TRAFFIC_POSTPAID_BY_HOUR".to_owned()),
        system_disk_type: opt_str(obj, "system_disk_type", path)?,
    })
}

fn parse_pool(
    name: &str,
    obj: &Map<String, Value>,
    providers: &BTreeMap<String, ProviderProfile>,
    path: &str,
) -> Result<ResolvedPool, ConfigError> {
    let provider_ref = obj
        .get("provider")
        .and_then(Value::as_str)
        .ok_or_else(|| ConfigError::new(format!("{path}.provider is required")))?;
    let base = providers.get(provider_ref).ok_or_else(|| {
        ConfigError::new(format!(
            "{path}.provider references unknown profile {provider_ref:?}"
        ))
    })?;
    let mut raw = profile_to_object(base);
    let mut overrides = obj.clone();
    for key in [
        "provider",
        "min_size",
        "max_size",
        "idle_timeout",
        "health_check_interval",
        "max_lifetime",
    ] {
        overrides.remove(key);
    }
    merge_objects(&mut raw, &overrides);
    let kind = parse_kind_from_obj(&raw, path)?;
    check_keys(&raw, path, kind.allowed_keys())?;
    let profile = parse_profile_fields(name, kind, &raw, path)?;
    let min_size = parse_usize_default(
        opt_str(obj, "min_size", path)?,
        0,
        &format!("{path}.min_size"),
    )?;
    let max_size = parse_usize_default(
        opt_str(obj, "max_size", path)?,
        1,
        &format!("{path}.max_size"),
    )?;
    if max_size == 0 {
        return Err(ConfigError::new(format!("{path}.max_size must be > 0")));
    }
    if min_size > max_size {
        return Err(ConfigError::new(format!(
            "{path}.min_size ({min_size}) must not exceed max_size ({max_size})"
        )));
    }
    let idle_timeout = match opt_str(obj, "idle_timeout", path)? {
        Some(raw) => parse_duration(&raw, &format!("{path}.idle_timeout"))?,
        None => Duration::from_secs(600),
    };
    let health_check_interval = match opt_str(obj, "health_check_interval", path)? {
        Some(raw) => parse_duration(&raw, &format!("{path}.health_check_interval"))?,
        None => Duration::from_secs(30),
    };
    let max_lifetime = match opt_str(obj, "max_lifetime", path)? {
        Some(raw) => parse_duration(&raw, &format!("{path}.max_lifetime"))?,
        None => profile.limits.max_lifetime,
    };
    Ok(ResolvedPool {
        name: name.to_owned(),
        profile,
        min_size,
        max_size,
        idle_timeout,
        health_check_interval,
        max_lifetime,
    })
}

fn resolve_mapping(
    key: &str,
    mappings: &Map<String, Value>,
    providers: &BTreeMap<String, ProviderProfile>,
    pools: &BTreeMap<String, ResolvedPool>,
    stack: &mut Vec<String>,
) -> Result<ResolvedJobTarget, ConfigError> {
    if stack.iter().any(|item| item == key) {
        return Err(ConfigError::new(format!(
            "cyclic extends chain through {key:?}"
        )));
    }
    stack.push(key.to_owned());
    let value = mappings
        .get(key)
        .ok_or_else(|| ConfigError::new(format!("unknown runs-on mapping {key:?}")))?;
    let obj = value
        .as_object()
        .ok_or_else(|| ConfigError::new("mapping must be an object"))?;
    let mut merged = Map::new();
    let mut instance_type_overridden = false;
    if let Some(parent) = obj.get("extends").and_then(Value::as_str) {
        if mappings.contains_key(parent) {
            let parent_target = resolve_mapping(parent, mappings, providers, pools, stack)?;
            instance_type_overridden = parent_target.instance_type_overridden;
            merged = profile_to_object(&parent_target.profile);
        } else if let Some(profile) = providers.get(parent) {
            merged = profile_to_object(profile);
        } else {
            return Err(ConfigError::new(format!(
                "extends references unknown mapping or provider profile {parent:?}"
            )));
        }
    }
    let mut control = Map::new();
    let mut overrides = Map::new();
    for (field, value) in obj {
        if matches!(field.as_str(), "provider" | "extends" | "mode" | "pool") {
            control.insert(field.clone(), value.clone());
        } else {
            overrides.insert(field.clone(), value.clone());
        }
    }
    if overrides.contains_key("instance_type") {
        instance_type_overridden = true;
    }
    let provider_ref = control.get("provider").and_then(Value::as_str);
    if let Some(provider_name) = provider_ref {
        let base = providers.get(provider_name).ok_or_else(|| {
            ConfigError::new(format!(
                "provider references unknown profile {provider_name:?}"
            ))
        })?;
        merged = profile_to_object(base);
        merge_objects(&mut merged, &overrides);
    } else if merged.is_empty() {
        if overrides.get("kind").is_none() {
            return Err(ConfigError::new(
                "mapping must set provider (or kind for an inline provider definition)".to_owned(),
            ));
        }
        merged = overrides;
    } else {
        merge_objects(&mut merged, &overrides);
    }
    let kind = parse_kind_from_obj(&merged, "mapping")?;
    check_keys(&merged, "mapping", kind.allowed_keys())?;
    let profile = parse_profile_fields(key, kind, &merged, "mapping")?;
    let mode_value = control.get("mode").and_then(Value::as_str);
    let pool_name = control
        .get("pool")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mode = match mode_value {
        Some(raw) => match raw.to_ascii_lowercase().replace('_', "-").as_str() {
            "on-demand" | "ondemand" => TargetMode::OnDemand,
            "pool" => TargetMode::Pool,
            other => {
                return Err(ConfigError::new(format!(
                    "unsupported mode {other:?}; expected on-demand or pool"
                )));
            }
        },
        None if pool_name.is_some() => TargetMode::Pool,
        None => TargetMode::OnDemand,
    };
    if mode == TargetMode::Pool && pool_name.is_none() {
        return Err(ConfigError::new("mode pool requires a pool name"));
    }
    if let Some(name) = &pool_name
        && !pools.contains_key(name)
    {
        return Err(ConfigError::new(format!(
            "references unknown pool {name:?}"
        )));
    }
    if mode == TargetMode::OnDemand && pool_name.is_some() {
        return Err(ConfigError::new("pool must not be set for mode on-demand"));
    }
    stack.pop();
    Ok(ResolvedJobTarget {
        mapping_label: key.to_owned(),
        profile,
        mode,
        pool: pool_name,
        instance_type_overridden,
    })
}

fn profile_to_object(profile: &ProviderProfile) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(
        "kind".to_owned(),
        Value::String(profile.kind.as_str().to_owned()),
    );
    map.insert("region".to_owned(), Value::String(profile.region.clone()));
    if let Some(zone) = &profile.zone {
        map.insert("zone".to_owned(), Value::String(zone.clone()));
    }
    map.insert("image".to_owned(), Value::String(profile.image.clone()));
    if !profile.instance_type.is_empty() {
        map.insert(
            "instance_type".to_owned(),
            Value::String(profile.instance_type.clone()),
        );
    }
    if !profile.labels.is_empty() {
        map.insert(
            "labels".to_owned(),
            Value::Array(profile.labels.iter().cloned().map(Value::String).collect()),
        );
    }
    if profile.user_data.is_some() {
        map.insert(
            "user_data".to_owned(),
            Value::String(profile.user_data.clone().unwrap_or_default()),
        );
    }
    if !profile.tags.is_empty() {
        map.insert(
            "tags".to_owned(),
            Value::Object(
                profile
                    .tags
                    .iter()
                    .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                    .collect(),
            ),
        );
    }
    let mut ssh = Map::new();
    ssh.insert("user".to_owned(), Value::String(profile.ssh.user.clone()));
    ssh.insert(
        "port".to_owned(),
        Value::String(profile.ssh.port.to_string()),
    );
    if let Some(key) = &profile.ssh.key_file {
        ssh.insert("key_file".to_owned(), Value::String(key.clone()));
    }
    if let Some(key) = &profile.ssh.public_key {
        ssh.insert("public_key".to_owned(), Value::String(key.clone()));
    }
    if let Some(file) = &profile.ssh.known_hosts_file {
        ssh.insert("known_hosts_file".to_owned(), Value::String(file.clone()));
    }
    ssh.insert(
        "host_key_checking".to_owned(),
        Value::String(profile.ssh.host_key_checking.openssh_value().to_owned()),
    );
    if !profile.ssh.extra_options.is_empty() {
        ssh.insert(
            "extra_options".to_owned(),
            Value::Array(
                profile
                    .ssh
                    .extra_options
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    ssh.insert(
        "worker_command".to_owned(),
        Value::String(profile.ssh.worker_command.clone()),
    );
    ssh.insert(
        "workspace_root".to_owned(),
        Value::String(profile.ssh.workspace_root.clone()),
    );
    if let Some(dir) = &profile.ssh.action_cache_dir {
        ssh.insert("action_cache_dir".to_owned(), Value::String(dir.clone()));
    }
    if let Some(host) = &profile.ssh.docker_host {
        ssh.insert("docker_host".to_owned(), Value::String(host.clone()));
    }
    if let Some(cmd) = &profile.ssh.bootstrap_command {
        ssh.insert("bootstrap_command".to_owned(), Value::String(cmd.clone()));
    }
    map.insert("ssh".to_owned(), Value::Object(ssh));
    let mut limits = Map::new();
    limits.insert(
        "max_concurrent".to_owned(),
        Value::String(profile.limits.max_concurrent.to_string()),
    );
    limits.insert(
        "max_lifetime".to_owned(),
        Value::String(format!("{}s", profile.limits.max_lifetime.as_secs())),
    );
    map.insert("limits".to_owned(), Value::Object(limits));
    let mut network = Map::new();
    network.insert(
        "public_ip".to_owned(),
        Value::Bool(profile.network.public_ip),
    );
    network.insert(
        "reverse_tunnel".to_owned(),
        Value::Bool(profile.network.reverse_tunnel),
    );
    map.insert("network".to_owned(), Value::Object(network));
    let mut credentials = Map::new();
    if let Some(source) = profile.credentials.source {
        let text = match source {
            CredentialSource::Auto => "auto",
            CredentialSource::Env => "env",
            CredentialSource::File => "file",
            CredentialSource::InstanceRole => "instance-role",
        };
        credentials.insert("source".to_owned(), Value::String(text.to_owned()));
    }
    if let Some(profile_name) = &profile.credentials.profile {
        credentials.insert("profile".to_owned(), Value::String(profile_name.clone()));
    }
    if !credentials.is_empty() {
        map.insert("credentials".to_owned(), Value::Object(credentials));
    }
    match &profile.options {
        ProviderOptions::Aliyun(options) => {
            map.insert(
                "vswitch_id".to_owned(),
                Value::String(options.vswitch_id.clone()),
            );
            map.insert(
                "security_group_id".to_owned(),
                Value::String(options.security_group_id.clone()),
            );
            if let Some(key) = &options.key_pair_name {
                map.insert("key_pair_name".to_owned(), Value::String(key.clone()));
            }
            map.insert(
                "internet_max_bandwidth_out".to_owned(),
                Value::String(options.internet_max_bandwidth_out.to_string()),
            );
            if let Some(disk) = &options.system_disk_category {
                map.insert(
                    "system_disk_category".to_owned(),
                    Value::String(disk.clone()),
                );
            }
        }
        ProviderOptions::Aws(options) => {
            if let Some(subnet) = &options.subnet_id {
                map.insert("subnet_id".to_owned(), Value::String(subnet.clone()));
            }
            if !options.security_group_ids.is_empty() {
                map.insert(
                    "security_group_ids".to_owned(),
                    Value::Array(
                        options
                            .security_group_ids
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                );
            }
            if let Some(key) = &options.key_name {
                map.insert("key_name".to_owned(), Value::String(key.clone()));
            }
            map.insert(
                "associate_public_ip_address".to_owned(),
                Value::Bool(options.associate_public_ip_address),
            );
            if let Some(profile) = &options.iam_instance_profile {
                map.insert(
                    "iam_instance_profile".to_owned(),
                    Value::String(profile.clone()),
                );
            }
            if let Some(volume) = &options.volume_type {
                map.insert("volume_type".to_owned(), Value::String(volume.clone()));
            }
            if let Some(size) = options.volume_size {
                map.insert("volume_size".to_owned(), Value::String(size.to_string()));
            }
        }
        ProviderOptions::Gcp(options) => {
            map.insert("project".to_owned(), Value::String(options.project.clone()));
            map.insert(
                "network_name".to_owned(),
                Value::String(options.network_name.clone()),
            );
            if let Some(subnetwork) = &options.subnetwork {
                map.insert("subnetwork".to_owned(), Value::String(subnetwork.clone()));
            }
            if let Some(email) = &options.service_account_email {
                map.insert(
                    "service_account_email".to_owned(),
                    Value::String(email.clone()),
                );
            }
            if let Some(project) = &options.image_project {
                map.insert("image_project".to_owned(), Value::String(project.clone()));
            }
        }
        ProviderOptions::Tencent(options) => {
            map.insert("vpc_id".to_owned(), Value::String(options.vpc_id.clone()));
            map.insert(
                "subnet_id".to_owned(),
                Value::String(options.subnet_id.clone()),
            );
            map.insert(
                "security_group_ids".to_owned(),
                Value::Array(
                    options
                        .security_group_ids
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ),
            );
            if let Some(key) = &options.key_id {
                map.insert("key_id".to_owned(), Value::String(key.clone()));
            }
            map.insert(
                "internet_max_bandwidth_out".to_owned(),
                Value::String(options.internet_max_bandwidth_out.to_string()),
            );
            map.insert(
                "internet_charge_type".to_owned(),
                Value::String(options.internet_charge_type.clone()),
            );
            if let Some(disk) = &options.system_disk_type {
                map.insert("system_disk_type".to_owned(), Value::String(disk.clone()));
            }
        }
    }
    map
}

/// Builds provider resource tags from configured tags and attempt metadata.
pub(crate) fn profile_tags(
    profile: &ProviderProfile,
    context: &crate::providers::ProvisionContext,
) -> BTreeMap<String, String> {
    let mut tags = profile.tags.clone();
    tags.insert("act-run-id".to_owned(), context.run_id.clone());
    tags.insert("act-job-key".to_owned(), context.job_key.clone());
    tags.insert("act-attempt".to_owned(), context.attempt.to_string());
    tags
}

fn merge_objects(base: &mut Map<String, Value>, overrides: &Map<String, Value>) {
    for (key, value) in overrides {
        match (base.get_mut(key), value) {
            (Some(Value::Object(base_child)), Value::Object(over_child)) => {
                merge_objects(base_child, over_child);
            }
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

fn parse_kind_from_obj(obj: &Map<String, Value>, path: &str) -> Result<ProviderKind, ConfigError> {
    let raw = obj
        .get("kind")
        .ok_or_else(|| ConfigError::new(format!("{path}.kind is required")))?;
    let text = json_scalar_string(raw)
        .ok_or_else(|| ConfigError::new(format!("{path}.kind must be a string")))?;
    ProviderKind::parse(&text)
        .map_err(|error| ConfigError::new(format!("{path}.kind: {}", error.0)))
}

fn check_keys(obj: &Map<String, Value>, path: &str, allowed: &[&str]) -> Result<(), ConfigError> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ConfigError::new(format!(
                "{path}.{key}: unsupported option for this provider kind or scope"
            )));
        }
    }
    Ok(())
}

fn opt_str(obj: &Map<String, Value>, key: &str, path: &str) -> Result<Option<String>, ConfigError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => json_scalar_string(value)
            .map(Some)
            .ok_or_else(|| ConfigError::new(format!("{path}.{key} must be a scalar"))),
    }
}

fn opt_bool(obj: &Map<String, Value>, key: &str, path: &str) -> Result<Option<bool>, ConfigError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(Value::String(text)) => match text.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(Some(true)),
            "false" | "0" | "no" => Ok(Some(false)),
            _ => Err(ConfigError::new(format!(
                "{path}.{key}: expected a boolean"
            ))),
        },
        _ => Err(ConfigError::new(format!(
            "{path}.{key}: expected a boolean"
        ))),
    }
}

fn opt_string_list(
    obj: &Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<Option<Vec<String>>, ConfigError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut values = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let text = json_scalar_string(item).ok_or_else(|| {
                    ConfigError::new(format!("{path}.{key}[{index}] must be a scalar"))
                })?;
                values.push(text);
            }
            Ok(Some(values))
        }
        Some(Value::String(text)) => Ok(Some(vec![text.clone()])),
        Some(_) => Err(ConfigError::new(format!(
            "{path}.{key} must be a string or list of strings"
        ))),
    }
}

fn parse_u32_default(raw: Option<String>, default: u32, path: &str) -> Result<u32, ConfigError> {
    match raw {
        Some(text) => text
            .parse::<u32>()
            .map_err(|error| ConfigError::new(format!("{path}: {error}"))),
        None => Ok(default),
    }
}

fn parse_usize_default(
    raw: Option<String>,
    default: usize,
    path: &str,
) -> Result<usize, ConfigError> {
    match raw {
        Some(text) => text
            .parse::<usize>()
            .map_err(|error| ConfigError::new(format!("{path}: {error}"))),
        None => Ok(default),
    }
}

fn parse_duration(raw: &str, path: &str) -> Result<Duration, ConfigError> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(ConfigError::new(format!("{path}: duration is empty")));
    }
    let split = text
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(text.len());
    let amount = text[..split]
        .parse::<u64>()
        .map_err(|error| ConfigError::new(format!("{path}: invalid duration {raw:?}: {error}")))?;
    let unit = &text[split..];
    let multiplier = match unit {
        "s" | "sec" | "secs" => 1,
        "m" | "min" | "mins" => 60,
        "h" | "hr" | "hrs" => 3600,
        "d" => 86_400,
        _ => {
            return Err(ConfigError::new(format!(
                "{path}: unsupported duration unit in {raw:?}; expected s, m, h, or d"
            )));
        }
    };
    Ok(Duration::from_secs(amount.saturating_mul(multiplier)))
}

fn as_object<'a>(
    value: &'a Value,
    path: &str,
) -> Result<Option<&'a Map<String, Value>>, ConfigError> {
    match value {
        Value::Null => Ok(None),
        Value::Object(obj) => Ok(Some(obj)),
        _ => Err(ConfigError::new(format!("{path} must be a mapping"))),
    }
}

fn json_scalar_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(number) => Some(number.to_string()),
        Value::Null => Some(String::new()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

fn raw_to_json(value: RawValue) -> Value {
    match value {
        RawValue::Null => Value::Null,
        RawValue::Bool(flag) => Value::Bool(flag),
        RawValue::Number(number) => number
            .parse::<serde_json::Number>()
            .map(Value::Number)
            .unwrap_or(Value::String(number)),
        RawValue::String(text) => Value::String(text),
        RawValue::Sequence(items) => Value::Array(items.into_iter().map(raw_to_json).collect()),
        RawValue::Mapping(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(key, value)| (key, raw_to_json(value)))
                .collect(),
        ),
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
version: 1
providers:
  aliyun-cn:
    kind: aliyun
    region: cn-hangzhou
    image: ubuntu_22_04
    instance_type: ecs.g6.large
    vswitch_id: vsw-1
    security_group_id: sg-1
    ssh:
      user: root
      public_key: "ssh-ed25519 AAAA test"
pools:
  linux-pool:
    provider: aliyun-cn
    instance_type: ecs.g6.2xlarge
    min_size: 1
    max_size: 3
    idle_timeout: 10m
    health_check_interval: 15s
runs-on:
  build-linux:
    extends: aliyun-cn
    instance_type: ecs.g6.xlarge
  pooled:
    provider: aliyun-cn
    pool: linux-pool
"#;

    #[test]
    fn resolves_mapping_overrides_and_pools() {
        let config = RunnerConfig::parse(BASE).expect("parse config");
        assert_eq!(config.providers["aliyun-cn"].instance_type, "ecs.g6.large");
        assert_eq!(config.pools["linux-pool"].max_size, 3);
        assert_eq!(
            config.pools["linux-pool"].profile.instance_type,
            "ecs.g6.2xlarge"
        );
        let target = config
            .resolve_labels(&["build-linux".to_owned()])
            .expect("resolve")
            .expect("cloud target");
        assert_eq!(target.profile.instance_type, "ecs.g6.xlarge");
        assert!(target.instance_type_overridden);
        assert_eq!(target.mode, TargetMode::OnDemand);
        let pooled = config
            .resolve_labels(&["pooled".to_owned()])
            .expect("resolve")
            .expect("pool target");
        assert_eq!(pooled.mode, TargetMode::Pool);
        assert_eq!(pooled.pool.as_deref(), Some("linux-pool"));
    }

    #[test]
    fn exact_and_wildcard_runs_on_mappings_override_grammar() {
        let config = RunnerConfig::parse(
            r#"
providers:
  aliyun-cn:
    kind: aliyun
    region: cn-hangzhou
    image: ubuntu
    vswitch_id: vsw-1
    security_group_id: sg-1
runs-on:
  "aliyun.ecs.cn-hangzhou.ecs.g6.large":
    provider: aliyun-cn
    instance_type: ecs.g6.2xlarge
  "aliyun.ecs.cn-hangzhou.*":
    provider: aliyun-cn
"#,
        )
        .expect("parse config");
        let exact = config
            .resolve_labels(&["aliyun.ecs.cn-hangzhou.ecs.g6.large".to_owned()])
            .expect("resolve")
            .expect("target");
        assert_eq!(exact.profile.instance_type, "ecs.g6.2xlarge");
        let wildcard = config
            .resolve_labels(&["aliyun.ecs.cn-hangzhou.ecs.c7.large".to_owned()])
            .expect("resolve")
            .expect("target");
        assert_eq!(wildcard.profile.instance_type, "ecs.c7.large");
        let regular = config
            .resolve_labels(&["ubuntu-latest".to_owned()])
            .expect("resolve");
        assert!(regular.is_none());
    }

    #[test]
    fn builtin_grammar_uses_profile_and_label_instance_type() {
        let config = RunnerConfig::parse(BASE).expect("parse config");
        let target = config
            .resolve_labels(&["aliyun.ecs.cn-hangzhou.ecs.c7.large".to_owned()])
            .expect("resolve")
            .expect("target");
        assert_eq!(target.profile.instance_type, "ecs.c7.large");
        assert_eq!(target.profile.region, "cn-hangzhou");
    }

    #[test]
    fn unsupported_provider_fields_and_targets_fail_fast() {
        let error = RunnerConfig::parse(
            r#"
providers:
  aws:
    kind: aws
    region: us-east-1
    image: ami-1
    vswitch_id: wrong-provider-field
"#,
        )
        .expect_err("aws must reject aliyun field");
        assert!(error.message().contains("unsupported option"));

        let config = RunnerConfig::parse(BASE).expect("parse config");
        let error = config
            .resolve_labels(&["aliyun.oss.cn-hangzhou.standard".to_owned()])
            .expect_err("unsupported service");
        assert!(error.to_string().contains("expected \"ecs\""));
        let error = config
            .resolve_labels(&["aws.ec2.eu-west-1.m5.large".to_owned()])
            .expect_err("no matching provider");
        assert!(error.to_string().contains("no provider profile"));

        let error = RunnerConfig::parse(
            r#"
providers:
  aws-main:
    kind: aws
    region: us-east-1
    image: ami-1
runs-on:
  bad:
    provider: aws-main
    vswitch_id: vsw-1
"#,
        )
        .expect_err("mapping must reject unsupported provider override");
        assert!(error.message().contains("unsupported option"));
    }
}
