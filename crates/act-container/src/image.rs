//! Pure image helpers: platform parsing, reference normalization, and docker
//! auth config resolution.
//!
//! Ports the behavior of `docker_images.go`, `docker_pull.go`, and
//! `docker_auth.go` without touching the daemon. Filesystem access for docker
//! config is injected through an explicit config directory.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE};
use serde::Deserialize;

use crate::error::ContainerError;
use crate::types::{ImageInfo, Platform, RegistryAuth};

/// Parses the `os/arch` platform string used by pulls and builds.
///
/// Mirrors `platformSpec` in `pkg/container/docker_images.go @9ae6f10`: `""` and `"any"`
/// mean no filter, and the architecture captures everything after the first
/// slash.
pub fn platform_spec(platform: &str) -> Option<Platform> {
    if platform.is_empty() || platform == "any" {
        return None;
    }
    let (os, arch) = platform.split_once('/')?;
    if os.is_empty() || arch.is_empty() {
        return None;
    }
    Some(Platform {
        os: os.to_owned(),
        arch: arch.to_owned(),
    })
}

/// Reports whether an image inspect error means the daemon predates API 1.49
/// platform-scoped inspect.
///
/// Mirrors `isUnsupportedImageInspectPlatform` in
/// `pkg/container/docker_images.go @9ae6f10`.
pub fn is_unsupported_image_inspect_platform(message: &str) -> bool {
    message.contains("\"platform\"") && message.contains("requires API version")
}

/// Checks whether an inspected image matches the requested platform.
///
/// Mirrors the comparison in `imageExistsLocally`
/// (`pkg/container/docker_images.go @9ae6f10`): a missing filter matches everything,
/// otherwise `os/arch` must match exactly.
pub fn image_matches_platform(info: &ImageInfo, platform: Option<&Platform>) -> bool {
    match platform {
        None => true,
        Some(platform) => format!("{}/{}", info.os, info.arch) == platform.to_string(),
    }
}

/// Normalizes an image reference like Go's `cleanImage`.
///
/// Mirrors `cleanImage` in `pkg/container/docker_pull.go @9ae6f10`: familiar names gain
/// the `docker.io/library/` prefix, `index.docker.io` collapses to
/// `docker.io`, and invalid references yield `""` because the Go version logs
/// and returns the empty string.
pub fn clean_image(image: &str) -> String {
    normalize_image_reference(image).unwrap_or_default()
}

/// Normalizes an image reference, returning an error for invalid input.
///
/// # Errors
///
/// Returns [`ContainerError::InvalidArgument`] when the reference violates the
/// distribution reference grammar.
pub fn normalize_image_reference(image: &str) -> Result<String, ContainerError> {
    if image.is_empty() || image.chars().any(char::is_whitespace) {
        return Err(ContainerError::invalid_argument(format!(
            "invalid image reference: {image:?}"
        )));
    }
    if image.len() == 64 && image.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(format!("sha256:{image}"));
    }
    if let Some(hex) = image.strip_prefix("sha256:") {
        if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(image.to_owned());
        }
        return Err(ContainerError::invalid_argument(format!(
            "invalid image digest: {image:?}"
        )));
    }

    let (name_part, digest_suffix) = match image.split_once('@') {
        Some((name, digest)) => {
            let (algo, hex) = digest.split_once(':').ok_or_else(|| {
                ContainerError::invalid_argument(format!("invalid image digest: {image:?}"))
            })?;
            if algo != "sha256" || hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ContainerError::invalid_argument(format!(
                    "invalid image digest: {image:?}"
                )));
            }
            (name, Some(format!("@{digest}")))
        }
        None => (image, None),
    };

    let (domain, remainder) = split_docker_domain(name_part)?;
    let (repo, tag) = match remainder.split_once(':') {
        Some((repo, tag)) => (repo, Some(tag)),
        None => (remainder.as_str(), None),
    };
    if repo.to_ascii_lowercase() != repo {
        return Err(ContainerError::invalid_argument(format!(
            "invalid reference format: repository name ({repo}) must be lowercase"
        )));
    }
    validate_repository(repo)?;
    if let Some(tag) = tag {
        validate_tag(tag)?;
    }

    let mut normalized = format!("{domain}/{remainder}");
    if let Some(suffix) = digest_suffix {
        normalized.push_str(&suffix);
    }
    Ok(normalized)
}

fn split_docker_domain(name: &str) -> Result<(String, String), ContainerError> {
    let (domain, mut remote) = match name.split_once('/') {
        None => ("docker.io".to_owned(), format!("library/{name}")),
        Some((maybe_domain, maybe_remote)) => {
            if maybe_domain == "localhost" {
                (maybe_domain.to_owned(), maybe_remote.to_owned())
            } else if maybe_domain == "index.docker.io" {
                ("docker.io".to_owned(), maybe_remote.to_owned())
            } else if maybe_domain.contains('.')
                || maybe_domain.contains(':')
                || maybe_domain.to_ascii_lowercase() != maybe_domain
            {
                validate_domain(maybe_domain)?;
                (maybe_domain.to_owned(), maybe_remote.to_owned())
            } else {
                ("docker.io".to_owned(), name.to_owned())
            }
        }
    };
    if domain == "docker.io" && !remote.contains('/') {
        remote = format!("library/{remote}");
    }
    if domain.is_empty() {
        return Err(ContainerError::invalid_argument(
            "image reference has an empty domain",
        ));
    }
    Ok((domain, remote))
}

fn validate_domain(domain: &str) -> Result<(), ContainerError> {
    if domain.is_empty() {
        return Err(ContainerError::invalid_argument(
            "image reference has an empty domain",
        ));
    }
    let valid = domain
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'));
    if !valid || domain.chars().any(char::is_whitespace) {
        return Err(ContainerError::invalid_argument(format!(
            "invalid domain in image reference: {domain:?}"
        )));
    }
    Ok(())
}

fn validate_repository(repo: &str) -> Result<(), ContainerError> {
    if repo.is_empty() {
        return Err(ContainerError::invalid_argument(
            "image reference has an empty repository",
        ));
    }
    for component in repo.split('/') {
        let bytes = component.as_bytes();
        let valid_chars = component
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
        let valid_edges = bytes
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && bytes
                .last()
                .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if !valid_chars || !valid_edges || component.contains("..") {
            return Err(ContainerError::invalid_argument(format!(
                "invalid repository component in image reference: {component:?}"
            )));
        }
    }
    Ok(())
}

fn validate_tag(tag: &str) -> Result<(), ContainerError> {
    let mut chars = tag.chars();
    let valid_first = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let valid_rest = tag.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !first_and_rest(valid_first, valid_rest) {
        return Err(ContainerError::invalid_argument(format!(
            "invalid tag in image reference: {tag:?}"
        )));
    }
    Ok(())
}

fn first_and_rest(first: bool, rest: bool) -> bool {
    first && rest
}

/// Encodes registry credentials into the base64 `X-Registry-Auth` payload.
///
/// Mirrors `getImagePullOptions` in `pkg/container/docker_pull.go @9ae6f10`: the JSON
/// payload is base64 URL-safe encoded and omits empty fields.
///
/// # Errors
///
/// Returns [`ContainerError::InvalidArgument`] if the credentials cannot be
/// serialized.
pub fn encode_registry_auth(auth: &RegistryAuth) -> Result<String, ContainerError> {
    let json = serde_json::to_vec(auth)
        .map_err(|err| ContainerError::invalid_argument(format!("registry auth: {err}")))?;
    Ok(URL_SAFE.encode(json))
}

/// Returns the registry host used to look up credentials for `image`.
///
/// Mirrors `LoadDockerAuthConfig` in `pkg/container/docker_auth.go @9ae6f10`.
pub fn image_registry_host(image: &str) -> &str {
    if let Some((first, _)) = image.split_once('/')
        && (first.contains('.') || first.contains(':') || first == "localhost")
    {
        return first;
    }
    "index.docker.io"
}

#[derive(Debug, Default)]
struct DockerConfig {
    auths: BTreeMap<String, RegistryAuth>,
}

#[derive(Debug, Deserialize)]
struct RawDockerConfig {
    #[serde(default)]
    auths: BTreeMap<String, RawAuthEntry>,
}

#[derive(Debug, Deserialize, Default)]
struct RawAuthEntry {
    #[serde(default)]
    auth: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

/// Loads and resolves docker config credentials for `image`.
///
/// Reads `config.json` from `config_dir`; a missing file yields empty
/// credentials, matching `github.com/docker/cli/cli/config.Load`. Only the
/// `auths` map is supported; credential helpers are deferred.
///
/// # Errors
///
/// Returns [`ContainerError::Io`] for unreadable files and
/// [`ContainerError::InvalidArgument`] for malformed JSON or `auth` entries.
pub fn load_docker_auth_config(
    config_dir: &Path,
    image: &str,
) -> Result<RegistryAuth, ContainerError> {
    let config = load_docker_config(config_dir)?;
    let host = image_registry_host(image);
    if let Some(auth) = config.auths.get(host) {
        return Ok(auth.clone());
    }
    for (key, auth) in &config.auths {
        if convert_to_hostname(key) == host {
            return Ok(auth.clone());
        }
    }
    Ok(RegistryAuth::default())
}

/// Loads every credential in the docker config keyed by its registry address.
///
/// Mirrors `LoadDockerAuthConfigs` in `pkg/container/docker_auth.go @9ae6f10`.
///
/// # Errors
///
/// Returns [`ContainerError::Io`] for unreadable files and
/// [`ContainerError::InvalidArgument`] for malformed JSON or `auth` entries.
pub fn load_docker_auth_configs(
    config_dir: &Path,
) -> Result<BTreeMap<String, RegistryAuth>, ContainerError> {
    let config = load_docker_config(config_dir)?;
    Ok(config.auths)
}

fn load_docker_config(config_dir: &Path) -> Result<DockerConfig, ContainerError> {
    let path = config_dir.join("config.json");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DockerConfig::default());
        }
        Err(err) => return Err(ContainerError::io("docker config", err)),
    };
    if bytes.trim_ascii().is_empty() {
        return Ok(DockerConfig::default());
    }
    let raw: RawDockerConfig = serde_json::from_slice(&bytes)
        .map_err(|err| ContainerError::invalid_argument(format!("docker config: {err}")))?;
    let mut auths = BTreeMap::new();
    for (address, entry) in raw.auths {
        let (mut username, mut password) = (
            entry.username.unwrap_or_default(),
            entry.password.unwrap_or_default(),
        );
        if let Some(auth) = entry.auth.filter(|auth| !auth.is_empty()) {
            let decoded = STANDARD.decode(auth.as_bytes()).map_err(|err| {
                ContainerError::invalid_argument(format!("docker config auth entry: {err}"))
            })?;
            let decoded = String::from_utf8(decoded).map_err(|err| {
                ContainerError::invalid_argument(format!("docker config auth entry: {err}"))
            })?;
            let (user, pass) = decoded.split_once(':').ok_or_else(|| {
                ContainerError::invalid_argument(
                    "docker config auth entry is missing a username separator",
                )
            })?;
            username = user.to_owned();
            password = pass.to_owned();
        }
        auths.insert(
            address.clone(),
            RegistryAuth {
                username,
                password,
                server_address: Some(address),
            },
        );
    }
    Ok(DockerConfig { auths })
}

/// Strips scheme and path from a registry address, like `ConvertToHostname`.
pub fn convert_to_hostname(address: &str) -> &str {
    let stripped = address
        .strip_prefix("https://")
        .or_else(|| address.strip_prefix("http://"))
        .unwrap_or(address);
    match stripped.find('/') {
        Some(index) => &stripped[..index],
        None => stripped,
    }
}

/// Resolves registry auth for a pull request.
///
/// Mirrors `getImagePullOptions` in `pkg/container/docker_pull.go @9ae6f10`: explicit
/// username and password win, otherwise `config.json` in `config_dir` is
/// consulted and empty credentials mean no auth header.
///
/// # Errors
///
/// Propagates docker config loading errors.
pub fn resolve_pull_auth(
    config_dir: &Path,
    image: &str,
    username: Option<&str>,
    password: Option<&str>,
) -> Result<Option<RegistryAuth>, ContainerError> {
    if let (Some(username), Some(password)) = (username, password)
        && !username.is_empty()
        && !password.is_empty()
    {
        return Ok(Some(RegistryAuth {
            username: username.to_owned(),
            password: password.to_owned(),
            server_address: None,
        }));
    }
    let auth = load_docker_auth_config(config_dir, image)?;
    if auth.username.is_empty() && auth.password.is_empty() {
        return Ok(None);
    }
    Ok(Some(auth))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ContainerError;

    #[test]
    fn clean_image_matches_go_table() {
        let tables = [
            ("myhost.com/foo/bar", "myhost.com/foo/bar"),
            (
                "localhost:8000/canonical/ubuntu",
                "localhost:8000/canonical/ubuntu",
            ),
            (
                "localhost/canonical/ubuntu:latest",
                "localhost/canonical/ubuntu:latest",
            ),
            (
                "localhost:8000/canonical/ubuntu:latest",
                "localhost:8000/canonical/ubuntu:latest",
            ),
            ("ubuntu", "docker.io/library/ubuntu"),
            ("ubuntu:18.04", "docker.io/library/ubuntu:18.04"),
            ("cibuilds/hugo:0.53", "docker.io/cibuilds/hugo:0.53"),
        ];
        for (input, expected) in tables {
            assert_eq!(clean_image(input), expected, "input: {input}");
        }
    }

    #[test]
    fn clean_image_normalizes_legacy_domain_and_digests() {
        assert_eq!(
            clean_image("index.docker.io/ubuntu"),
            "docker.io/library/ubuntu"
        );
        assert_eq!(clean_image("docker.io/ubuntu"), "docker.io/library/ubuntu");
        assert_eq!(
            clean_image("docker.io/cibuilds/hugo:0.53"),
            "docker.io/cibuilds/hugo:0.53"
        );
        assert_eq!(
            clean_image(
                "ubuntu@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            ),
            "docker.io/library/ubuntu@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
        let hex = "a".repeat(64);
        assert_eq!(clean_image(&hex), format!("sha256:{hex}"));
    }

    #[test]
    fn clean_image_rejects_invalid_references() {
        assert_eq!(clean_image(""), "");
        assert_eq!(clean_image("Ubuntu"), "");
        assert_eq!(clean_image("myhost.com/Foo/bar"), "");
        assert_eq!(clean_image("bad tag"), "");
        assert_eq!(clean_image("ubuntu:"), "");
        assert_eq!(clean_image("ubuntu@sha256:xyz"), "");
        assert!(normalize_image_reference("Ubuntu").is_err());
    }

    #[test]
    fn platform_spec_matches_go_rules() {
        assert_eq!(platform_spec(""), None);
        assert_eq!(platform_spec("any"), None);
        let linux = platform_spec("linux/amd64").unwrap();
        assert_eq!(linux.os, "linux");
        assert_eq!(linux.arch, "amd64");
        let variant = platform_spec("linux/arm64/v8").unwrap();
        assert_eq!(variant.arch, "arm64/v8");
        assert_eq!(platform_spec("/amd64"), None);
        assert_eq!(platform_spec("linux/"), None);
        assert_eq!(platform_spec("linux"), None);
    }

    #[test]
    fn image_platform_matching_matches_go_cases() {
        let arm64 = ImageInfo {
            id: String::new(),
            os: "linux".into(),
            arch: "arm64".into(),
            env: Vec::new(),
            repo_tags: Vec::new(),
        };
        let amd64 = ImageInfo {
            arch: "amd64".into(),
            ..arm64.clone()
        };
        let empty = ImageInfo {
            os: String::new(),
            arch: String::new(),
            ..arm64.clone()
        };
        let linux_arm64 = platform_spec("linux/arm64");
        assert!(image_matches_platform(&arm64, linux_arm64.as_ref()));
        assert!(!image_matches_platform(&amd64, linux_arm64.as_ref()));
        assert!(!image_matches_platform(&empty, linux_arm64.as_ref()));
        assert!(image_matches_platform(&amd64, None));
        assert!(image_matches_platform(
            &amd64,
            platform_spec("any").as_ref()
        ));
    }

    #[test]
    fn unsupported_platform_inspect_error_detection_matches_go() {
        let unsupported =
            "\"platform\" requires API version 1.49, but the Docker daemon API version is 1.48";
        assert!(is_unsupported_image_inspect_platform(unsupported));
        assert!(!is_unsupported_image_inspect_platform("daemon exploded"));
        assert!(!is_unsupported_image_inspect_platform(
            "API version 1.49 required"
        ));
    }

    #[test]
    fn image_registry_host_matches_go_rules() {
        assert_eq!(image_registry_host("nektos/act"), "index.docker.io");
        assert_eq!(image_registry_host("ubuntu"), "index.docker.io");
        assert_eq!(image_registry_host("localhost/foo"), "localhost");
        assert_eq!(image_registry_host("localhost:5000/foo"), "localhost:5000");
        assert_eq!(image_registry_host("myhost.com/foo/bar"), "myhost.com");
    }

    #[test]
    fn pull_auth_without_credentials_has_no_header() {
        let temp = tempfile::tempdir().unwrap();
        let nonexistent = temp.path().join("non-existent");
        let options = resolve_pull_auth(&nonexistent, "", None, None).unwrap();
        assert_eq!(options, None);
    }

    #[test]
    fn pull_auth_from_explicit_username_password_matches_go() {
        let temp = tempfile::tempdir().unwrap();
        let options =
            resolve_pull_auth(temp.path(), "", Some("username"), Some("password")).unwrap();
        let auth = options.unwrap();
        assert_eq!(
            encode_registry_auth(&auth).unwrap(),
            "eyJ1c2VybmFtZSI6InVzZXJuYW1lIiwicGFzc3dvcmQiOiJwYXNzd29yZCJ9"
        );
    }

    #[test]
    fn pull_auth_from_docker_config_matches_go() {
        let temp = tempfile::tempdir().unwrap();
        let config = r#"{
  "auths": {
          "https://index.docker.io/v1/": {
                  "auth": "dXNlcm5hbWU6cGFzc3dvcmQK"
          }
  }
}"#;
        fs::write(temp.path().join("config.json"), config).unwrap();
        let options = resolve_pull_auth(temp.path(), "nektos/act", None, None).unwrap();
        let auth = options.unwrap();
        assert_eq!(auth.username, "username");
        assert_eq!(auth.password, "password\n");
        assert_eq!(
            auth.server_address.as_deref(),
            Some("https://index.docker.io/v1/")
        );
        assert_eq!(
            encode_registry_auth(&auth).unwrap(),
            "eyJ1c2VybmFtZSI6InVzZXJuYW1lIiwicGFzc3dvcmQiOiJwYXNzd29yZFxuIiwic2VydmVyYWRkcmVzcyI6Imh0dHBzOi8vaW5kZXguZG9ja2VyLmlvL3YxLyJ9"
        );
    }

    #[test]
    fn malformed_docker_config_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("config.json"), b"{not json").unwrap();
        let err = load_docker_auth_config(temp.path(), "ubuntu").unwrap_err();
        assert!(matches!(err, ContainerError::InvalidArgument { .. }));
    }

    #[test]
    fn convert_to_hostname_strips_scheme_and_path() {
        assert_eq!(
            convert_to_hostname("https://index.docker.io/v1/"),
            "index.docker.io"
        );
        assert_eq!(
            convert_to_hostname("http://localhost:5000/x"),
            "localhost:5000"
        );
        assert_eq!(convert_to_hostname("myhost.com"), "myhost.com");
    }
}
