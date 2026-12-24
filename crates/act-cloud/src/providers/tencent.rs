//! Tencent Cloud CVM provider adapter using TC3-HMAC-SHA256 signing.
use crate::CloudError;
use crate::config::{ProviderKind, ProviderOptions, ProviderProfile, profile_tags};
use crate::credentials::AccessKeyPair;
use crate::providers::{
    CloudProvider, InstanceInfo, InstanceState, ProvisionContext, base64_encode, build_user_data,
    hex, require_ssh_key,
};
use async_trait::async_trait;
use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// Tencent Cloud CVM adapter.
pub struct TencentProvider {
    client: reqwest::Client,
    credentials: AccessKeyPair,
}

impl TencentProvider {
    /// Creates an adapter from an HTTP client and AK/SK pair.
    #[must_use]
    pub fn new(client: reqwest::Client, credentials: AccessKeyPair) -> Self {
        Self {
            client,
            credentials,
        }
    }

    async fn call(
        &self,
        profile: &ProviderProfile,
        action: &str,
        payload: &Value,
    ) -> Result<Value, CloudError> {
        let host = "cvm.tencentcloudapi.com";
        let body = serde_json::to_string(payload).map_err(|error| {
            CloudError::Provider(format!("serialize tencent {action}: {error}"))
        })?;
        let (authorization, timestamp) = tc3_authorization(
            &self.credentials,
            host,
            action,
            "2017-03-12",
            &profile.region,
            &body,
        );
        let mut request = self
            .client
            .post(format!("https://{host}/"))
            .header("Content-Type", "application/json; charset=utf-8")
            .header("Authorization", authorization)
            .header("X-TC-Action", action)
            .header("X-TC-Version", "2017-03-12")
            .header("X-TC-Timestamp", timestamp)
            .header("X-TC-Region", &profile.region);
        if let Some(token) = &self.credentials.session_token {
            request = request.header("X-TC-Token", token);
        }
        let response = request.body(body).send().await.map_err(|error| {
            CloudError::Provider(format!("tencent {action} request failed: {error}"))
        })?;
        let status = response.status();
        let text = response.text().await.map_err(|error| {
            CloudError::Provider(format!("tencent {action} read body: {error}"))
        })?;
        let value: Value = serde_json::from_str(&text).map_err(|error| {
            CloudError::Provider(format!(
                "tencent {action} decode response ({status}): {error}"
            ))
        })?;
        if let Some(error) = value.pointer("/Response/Error") {
            let code = error.get("Code").and_then(Value::as_str).unwrap_or("");
            let message = error
                .get("Message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(CloudError::Provider(format!(
                "tencent {action} rejected: {code} {message}"
            )));
        }
        if !status.is_success() {
            return Err(CloudError::Provider(format!(
                "tencent {action} returned HTTP {status}: {text}"
            )));
        }
        Ok(value)
    }
}

#[async_trait]
impl CloudProvider for TencentProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Tencent
    }

    async fn provision(
        &self,
        profile: &ProviderProfile,
        context: &ProvisionContext,
    ) -> Result<InstanceInfo, CloudError> {
        require_ssh_key(profile)?;
        let ProviderOptions::Tencent(options) = &profile.options else {
            return Err(CloudError::Provider(
                "profile options are not tencent".to_owned(),
            ));
        };
        let bandwidth = if profile.network.public_ip {
            options.internet_max_bandwidth_out
        } else {
            0
        };
        let mut payload = json!({
            "InstanceChargeType": "POSTPAID_BY_HOUR",
            "ImageId": profile.image,
            "InstanceType": profile.instance_type,
            "InstanceName": context.instance_name,
            "InstanceCount": 1,
            "VirtualPrivateCloud": {
                "VpcId": options.vpc_id,
                "SubnetId": options.subnet_id,
            },
            "SecurityGroupIds": options.security_group_ids,
            "InternetAccessible": {
                "InternetChargeType": options.internet_charge_type,
                "InternetMaxBandwidthOut": bandwidth,
            },
        });
        if let Some(zone) = &profile.zone {
            payload["Placement"] = json!({ "Zone": zone });
        }
        if let Some(key_id) = &options.key_id {
            payload["KeyId"] = json!(key_id);
        }
        if let Some(disk) = &options.system_disk_type {
            payload["SystemDisk"] = json!({ "DiskType": disk });
        }
        if let Some(user_data) = build_user_data(profile)? {
            payload["UserData"] = json!(base64_encode(user_data.as_bytes()));
        }
        let tags = profile_tags(profile, context);
        if !tags.is_empty() {
            let entries: Vec<Value> = tags
                .into_iter()
                .map(|(key, value)| json!({ "Key": key, "Value": value }))
                .collect();
            payload["TagSpecification"] = json!([
                { "ResourceType": "instance", "Tags": entries }
            ]);
        }
        let value = self.call(profile, "RunInstances", &payload).await?;
        let id = value
            .pointer("/Response/InstanceIdSet/0")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CloudError::Provider(format!(
                    "tencent RunInstances response missing InstanceIdSet: {value}"
                ))
            })?
            .to_owned();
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
        let value = self
            .call(
                profile,
                "DescribeInstances",
                &json!({ "InstanceIds": [instance_id] }),
            )
            .await?;
        parse_describe(&value, instance_id)
    }

    async fn destroy(
        &self,
        profile: &ProviderProfile,
        instance_id: &str,
    ) -> Result<(), CloudError> {
        self.call(
            profile,
            "TerminateInstances",
            &json!({ "InstanceIds": [instance_id] }),
        )
        .await?;
        Ok(())
    }
}

fn hmac_sha256(key: &[u8], data: &str) -> Vec<u8> {
    match HmacSha256::new_from_slice(key) {
        Ok(mut mac) => {
            mac.update(data.as_bytes());
            mac.finalize().into_bytes().to_vec()
        }
        Err(_) => Vec::new(),
    }
}

fn sha256_hex(data: &str) -> String {
    hex(&Sha256::digest(data.as_bytes()))
}

fn tc3_authorization(
    credentials: &AccessKeyPair,
    host: &str,
    action: &str,
    version: &str,
    region: &str,
    payload: &str,
) -> (String, String) {
    let timestamp = Utc::now().timestamp().to_string();
    let date = Utc::now().format("%Y-%m-%d").to_string();
    let content_type = "application/json; charset=utf-8";
    let action_lower = action.to_ascii_lowercase();
    let canonical_headers =
        format!("content-type:{content_type}\nhost:{host}\nx-tc-action:{action_lower}\n");
    let signed_headers = "content-type;host;x-tc-action";
    let canonical_request = format!(
        "POST\n/\n\n{canonical_headers}\n{signed_headers}\n{}",
        sha256_hex(payload)
    );
    let scope = format!("{date}/cvm/tc3_request");
    let string_to_sign = format!(
        "TC3-HMAC-SHA256\n{timestamp}\n{scope}\n{}",
        sha256_hex(&canonical_request)
    );
    let secret_date = hmac_sha256(
        format!("TC3{}", credentials.secret_access_key).as_bytes(),
        &date,
    );
    let secret_service = hmac_sha256(&secret_date, "cvm");
    let secret_signing = hmac_sha256(&secret_service, "tc3_request");
    let signature = hex(&hmac_sha256(&secret_signing, &string_to_sign));
    let authorization = format!(
        "TC3-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        credentials.access_key_id
    );
    let _ = (version, region);
    (authorization, timestamp)
}

fn parse_describe(value: &Value, fallback_id: &str) -> Result<InstanceInfo, CloudError> {
    let item = value.pointer("/Response/InstanceSet/0").ok_or_else(|| {
        CloudError::Provider(format!(
            "tencent DescribeInstances missing InstanceSet: {value}"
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
    let state_text = item
        .get("InstanceState")
        .and_then(Value::as_str)
        .unwrap_or("");
    let state = match state_text.to_ascii_uppercase().as_str() {
        "RUNNING" => InstanceState::Running,
        "PENDING" | "STARTING" | "REBOOTING" => InstanceState::Pending,
        "STOPPED" | "STOPPING" => InstanceState::Stopped,
        "TERMINATED" | "SHUTDOWN" | "LAUNCH_FAILED" => InstanceState::Failed,
        _ => InstanceState::Pending,
    };
    let public_ip = item
        .get("PublicIpAddresses")
        .and_then(Value::as_array)
        .and_then(|ips| ips.first())
        .and_then(Value::as_str)
        .map(str::to_owned);
    let private_ip = item
        .get("PrivateIpAddresses")
        .and_then(Value::as_array)
        .and_then(|ips| ips.first())
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(InstanceInfo {
        id,
        name,
        public_ip,
        private_ip,
        state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tc3_authorization_format() {
        let credentials = AccessKeyPair {
            access_key_id: "AKID".to_owned(),
            secret_access_key: "secret".to_owned(),
            session_token: None,
        };
        let (auth, timestamp) = tc3_authorization(
            &credentials,
            "cvm.tencentcloudapi.com",
            "RunInstances",
            "2017-03-12",
            "ap-guangzhou",
            "{}",
        );
        assert!(auth.starts_with("TC3-HMAC-SHA256 Credential=AKID/"));
        assert!(auth.contains("/cvm/tc3_request"));
        assert!(auth.contains("SignedHeaders=content-type;host;x-tc-action"));
        assert!(!timestamp.is_empty());
    }

    #[test]
    fn parses_cvm_instance() {
        let value = json!({
            "Response": {
                "InstanceSet": [{
                    "InstanceId": "ins-123",
                    "InstanceName": "act-job",
                    "InstanceState": "RUNNING",
                    "PublicIpAddresses": ["1.2.3.4"],
                    "PrivateIpAddresses": ["10.0.0.8"]
                }]
            }
        });
        let info = parse_describe(&value, "ins-123").expect("parse");
        assert_eq!(info.state, InstanceState::Running);
        assert_eq!(info.public_ip.as_deref(), Some("1.2.3.4"));
        assert_eq!(info.private_ip.as_deref(), Some("10.0.0.8"));
    }
}
