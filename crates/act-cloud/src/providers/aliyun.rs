//! Alibaba Cloud ECS provider adapter using the RPC API with AK/SK signing.
use crate::CloudError;
use crate::config::{ProviderKind, ProviderOptions, ProviderProfile};
use crate::credentials::AccessKeyPair;
use crate::providers::{
    CloudProvider, InstanceInfo, InstanceState, ProvisionContext, base64_encode, build_user_data,
    percent_encode, require_ssh_key,
};
use async_trait::async_trait;
use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::Value;
use sha1::Sha1;

type HmacSha1 = Hmac<Sha1>;

/// Alibaba Cloud ECS adapter.
pub struct AliyunProvider {
    client: reqwest::Client,
    credentials: AccessKeyPair,
}

impl AliyunProvider {
    /// Creates an adapter from an HTTP client and AK/SK pair.
    #[must_use]
    pub fn new(client: reqwest::Client, credentials: AccessKeyPair) -> Self {
        Self {
            client,
            credentials,
        }
    }

    fn endpoint(region: &str) -> String {
        format!("https://ecs.{region}.aliyuncs.com/")
    }

    async fn call(
        &self,
        region: &str,
        action: &str,
        params: Vec<(String, String)>,
    ) -> Result<Value, CloudError> {
        let signed_query = signed_query(&self.credentials, action, region, params);
        let url = format!("{}?{}", Self::endpoint(region), signed_query);
        let response = self.client.get(url).send().await.map_err(|error| {
            CloudError::Provider(format!("aliyun {action} request failed: {error}"))
        })?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| CloudError::Provider(format!("aliyun {action} read body: {error}")))?;
        let value: Value = serde_json::from_str(&text).map_err(|error| {
            CloudError::Provider(format!(
                "aliyun {action} decode response ({status}): {error}"
            ))
        })?;
        if !status.is_success() || value.get("Code").is_some() {
            let code = value.get("Code").and_then(Value::as_str).unwrap_or("");
            let message = value
                .get("Message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(CloudError::Provider(format!(
                "aliyun {action} rejected ({status}): {code} {message}"
            )));
        }
        Ok(value)
    }
}

#[async_trait]
impl CloudProvider for AliyunProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Aliyun
    }

    async fn provision(
        &self,
        profile: &ProviderProfile,
        context: &ProvisionContext,
    ) -> Result<InstanceInfo, CloudError> {
        require_ssh_key(profile)?;
        let ProviderOptions::Aliyun(options) = &profile.options else {
            return Err(CloudError::Provider(
                "profile options are not aliyun".to_owned(),
            ));
        };
        let mut params = vec![
            ("RegionId".to_owned(), profile.region.clone()),
            ("ImageId".to_owned(), profile.image.clone()),
            ("InstanceType".to_owned(), profile.instance_type.clone()),
            (
                "SecurityGroupId".to_owned(),
                options.security_group_id.clone(),
            ),
            ("VSwitchId".to_owned(), options.vswitch_id.clone()),
            ("Amount".to_owned(), "1".to_owned()),
            ("InstanceChargeType".to_owned(), "PostPaid".to_owned()),
            ("InstanceName".to_owned(), context.instance_name.clone()),
        ];
        let mut bandwidth = options.internet_max_bandwidth_out;
        if !profile.network.public_ip {
            bandwidth = 0;
        }
        if bandwidth > 0 {
            params.push(("InternetChargeType".to_owned(), "PayByTraffic".to_owned()));
            params.push(("InternetMaxBandwidthOut".to_owned(), bandwidth.to_string()));
        }
        if let Some(zone) = &profile.zone {
            params.push(("ZoneId".to_owned(), zone.clone()));
        }
        if let Some(key_pair) = &options.key_pair_name {
            params.push(("KeyPairName".to_owned(), key_pair.clone()));
        }
        if let Some(disk) = &options.system_disk_category {
            params.push(("SystemDisk.Category".to_owned(), disk.clone()));
        }
        if let Some(user_data) = build_user_data(profile)? {
            params.push(("UserData".to_owned(), base64_encode(user_data.as_bytes())));
        }
        let tags = super::super::config::profile_tags(profile, context);
        for (index, (key, value)) in tags.into_iter().enumerate() {
            params.push((format!("Tag.{}.Key", index + 1), key));
            params.push((format!("Tag.{}.Value", index + 1), value));
        }
        let value = self.call(&profile.region, "RunInstances", params).await?;
        let id = extract_instance_id(&value).ok_or_else(|| {
            CloudError::Provider(format!(
                "aliyun RunInstances response did not include an instance id: {value}"
            ))
        })?;
        match self.describe(profile, &id).await {
            Ok(info) => Ok(info),
            Err(_) => Ok(InstanceInfo {
                id,
                name: context.instance_name.clone(),
                public_ip: None,
                private_ip: None,
                state: InstanceState::Pending,
            }),
        }
    }

    async fn describe(
        &self,
        profile: &ProviderProfile,
        instance_id: &str,
    ) -> Result<InstanceInfo, CloudError> {
        let params = vec![
            ("RegionId".to_owned(), profile.region.clone()),
            ("InstanceId.1".to_owned(), instance_id.to_owned()),
        ];
        let value = self
            .call(&profile.region, "DescribeInstances", params)
            .await?;
        parse_describe(&value, instance_id)
    }

    async fn destroy(
        &self,
        profile: &ProviderProfile,
        instance_id: &str,
    ) -> Result<(), CloudError> {
        let params = vec![
            ("RegionId".to_owned(), profile.region.clone()),
            ("InstanceId".to_owned(), instance_id.to_owned()),
        ];
        self.call(&profile.region, "DeleteInstance", params).await?;
        Ok(())
    }
}

fn signed_query(
    credentials: &AccessKeyPair,
    action: &str,
    region: &str,
    mut params: Vec<(String, String)>,
) -> String {
    let timestamp = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let nonce = format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    );
    params.extend([
        ("Action".to_owned(), action.to_owned()),
        ("Version".to_owned(), "2014-05-26".to_owned()),
        ("Format".to_owned(), "JSON".to_owned()),
        ("AccessKeyId".to_owned(), credentials.access_key_id.clone()),
        ("SignatureMethod".to_owned(), "HMAC-SHA1".to_owned()),
        ("SignatureVersion".to_owned(), "1.0".to_owned()),
        ("SignatureNonce".to_owned(), nonce),
        ("Timestamp".to_owned(), timestamp),
        ("RegionId".to_owned(), region.to_owned()),
    ]);
    if let Some(token) = &credentials.session_token {
        params.push(("SecurityToken".to_owned(), token.clone()));
    }
    let mut encoded: Vec<(String, String)> = params
        .into_iter()
        .map(|(key, value)| (percent_encode(&key, true), percent_encode(&value, true)))
        .collect();
    encoded.sort();
    let canonical = encoded
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    let string_to_sign = format!("GET&%2F&{}", percent_encode(&canonical, true));
    let key = format!("{}&", credentials.secret_access_key);
    let signature = match HmacSha1::new_from_slice(key.as_bytes()) {
        Ok(mut mac) => {
            mac.update(string_to_sign.as_bytes());
            base64_encode(&mac.finalize().into_bytes())
        }
        Err(_) => String::new(),
    };
    format!("{canonical}&Signature={}", percent_encode(&signature, true))
}

fn extract_instance_id(value: &Value) -> Option<String> {
    for pointer in [
        "/InstanceIdSets/InstanceIdSet/0",
        "/Instances/Instance/0/InstanceId",
        "/InstanceId",
    ] {
        if let Some(found) = value.pointer(pointer) {
            if let Some(text) = found.as_str() {
                return Some(text.to_owned());
            }
            if let Some(text) = found
                .as_array()
                .and_then(|items| items.first())
                .and_then(Value::as_str)
            {
                return Some(text.to_owned());
            }
        }
    }
    if let Some(array) = value
        .pointer("/InstanceIdSets/InstanceIdSet")
        .and_then(Value::as_array)
    {
        return array.first().and_then(Value::as_str).map(str::to_owned);
    }
    None
}

fn parse_describe(value: &Value, fallback_id: &str) -> Result<InstanceInfo, CloudError> {
    let item = value
        .pointer("/Instances/InstanceSet/0")
        .or_else(|| value.pointer("/Instances/Instance/0"))
        .or_else(|| value.get("InstanceSet").and_then(|set| set.get(0)))
        .ok_or_else(|| {
            CloudError::Provider(format!(
                "aliyun DescribeInstances missing instance: {value}"
            ))
        })?;
    let id = item
        .get("InstanceId")
        .and_then(Value::as_str)
        .unwrap_or(fallback_id)
        .to_owned();
    let name = item
        .get("InstanceName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let status = item.get("Status").and_then(Value::as_str).unwrap_or("");
    let state = match status.to_ascii_lowercase().as_str() {
        "running" => InstanceState::Running,
        "pending" | "starting" => InstanceState::Pending,
        "stopping" | "stopped" => InstanceState::Stopped,
        "deleting" | "deleted" | "error" => InstanceState::Failed,
        _ => InstanceState::Pending,
    };
    let public_ip = extract_ips(item.get("PublicIpAddress"))
        .or_else(|| extract_ips(item.get("EipAddress")))
        .or_else(|| extract_nested_ips(item, "PublicIpAddress"));
    let private_ip = extract_ips(item.pointer("/VpcAttributes/PrivateIpAddress"))
        .or_else(|| extract_ips(item.get("InnerIpAddress")))
        .or_else(|| extract_nested_ips(item, "PrivateIpAddress"));
    Ok(InstanceInfo {
        id,
        name,
        public_ip,
        private_ip,
        state,
    })
}

fn extract_ips(value: Option<&Value>) -> Option<String> {
    let value = value?;
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Object(_) => value
            .get("IpAddress")
            .or_else(|| value.get("IpAddresses"))
            .and_then(|inner| extract_ips(Some(inner))),
        Value::Array(items) => items.iter().find_map(|item| extract_ips(Some(item))),
        _ => None,
    }
}

fn extract_nested_ips(item: &Value, key: &str) -> Option<String> {
    item.get(key).and_then(|value| extract_ips(Some(value)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_query_contains_required_parameters() {
        let credentials = AccessKeyPair {
            access_key_id: "test-id".to_owned(),
            secret_access_key: "test-secret".to_owned(),
            session_token: None,
        };
        let query = signed_query(
            &credentials,
            "DescribeInstances",
            "cn-hangzhou",
            vec![("InstanceId.1".to_owned(), "i-123".to_owned())],
        );
        assert!(query.contains("Action=DescribeInstances"));
        assert!(query.contains("AccessKeyId=test-id"));
        assert!(query.contains("Signature="));
        assert!(query.contains("InstanceId.1=i-123"));
    }

    #[test]
    fn parses_describe_instance_shape() {
        let value = serde_json::json!({
            "Instances": {
                "InstanceSet": [{
                    "InstanceId": "i-123",
                    "InstanceName": "act-job",
                    "Status": "Running",
                    "PublicIpAddress": { "IpAddress": ["47.0.0.1"] },
                    "VpcAttributes": { "PrivateIpAddress": { "IpAddress": ["172.16.0.2"] } }
                }]
            }
        });
        let info = parse_describe(&value, "i-123").expect("describe");
        assert_eq!(info.state, InstanceState::Running);
        assert_eq!(info.public_ip.as_deref(), Some("47.0.0.1"));
        assert_eq!(info.private_ip.as_deref(), Some("172.16.0.2"));
    }
}
