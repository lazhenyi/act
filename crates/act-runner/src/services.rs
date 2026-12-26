//! Artifact and cache service lifecycle around a plan execution.
//!
//! The artifact server starts when `ArtifactServerPath` is non-empty, the
//! cache server starts unless `NoCacheServer` is set or `ACTIONS_CACHE_URL` is
//! already provided, and both stop when the plan finishes (success, failure,
//! or cancellation). Empty cache flags are passed through so the cache server
//! resolves its defaults (`<home>/.cache/actcache` and the outbound IP).
//! Dry runs start neither service and emit no lifecycle events. When the cache
//! server starts, its `<external URL>/` is injected as `ACTIONS_CACHE_URL` for
//! jobs.

use std::collections::BTreeMap;
use std::path::PathBuf;

use act_artifacts::{
    ArtifactServer, ArtifactServerConfig, CacheServer, CacheServerConfig, start_cache_server,
};
use act_core::logging::LogLevel;
use serde_json::{Value, json};

use crate::context::Config;
use crate::error::RunnerError;
use crate::log::RunLogger;

#[derive(Debug, Clone)]
struct ServiceInfo {
    service: &'static str,
    address: String,
    port: u16,
    url: String,
    path: String,
    mode: String,
    backend: String,
}

impl ServiceInfo {
    fn fields(&self, event: &str, action: &str) -> BTreeMap<String, Value> {
        BTreeMap::from([
            ("event".to_owned(), json!(event)),
            ("action".to_owned(), json!(action)),
            ("service".to_owned(), json!(self.service)),
            ("address".to_owned(), json!(self.address)),
            ("port".to_owned(), json!(self.port)),
            ("url".to_owned(), json!(self.url)),
            ("path".to_owned(), json!(self.path)),
            ("mode".to_owned(), json!(self.mode)),
            ("backend".to_owned(), json!(self.backend)),
        ])
    }
}

fn emit_service_event(
    logger: &RunLogger,
    level: LogLevel,
    message: &str,
    mut fields: BTreeMap<String, Value>,
) {
    if !logger.has_sink() {
        return;
    }
    if let Some(error) = fields.remove("error")
        && !error.is_null()
        && !error.as_str().is_some_and(str::is_empty)
    {
        fields.insert("error".to_owned(), error);
    }
    logger.emit_with_extra(level, message, fields);
}

/// Handles to services started for one top-level plan execution.
#[derive(Debug)]
pub(crate) struct RunningServices {
    artifact: Option<ArtifactServer>,
    artifact_info: Option<ServiceInfo>,
    cache: Option<CacheServer>,
    cache_info: Option<ServiceInfo>,
}

impl RunningServices {
    /// Starts the configured services, emitting structured start events when
    /// the logger has an event sink, and returns the cache URL to inject.
    pub(crate) async fn start_with_logger(
        config: &Config,
        logger: &RunLogger,
    ) -> Result<(Self, Option<String>), RunnerError> {
        let mut services = Self {
            artifact: None,
            artifact_info: None,
            cache: None,
            cache_info: None,
        };
        if config.dryrun {
            return Ok((services, None));
        }
        if !config.artifact_server_path.is_empty() {
            let path = PathBuf::from(&config.artifact_server_path);
            let started = ArtifactServer::start(ArtifactServerConfig {
                path: path.clone(),
                addr: config.artifact_server_addr.clone(),
                port: config.artifact_server_port.clone(),
                auth_key: config.artifact_server_auth_key.clone(),
                app_url: (!config.artifact_server_external_url.is_empty())
                    .then(|| config.artifact_server_external_url.clone()),
                storage: config.artifact_server_storage.clone(),
            })
            .await;
            let server = match started {
                Ok(server) => server,
                Err(error) => {
                    let message = error.to_string();
                    let mut fields = BTreeMap::from([
                        ("event".to_owned(), json!("service_start_failed")),
                        ("action".to_owned(), json!("start")),
                        ("service".to_owned(), json!("artifact")),
                        ("address".to_owned(), json!(config.artifact_server_addr)),
                        (
                            "port".to_owned(),
                            config
                                .artifact_server_port
                                .parse::<u16>()
                                .map_or(Value::Null, |port| json!(port)),
                        ),
                        ("path".to_owned(), json!(config.artifact_server_path)),
                        (
                            "mode".to_owned(),
                            json!(config.artifact_server_storage.mode.as_str()),
                        ),
                        (
                            "backend".to_owned(),
                            json!(config.artifact_server_storage.backend.as_str()),
                        ),
                        ("error".to_owned(), json!(message)),
                    ]);
                    if fields.get("port").is_some_and(Value::is_null) {
                        fields.remove("port");
                    }
                    emit_service_event(
                        logger,
                        LogLevel::Error,
                        "artifact server failed to start",
                        fields,
                    );
                    return Err(RunnerError::Message { message });
                }
            };
            let local_addr = server.local_addr();
            let url = if config.artifact_server_external_url.is_empty() {
                format!("http://{local_addr}/")
            } else {
                format!(
                    "{}/",
                    config.artifact_server_external_url.trim_end_matches('/')
                )
            };
            let info = ServiceInfo {
                service: "artifact",
                address: local_addr.ip().to_string(),
                port: local_addr.port(),
                url,
                path: config.artifact_server_path.clone(),
                mode: config.artifact_server_storage.mode.as_str().to_owned(),
                backend: config.artifact_server_storage.backend.as_str().to_owned(),
            };
            emit_service_event(
                logger,
                LogLevel::Info,
                "artifact server started",
                info.fields("service_start", "start"),
            );
            services.artifact = Some(server);
            services.artifact_info = Some(info);
        }
        let cache_url_present = config
            .env
            .get("ACTIONS_CACHE_URL")
            .is_some_and(|value| !value.is_empty());
        if !config.no_cache_server && !cache_url_present {
            let started = start_cache_server(CacheServerConfig {
                dir: PathBuf::from(&config.cache_server_path),
                custom_external_url: config.cache_server_external_url.clone(),
                outbound_ip: config.cache_server_addr.clone(),
                port: config.cache_server_port,
                storage: config.cache_server_storage.clone(),
                retention: config.cache_server_retention.clone(),
            })
            .await;
            let server = match started {
                Ok(server) => server,
                Err(error) => {
                    let message = error.to_string();
                    let fields = BTreeMap::from([
                        ("event".to_owned(), json!("service_start_failed")),
                        ("action".to_owned(), json!("start")),
                        ("service".to_owned(), json!("cache")),
                        ("address".to_owned(), json!(config.cache_server_addr)),
                        ("port".to_owned(), json!(config.cache_server_port)),
                        ("path".to_owned(), json!(config.cache_server_path)),
                        (
                            "mode".to_owned(),
                            json!(config.cache_server_storage.mode.as_str()),
                        ),
                        (
                            "backend".to_owned(),
                            json!(config.cache_server_storage.backend.as_str()),
                        ),
                        ("error".to_owned(), json!(message)),
                    ]);
                    emit_service_event(
                        logger,
                        LogLevel::Error,
                        "cache server failed to start",
                        fields,
                    );
                    return Err(RunnerError::Message { message });
                }
            };
            let local_addr = server.local_addr();
            let url = if config.cache_server_external_url.is_empty() {
                format!("http://{local_addr}/")
            } else {
                format!(
                    "{}/",
                    config.cache_server_external_url.trim_end_matches('/')
                )
            };
            let info = ServiceInfo {
                service: "cache",
                address: local_addr.ip().to_string(),
                port: local_addr.port(),
                url,
                path: config.cache_server_path.clone(),
                mode: config.cache_server_storage.mode.as_str().to_owned(),
                backend: config.cache_server_storage.backend.as_str().to_owned(),
            };
            emit_service_event(
                logger,
                LogLevel::Info,
                "cache server started",
                info.fields("service_start", "start"),
            );
            let cache_url = format!("{}/", server.external_url());
            services.cache = Some(server);
            services.cache_info = Some(info);
            return Ok((services, Some(cache_url)));
        }
        Ok((services, None))
    }

    /// Stops every running service, emitting structured stop events when the
    /// logger has an event sink.
    pub(crate) async fn shutdown_with_logger(mut self, logger: &RunLogger) {
        if let Some(mut cache) = self.cache.take() {
            let result = cache.close().await;
            if let Some(info) = self.cache_info.take() {
                let mut fields = info.fields("service_stop", "stop");
                fields.insert("reason".to_owned(), json!("shutdown"));
                match result {
                    Ok(()) => {
                        emit_service_event(logger, LogLevel::Info, "cache server stopped", fields)
                    }
                    Err(error) => {
                        fields.insert("error".to_owned(), json!(error.to_string()));
                        emit_service_event(
                            logger,
                            LogLevel::Error,
                            "cache server stopped with error",
                            fields,
                        );
                    }
                }
            }
        }
        if let Some(artifact) = self.artifact.take() {
            let result = artifact.shutdown().await;
            if let Some(info) = self.artifact_info.take() {
                let mut fields = info.fields("service_stop", "stop");
                fields.insert("reason".to_owned(), json!("shutdown"));
                match result {
                    Ok(()) => emit_service_event(
                        logger,
                        LogLevel::Info,
                        "artifact server stopped",
                        fields,
                    ),
                    Err(error) => {
                        fields.insert("error".to_owned(), json!(error.to_string()));
                        emit_service_event(
                            logger,
                            LogLevel::Error,
                            "artifact server stopped with error",
                            fields,
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use act_core::logging::{EventSink, LogEvent};
    use tokio::net::TcpListener;

    use super::*;

    #[derive(Default)]
    struct RecordingSink {
        events: Mutex<Vec<LogEvent>>,
    }

    impl EventSink for RecordingSink {
        fn emit(&self, event: &LogEvent) {
            self.events.lock().expect("lock").push(event.clone());
        }
    }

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
        let (services, cache_url) =
            RunningServices::start_with_logger(&config, &RunLogger::default())
                .await
                .expect("start");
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
        services.shutdown_with_logger(&RunLogger::default()).await;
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
        let (services, cache_url) =
            RunningServices::start_with_logger(&config, &RunLogger::default())
                .await
                .expect("start");
        assert!(services.artifact.is_none());
        assert!(services.cache.is_none());
        assert!(cache_url.is_none());
    }

    #[tokio::test]
    async fn lifecycle_events_include_structured_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = service_config(dir.path());
        let sink = Arc::new(RecordingSink::default());
        let logger = RunLogger::new(Some(sink.clone()));
        let (services, cache_url) = RunningServices::start_with_logger(&config, &logger)
            .await
            .expect("start");
        assert!(cache_url.is_some());
        let cache_token = services
            .cache
            .as_ref()
            .expect("cache")
            .external_url()
            .rsplit('/')
            .next()
            .expect("token")
            .to_owned();
        let artifact_port = services
            .artifact
            .as_ref()
            .expect("artifact")
            .local_addr()
            .port();
        let cache_port = services.cache.as_ref().expect("cache").actual_port();
        {
            let events = sink.events.lock().expect("lock");
            assert_eq!(events.len(), 2, "{events:?}");
            let artifact = events
                .iter()
                .find(|event| event.extra.get("service") == Some(&json!("artifact")))
                .expect("artifact event");
            assert_eq!(artifact.level, LogLevel::Info);
            assert!(artifact.message.contains("artifact") && artifact.message.contains("started"));
            assert_eq!(artifact.extra.get("event"), Some(&json!("service_start")));
            assert_eq!(artifact.extra.get("action"), Some(&json!("start")));
            assert_eq!(artifact.extra.get("port"), Some(&json!(artifact_port)));
            assert_eq!(
                artifact.extra.get("path"),
                Some(&json!(config.artifact_server_path))
            );
            assert_eq!(artifact.extra.get("mode"), Some(&json!("auto")));
            assert!(artifact.extra.contains_key("url"));
            let cache = events
                .iter()
                .find(|event| event.extra.get("service") == Some(&json!("cache")))
                .expect("cache event");
            assert!(cache.message.contains("cache") && cache.message.contains("started"));
            assert_eq!(cache.extra.get("event"), Some(&json!("service_start")));
            assert_eq!(cache.extra.get("port"), Some(&json!(cache_port)));
            assert_eq!(
                cache.extra.get("path"),
                Some(&json!(config.cache_server_path))
            );
            assert_eq!(cache.extra.get("mode"), Some(&json!("auto")));
            let serialized = events
                .iter()
                .flat_map(|event| event.extra.values().map(Value::to_string))
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                !serialized.contains(&cache_token),
                "cache token must not leak into lifecycle events"
            );
        }
        services.shutdown_with_logger(&logger).await;
        let events = sink.events.lock().expect("lock");
        assert_eq!(events.len(), 4, "{events:?}");
        for service in ["artifact", "cache"] {
            let stop = events
                .iter()
                .find(|event| {
                    event.extra.get("service") == Some(&json!(service))
                        && event.extra.get("event") == Some(&json!("service_stop"))
                })
                .expect("stop event");
            assert_eq!(stop.level, LogLevel::Info);
            assert!(stop.message.contains(service) && stop.message.contains("stopped"));
            assert_eq!(stop.extra.get("action"), Some(&json!("stop")));
            assert_eq!(stop.extra.get("reason"), Some(&json!("shutdown")));
            assert!(!stop.extra.contains_key("error"));
        }
    }

    #[tokio::test]
    async fn dry_run_emits_no_lifecycle_events() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config {
            dryrun: true,
            ..service_config(dir.path())
        };
        let sink = Arc::new(RecordingSink::default());
        let logger = RunLogger::new(Some(sink.clone()));
        let (services, cache_url) = RunningServices::start_with_logger(&config, &logger)
            .await
            .expect("start");
        assert!(cache_url.is_none());
        services.shutdown_with_logger(&logger).await;
        assert!(sink.events.lock().expect("lock").is_empty());
    }

    #[tokio::test]
    async fn start_failure_emits_structured_error_event() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config {
            artifact_server_port: "nope".to_owned(),
            ..service_config(dir.path())
        };
        let sink = Arc::new(RecordingSink::default());
        let logger = RunLogger::new(Some(sink.clone()));
        let error = RunningServices::start_with_logger(&config, &logger)
            .await
            .expect_err("invalid port");
        assert!(error.to_string().contains("invalid port"));
        let events = sink.events.lock().expect("lock");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].level, LogLevel::Error);
        assert_eq!(
            events[0].extra.get("event"),
            Some(&json!("service_start_failed"))
        );
        assert_eq!(events[0].extra.get("service"), Some(&json!("artifact")));
        assert!(events[0].extra.contains_key("error"));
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
        let (services, cache_url) =
            RunningServices::start_with_logger(&config, &RunLogger::default())
                .await
                .expect("start");
        assert!(services.artifact.is_some());
        assert!(services.cache.is_none());
        assert!(cache_url.is_none());
        services.shutdown_with_logger(&RunLogger::default()).await;

        // An empty ACTIONS_CACHE_URL is treated as unset.
        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config {
            env: std::collections::BTreeMap::from([(
                "ACTIONS_CACHE_URL".to_owned(),
                String::new(),
            )]),
            ..service_config(dir.path())
        };
        let (services, cache_url) =
            RunningServices::start_with_logger(&config, &RunLogger::default())
                .await
                .expect("start");
        assert!(services.cache.is_some());
        assert!(cache_url.is_some());
        services.shutdown_with_logger(&RunLogger::default()).await;

        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config {
            no_cache_server: true,
            ..service_config(dir.path())
        };
        let (services, cache_url) =
            RunningServices::start_with_logger(&config, &RunLogger::default())
                .await
                .expect("start");
        assert!(services.cache.is_none());
        assert!(cache_url.is_none());
        services.shutdown_with_logger(&RunLogger::default()).await;
    }

    #[tokio::test]
    async fn invalid_artifact_port_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = Config {
            artifact_server_port: "nope".to_owned(),
            ..service_config(dir.path())
        };
        let error = RunningServices::start_with_logger(&config, &RunLogger::default())
            .await
            .expect_err("invalid port");
        assert!(error.to_string().contains("invalid port"));
    }
}
