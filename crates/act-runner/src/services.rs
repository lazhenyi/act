//! Artifact and cache service lifecycle around a plan execution.
//!
//! The artifact server starts when `ArtifactServerPath` is non-empty, the
//! cache server starts unless `NoCacheServer` is set or `ACTIONS_CACHE_URL` is
//! already provided, and both stop when the plan finishes (success, failure,
//! or cancellation). Empty cache flags are passed through so the cache server
//! resolves its defaults (`<home>/.cache/actcache` and the outbound IP).
//! Dry runs start neither service. When the cache server starts, its
//! `<external URL>/` is injected as `ACTIONS_CACHE_URL` for jobs.

use std::path::PathBuf;

use act_artifacts::{
    ArtifactServer, ArtifactServerConfig, CacheServer, CacheServerConfig, start_cache_server,
};

use crate::context::Config;
use crate::error::RunnerError;

/// Handles to services started for one top-level plan execution.
#[derive(Debug)]
pub(crate) struct RunningServices {
    artifact: Option<ArtifactServer>,
    cache: Option<CacheServer>,
}

impl RunningServices {
    /// Starts the configured services and returns the cache URL to inject.
    pub(crate) async fn start(config: &Config) -> Result<(Self, Option<String>), RunnerError> {
        let mut services = Self {
            artifact: None,
            cache: None,
        };
        if config.dryrun {
            return Ok((services, None));
        }
        if !config.artifact_server_path.is_empty() {
            let server = ArtifactServer::start(ArtifactServerConfig {
                path: PathBuf::from(&config.artifact_server_path),
                addr: config.artifact_server_addr.clone(),
                port: config.artifact_server_port.clone(),
                auth_key: config.artifact_server_auth_key.clone(),
                app_url: (!config.artifact_server_external_url.is_empty())
                    .then(|| config.artifact_server_external_url.clone()),
                storage: config.artifact_server_storage.clone(),
            })
            .await
            .map_err(|error| RunnerError::Message {
                message: error.to_string(),
            })?;
            services.artifact = Some(server);
        }
        let cache_url_present = config
            .env
            .get("ACTIONS_CACHE_URL")
            .is_some_and(|value| !value.is_empty());
        if !config.no_cache_server && !cache_url_present {
            let server = start_cache_server(CacheServerConfig {
                dir: PathBuf::from(&config.cache_server_path),
                custom_external_url: config.cache_server_external_url.clone(),
                outbound_ip: config.cache_server_addr.clone(),
                port: config.cache_server_port,
                storage: config.cache_server_storage.clone(),
                retention: config.cache_server_retention.clone(),
            })
            .await
            .map_err(|error| RunnerError::Message {
                message: error.to_string(),
            })?;
            let url = format!("{}/", server.external_url());
            services.cache = Some(server);
            return Ok((services, Some(url)));
        }
        Ok((services, None))
    }

    /// Stops every running service, ignoring shutdown errors.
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
    use std::time::Duration;

    use tokio::net::TcpListener;

    use super::*;

    fn service_config(dir: &std::path::Path) -> Config {
        Config {
            artifact_server_path: dir.join("artifacts").to_string_lossy().into_owned(),
            artifact_server_addr: "127.0.0.1".to_owned(),
            artifact_server_port: "0".to_owned(),
            artifact_server_auth_key: b"key".to_vec(),
            cache_server_path: dir.join("cache").to_string_lossy().into_owned(),
            cache_server_addr: "127.0.0.1".to_owned(),
            cache_server_port: 0,
            ..Config::default()
        }
    }

    async fn assert_closed(port: u16) {
        for _ in 0..50 {
            if TcpListener::bind(("127.0.0.1", port)).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("port {port} was not released after shutdown");
    }

    #[tokio::test]
    async fn starts_both_services_and_stops_them() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = service_config(dir.path());
        let (services, cache_url) = RunningServices::start(&config).await.expect("start");
        let artifact = services.artifact.as_ref().expect("artifact server");
        let cache = services.cache.as_ref().expect("cache server");
        let artifact_port = artifact.local_addr().port();
        let cache_port = cache.actual_port();
        assert_ne!(artifact_port, 0);
        assert_ne!(cache_port, 0);
        assert_eq!(
            cache_url.as_deref(),
            Some(format!("{}/", cache.external_url()).as_str())
        );
        services.shutdown().await;
        assert_closed(artifact_port).await;
        assert_closed(cache_port).await;
    }

    #[tokio::test]
    async fn dry_run_does_not_start_services() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config {
            dryrun: true,
            ..service_config(dir.path())
        };
        let (services, cache_url) = RunningServices::start(&config).await.expect("start");
        assert!(services.artifact.is_none());
        assert!(services.cache.is_none());
        assert!(cache_url.is_none());
    }

    #[tokio::test]
    async fn overrides_are_honored_and_empty_cache_url_still_starts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config {
            env: std::collections::BTreeMap::from([(
                "ACTIONS_CACHE_URL".to_owned(),
                "http://cache.example.com/".to_owned(),
            )]),
            ..service_config(dir.path())
        };
        let (services, cache_url) = RunningServices::start(&config).await.expect("start");
        assert!(services.artifact.is_some());
        assert!(services.cache.is_none());
        assert!(cache_url.is_none());
        services.shutdown().await;

        // An empty ACTIONS_CACHE_URL is treated as unset.
        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config {
            env: std::collections::BTreeMap::from([(
                "ACTIONS_CACHE_URL".to_owned(),
                String::new(),
            )]),
            ..service_config(dir.path())
        };
        let (services, cache_url) = RunningServices::start(&config).await.expect("start");
        assert!(services.cache.is_some());
        assert!(cache_url.is_some());
        services.shutdown().await;

        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config {
            no_cache_server: true,
            ..service_config(dir.path())
        };
        let (services, cache_url) = RunningServices::start(&config).await.expect("start");
        assert!(services.cache.is_none());
        assert!(cache_url.is_none());
        services.shutdown().await;
    }

    #[tokio::test]
    async fn invalid_artifact_port_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config {
            artifact_server_port: "nope".to_owned(),
            ..service_config(dir.path())
        };
        let error = RunningServices::start(&config)
            .await
            .expect_err("invalid port");
        assert!(error.to_string().contains("invalid port"));
    }
}
