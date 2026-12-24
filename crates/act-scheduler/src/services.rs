//! Centralized artifact and cache service hosting for a scheduler node.
//!
//! The scheduler starts these services once for its lifetime and hands every
//! leased job the same reachable URLs plus a per-run signed runtime token.

use std::path::PathBuf;

use act_artifacts::{
    ArtifactServer, ArtifactServerConfig, CacheRetention, CacheServer, CacheServerConfig,
    StorageConfig, create_signed_authorization_token, new_auth_key, start_cache_server,
};
use act_protocol::RuntimeAccess;

/// Configuration for services hosted by the scheduler node.
#[derive(Debug, Clone)]
pub struct SharedServicesConfig {
    /// Directory for artifact storage; `None` disables the artifact server.
    pub artifact_server_path: Option<PathBuf>,
    /// Bind address for the artifact server.
    pub artifact_server_addr: String,
    /// Bind port for the artifact server; `"0"` picks an ephemeral port.
    pub artifact_server_port: String,
    /// Advertised base URL reachable by all workers; empty derives it from the
    /// bind address and bound port.
    pub artifact_server_external_url: String,
    /// Artifact storage backend settings.
    pub artifact_server_storage: StorageConfig,
    /// Directory for cache storage; `None` disables the cache server.
    pub cache_server_path: Option<PathBuf>,
    /// Bind address for the cache server.
    pub cache_server_addr: String,
    /// Bind port for the cache server; `0` picks an ephemeral port.
    pub cache_server_port: u16,
    /// Advertised base URL reachable by all workers.
    pub cache_server_external_url: String,
    /// Cache storage backend settings.
    pub cache_server_storage: StorageConfig,
    /// Cache retention and GC policy.
    pub cache_server_retention: CacheRetention,
    /// Persistent HMAC key used to sign runtime tokens; empty generates one
    /// for this process (use a configured key on real deployments so restart
    /// does not invalidate in-flight artifact tokens).
    pub runtime_auth_key: Vec<u8>,
}

impl Default for SharedServicesConfig {
    fn default() -> Self {
        Self {
            artifact_server_path: None,
            artifact_server_addr: "127.0.0.1".to_owned(),
            artifact_server_port: "0".to_owned(),
            artifact_server_external_url: String::new(),
            artifact_server_storage: StorageConfig::default(),
            cache_server_path: None,
            cache_server_addr: "127.0.0.1".to_owned(),
            cache_server_port: 0,
            cache_server_external_url: String::new(),
            cache_server_storage: StorageConfig::default(),
            cache_server_retention: CacheRetention::default(),
            runtime_auth_key: Vec::new(),
        }
    }
}

/// Runtime endpoints shared by every job.
#[derive(Debug, Clone)]
pub(crate) struct SharedRuntimeAccess {
    artifact_url: String,
    cache_url: String,
    auth_key: Vec<u8>,
}

impl SharedRuntimeAccess {
    /// Builds per-run access with a freshly signed runtime token.
    pub(crate) fn for_run(&self, run_id: &str, now_unix_ms: u64) -> RuntimeAccess {
        let numeric = run_id.parse::<i64>().unwrap_or(0);
        let now_unix = (now_unix_ms / 1000) as i64;
        let runtime_token =
            create_signed_authorization_token(&self.auth_key, numeric, numeric, numeric, now_unix);
        RuntimeAccess {
            artifact_url: self.artifact_url.clone(),
            cache_url: self.cache_url.clone(),
            runtime_token,
        }
    }
}

/// Running service handles owned by one scheduler instance.
pub(crate) struct RunningSharedServices {
    artifact: Option<ArtifactServer>,
    cache: Option<CacheServer>,
    pub access: Option<SharedRuntimeAccess>,
}

impl RunningSharedServices {
    /// Starts the configured artifact and cache servers.
    pub(crate) async fn start(config: &SharedServicesConfig) -> Result<Self, String> {
        let auth_key = if config.runtime_auth_key.is_empty() {
            new_auth_key().map_err(|error| error.to_string())?
        } else {
            config.runtime_auth_key.clone()
        };
        let mut services = Self {
            artifact: None,
            cache: None,
            access: None,
        };
        let mut artifact_url = String::new();
        let mut cache_url = String::new();

        if let Some(path) = &config.artifact_server_path {
            let server = ArtifactServer::start(ArtifactServerConfig {
                path: path.clone(),
                addr: config.artifact_server_addr.clone(),
                port: config.artifact_server_port.clone(),
                auth_key: auth_key.clone(),
                app_url: (!config.artifact_server_external_url.is_empty())
                    .then(|| config.artifact_server_external_url.clone()),
                storage: config.artifact_server_storage.clone(),
            })
            .await
            .map_err(|error| error.to_string())?;
            let base = if config.artifact_server_external_url.is_empty() {
                let addr = server.local_addr();
                format!("http://{addr}")
            } else {
                config
                    .artifact_server_external_url
                    .trim_end_matches('/')
                    .to_owned()
            };
            artifact_url = format!("{base}/");
            services.artifact = Some(server);
        }

        if let Some(path) = &config.cache_server_path {
            let server = start_cache_server(CacheServerConfig {
                dir: path.clone(),
                custom_external_url: config.cache_server_external_url.clone(),
                outbound_ip: config.cache_server_addr.clone(),
                port: config.cache_server_port,
                storage: config.cache_server_storage.clone(),
                retention: config.cache_server_retention.clone(),
            })
            .await
            .map_err(|error| error.to_string())?;
            cache_url = format!("{}/", server.external_url());
            services.cache = Some(server);
        }

        if !artifact_url.is_empty() || !cache_url.is_empty() {
            services.access = Some(SharedRuntimeAccess {
                artifact_url,
                cache_url,
                auth_key,
            });
        }
        Ok(services)
    }

    /// Stops every running service.
    pub(crate) async fn shutdown(mut self) {
        if let Some(mut cache) = self.cache.take() {
            let _ = cache.close().await;
        }
        if let Some(artifact) = self.artifact.take() {
            let _ = artifact.shutdown().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hosts_services_and_signs_per_run_runtime_access() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = SharedServicesConfig {
            artifact_server_path: Some(dir.path().join("artifacts")),
            artifact_server_addr: "127.0.0.1".to_owned(),
            artifact_server_port: "0".to_owned(),
            cache_server_path: Some(dir.path().join("cache")),
            cache_server_addr: "127.0.0.1".to_owned(),
            cache_server_port: 0,
            runtime_auth_key: b"fixed-test-key".to_vec(),
            ..SharedServicesConfig::default()
        };
        let services = RunningSharedServices::start(&config)
            .await
            .expect("start shared services");
        let access = services.access.as_ref().expect("runtime access");
        assert!(access.artifact_url.starts_with("http://127.0.0.1:"));
        assert!(access.cache_url.starts_with("http://127.0.0.1:"));
        let runtime = access.for_run("7", 1_700_000_000_000);
        assert!(!runtime.runtime_token.is_empty());
        let claims =
            act_artifacts::validate_token(&access.auth_key, &runtime.runtime_token, 1_700_000_000)
                .expect("token validates with shared key");
        assert_eq!(claims, 7);
        services.shutdown().await;
    }
}
