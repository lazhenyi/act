//! Built-in `runs-on` grammar for cloud providers.
//!
//! Supported shapes are `aliyun.ecs.<region>.<instance-type>`,
//! `aws.ec2.<region>.<instance-type>`, `google.compute.<zone>.<machine-type>`,
//! and `tencent.cvm.<region>.<instance-type>`. Instance types may contain
//! dots, so only the first three dot-separated segments are structural and
//! the remaining suffix is preserved verbatim as the instance type.
use crate::CloudError;
use crate::config::ProviderKind;

/// Parsed cloud target extracted from one `runs-on` label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudLabel {
    /// Cloud provider kind.
    pub kind: ProviderKind,
    /// Service segment (`ecs`, `ec2`, `compute`, `cvm`).
    pub service: String,
    /// Region or zone segment.
    pub region: String,
    /// Instance specification including any dots.
    pub instance_type: String,
    /// Original label text.
    pub label: String,
}

/// Returns true when a label begins with a recognised provider prefix.
#[must_use]
pub fn has_cloud_prefix(label: &str) -> bool {
    let first = label
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        first.as_str(),
        "aliyun" | "aws" | "google" | "gcp" | "tencent"
    )
}

/// Parses one built-in cloud `runs-on` label.
///
/// Returns `Ok(None)` when the label does not start with a cloud provider
/// prefix and should continue as a regular worker label.
///
/// # Errors
///
/// Returns [`CloudError::Target`] when the label uses a known provider prefix
/// but has an unsupported service, missing region, or missing instance type.
pub fn parse_cloud_label(label: &str) -> Result<Option<CloudLabel>, CloudError> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let mut parts = trimmed.splitn(4, '.');
    let Some(provider) = parts.next() else {
        return Ok(None);
    };
    let provider_lower = provider.to_ascii_lowercase();
    let kind = match provider_lower.as_str() {
        "aliyun" => ProviderKind::Aliyun,
        "aws" => ProviderKind::Aws,
        "google" | "gcp" => ProviderKind::Gcp,
        "tencent" => ProviderKind::Tencent,
        _ => return Ok(None),
    };
    let Some(service) = parts.next() else {
        return Err(CloudError::Target(format!(
            "cloud target {label:?} must have the form <provider>.<service>.<region>.<instance-type>"
        )));
    };
    let expected_service = match kind {
        ProviderKind::Aliyun => "ecs",
        ProviderKind::Aws => "ec2",
        ProviderKind::Gcp => "compute",
        ProviderKind::Tencent => "cvm",
    };
    if !service.eq_ignore_ascii_case(expected_service) {
        return Err(CloudError::Target(format!(
            "provider \"{}\" does not support service \"{service}\" in runs-on label {label:?}; expected \"{expected_service}\"",
            kind.as_str()
        )));
    }
    let Some(region) = parts.next().filter(|part| !part.is_empty()) else {
        return Err(CloudError::Target(format!(
            "cloud target {label:?} is missing a region or zone segment"
        )));
    };
    let Some(instance_type) = parts.next().filter(|part| !part.is_empty()) else {
        return Err(CloudError::Target(format!(
            "cloud target {label:?} is missing an instance type segment"
        )));
    };
    Ok(Some(CloudLabel {
        kind,
        service: expected_service.to_owned(),
        region: region.to_owned(),
        instance_type: instance_type.to_owned(),
        label: trimmed.to_owned(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_provider_grammar_with_dotted_instance_types() {
        let aliyun = parse_cloud_label("aliyun.ecs.cn-hangzhou.ecs.g6.large")
            .expect("parse")
            .expect("cloud");
        assert_eq!(aliyun.kind, ProviderKind::Aliyun);
        assert_eq!(aliyun.region, "cn-hangzhou");
        assert_eq!(aliyun.instance_type, "ecs.g6.large");
        let aws = parse_cloud_label("aws.ec2.us-east-1.m6i.large")
            .expect("parse")
            .expect("cloud");
        assert_eq!(aws.instance_type, "m6i.large");
        let gcp = parse_cloud_label("google.compute.us-central1-a.e2-standard-2")
            .expect("parse")
            .expect("cloud");
        assert_eq!(gcp.kind, ProviderKind::Gcp);
        assert_eq!(gcp.region, "us-central1-a");
        let tencent = parse_cloud_label("tencent.cvm.ap-guangzhou.S5.MEDIUM4")
            .expect("parse")
            .expect("cloud");
        assert_eq!(tencent.instance_type, "S5.MEDIUM4");
    }

    #[test]
    fn regular_labels_are_not_cloud_targets() {
        assert_eq!(parse_cloud_label("ubuntu-latest").expect("ok"), None);
        assert!(parse_cloud_label("aliyun.ecs.cn-hangzhou").is_err());
        assert!(parse_cloud_label("aliyun.oss.cn-hangzhou.standard").is_err());
    }
}
