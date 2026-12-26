//! JSON conversion and field-parsing helpers for runner configuration.

use super::*;

pub(super) fn profile_to_object(profile: &ProviderProfile) -> Map<String, Value> {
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

pub(super) fn merge_objects(base: &mut Map<String, Value>, overrides: &Map<String, Value>) {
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

pub(super) fn parse_kind_from_obj(
    obj: &Map<String, Value>,
    path: &str,
) -> Result<ProviderKind, ConfigError> {
    let raw = obj
        .get("kind")
        .ok_or_else(|| ConfigError::new(format!("{path}.kind is required")))?;
    let text = json_scalar_string(raw)
        .ok_or_else(|| ConfigError::new(format!("{path}.kind must be a string")))?;
    ProviderKind::parse(&text)
        .map_err(|error| ConfigError::new(format!("{path}.kind: {}", error.0)))
}

pub(super) fn check_keys(
    obj: &Map<String, Value>,
    path: &str,
    allowed: &[&str],
) -> Result<(), ConfigError> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ConfigError::new(format!(
                "{path}.{key}: unsupported option for this provider kind or scope"
            )));
        }
    }
    Ok(())
}

pub(super) fn opt_str(
    obj: &Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<Option<String>, ConfigError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => json_scalar_string(value)
            .map(Some)
            .ok_or_else(|| ConfigError::new(format!("{path}.{key} must be a scalar"))),
    }
}

pub(super) fn opt_bool(
    obj: &Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<Option<bool>, ConfigError> {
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

pub(super) fn opt_string_list(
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

pub(super) fn parse_u32_default(
    raw: Option<String>,
    default: u32,
    path: &str,
) -> Result<u32, ConfigError> {
    match raw {
        Some(text) => text
            .parse::<u32>()
            .map_err(|error| ConfigError::new(format!("{path}: {error}"))),
        None => Ok(default),
    }
}

pub(super) fn parse_usize_default(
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

pub(super) fn parse_duration(raw: &str, path: &str) -> Result<Duration, ConfigError> {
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

pub(super) fn as_object<'a>(
    value: &'a Value,
    path: &str,
) -> Result<Option<&'a Map<String, Value>>, ConfigError> {
    match value {
        Value::Null => Ok(None),
        Value::Object(obj) => Ok(Some(obj)),
        _ => Err(ConfigError::new(format!("{path} must be a mapping"))),
    }
}

pub(super) fn json_scalar_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(number) => Some(number.to_string()),
        Value::Null => Some(String::new()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

pub(super) fn raw_to_json(value: RawValue) -> Value {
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
