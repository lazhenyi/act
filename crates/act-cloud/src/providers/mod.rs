//! Provider adapters for on-demand cloud instances.
//!
//! Each adapter performs signed provider control-plane requests and returns a
//! normalized [`InstanceInfo`]. SSH transport and scheduling are intentionally
//! outside this module.
mod aliyun;
mod aws;
mod gcp;
mod tencent;

use crate::CloudError;
use crate::config::{ProviderKind, ProviderProfile};
use crate::credentials::ProviderCredentials;
use async_trait::async_trait;

pub use aliyun::AliyunProvider;
pub use aws::AwsProvider;
pub use gcp::GcpProvider;
pub use tencent::TencentProvider;

/// Normalized cloud instance state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceState {
    /// Instance is being created or has not finished booting.
    Pending,
    /// Instance is running.
    Running,
    /// Instance is stopped or terminated.
    Stopped,
    /// Instance is in an error/failed state.
    Failed,
}

/// Normalized instance description returned by provider adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceInfo {
    /// Provider-assigned instance identifier.
    pub id: String,
    /// Instance display name when known.
    pub name: String,
    /// Public IPv4 address when assigned.
    pub public_ip: Option<String>,
    /// Private IPv4 address when assigned.
    pub private_ip: Option<String>,
    /// Normalized lifecycle state.
    pub state: InstanceState,
}

/// Per-attempt metadata attached to a provisioning request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionContext {
    /// Scheduler run id.
    pub run_id: String,
    /// Scheduler job key.
    pub job_key: String,
    /// Attempt number.
    pub attempt: u32,
    /// Unique instance name suggested by the scheduler.
    pub instance_name: String,
}

/// Cloud provider control-plane interface.
#[async_trait]
pub trait CloudProvider: Send + Sync {
    /// Returns the provider family implemented by this adapter.
    fn kind(&self) -> ProviderKind;

    /// Creates a pay-as-you-go instance and returns its initial description.
    ///
    /// Implementations must request a public address when
    /// `profile.network.public_ip` is true and attach the configured SSH key
    /// or injected cloud-init authorized key.
    ///
    /// # Errors
    ///
    /// Returns [`CloudError::Provider`] when the API rejects the request or
    /// returns an unusable response.
    async fn provision(
        &self,
        profile: &ProviderProfile,
        context: &ProvisionContext,
    ) -> Result<InstanceInfo, CloudError>;

    /// Describes one instance.
    ///
    /// # Errors
    ///
    /// Returns [`CloudError::Provider`] when the API call fails.
    async fn describe(
        &self,
        profile: &ProviderProfile,
        instance_id: &str,
    ) -> Result<InstanceInfo, CloudError>;

    /// Destroys one instance.
    ///
    /// # Errors
    ///
    /// Returns [`CloudError::Provider`] when the API call fails.
    async fn destroy(&self, profile: &ProviderProfile, instance_id: &str)
    -> Result<(), CloudError>;
}

/// Builds the provider adapter selected by `profile.kind`.
///
/// # Errors
///
/// Returns [`CloudError::Credential`] when the resolved credential type does
/// not match the provider's control-plane API.
pub fn create_provider(
    profile: &ProviderProfile,
    credentials: &ProviderCredentials,
) -> Result<std::sync::Arc<dyn CloudProvider>, CloudError> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|error| CloudError::Provider(format!("build HTTP client: {error}")))?;
    match profile.kind {
        ProviderKind::Aliyun => {
            let pair = credentials.access_key()?.clone();
            Ok(std::sync::Arc::new(AliyunProvider::new(client, pair)))
        }
        ProviderKind::Aws => {
            let pair = credentials.access_key()?.clone();
            Ok(std::sync::Arc::new(AwsProvider::new(client, pair)))
        }
        ProviderKind::Tencent => {
            let pair = credentials.access_key()?.clone();
            Ok(std::sync::Arc::new(TencentProvider::new(client, pair)))
        }
        ProviderKind::Gcp => {
            let token = credentials.bearer_token()?.to_owned();
            Ok(std::sync::Arc::new(GcpProvider::new(client, token)))
        }
    }
}

/// Builds a cloud-init user-data script that authorizes the SSH key and
/// optionally runs the configured bootstrap command.
pub(crate) fn build_user_data(profile: &ProviderProfile) -> Result<Option<String>, CloudError> {
    let public_key = profile
        .ssh
        .public_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    if public_key.is_none() && profile.user_data.is_none() {
        return Ok(None);
    }
    let mut script = String::from("#cloud-config\n");
    if let Some(key) = public_key {
        if key.contains('\n') || key.contains('\r') {
            return Err(CloudError::Config(
                "ssh.public_key must be a single line".to_owned(),
            ));
        }
        script.push_str("users:\n");
        script.push_str(&format!("  - name: {}\n", profile.ssh.user));
        script.push_str("    shell: /bin/bash\n");
        script.push_str("    sudo: ALL=(ALL) NOPASSWD:ALL\n");
        script.push_str("    ssh_authorized_keys:\n");
        script.push_str(&format!("      - {}\n", yaml_scalar(key)));
    }
    if let Some(extra) = &profile.user_data {
        if extra.trim_start().starts_with("#cloud-config") {
            script = extra.clone();
            if !script.ends_with('\n') {
                script.push('\n');
            }
            if let Some(key) = public_key {
                script.push_str("ssh_authorized_keys:\n");
                script.push_str(&format!("  - {}\n", yaml_scalar(key)));
            }
        } else {
            script.push_str("runcmd:\n");
            script.push_str(&format!("  - {}\n", yaml_scalar(extra)));
        }
    }
    if let Some(command) = &profile.ssh.bootstrap_command {
        script.push_str("runcmd:\n");
        script.push_str(&format!("  - {}\n", yaml_scalar(command)));
    }
    Ok(Some(script))
}

/// Checks that cloud provisioning has a way to authorize SSH access.
pub(crate) fn require_ssh_key(profile: &ProviderProfile) -> Result<(), CloudError> {
    let has_public = profile
        .ssh
        .public_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty());
    let has_provider_key = match &profile.options {
        crate::config::ProviderOptions::Aliyun(options) => options.key_pair_name.is_some(),
        crate::config::ProviderOptions::Aws(options) => options.key_name.is_some(),
        crate::config::ProviderOptions::Tencent(options) => options.key_id.is_some(),
        crate::config::ProviderOptions::Gcp(_) => false,
    };
    if has_public || has_provider_key {
        Ok(())
    } else {
        Err(CloudError::Config(format!(
            "provider profile {:?} requires ssh.public_key or a provider key pair/name/id so the scheduler can log in",
            profile.name
        )))
    }
}

fn yaml_scalar(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

/// Small percent encoder implementing RFC 3986 unreserved characters.
pub(crate) fn percent_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let ch = byte as char;
        if ch.is_ascii_alphanumeric()
            || matches!(ch, '-' | '_' | '.' | '~')
            || (!encode_slash && ch == '/')
        {
            out.push(ch);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Limits, NetworkConfig, ProviderOptions, SshConfig};
    use crate::credentials::CredentialConfig;

    #[test]
    fn percent_encoding_matches_rfc3986() {
        assert_eq!(percent_encode("a b/c~", false), "a%20b/c~");
        assert_eq!(percent_encode("a b/c~", true), "a%20b%2Fc~");
    }

    #[test]
    fn cloud_init_contains_key_and_bootstrap() {
        let profile = ProviderProfile {
            name: "test".to_owned(),
            kind: ProviderKind::Aliyun,
            region: "cn-hangzhou".to_owned(),
            zone: None,
            instance_type: "ecs.g6.large".to_owned(),
            image: "ubuntu".to_owned(),
            credentials: CredentialConfig::default(),
            ssh: SshConfig {
                user: "act".to_owned(),
                public_key: Some("ssh-ed25519 AAAA test".to_owned()),
                bootstrap_command: Some("echo ready".to_owned()),
                ..SshConfig::default()
            },
            labels: Vec::new(),
            limits: Limits::default(),
            network: NetworkConfig::default(),
            options: ProviderOptions::Aliyun(crate::config::AliyunOptions {
                vswitch_id: "vsw".to_owned(),
                security_group_id: "sg".to_owned(),
                key_pair_name: None,
                internet_max_bandwidth_out: 10,
                system_disk_category: None,
            }),
            user_data: None,
            tags: Default::default(),
        };
        let data = build_user_data(&profile).expect("user data").expect("some");
        assert!(data.contains("ssh-ed25519 AAAA test"));
        assert!(data.contains("echo ready"));
        assert!(data.contains("name: act"));
    }
}
