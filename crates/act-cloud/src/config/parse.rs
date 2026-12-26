//! YAML parsing and mapping/pool resolution for runner configuration.

use super::helpers::*;
use super::*;

pub(super) fn profile_matches_region(profile: &ProviderProfile, parsed: &CloudLabel) -> bool {
    if profile.region.eq_ignore_ascii_case(&parsed.region) {
        return true;
    }
    profile
        .zone
        .as_deref()
        .is_some_and(|zone| zone.eq_ignore_ascii_case(&parsed.region))
}

pub(super) fn apply_parsed_label(
    mut profile: ProviderProfile,
    parsed: &CloudLabel,
) -> ProviderProfile {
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

pub(super) fn parse_provider_profile(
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

pub(super) fn parse_profile_fields(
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

pub(super) fn parse_credentials(
    value: Option<&Value>,
    path: &str,
) -> Result<CredentialConfig, ConfigError> {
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

pub(super) fn parse_tags(
    value: Option<&Value>,
    path: &str,
) -> Result<BTreeMap<String, String>, ConfigError> {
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

pub(super) fn parse_aliyun(
    obj: &Map<String, Value>,
    path: &str,
) -> Result<AliyunOptions, ConfigError> {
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

pub(super) fn parse_aws(obj: &Map<String, Value>, path: &str) -> Result<AwsOptions, ConfigError> {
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

pub(super) fn parse_gcp(obj: &Map<String, Value>, path: &str) -> Result<GcpOptions, ConfigError> {
    Ok(GcpOptions {
        project: opt_str(obj, "project", path)?
            .ok_or_else(|| ConfigError::new(format!("{path}.project is required for gcp")))?,
        network_name: opt_str(obj, "network_name", path)?.unwrap_or_else(|| "default".to_owned()),
        subnetwork: opt_str(obj, "subnetwork", path)?,
        service_account_email: opt_str(obj, "service_account_email", path)?,
        image_project: opt_str(obj, "image_project", path)?,
    })
}

pub(super) fn parse_tencent(
    obj: &Map<String, Value>,
    path: &str,
) -> Result<TencentOptions, ConfigError> {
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

pub(super) fn parse_pool(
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

pub(super) fn resolve_mapping(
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
