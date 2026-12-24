//! Google Compute Engine provider adapter using the REST API with a bearer token.
use crate::CloudError;
use crate::config::{ProviderKind, ProviderOptions, ProviderProfile, profile_tags};
use crate::providers::{CloudProvider, InstanceInfo, InstanceState, ProvisionContext};
use async_trait::async_trait;
use serde_json::{Map, Value, json};

/// Google Compute Engine adapter.
pub struct GcpProvider {
    client: reqwest::Client,
    token: String,
}

impl GcpProvider {
    /// Creates an adapter from an HTTP client and OAuth bearer token.
    #[must_use]
    pub fn new(client: reqwest::Client, token: String) -> Self {
        Self { client, token }
    }

    fn instance_url(profile: &ProviderProfile, name: Option<&str>) -> Result<String, CloudError> {
        let ProviderOptions::Gcp(options) = &profile.options else {
            return Err(CloudError::Provider(
                "profile options are not gcp".to_owned(),
            ));
        };
        let zone = profile.zone.as_deref().unwrap_or(&profile.region);
        if zone.is_empty() || options.project.is_empty() {
            return Err(CloudError::Provider(
                "gcp provider requires project and zone".to_owned(),
            ));
        }
        let base = format!(
            "https://compute.googleapis.com/compute/v1/projects/{}/zones/{}/instances",
            options.project, zone
        );
        Ok(match name {
            Some(name) => format!("{base}/{name}"),
            None => base,
        })
    }

    async fn request_json(
        &self,
        method: reqwest::Method,
        url: &str,
        body: Option<&Value>,
        action: &str,
    ) -> Result<Value, CloudError> {
        let mut request = self
            .client
            .request(method, url)
            .header("Authorization", format!("Bearer {}", self.token));
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|error| {
            CloudError::Provider(format!("gcp {action} request failed: {error}"))
        })?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| CloudError::Provider(format!("gcp {action} read body: {error}")))?;
        if !status.is_success() {
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| {
                    value
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| text.chars().take(300).collect());
            return Err(CloudError::Provider(format!(
                "gcp {action} rejected ({status}): {message}"
            )));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text)
            .map_err(|error| CloudError::Provider(format!("gcp {action} decode response: {error}")))
    }
}

#[async_trait]
impl CloudProvider for GcpProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Gcp
    }

    async fn provision(
        &self,
        profile: &ProviderProfile,
        context: &ProvisionContext,
    ) -> Result<InstanceInfo, CloudError> {
        let ProviderOptions::Gcp(options) = &profile.options else {
            return Err(CloudError::Provider(
                "profile options are not gcp".to_owned(),
            ));
        };
        let public_key = profile
            .ssh
            .public_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or_else(|| {
                CloudError::Config(format!(
                    "gcp profile {:?} requires ssh.public_key for instance metadata ssh-keys",
                    profile.name
                ))
            })?;
        let zone = profile.zone.as_deref().unwrap_or(&profile.region);
        let name = sanitize_gcp_name(&context.instance_name);
        let source_image = gcp_image_url(profile, options);
        let machine_type = if profile.instance_type.contains('/') {
            profile.instance_type.clone()
        } else {
            format!("zones/{zone}/machineTypes/{}", profile.instance_type)
        };
        let mut metadata = vec![json!({
            "key": "ssh-keys",
            "value": format!("{}:{}", profile.ssh.user, public_key)
        })];
        if let Some(script) = &profile.user_data {
            metadata.push(json!({ "key": "startup-script", "value": script }));
        }
        if let Some(command) = &profile.ssh.bootstrap_command {
            metadata.push(json!({ "key": "startup-script", "value": command }));
        }
        let mut network_interface = Map::new();
        network_interface.insert(
            "network".to_owned(),
            json!(format!("global/networks/{}", options.network_name)),
        );
        if let Some(subnetwork) = &options.subnetwork {
            network_interface.insert("subnetwork".to_owned(), json!(subnetwork));
        }
        if profile.network.public_ip {
            network_interface.insert(
                "accessConfigs".to_owned(),
                json!([{ "name": "External NAT", "type": "ONE_TO_ONE_NAT" }]),
            );
        }
        let mut labels = Map::new();
        for (key, value) in profile_tags(profile, context) {
            labels.insert(sanitize_gcp_label(&key), json!(sanitize_gcp_label(&value)));
        }
        let mut body = json!({
            "name": name,
            "machineType": machine_type,
            "disks": [{
                "boot": true,
                "autoDelete": true,
                "initializeParams": { "sourceImage": source_image }
            }],
            "networkInterfaces": [Value::Object(network_interface)],
            "metadata": { "items": metadata },
            "scheduling": {
                "automaticRestart": false,
                "onHostMaintenance": "TERMINATE"
            },
            "labels": labels,
        });
        if let Some(email) = &options.service_account_email {
            body["serviceAccounts"] = json!([{
                "email": email,
                "scopes": ["https://www.googleapis.com/auth/cloud-platform"]
            }]);
        }
        let url = Self::instance_url(profile, None)?;
        let _operation = self
            .request_json(reqwest::Method::POST, &url, Some(&body), "instances.insert")
            .await?;
        match self.describe(profile, &name).await {
            Ok(info) => Ok(info),
            Err(_) => Ok(InstanceInfo {
                id: name.clone(),
                name,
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
        let url = Self::instance_url(profile, Some(instance_id))?;
        let value = self
            .request_json(reqwest::Method::GET, &url, None, "instances.get")
            .await?;
        parse_instance(&value, instance_id)
    }

    async fn destroy(
        &self,
        profile: &ProviderProfile,
        instance_id: &str,
    ) -> Result<(), CloudError> {
        let url = Self::instance_url(profile, Some(instance_id))?;
        match self
            .request_json(reqwest::Method::DELETE, &url, None, "instances.delete")
            .await
        {
            Ok(_) => Ok(()),
            Err(CloudError::Provider(message))
                if message.contains("404") || message.contains("not found") =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

fn gcp_image_url(profile: &ProviderProfile, options: &crate::config::GcpOptions) -> String {
    let image = &profile.image;
    if image.starts_with("projects/")
        || image.starts_with("https://")
        || image.starts_with("global/")
    {
        return image.clone();
    }
    let project = options.image_project.as_deref().unwrap_or(&options.project);
    if let Some(family) = image.strip_prefix("family:") {
        return format!("projects/{project}/global/images/family/{family}");
    }
    format!("projects/{project}/global/images/{image}")
}

fn sanitize_gcp_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '-' {
            out.push(lower);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "act-worker".to_owned()
    } else {
        trimmed.chars().take(63).collect()
    }
}

fn sanitize_gcp_label(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '-' || lower == '_' {
            out.push(lower);
        } else {
            out.push('-');
        }
    }
    out.chars().take(63).collect()
}

fn parse_instance(value: &Value, fallback_id: &str) -> Result<InstanceInfo, CloudError> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(fallback_id)
        .to_owned();
    let status = value.get("status").and_then(Value::as_str).unwrap_or("");
    let state = match status.to_ascii_uppercase().as_str() {
        "RUNNING" => InstanceState::Running,
        "PROVISIONING" | "STAGING" | "PENDING" => InstanceState::Pending,
        "TERMINATED" | "STOPPED" | "SUSPENDED" => InstanceState::Stopped,
        "STOPPING" | "REPAIRING" => InstanceState::Failed,
        _ => InstanceState::Pending,
    };
    let interface = value.pointer("/networkInterfaces/0");
    let public_ip = interface
        .and_then(|nic| nic.pointer("/accessConfigs/0/natIP"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let private_ip = interface
        .and_then(|nic| nic.get("networkIP"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(InstanceInfo {
        id: name.clone(),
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
    fn parses_gcp_instance_network() {
        let value = json!({
            "name": "act-run-1-job-2",
            "status": "RUNNING",
            "networkInterfaces": [{
                "networkIP": "10.128.0.4",
                "accessConfigs": [{ "natIP": "34.1.2.3" }]
            }]
        });
        let info = parse_instance(&value, "fallback").expect("parse");
        assert_eq!(info.state, InstanceState::Running);
        assert_eq!(info.public_ip.as_deref(), Some("34.1.2.3"));
        assert_eq!(info.private_ip.as_deref(), Some("10.128.0.4"));
    }

    #[test]
    fn sanitizes_instance_names() {
        assert_eq!(sanitize_gcp_name("Act_Run/1 Job"), "act-run-1-job");
        assert!(sanitize_gcp_name("").len() <= 63);
    }
}
