//! Cloud provider configuration types, defaults, and label resolution.
//!
//! Defines the profile, provider option, SSH, network, limit, and runner config
//! models loaded from YAML along with their validation constructors.

use super::helpers::*;
use super::parse::*;
use super::*;

/// Configuration validation error with a user-facing location message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(pub(super) String);

impl ConfigError {
    pub(super) fn new(message: impl Into<String>) -> Self {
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
    pub(super) fn allowed_keys(self) -> &'static [&'static str] {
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
    pub(super) fn parse(input: &str) -> Result<Self, ConfigError> {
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
    pub(super) fn from_value(value: &Value, path: &str) -> Result<Self, ConfigError> {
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
    pub(super) fn from_value(value: &Value, path: &str) -> Result<Self, ConfigError> {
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
    pub(super) fn from_value(value: &Value, path: &str) -> Result<Self, ConfigError> {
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
