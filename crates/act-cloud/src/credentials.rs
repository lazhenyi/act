//! Unified access-key credential resolution for cloud providers.
//!
//! Resolution order follows each provider's standard environment variables,
//! shared credentials files, and finally instance-role metadata endpoints.
//! Secrets stay in memory and never implement `Debug` formatting.
use crate::CloudError;
use crate::config::ProviderKind;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where credentials should be read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    /// Environment variables, then shared files, then instance metadata.
    Auto,
    /// Standard provider environment variables only.
    Env,
    /// Standard shared credentials/config file only.
    File,
    /// Instance metadata role credentials only.
    InstanceRole,
}

impl CredentialSource {
    /// Parses a configuration source name.
    ///
    /// # Errors
    ///
    /// Returns an error for unrecognised source names.
    pub fn parse(input: &str) -> Result<Self, CloudError> {
        match input.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "" | "auto" => Ok(Self::Auto),
            "env" | "environment" => Ok(Self::Env),
            "file" | "config" | "profile" => Ok(Self::File),
            "instance-role" | "instance" | "metadata" | "role" => Ok(Self::InstanceRole),
            other => Err(CloudError::Config(format!(
                "unsupported credentials source {other:?}; expected auto, env, file, or instance-role"
            ))),
        }
    }
}

/// Credential resolution settings attached to a provider profile.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CredentialConfig {
    /// Credential source selection.
    pub source: Option<CredentialSource>,
    /// Profile or role name for shared file or metadata lookup.
    pub profile: Option<String>,
}

/// AK/SK pair with an optional temporary session token.
#[derive(Clone, PartialEq, Eq)]
pub struct AccessKeyPair {
    pub(crate) access_key_id: String,
    pub(crate) secret_access_key: String,
    pub(crate) session_token: Option<String>,
}

impl fmt::Debug for AccessKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccessKeyPair")
            .field("access_key_id", &"<redacted>")
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Resolved provider authentication material.
#[derive(Clone, PartialEq, Eq)]
pub enum ProviderCredentials {
    /// AK/SK credentials for Aliyun, AWS, Tencent, or GCP HMAC flows.
    AccessKey(AccessKeyPair),
    /// OAuth bearer token for providers whose control-plane API requires it.
    BearerToken(String),
}

impl fmt::Debug for ProviderCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessKey(_) => f.write_str("ProviderCredentials::AccessKey(<redacted>)"),
            Self::BearerToken(_) => f.write_str("ProviderCredentials::BearerToken(<redacted>)"),
        }
    }
}

impl ProviderCredentials {
    pub(crate) fn access_key(&self) -> Result<&AccessKeyPair, CloudError> {
        match self {
            Self::AccessKey(pair) => Ok(pair),
            Self::BearerToken(_) => Err(CloudError::Credential(
                "provider requires AK/SK credentials but only a bearer token is available"
                    .to_owned(),
            )),
        }
    }

    pub(crate) fn bearer_token(&self) -> Result<&str, CloudError> {
        match self {
            Self::BearerToken(token) => Ok(token),
            Self::AccessKey(_) => Err(CloudError::Credential(
                "provider requires a bearer token but AK/SK credentials are configured".to_owned(),
            )),
        }
    }
}

impl ProviderCredentials {
    /// Resolves credentials for `kind` using standard provider locations.
    ///
    /// # Errors
    ///
    /// Returns [`CloudError::Credential`] when the selected source has no
    /// usable credentials or the shared file is malformed.
    pub async fn resolve(
        kind: ProviderKind,
        config: &CredentialConfig,
    ) -> Result<Self, CloudError> {
        let source = config.source.unwrap_or(CredentialSource::Auto);
        match source {
            CredentialSource::Env => from_env(kind),
            CredentialSource::File => from_file(kind, config.profile.as_deref()).await,
            CredentialSource::InstanceRole => {
                from_instance_role(kind, config.profile.as_deref()).await
            }
            CredentialSource::Auto => {
                if let Ok(found) = from_env(kind) {
                    return Ok(found);
                }
                if let Ok(found) = from_file(kind, config.profile.as_deref()).await {
                    return Ok(found);
                }
                from_instance_role(kind, config.profile.as_deref()).await
            }
        }
    }
}

fn env_var(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    })
}

fn from_env(kind: ProviderKind) -> Result<ProviderCredentials, CloudError> {
    match kind {
        ProviderKind::Aliyun => {
            let id = env_var(&["ALIBABA_CLOUD_ACCESS_KEY_ID", "ALIYUN_ACCESS_KEY_ID"])
                .ok_or_else(|| missing_env("aliyun", "ALIBABA_CLOUD_ACCESS_KEY_ID"))?;
            let secret = env_var(&[
                "ALIBABA_CLOUD_ACCESS_KEY_SECRET",
                "ALIYUN_ACCESS_KEY_SECRET",
            ])
            .ok_or_else(|| missing_env("aliyun", "ALIBABA_CLOUD_ACCESS_KEY_SECRET"))?;
            Ok(ProviderCredentials::AccessKey(AccessKeyPair {
                access_key_id: id,
                secret_access_key: secret,
                session_token: env_var(&["ALIBABA_CLOUD_SECURITY_TOKEN", "ALIYUN_SECURITY_TOKEN"]),
            }))
        }
        ProviderKind::Aws => {
            let id = env_var(&["AWS_ACCESS_KEY_ID"])
                .ok_or_else(|| missing_env("aws", "AWS_ACCESS_KEY_ID"))?;
            let secret = env_var(&["AWS_SECRET_ACCESS_KEY"])
                .ok_or_else(|| missing_env("aws", "AWS_SECRET_ACCESS_KEY"))?;
            Ok(ProviderCredentials::AccessKey(AccessKeyPair {
                access_key_id: id,
                secret_access_key: secret,
                session_token: env_var(&["AWS_SESSION_TOKEN"]),
            }))
        }
        ProviderKind::Tencent => {
            let id = env_var(&[
                "TENCENTCLOUD_SECRET_ID",
                "TENCENTCLOUD_ACCESS_KEY_ID",
                "TENCENTCLOUD_CAM_SECRET_ID",
            ])
            .ok_or_else(|| missing_env("tencent", "TENCENTCLOUD_SECRET_ID"))?;
            let secret = env_var(&[
                "TENCENTCLOUD_SECRET_KEY",
                "TENCENTCLOUD_ACCESS_KEY_SECRET",
                "TENCENTCLOUD_CAM_SECRET_KEY",
            ])
            .ok_or_else(|| missing_env("tencent", "TENCENTCLOUD_SECRET_KEY"))?;
            Ok(ProviderCredentials::AccessKey(AccessKeyPair {
                access_key_id: id,
                secret_access_key: secret,
                session_token: env_var(&["TENCENTCLOUD_TOKEN", "TENCENTCLOUD_SESSION_TOKEN"]),
            }))
        }
        ProviderKind::Gcp => {
            if let Some(token) = env_var(&[
                "GOOGLE_OAUTH_ACCESS_TOKEN",
                "GOOGLE_ACCESS_TOKEN",
                "GCP_ACCESS_TOKEN",
            ]) {
                return Ok(ProviderCredentials::BearerToken(token));
            }
            Err(CloudError::Credential(
                "google credentials not found in environment; expected GOOGLE_OAUTH_ACCESS_TOKEN or GOOGLE_APPLICATION_CREDENTIALS".to_owned(),
            ))
        }
    }
}

fn missing_env(kind: &str, name: &str) -> CloudError {
    CloudError::Credential(format!(
        "{kind} credentials not found in environment; expected {name}"
    ))
}

fn home_dir() -> Option<PathBuf> {
    env_var(&["HOME", "USERPROFILE"]).map(PathBuf::from)
}

fn read_optional(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

async fn from_file(
    kind: ProviderKind,
    profile: Option<&str>,
) -> Result<ProviderCredentials, CloudError> {
    match kind {
        ProviderKind::Aliyun => {
            let path = env_var(&[
                "ALIBABA_CLOUD_CONFIG_FILE",
                "ALIBABA_CLOUD_CREDENTIALS_FILE",
                "ALIYUN_CONFIG_FILE",
            ])
            .map(PathBuf::from)
            .or_else(|| home_dir().map(|home| home.join(".aliyun").join("config.json")))
            .ok_or_else(|| missing_file("aliyun"))?;
            let text = read_optional(&path).ok_or_else(|| missing_file_path("aliyun", &path))?;
            let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
                CloudError::Credential(format!("parse {}: {error}", path.display()))
            })?;
            let wanted = profile.unwrap_or("default");
            let entries = value
                .get("profiles")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| {
                    CloudError::Credential(format!("{} has no profiles array", path.display()))
                })?;
            let selected = entries
                .iter()
                .find(|entry| {
                    entry
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|name| name == wanted)
                })
                .ok_or_else(|| {
                    CloudError::Credential(format!(
                        "{} has no aliyun profile named {wanted:?}",
                        path.display()
                    ))
                })?;
            let id = selected
                .get("access_key_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    CloudError::Credential("aliyun profile lacks access_key_id".to_owned())
                })?;
            let secret = selected
                .get("access_key_secret")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    CloudError::Credential("aliyun profile lacks access_key_secret".to_owned())
                })?;
            Ok(ProviderCredentials::AccessKey(AccessKeyPair {
                access_key_id: id.to_owned(),
                secret_access_key: secret.to_owned(),
                session_token: selected
                    .get("security_token")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
            }))
        }
        ProviderKind::Aws => {
            let path = env_var(&["AWS_SHARED_CREDENTIALS_FILE"])
                .map(PathBuf::from)
                .or_else(|| home_dir().map(|home| home.join(".aws").join("credentials")))
                .ok_or_else(|| missing_file("aws"))?;
            let text = read_optional(&path).ok_or_else(|| missing_file_path("aws", &path))?;
            let wanted = profile
                .map(str::to_owned)
                .or_else(|| env_var(&["AWS_PROFILE"]))
                .unwrap_or_else(|| "default".to_owned());
            let values = parse_ini_profile(&text, &wanted).ok_or_else(|| {
                CloudError::Credential(format!(
                    "{} has no AWS profile named {wanted:?}",
                    path.display()
                ))
            })?;
            let id = values.get("aws_access_key_id").cloned().ok_or_else(|| {
                CloudError::Credential("AWS profile lacks aws_access_key_id".to_owned())
            })?;
            let secret = values
                .get("aws_secret_access_key")
                .cloned()
                .ok_or_else(|| {
                    CloudError::Credential("AWS profile lacks aws_secret_access_key".to_owned())
                })?;
            Ok(ProviderCredentials::AccessKey(AccessKeyPair {
                access_key_id: id,
                secret_access_key: secret,
                session_token: values.get("aws_session_token").cloned(),
            }))
        }
        ProviderKind::Tencent => {
            let wanted = profile.unwrap_or("default");
            let path = env_var(&["TENCENTCLOUD_CREDENTIAL_FILE", "TCCLI_CONFIG_FILE"])
                .map(PathBuf::from)
                .or_else(|| {
                    env_var(&["TCCLI_CONFIG_HOME"])
                        .map(PathBuf::from)
                        .or_else(|| home_dir().map(|home| home.join(".tccli")))
                        .map(|dir| dir.join(format!("{wanted}.credential")))
                })
                .ok_or_else(|| missing_file("tencent"))?;
            let text = read_optional(&path).ok_or_else(|| missing_file_path("tencent", &path))?;
            let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
                CloudError::Credential(format!("parse {}: {error}", path.display()))
            })?;
            let pick = |names: &[&str]| -> Option<String> {
                names.iter().find_map(|name| {
                    value
                        .get(*name)
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
            };
            let id = pick(&["secretId", "secret_id", "SecretId"]).ok_or_else(|| {
                CloudError::Credential("tencent credential lacks secretId".to_owned())
            })?;
            let secret = pick(&["secretKey", "secret_key", "SecretKey"]).ok_or_else(|| {
                CloudError::Credential("tencent credential lacks secretKey".to_owned())
            })?;
            Ok(ProviderCredentials::AccessKey(AccessKeyPair {
                access_key_id: id,
                secret_access_key: secret,
                session_token: pick(&["token", "Token"]),
            }))
        }
        ProviderKind::Gcp => {
            let path = env_var(&["GOOGLE_APPLICATION_CREDENTIALS"])
                .map(PathBuf::from)
                .or_else(|| {
                    home_dir().map(|home| {
                        home.join(".config")
                            .join("gcloud")
                            .join("application_default_credentials.json")
                    })
                })
                .ok_or_else(|| missing_file("google"))?;
            let text = read_optional(&path).ok_or_else(|| missing_file_path("google", &path))?;
            let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
                CloudError::Credential(format!("parse {}: {error}", path.display()))
            })?;
            if let Some(token) = value
                .get("access_token")
                .and_then(serde_json::Value::as_str)
            {
                return Ok(ProviderCredentials::BearerToken(token.to_owned()));
            }
            let cred_type = value
                .get("type")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if cred_type == "authorized_user" {
                let token = refresh_google_token(
                    value
                        .get("client_id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(""),
                    value
                        .get("client_secret")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(""),
                    value
                        .get("refresh_token")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(""),
                )
                .await?;
                return Ok(ProviderCredentials::BearerToken(token));
            }
            Err(CloudError::Credential(format!(
                "{} uses {cred_type:?} credentials; set GOOGLE_OAUTH_ACCESS_TOKEN or use an authorized_user ADC file",
                path.display()
            )))
        }
    }
}

fn missing_file(kind: &str) -> CloudError {
    CloudError::Credential(format!("{kind} credential file location is not configured"))
}

fn missing_file_path(kind: &str, path: &Path) -> CloudError {
    CloudError::Credential(format!(
        "{kind} credential file {} does not exist",
        path.display()
    ))
}

fn parse_ini_profile(
    text: &str,
    wanted: &str,
) -> Option<std::collections::BTreeMap<String, String>> {
    let mut current = String::new();
    let mut values = std::collections::BTreeMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            current = line[1..line.len() - 1].trim().to_owned();
            continue;
        }
        if current == wanted
            && let Some((key, value)) = line.split_once('=')
        {
            values.insert(key.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    if values.is_empty() {
        None
    } else {
        Some(values)
    }
}

fn form_encode(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        let ch = byte as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~') {
            out.push(ch);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn refresh_google_token(
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<String, CloudError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| CloudError::Credential(format!("build google token client: {error}")))?;
    let body = format!(
        "grant_type=refresh_token&client_id={}&client_secret={}&refresh_token={}",
        form_encode(client_id),
        form_encode(client_secret),
        form_encode(refresh_token)
    );
    let response = client
        .post("https://oauth2.googleapis.com/token")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|error| CloudError::Credential(format!("refresh google token: {error}")))?;
    if !response.status().is_success() {
        return Err(CloudError::Credential(format!(
            "refresh google token returned {}",
            response.status()
        )));
    }
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|error| CloudError::Credential(format!("decode google token: {error}")))?;
    value
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            CloudError::Credential("google token response lacks access_token".to_owned())
        })
}

async fn from_instance_role(
    kind: ProviderKind,
    profile: Option<&str>,
) -> Result<ProviderCredentials, CloudError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(|error| CloudError::Credential(format!("build metadata client: {error}")))?;
    match kind {
        ProviderKind::Aliyun => {
            let role = metadata_text(
                &client,
                "http://100.100.100.200/latest/meta-data/ram/security-credentials/",
                &[],
            )
            .await?;
            let role = role.trim().trim_end_matches('/').to_owned();
            let url = if let Some(name) = profile {
                format!("http://100.100.100.200/latest/meta-data/ram/security-credentials/{name}")
            } else {
                format!("http://100.100.100.200/latest/meta-data/ram/security-credentials/{role}")
            };
            let body = metadata_text(&client, &url, &[]).await?;
            let value: serde_json::Value = serde_json::from_str(&body).map_err(|error| {
                CloudError::Credential(format!("parse aliyun metadata role: {error}"))
            })?;
            let id = value
                .get("AccessKeyId")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let secret = value
                .get("AccessKeySecret")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if id.is_empty() || secret.is_empty() {
                return Err(CloudError::Credential(
                    "aliyun metadata role returned empty credentials".to_owned(),
                ));
            }
            Ok(ProviderCredentials::AccessKey(AccessKeyPair {
                access_key_id: id.to_owned(),
                secret_access_key: secret.to_owned(),
                session_token: value
                    .get("SecurityToken")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
            }))
        }
        ProviderKind::Aws => {
            let token = metadata_text_with_method(
                &client,
                reqwest::Method::PUT,
                "http://169.254.169.254/latest/api/token",
                &[("X-aws-ec2-metadata-token-ttl-seconds", "21600")],
            )
            .await
            .unwrap_or_default();
            let headers: Vec<(&str, &str)> = if token.is_empty() {
                Vec::new()
            } else {
                vec![("X-aws-ec2-metadata-token", token.as_str())]
            };
            let role = metadata_text(
                &client,
                "http://169.254.169.254/latest/meta-data/iam/security-credentials/",
                &headers,
            )
            .await?;
            let role = role.lines().next().unwrap_or("").trim().to_owned();
            let url =
                format!("http://169.254.169.254/latest/meta-data/iam/security-credentials/{role}");
            let body = metadata_text(&client, &url, &headers).await?;
            let value: serde_json::Value = serde_json::from_str(&body).map_err(|error| {
                CloudError::Credential(format!("parse AWS metadata role: {error}"))
            })?;
            let id = value
                .get("AccessKeyId")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let secret = value
                .get("SecretAccessKey")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if id.is_empty() || secret.is_empty() {
                return Err(CloudError::Credential(
                    "AWS metadata role returned empty credentials".to_owned(),
                ));
            }
            Ok(ProviderCredentials::AccessKey(AccessKeyPair {
                access_key_id: id.to_owned(),
                secret_access_key: secret.to_owned(),
                session_token: value
                    .get("Token")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
            }))
        }
        ProviderKind::Tencent => {
            let role = metadata_text(
                &client,
                "http://metadata.tencentyun.com/latest/meta-data/cam/security-credentials/",
                &[],
            )
            .await?;
            let role = profile.unwrap_or(role.trim());
            let url = format!(
                "http://metadata.tencentyun.com/latest/meta-data/cam/security-credentials/{role}"
            );
            let body = metadata_text(&client, &url, &[]).await?;
            let value: serde_json::Value = serde_json::from_str(&body).map_err(|error| {
                CloudError::Credential(format!("parse tencent metadata role: {error}"))
            })?;
            let id = value
                .get("TmpSecretId")
                .or_else(|| value.get("SecretId"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let secret = value
                .get("TmpSecretKey")
                .or_else(|| value.get("SecretKey"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if id.is_empty() || secret.is_empty() {
                return Err(CloudError::Credential(
                    "tencent metadata role returned empty credentials".to_owned(),
                ));
            }
            Ok(ProviderCredentials::AccessKey(AccessKeyPair {
                access_key_id: id.to_owned(),
                secret_access_key: secret.to_owned(),
                session_token: value
                    .get("Token")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
            }))
        }
        ProviderKind::Gcp => {
            let body = metadata_text(
                &client,
                "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token",
                &[("Metadata-Flavor", "Google")],
            )
            .await?;
            let value: serde_json::Value = serde_json::from_str(&body).map_err(|error| {
                CloudError::Credential(format!("parse GCP metadata token: {error}"))
            })?;
            let token = value
                .get("access_token")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    CloudError::Credential("GCP metadata response lacks access_token".to_owned())
                })?;
            Ok(ProviderCredentials::BearerToken(token.to_owned()))
        }
    }
}

async fn metadata_text(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<String, CloudError> {
    metadata_text_with_method(client, reqwest::Method::GET, url, headers).await
}

async fn metadata_text_with_method(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<String, CloudError> {
    let mut request = client.request(method, url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await.map_err(|error| {
        CloudError::Credential(format!("instance metadata request failed: {error}"))
    })?;
    if !response.status().is_success() {
        return Err(CloudError::Credential(format!(
            "instance metadata at {url} returned {}",
            response.status()
        )));
    }
    response
        .text()
        .await
        .map_err(|error| CloudError::Credential(format!("read instance metadata: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_aws_ini_profiles() {
        let text = "[default]\naws_access_key_id = A\naws_secret_access_key = B\n\n[ci]\naws_access_key_id=C\naws_secret_access_key=D\n";
        let default = parse_ini_profile(text, "default").expect("default");
        assert_eq!(
            default.get("aws_access_key_id").map(String::as_str),
            Some("A")
        );
        let ci = parse_ini_profile(text, "ci").expect("ci");
        assert_eq!(
            ci.get("aws_secret_access_key").map(String::as_str),
            Some("D")
        );
        assert!(parse_ini_profile(text, "missing").is_none());
    }

    #[test]
    fn debug_redacts_access_keys() {
        let pair = AccessKeyPair {
            access_key_id: "id-secret".to_owned(),
            secret_access_key: "sk-secret".to_owned(),
            session_token: Some("token-secret".to_owned()),
        };
        let rendered = format!("{pair:?}");
        assert!(!rendered.contains("id-secret"));
        assert!(!rendered.contains("sk-secret"));
        assert!(!rendered.contains("token-secret"));
    }
}
