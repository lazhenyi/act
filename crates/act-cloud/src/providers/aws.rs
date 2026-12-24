//! Amazon EC2 provider adapter using the Query API with AWS SigV4 signing.
use crate::CloudError;
use crate::config::{ProviderKind, ProviderOptions, ProviderProfile, profile_tags};
use crate::credentials::AccessKeyPair;
use crate::providers::{
    CloudProvider, InstanceInfo, InstanceState, ProvisionContext, base64_encode, build_user_data,
    hex, percent_encode, require_ssh_key,
};
use async_trait::async_trait;
use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// Amazon EC2 adapter.
pub struct AwsProvider {
    client: reqwest::Client,
    credentials: AccessKeyPair,
}

impl AwsProvider {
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
        extra: Vec<(String, String)>,
    ) -> Result<String, CloudError> {
        let host = format!("ec2.{}.amazonaws.com", profile.region);
        let mut params = vec![
            ("Action".to_owned(), action.to_owned()),
            ("Version".to_owned(), "2016-11-15".to_owned()),
        ];
        params.extend(extra);
        let (url, headers) =
            signed_request(&self.credentials, &profile.region, &host, "ec2", params);
        let mut request = self.client.get(url);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(|error| {
            CloudError::Provider(format!("aws {action} request failed: {error}"))
        })?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| CloudError::Provider(format!("aws {action} read body: {error}")))?;
        if !status.is_success() {
            let message =
                xml_tag(&text, "Message").unwrap_or_else(|| text.chars().take(300).collect());
            return Err(CloudError::Provider(format!(
                "aws {action} rejected ({status}): {message}"
            )));
        }
        Ok(text)
    }
}

#[async_trait]
impl CloudProvider for AwsProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Aws
    }

    async fn provision(
        &self,
        profile: &ProviderProfile,
        context: &ProvisionContext,
    ) -> Result<InstanceInfo, CloudError> {
        require_ssh_key(profile)?;
        let ProviderOptions::Aws(options) = &profile.options else {
            return Err(CloudError::Provider(
                "profile options are not aws".to_owned(),
            ));
        };
        let mut params = vec![
            ("ImageId".to_owned(), profile.image.clone()),
            ("InstanceType".to_owned(), profile.instance_type.clone()),
            ("MinCount".to_owned(), "1".to_owned()),
            ("MaxCount".to_owned(), "1".to_owned()),
            (
                "InstanceInitiatedShutdownBehavior".to_owned(),
                "terminate".to_owned(),
            ),
        ];
        if let Some(key) = &options.key_name {
            params.push(("KeyName".to_owned(), key.clone()));
        }
        if let Some(user_data) = build_user_data(profile)? {
            params.push(("UserData".to_owned(), base64_encode(user_data.as_bytes())));
        }
        if let Some(profile_arn) = &options.iam_instance_profile {
            params.push(("IamInstanceProfile.Name".to_owned(), profile_arn.clone()));
        }
        if let Some(volume_type) = &options.volume_type {
            params.push((
                "BlockDeviceMapping.1.DeviceName".to_owned(),
                "/dev/sda1".to_owned(),
            ));
            params.push((
                "BlockDeviceMapping.1.Ebs.VolumeType".to_owned(),
                volume_type.clone(),
            ));
            params.push((
                "BlockDeviceMapping.1.Ebs.DeleteOnTermination".to_owned(),
                "true".to_owned(),
            ));
            if let Some(size) = options.volume_size {
                params.push((
                    "BlockDeviceMapping.1.Ebs.VolumeSize".to_owned(),
                    size.to_string(),
                ));
            }
        } else if let Some(size) = options.volume_size {
            params.push((
                "BlockDeviceMapping.1.DeviceName".to_owned(),
                "/dev/sda1".to_owned(),
            ));
            params.push((
                "BlockDeviceMapping.1.Ebs.VolumeSize".to_owned(),
                size.to_string(),
            ));
            params.push((
                "BlockDeviceMapping.1.Ebs.DeleteOnTermination".to_owned(),
                "true".to_owned(),
            ));
        }
        let use_eni = options.subnet_id.is_some()
            || (profile.network.public_ip && options.associate_public_ip_address);
        if use_eni {
            params.push(("NetworkInterface.1.DeviceIndex".to_owned(), "0".to_owned()));
            if let Some(subnet) = &options.subnet_id {
                params.push(("NetworkInterface.1.SubnetId".to_owned(), subnet.clone()));
            }
            let want_public = profile.network.public_ip && options.associate_public_ip_address;
            params.push((
                "NetworkInterface.1.AssociatePublicIpAddress".to_owned(),
                want_public.to_string(),
            ));
            for (index, group) in options.security_group_ids.iter().enumerate() {
                params.push((
                    format!("NetworkInterface.1.GroupSet.{}.GroupId", index + 1),
                    group.clone(),
                ));
            }
        } else {
            if let Some(subnet) = &options.subnet_id {
                params.push(("SubnetId".to_owned(), subnet.clone()));
            }
            for (index, group) in options.security_group_ids.iter().enumerate() {
                params.push((format!("SecurityGroupId.{}", index + 1), group.clone()));
            }
        }
        let tags = profile_tags(profile, context);
        params.push((
            "TagSpecification.1.ResourceType".to_owned(),
            "instance".to_owned(),
        ));
        for (index, (key, value)) in tags.into_iter().enumerate() {
            params.push((format!("TagSpecification.1.Tag.{}.Key", index + 1), key));
            params.push((format!("TagSpecification.1.Tag.{}.Value", index + 1), value));
        }
        let xml = self.call(profile, "RunInstances", params).await?;
        let id = xml_tag(&xml, "instanceId").ok_or_else(|| {
            CloudError::Provider("aws RunInstances response did not include instanceId".to_owned())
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
        let xml = self
            .call(
                profile,
                "DescribeInstances",
                vec![("InstanceIds.1".to_owned(), instance_id.to_owned())],
            )
            .await?;
        Ok(parse_describe(&xml, instance_id))
    }

    async fn destroy(
        &self,
        profile: &ProviderProfile,
        instance_id: &str,
    ) -> Result<(), CloudError> {
        self.call(
            profile,
            "TerminateInstances",
            vec![("InstanceIds.1".to_owned(), instance_id.to_owned())],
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

fn signed_request(
    credentials: &AccessKeyPair,
    region: &str,
    host: &str,
    service: &str,
    params: Vec<(String, String)>,
) -> (String, Vec<(String, String)>) {
    let now = Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date = now.format("%Y%m%d").to_string();
    let mut encoded: Vec<(String, String)> = params
        .into_iter()
        .map(|(key, value)| (percent_encode(&key, true), percent_encode(&value, true)))
        .collect();
    encoded.sort();
    let canonical_query = encoded
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    let mut canonical_headers = format!("host:{host}\nx-amz-date:{amz_date}\n");
    let mut signed_headers = "host;x-amz-date".to_owned();
    let mut headers = vec![("x-amz-date".to_owned(), amz_date.clone())];
    if let Some(token) = &credentials.session_token {
        canonical_headers.push_str(&format!("x-amz-security-token:{token}\n"));
        signed_headers.push_str(";x-amz-security-token");
        headers.push(("x-amz-security-token".to_owned(), token.clone()));
    }
    let payload_hash = sha256_hex("");
    let canonical_request =
        format!("GET\n/\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}");
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(&canonical_request)
    );
    let k_date = hmac_sha256(
        format!("AWS4{}", credentials.secret_access_key).as_bytes(),
        &date,
    );
    let k_region = hmac_sha256(&k_date, region);
    let k_service = hmac_sha256(&k_region, service);
    let k_signing = hmac_sha256(&k_service, "aws4_request");
    let signature = hex(&hmac_sha256(&k_signing, &string_to_sign));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        credentials.access_key_id
    );
    headers.push(("Authorization".to_owned(), authorization));
    (format!("https://{host}/?{canonical_query}"), headers)
}

fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    let value = xml[start..end].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

fn parse_describe(xml: &str, fallback_id: &str) -> InstanceInfo {
    let id = xml_tag(xml, "instanceId").unwrap_or_else(|| fallback_id.to_owned());
    let state_text = xml_tag(xml, "instanceState")
        .and_then(|block| xml_value_in_block(&block, "name"))
        .or_else(|| xml_tag(xml, "name"))
        .unwrap_or_default();
    let state = match state_text.to_ascii_lowercase().as_str() {
        "running" => InstanceState::Running,
        "pending" => InstanceState::Pending,
        "stopping" | "stopped" => InstanceState::Stopped,
        "shutting-down" | "terminated" => InstanceState::Failed,
        _ => InstanceState::Pending,
    };
    InstanceInfo {
        id,
        name: String::new(),
        public_ip: xml_tag(xml, "ipAddress").or_else(|| xml_tag(xml, "publicIpAddress")),
        private_ip: xml_tag(xml, "privateIpAddress"),
        state,
    }
}

fn xml_value_in_block(block: &str, tag: &str) -> Option<String> {
    xml_tag(block, tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aws_sigv4_authorization_and_canonical_query() {
        let credentials = AccessKeyPair {
            access_key_id: "AKIDEXAMPLE".to_owned(),
            secret_access_key: "secret".to_owned(),
            session_token: None,
        };
        let (url, headers) = signed_request(
            &credentials,
            "us-east-1",
            "ec2.us-east-1.amazonaws.com",
            "ec2",
            vec![("Action".to_owned(), "DescribeInstances".to_owned())],
        );
        assert!(url.contains("Action=DescribeInstances"));
        let auth = headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .map(|(_, value)| value)
            .expect("authorization");
        assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"));
        assert!(auth.contains("SignedHeaders=host;x-amz-date"));
    }

    #[test]
    fn parses_ec2_xml_response() {
        let xml = "<DescribeInstancesResponse><reservationSet><item><instancesSet><item><instanceId>i-123</instanceId><instanceState><code>16</code><name>running</name></instanceState><privateIpAddress>10.0.0.2</privateIpAddress><ipAddress>54.0.0.1</ipAddress></item></instancesSet></item></reservationSet></DescribeInstancesResponse>";
        let info = parse_describe(xml, "i-123");
        assert_eq!(info.state, InstanceState::Running);
        assert_eq!(info.public_ip.as_deref(), Some("54.0.0.1"));
        assert_eq!(info.private_ip.as_deref(), Some("10.0.0.2"));
    }
}
