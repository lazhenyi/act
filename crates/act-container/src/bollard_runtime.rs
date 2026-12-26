//! `bollard` adapter implementing [`ContainerRuntime`] over Docker's HTTP API.
//!
//! Works with Docker and Podman's Docker-compatible socket. No `bollard`
//! type appears in the public API: errors are mapped to [`ContainerError`],
//! and request/response models are translated to [`crate::types`].

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use bollard::Docker;
use bollard::auth::DockerCredentials;
use bollard::container::LogOutput;
use bollard::errors::Error as BollardError;
use bollard::exec::{CreateExecOptions, StartExecOptions, StartExecResults};
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerSummary, ContainerSummaryStateEnum,
    DeviceMapping as BollardDeviceMapping, DeviceRequest as BollardDeviceRequest, EndpointSettings,
    HealthConfig, HealthStatusEnum, HostConfig, HostConfigCgroupnsModeEnum, HostConfigLogConfig,
    ImageInspect, MountType, NetworkingConfig, PortBinding as BollardPortBinding,
    RestartPolicy as BollardRestartPolicy, RestartPolicyNameEnum, SystemVersion,
};
use bollard::query_parameters::{
    BuildImageOptionsBuilder, CreateContainerOptions, CreateImageOptions,
    DownloadFromContainerOptions, InspectContainerOptions, InspectImageOptions,
    InspectNetworkOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions,
    LogsOptions, RemoveContainerOptions, RemoveImageOptions, RemoveVolumeOptions,
    StartContainerOptions, UploadToContainerOptions, WaitContainerOptions,
};
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::error::ContainerError;
use crate::image::{clean_image, is_unsupported_image_inspect_platform, load_docker_auth_config};
use crate::runtime::ContainerRuntime;
use crate::socket::{COMMON_SOCKET_LOCATIONS, get_socket_and_host};
use crate::types::{
    BuildImageRequest, ContainerId, ContainerInfo, ContainerSpec,
    ContainerSummary as DomainContainerSummary, DaemonInfo, ExecRequest, ExitCode, Health,
    HostInfo, ImageInfo, ImageRef, LogSinkRef, LogStream, LogsRequest, Mount, NetworkName,
    Platform, PullImageRequest, RemoveContainerRequest, RestartPolicyName, VolumeName,
};

/// Docker API version pinned for compatibility with Docker 25+ and Podman 5.
///
/// A fixed 1.44 keeps container, image, and exec endpoints available across
/// both backends, and platform-scoped inspect falls back when the daemon
/// predates API 1.49.
const CLIENT_API_VERSION: bollard::ClientVersion = bollard::ClientVersion {
    major_version: 1,
    minor_version: 44,
};

/// Default request timeout for [`BollardRuntime::from_environment`].
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// `bollard`-backed implementation of [`ContainerRuntime`].
#[derive(Debug, Clone)]
pub struct BollardRuntime {
    docker: Docker,
}

impl BollardRuntime {
    /// Connects to a daemon at `uri` with the given connection timeout.
    ///
    /// Supported schemes are `unix://`, `npipe://` (Windows), and `tcp://` /
    /// `http://`. The socket file for `unix://` must exist when connecting.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::InvalidArgument`] for unsupported or
    /// platform-mismatched URIs and [`ContainerError::Daemon`] when the
    /// transport cannot be constructed or the socket is missing.
    pub fn connect(uri: &str, timeout: Duration) -> Result<Self, ContainerError> {
        let timeout_secs = timeout.as_secs().max(1);
        let docker = if uri.starts_with("unix://") {
            #[cfg(unix)]
            {
                Docker::connect_with_unix(uri, timeout_secs, &CLIENT_API_VERSION)
            }
            #[cfg(not(unix))]
            {
                return Err(ContainerError::invalid_argument(format!(
                    "unix socket URI is not supported on this platform: {uri}"
                )));
            }
        } else if uri.starts_with("npipe://") {
            #[cfg(windows)]
            {
                Docker::connect_with_named_pipe(uri, timeout_secs, &CLIENT_API_VERSION)
            }
            #[cfg(not(windows))]
            {
                return Err(ContainerError::invalid_argument(format!(
                    "named pipe URI is only supported on Windows: {uri}"
                )));
            }
        } else if uri.starts_with("tcp://") || uri.starts_with("http://") {
            Docker::connect_with_http(uri, timeout_secs, &CLIENT_API_VERSION)
        } else {
            return Err(ContainerError::invalid_argument(format!(
                "unsupported container host URI: {uri}"
            )));
        }
        .map_err(|err| ContainerError::Daemon {
            operation: "connect",
            message: err.to_string(),
        })?;
        Ok(Self { docker })
    }

    /// Resolves the daemon URI from `DOCKER_HOST` or the common socket
    /// locations and connects with [`DEFAULT_TIMEOUT`].
    ///
    /// Socket mounting is skipped (`container_socket = "-"`).
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::InvalidArgument`] when no daemon URI can be
    /// discovered and [`ContainerError::Daemon`] when connecting fails.
    pub fn from_environment() -> Result<Self, ContainerError> {
        Self::from_environment_with(DEFAULT_TIMEOUT)
    }

    /// Like [`Self::from_environment`] with an explicit connection timeout.
    ///
    /// # Errors
    ///
    /// See [`Self::from_environment`].
    pub fn from_environment_with(timeout: Duration) -> Result<Self, ContainerError> {
        let env = |key: &str| std::env::var(key).ok();
        let exists = |path: &str| std::fs::symlink_metadata(path).is_ok();
        let resolved = get_socket_and_host("-", &env, &exists, COMMON_SOCKET_LOCATIONS)?;
        if resolved.host.is_empty() {
            return Err(ContainerError::invalid_argument(
                "no container daemon host could be discovered",
            ));
        }
        Self::connect(&resolved.host, timeout)
    }

    /// Fetches daemon information for `--bug-report`.
    ///
    /// Calls Docker's `/info` endpoint and flattens the fields act reports.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] when the daemon request fails.
    pub async fn host_info(&self) -> Result<HostInfo, ContainerError> {
        let info = self
            .docker
            .info()
            .await
            .map_err(|err| map_error("info", "daemon", "", err))?;
        Ok(HostInfo {
            server_version: info.server_version.unwrap_or_default(),
            default_runtime: info.default_runtime.unwrap_or_default(),
            cgroup_version: info
                .cgroup_version
                .map(|value| value.to_string())
                .unwrap_or_default(),
            cgroup_driver: info
                .cgroup_driver
                .map(|value| value.to_string())
                .unwrap_or_default(),
            storage_driver: info.driver.unwrap_or_default(),
            registry_uri: info.index_server_address.unwrap_or_default(),
            operating_system: info.operating_system.unwrap_or_default(),
            os_type: info.os_type.unwrap_or_default(),
            os_version: info.os_version.unwrap_or_default(),
            architecture: info.architecture.unwrap_or_default(),
            kernel_version: info.kernel_version.unwrap_or_default(),
            ncpus: info.ncpu.unwrap_or_default(),
            memory_total: info.mem_total.unwrap_or_default(),
            security_options: info.security_options.unwrap_or_default(),
        })
    }

    /// Resolves pull credentials for a docker config directory.
    ///
    /// Retained for S10 callers that need the same auth resolution as pulls.
    ///
    /// # Errors
    ///
    /// Propagates docker config parsing errors.
    pub fn docker_auth_for(
        &self,
        config_dir: &Path,
        image: &str,
    ) -> Result<Option<crate::types::RegistryAuth>, ContainerError> {
        let auth = load_docker_auth_config(config_dir, image)?;
        if auth.username.is_empty() && auth.password.is_empty() {
            Ok(None)
        } else {
            Ok(Some(auth))
        }
    }
}

fn map_error(
    operation: &'static str,
    resource: &'static str,
    name: &str,
    err: BollardError,
) -> ContainerError {
    match err {
        BollardError::DockerResponseServerError {
            status_code: 404, ..
        } => ContainerError::NotFound {
            resource,
            name: name.to_owned(),
        },
        other => ContainerError::Daemon {
            operation,
            message: other.to_string(),
        },
    }
}

fn is_not_found(err: &BollardError) -> bool {
    matches!(
        err,
        BollardError::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

fn is_user_defined_network(mode: &str) -> bool {
    !mode.is_empty()
        && !matches!(mode, "bridge" | "host" | "none" | "default")
        && !mode.starts_with("container:")
}

fn health_from_inspect(response: &ContainerInspectResponse) -> Health {
    // Treat absent or disabled health checks as healthy.
    let Some(config) = response.config.as_ref() else {
        return Health::Healthy;
    };
    let Some(healthcheck) = config.healthcheck.as_ref() else {
        return Health::Healthy;
    };
    let Some(state) = response.state.as_ref() else {
        return Health::Healthy;
    };
    let Some(health) = state.health.as_ref() else {
        return Health::Healthy;
    };
    if is_healthcheck_disabled(healthcheck) {
        return Health::Healthy;
    }
    match health.status {
        Some(HealthStatusEnum::STARTING) => Health::Starting,
        Some(HealthStatusEnum::HEALTHY) => Health::Healthy,
        Some(HealthStatusEnum::UNHEALTHY) => Health::Unhealthy,
        _ => Health::Unhealthy,
    }
}

fn is_healthcheck_disabled(healthcheck: &HealthConfig) -> bool {
    matches!(healthcheck.test.as_ref(), Some(test) if test.len() == 1 && test[0].eq_ignore_ascii_case("NONE"))
}

fn container_info_from_inspect(
    fallback_id: &ContainerId,
    response: ContainerInspectResponse,
) -> Result<ContainerInfo, ContainerError> {
    let id = match response.id.as_deref() {
        Some(id) if !id.is_empty() => ContainerId::new(id)?,
        _ => fallback_id.clone(),
    };
    let health = health_from_inspect(&response);
    let state = response.state;
    let config = response.config;
    let status = state
        .as_ref()
        .and_then(|s| s.status.as_ref())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let running = state.as_ref().and_then(|s| s.running).unwrap_or(false);
    let exit_code = state.as_ref().and_then(|s| s.exit_code);
    let (image, env, working_dir, labels) = match config {
        Some(config) => (
            config.image.unwrap_or_default(),
            config.env.unwrap_or_default(),
            config.working_dir,
            config.labels.unwrap_or_default().into_iter().collect(),
        ),
        None => (String::new(), Vec::new(), None, BTreeMap::new()),
    };
    Ok(ContainerInfo {
        id,
        name: response
            .name
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_owned(),
        image,
        state: status,
        running,
        exit_code,
        health,
        env,
        working_dir,
        labels,
    })
}

fn build_container_body(spec: &ContainerSpec) -> ContainerCreateBody {
    let mounts: Vec<bollard::models::Mount> = spec
        .mounts
        .iter()
        .map(|mount| match mount {
            Mount::Volume {
                source,
                target,
                read_only,
            } => bollard::models::Mount {
                target: Some(target.clone()),
                source: source.clone(),
                typ: Some(MountType::VOLUME),
                read_only: Some(*read_only),
                ..Default::default()
            },
            Mount::Bind {
                source,
                target,
                read_only,
            } => bollard::models::Mount {
                target: Some(target.clone()),
                source: Some(source.clone()),
                typ: Some(MountType::BIND),
                read_only: Some(*read_only),
                ..Default::default()
            },
            Mount::Tmpfs { target, options } => bollard::models::Mount {
                target: Some(target.clone()),
                typ: Some(MountType::TMPFS),
                tmpfs_options: options.as_ref().map(|opts| {
                    let mut tmpfs = bollard::models::MountTmpfsOptions::default();
                    if let Some(size) = opts.strip_prefix("size=")
                        && let Ok(bytes) = size.parse::<i64>()
                    {
                        tmpfs.size_bytes = Some(bytes);
                    }
                    tmpfs
                }),
                ..Default::default()
            },
        })
        .collect();

    let mut port_bindings: HashMap<String, Option<Vec<BollardPortBinding>>> = HashMap::new();
    for binding in &spec.port_bindings {
        port_bindings
            .entry(binding.container_port.clone())
            .or_default()
            .get_or_insert_with(Vec::new)
            .push(BollardPortBinding {
                host_ip: binding.host_ip.clone(),
                host_port: Some(binding.host_port.clone()),
            });
    }

    let devices: Vec<BollardDeviceMapping> = spec
        .devices
        .iter()
        .map(|device| BollardDeviceMapping {
            path_on_host: Some(device.path_on_host.clone()),
            path_in_container: (!device.path_in_container.is_empty())
                .then(|| device.path_in_container.clone()),
            cgroup_permissions: (!device.cgroup_permissions.is_empty())
                .then(|| device.cgroup_permissions.clone()),
        })
        .collect();
    let device_requests: Vec<BollardDeviceRequest> = spec
        .device_requests
        .iter()
        .map(|request| BollardDeviceRequest {
            driver: (!request.driver.is_empty()).then(|| request.driver.clone()),
            count: None,
            device_ids: (!request.device_ids.is_empty()).then(|| request.device_ids.clone()),
            capabilities: None,
            options: None,
        })
        .collect();
    let log_config = if spec.log_driver.is_some() || !spec.log_opts.is_empty() {
        Some(HostConfigLogConfig {
            typ: spec.log_driver.clone(),
            config: (!spec.log_opts.is_empty()).then(|| {
                spec.log_opts
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect()
            }),
        })
    } else {
        None
    };
    let storage_opt = (!spec.storage_opt.is_empty()).then(|| {
        spec.storage_opt
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    });
    let restart_policy = spec
        .restart_policy
        .as_ref()
        .map(|policy| BollardRestartPolicy {
            name: Some(match policy.name {
                RestartPolicyName::No => RestartPolicyNameEnum::NO,
                RestartPolicyName::OnFailure => RestartPolicyNameEnum::ON_FAILURE,
                RestartPolicyName::Always => RestartPolicyNameEnum::ALWAYS,
                RestartPolicyName::UnlessStopped => RestartPolicyNameEnum::UNLESS_STOPPED,
            }),
            maximum_retry_count: policy.maximum_retry_count,
        });

    let host_config = HostConfig {
        cap_add: (!spec.cap_add.is_empty()).then(|| spec.cap_add.clone()),
        cap_drop: (!spec.cap_drop.is_empty()).then(|| spec.cap_drop.clone()),
        binds: (!spec.binds.is_empty()).then(|| spec.binds.clone()),
        mounts: (!mounts.is_empty()).then_some(mounts),
        network_mode: spec.network_mode.clone(),
        privileged: spec.privileged.then_some(true),
        userns_mode: spec.userns_mode.clone(),
        port_bindings: (!port_bindings.is_empty()).then_some(port_bindings),
        pid_mode: spec.pid_mode.clone(),
        ipc_mode: spec.ipc_mode.clone(),
        uts_mode: spec.uts_mode.clone(),
        cgroupns_mode: spec.cgroupns_mode.as_deref().map(|mode| match mode {
            "host" => HostConfigCgroupnsModeEnum::HOST,
            "private" => HostConfigCgroupnsModeEnum::PRIVATE,
            _ => HostConfigCgroupnsModeEnum::EMPTY,
        }),
        cgroup_parent: spec.cgroup_parent.clone(),
        devices: (!devices.is_empty()).then_some(devices),
        device_cgroup_rules: (!spec.device_cgroup_rules.is_empty())
            .then(|| spec.device_cgroup_rules.clone()),
        device_requests: (!device_requests.is_empty()).then_some(device_requests),
        volumes_from: (!spec.volumes_from.is_empty()).then(|| spec.volumes_from.clone()),
        security_opt: (!spec.security_opt.is_empty()).then(|| spec.security_opt.clone()),
        masked_paths: spec.masked_paths.clone(),
        readonly_paths: spec.readonly_paths.clone(),
        storage_opt,
        log_config,
        memory: spec.memory_bytes,
        nano_cpus: spec.nano_cpus,
        readonly_rootfs: spec.readonly_rootfs.then_some(true),
        init: spec.init.then_some(true),
        restart_policy,
        ..Default::default()
    };

    let networking_config = spec
        .network_mode
        .as_deref()
        .filter(|mode| is_user_defined_network(mode) && *mode != "host")
        .filter(|_| !spec.network_aliases.is_empty())
        .map(|mode| NetworkingConfig {
            endpoints_config: Some(HashMap::from([(
                mode.to_owned(),
                EndpointSettings {
                    aliases: Some(spec.network_aliases.clone()),
                    ..Default::default()
                },
            )])),
        });

    ContainerCreateBody {
        healthcheck: spec.health_check.as_ref().map(|health| HealthConfig {
            test: Some(health.test.clone()),
            interval: health.interval_ns,
            timeout: health.timeout_ns,
            retries: health.retries,
            start_period: health.start_period_ns,
            start_interval: health.start_interval_ns,
        }),
        image: Some(spec.image.as_str().to_owned()),
        working_dir: spec.working_dir.clone(),
        env: (!spec.env.is_empty()).then(|| spec.env.clone()),
        exposed_ports: (!spec.exposed_ports.is_empty()).then(|| spec.exposed_ports.clone()),
        tty: Some(spec.tty),
        cmd: (!spec.cmd.is_empty()).then(|| spec.cmd.clone()),
        entrypoint: (!spec.entrypoint.is_empty()).then(|| spec.entrypoint.clone()),
        labels: (!spec.labels.is_empty()).then(|| {
            spec.labels
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        }),
        user: spec.user.clone(),
        hostname: spec.hostname.clone(),
        domainname: spec.domainname.clone(),
        stop_signal: spec.stop_signal.clone(),
        stop_timeout: spec.stop_timeout,
        host_config: Some(host_config),
        networking_config,
        ..Default::default()
    }
}

fn credentials_for(auth: Option<&crate::types::RegistryAuth>) -> Option<DockerCredentials> {
    auth.map(|auth| DockerCredentials {
        username: (!auth.username.is_empty()).then(|| auth.username.clone()),
        password: (!auth.password.is_empty()).then(|| auth.password.clone()),
        serveraddress: auth.server_address.clone(),
        ..Default::default()
    })
}

fn image_info_from_inspect(inspect: ImageInspect) -> ImageInfo {
    ImageInfo {
        id: inspect.id.unwrap_or_default(),
        os: inspect.os.unwrap_or_default(),
        arch: inspect.architecture.unwrap_or_default(),
        env: inspect
            .config
            .and_then(|config| config.env)
            .unwrap_or_default(),
        repo_tags: inspect.repo_tags.unwrap_or_default(),
    }
}

fn daemon_info_from_version(version: SystemVersion) -> DaemonInfo {
    DaemonInfo {
        version: version.version.unwrap_or_default(),
        api_version: version.api_version.unwrap_or_default(),
        os: version.os.unwrap_or_default(),
        arch: version.arch.unwrap_or_default(),
    }
}

#[async_trait]
impl ContainerRuntime for BollardRuntime {
    async fn ping(&self) -> Result<DaemonInfo, ContainerError> {
        self.docker
            .ping()
            .await
            .map_err(|err| map_error("ping", "daemon", "", err))?;
        let version = self
            .docker
            .version()
            .await
            .map_err(|err| map_error("version", "daemon", "", err))?;
        Ok(daemon_info_from_version(version))
    }

    async fn inspect_image(
        &self,
        image: &ImageRef,
        platform: Option<&Platform>,
    ) -> Result<Option<ImageInfo>, ContainerError> {
        let inspect = match platform {
            Some(platform) => {
                let options = InspectImageOptions {
                    manifests: false,
                    platform: Some(platform.to_string()),
                };
                match self
                    .docker
                    .inspect_image(image.as_str(), Some(options))
                    .await
                {
                    Ok(inspect) => inspect,
                    Err(err) if is_unsupported_image_inspect_platform(&err.to_string()) => self
                        .docker
                        .inspect_image(image.as_str(), None::<InspectImageOptions>)
                        .await
                        .map_err(|err| map_error("inspect image", "image", image.as_str(), err))?,
                    Err(err) if is_not_found(&err) => return Ok(None),
                    Err(err) => {
                        return Err(map_error("inspect image", "image", image.as_str(), err));
                    }
                }
            }
            None => match self
                .docker
                .inspect_image(image.as_str(), None::<InspectImageOptions>)
                .await
            {
                Ok(inspect) => inspect,
                Err(err) if is_not_found(&err) => return Ok(None),
                Err(err) => return Err(map_error("inspect image", "image", image.as_str(), err)),
            },
        };
        Ok(Some(image_info_from_inspect(inspect)))
    }

    async fn pull_image(&self, request: &PullImageRequest) -> Result<(), ContainerError> {
        let cleaned = clean_image(request.image.as_str());
        if cleaned.is_empty() {
            return Err(ContainerError::invalid_argument(format!(
                "invalid image reference: {}",
                request.image.as_str()
            )));
        }
        let options = CreateImageOptions {
            from_image: Some(cleaned.clone()),
            platform: request
                .platform
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            ..Default::default()
        };
        let credentials = credentials_for(request.auth.as_ref());
        let had_credentials = credentials.is_some();
        let mut stream = self
            .docker
            .create_image(Some(options.clone()), None, credentials);
        let mut failure: Option<BollardError> = None;
        while let Some(item) = stream.next().await {
            if let Err(err) = item {
                failure = Some(err);
                break;
            }
        }
        if let Some(err) = failure {
            let message = err.to_string();
            if had_credentials && message.contains("unauthorized") {
                let mut retry = self.docker.create_image(Some(options), None, None);
                while let Some(item) = retry.next().await {
                    item.map_err(|err| map_error("pull image", "image", &cleaned, err))?;
                }
                return Ok(());
            }
            return Err(map_error("pull image", "image", &cleaned, err));
        }
        Ok(())
    }

    async fn remove_image(
        &self,
        image: &ImageRef,
        force: bool,
        prune_children: bool,
    ) -> Result<bool, ContainerError> {
        let inspect = match self
            .docker
            .inspect_image(image.as_str(), None::<InspectImageOptions>)
            .await
        {
            Ok(inspect) => inspect,
            Err(err) if is_not_found(&err) => return Ok(false),
            Err(err) => return Err(map_error("inspect image", "image", image.as_str(), err)),
        };
        let target = inspect.id.unwrap_or_else(|| image.as_str().to_owned());
        let options = RemoveImageOptions {
            force,
            noprune: !prune_children,
            platforms: None,
        };
        self.docker
            .remove_image(&target, Some(options), None)
            .await
            .map_err(|err| map_error("remove image", "image", image.as_str(), err))?;
        Ok(true)
    }

    async fn build_image(&self, request: &BuildImageRequest) -> Result<(), ContainerError> {
        let platform_text = request.platform.as_ref().map(ToString::to_string);
        let mut builder = BuildImageOptionsBuilder::default();
        builder = builder
            .dockerfile(request.dockerfile.as_str())
            .t(request.tag.as_str())
            .rm(true);
        if let Some(platform) = platform_text.as_deref() {
            builder = builder.platform(platform);
        }
        let options = builder.build();
        let credentials = credentials_for(request.auth.as_ref())
            .map(|credentials| HashMap::from([(String::new(), credentials)]));
        let body = bollard::body_full(bytes::Bytes::from(request.context.clone()));
        let mut stream = self.docker.build_image(options, credentials, Some(body));
        while let Some(item) = stream.next().await {
            let info =
                item.map_err(|err| map_error("build image", "image", request.tag.as_str(), err))?;
            if let Some(detail) = info.error_detail {
                return Err(ContainerError::Daemon {
                    operation: "build image",
                    message: detail.message.unwrap_or_default(),
                });
            }
        }
        Ok(())
    }

    async fn create_container(&self, spec: &ContainerSpec) -> Result<ContainerId, ContainerError> {
        let options = CreateContainerOptions {
            name: spec.name.as_ref().map(|name| name.as_str().to_owned()),
            platform: spec
                .platform
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
        };
        let body = build_container_body(spec);
        let response = self
            .docker
            .create_container(Some(options), body)
            .await
            .map_err(|err| map_error("create container", "image", spec.image.as_str(), err))?;
        ContainerId::new(response.id)
    }

    async fn start_container(&self, id: &ContainerId) -> Result<(), ContainerError> {
        self.docker
            .start_container(id.as_str(), None::<StartContainerOptions>)
            .await
            .map_err(|err| map_error("start container", "container", id.as_str(), err))?;
        Ok(())
    }

    async fn inspect_container(&self, id: &ContainerId) -> Result<ContainerInfo, ContainerError> {
        let response = self
            .docker
            .inspect_container(id.as_str(), None::<InspectContainerOptions>)
            .await
            .map_err(|err| map_error("inspect container", "container", id.as_str(), err))?;
        container_info_from_inspect(id, response)
    }

    async fn wait_container(
        &self,
        id: &ContainerId,
        cancel: &CancellationToken,
    ) -> Result<ExitCode, ContainerError> {
        let options = WaitContainerOptions {
            condition: "not-running".to_owned(),
        };
        let mut stream = self.docker.wait_container(id.as_str(), Some(options));
        tokio::select! {
            _ = cancel.cancelled() => Err(ContainerError::Cancelled),
            item = stream.next() => {
                match item {
                    Some(Ok(response)) => Ok(ExitCode(response.status_code)),
                    Some(Err(BollardError::DockerContainerWaitError { code, .. })) => {
                        Ok(ExitCode(code))
                    }
                    Some(Err(err)) => {
                        Err(map_error("wait container", "container", id.as_str(), err))
                    }
                    None => Err(ContainerError::Daemon {
                        operation: "wait container",
                        message: "wait stream ended without a status".to_owned(),
                    }),
                }
            }
        }
    }

    async fn logs(
        &self,
        id: &ContainerId,
        options: &LogsRequest,
        sink: &LogSinkRef,
        cancel: &CancellationToken,
    ) -> Result<(), ContainerError> {
        let query = LogsOptions {
            follow: options.follow,
            stdout: options.stdout,
            stderr: options.stderr,
            timestamps: options.timestamps,
            tail: options.tail.clone().unwrap_or_else(|| "all".to_owned()),
            ..Default::default()
        };
        let mut stream = self.docker.logs(id.as_str(), Some(query));
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return Err(ContainerError::Cancelled),
                item = stream.next() => {
                    let Some(item) = item else { return Ok(()); };
                    let output = item.map_err(|err| map_error("container logs", "container", id.as_str(), err))?;
                    match output {
                        LogOutput::StdOut { message } => sink.write(LogStream::Stdout, &message),
                        LogOutput::StdErr { message } => sink.write(LogStream::Stderr, &message),
                        LogOutput::Console { message } => sink.write(LogStream::Stdout, &message),
                        LogOutput::StdIn { .. } => {}
                    }
                }
            }
        }
    }

    async fn copy_to_container(
        &self,
        id: &ContainerId,
        destination: &crate::types::ContainerPath,
        archive: &[u8],
    ) -> Result<(), ContainerError> {
        let options = UploadToContainerOptions {
            path: destination.as_str().to_owned(),
            no_overwrite_dir_non_dir: None,
            copy_uidgid: None,
        };
        let body = bollard::body_full(bytes::Bytes::copy_from_slice(archive));
        self.docker
            .upload_to_container(id.as_str(), Some(options), body)
            .await
            .map_err(|err| map_error("copy to container", "container", id.as_str(), err))
    }

    async fn copy_from_container(
        &self,
        id: &ContainerId,
        source: &crate::types::ContainerPath,
    ) -> Result<Vec<u8>, ContainerError> {
        let options = DownloadFromContainerOptions {
            path: source.as_str().to_owned(),
        };
        let mut stream = self
            .docker
            .download_from_container(id.as_str(), Some(options));
        let mut archive = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|err| map_error("copy from container", "container", id.as_str(), err))?;
            archive.extend_from_slice(&chunk);
        }
        Ok(archive)
    }

    async fn exec(
        &self,
        id: &ContainerId,
        request: &ExecRequest,
        sink: &LogSinkRef,
        cancel: &CancellationToken,
    ) -> Result<ExitCode, ContainerError> {
        let config = CreateExecOptions {
            attach_stdin: Some(false),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            tty: Some(request.tty),
            env: (!request.env.is_empty()).then(|| request.env.clone()),
            cmd: Some(request.command.clone()),
            user: request.user.clone(),
            working_dir: request.working_dir.clone(),
            ..Default::default()
        };
        let created = self
            .docker
            .create_exec(id.as_str(), config)
            .await
            .map_err(|err| map_error("create exec", "container", id.as_str(), err))?;
        let exec_id = created.id;
        let started = self
            .docker
            .start_exec(
                &exec_id,
                Some(StartExecOptions {
                    tty: request.tty,
                    detach: false,
                    output_capacity: None,
                }),
            )
            .await
            .map_err(|err| map_error("start exec", "container", id.as_str(), err))?;
        match started {
            StartExecResults::Attached { mut output, input } => {
                drop(input);
                loop {
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(ContainerError::Cancelled),
                        item = output.next() => {
                            let Some(item) = item else { break; };
                            let output = item.map_err(|err| map_error("exec output", "container", id.as_str(), err))?;
                            match output {
                                LogOutput::StdOut { message } => sink.write(LogStream::Stdout, &message),
                                LogOutput::StdErr { message } => sink.write(LogStream::Stderr, &message),
                                LogOutput::Console { message } => sink.write(LogStream::Stdout, &message),
                                LogOutput::StdIn { .. } => {}
                            }
                        }
                    }
                }
            }
            StartExecResults::Detached => loop {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(ContainerError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {
                        let inspected = self.docker.inspect_exec(&exec_id).await.map_err(|err| map_error("inspect exec", "container", id.as_str(), err))?;
                        if inspected.running == Some(false) {
                            return Ok(ExitCode(inspected.exit_code.unwrap_or(0)));
                        }
                    }
                }
            },
        }
        let inspected = self
            .docker
            .inspect_exec(&exec_id)
            .await
            .map_err(|err| map_error("inspect exec", "container", id.as_str(), err))?;
        Ok(ExitCode(inspected.exit_code.unwrap_or(0)))
    }

    async fn remove_container(
        &self,
        id: &ContainerId,
        request: &RemoveContainerRequest,
    ) -> Result<(), ContainerError> {
        let options = RemoveContainerOptions {
            v: request.remove_volumes,
            force: request.force,
            link: false,
        };
        match self
            .docker
            .remove_container(id.as_str(), Some(options))
            .await
        {
            Ok(()) => Ok(()),
            Err(err) if is_not_found(&err) => Ok(()),
            Err(err) => Err(map_error("remove container", "container", id.as_str(), err)),
        }
    }

    async fn list_containers(
        &self,
        all: bool,
    ) -> Result<Vec<DomainContainerSummary>, ContainerError> {
        let options = ListContainersOptions {
            all,
            ..Default::default()
        };
        let containers = self
            .docker
            .list_containers(Some(options))
            .await
            .map_err(|err| map_error("list containers", "container", "", err))?;
        let mut summaries = Vec::with_capacity(containers.len());
        for container in containers {
            let ContainerSummary {
                id,
                names,
                image,
                state,
                ..
            } = container;
            let id = ContainerId::new(id.unwrap_or_default())?;
            let state = state.map(container_state_string).unwrap_or_default();
            summaries.push(DomainContainerSummary {
                id,
                names: names.unwrap_or_default(),
                image: image.unwrap_or_default(),
                state,
            });
        }
        Ok(summaries)
    }

    async fn create_network(&self, name: &NetworkName) -> Result<(), ContainerError> {
        let networks = self
            .docker
            .list_networks(Some(ListNetworksOptions::default()))
            .await
            .map_err(|err| map_error("list networks", "network", name.as_str(), err))?;
        if networks
            .iter()
            .any(|network| network.name.as_deref() == Some(name.as_str()))
        {
            return Ok(());
        }
        let request = bollard::models::NetworkCreateRequest {
            name: name.as_str().to_owned(),
            driver: Some("bridge".to_owned()),
            scope: Some("local".to_owned()),
            ..Default::default()
        };
        self.docker
            .create_network(request)
            .await
            .map_err(|err| map_error("create network", "network", name.as_str(), err))?;
        Ok(())
    }

    async fn remove_network(&self, name: &NetworkName) -> Result<(), ContainerError> {
        let networks = self
            .docker
            .list_networks(Some(ListNetworksOptions::default()))
            .await
            .map_err(|err| map_error("list networks", "network", name.as_str(), err))?;
        for network in networks {
            if network.name.as_deref() != Some(name.as_str()) {
                continue;
            }
            let target = network
                .id
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| name.as_str().to_owned());
            let inspected = self
                .docker
                .inspect_network(&target, None::<InspectNetworkOptions>)
                .await
                .map_err(|err| map_error("inspect network", "network", name.as_str(), err))?;
            let has_containers = inspected
                .containers
                .as_ref()
                .is_some_and(|containers| !containers.is_empty());
            if !has_containers {
                // Removal failures are ignored so cleanup stays best-effort.
                let _ = self.docker.remove_network(&target).await;
            }
        }
        Ok(())
    }

    async fn remove_volume(&self, name: &VolumeName, force: bool) -> Result<(), ContainerError> {
        let list = self
            .docker
            .list_volumes(None::<ListVolumesOptions>)
            .await
            .map_err(|err| map_error("list volumes", "volume", name.as_str(), err))?;
        let exists = list
            .volumes
            .unwrap_or_default()
            .iter()
            .any(|volume| volume.name == name.as_str());
        if !exists {
            return Ok(());
        }
        match self
            .docker
            .remove_volume(name.as_str(), Some(RemoveVolumeOptions { force }))
            .await
        {
            Ok(()) => Ok(()),
            Err(err) if is_not_found(&err) => Ok(()),
            Err(err) => Err(map_error("remove volume", "volume", name.as_str(), err)),
        }
    }
}

/// Formats the state enum using Docker's lowercase state names.
fn container_state_string(state: ContainerSummaryStateEnum) -> String {
    match state {
        ContainerSummaryStateEnum::CREATED => "created",
        ContainerSummaryStateEnum::RUNNING => "running",
        ContainerSummaryStateEnum::PAUSED => "paused",
        ContainerSummaryStateEnum::RESTARTING => "restarting",
        ContainerSummaryStateEnum::EXITED => "exited",
        ContainerSummaryStateEnum::REMOVING => "removing",
        ContainerSummaryStateEnum::DEAD => "dead",
        ContainerSummaryStateEnum::EMPTY => "",
        ContainerSummaryStateEnum::STOPPING => "stopping",
        ContainerSummaryStateEnum::STOPPED => "stopped",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::{DeviceMapping, DeviceRequest};
    use crate::types::{RestartPolicyName, RestartPolicySpec};

    #[test]
    fn build_container_body_maps_all_supported_fields() {
        let mut spec = ContainerSpec::new(ImageRef::new("alpine:3").unwrap());
        spec.domainname = Some("example.com".into());
        spec.pid_mode = Some("host".into());
        spec.ipc_mode = Some("shareable".into());
        spec.uts_mode = Some("host".into());
        spec.cgroupns_mode = Some("host".into());
        spec.cgroup_parent = Some("/act".into());
        spec.devices = vec![DeviceMapping {
            path_on_host: "/dev/null".into(),
            path_in_container: "/dev/null".into(),
            cgroup_permissions: "r".into(),
        }];
        spec.device_cgroup_rules = vec!["c 1:3 rwm".into()];
        spec.device_requests = vec![DeviceRequest {
            driver: "cdi".into(),
            device_ids: vec!["vendor.com/class=name".into()],
        }];
        spec.volumes_from = vec!["data".into()];
        spec.security_opt = vec!["no-new-privileges".into()];
        spec.masked_paths = Some(vec!["/proc/kcore".into()]);
        spec.readonly_paths = Some(vec!["/proc/sys".into()]);
        spec.storage_opt = BTreeMap::from([("size".into(), "1G".into())]);
        spec.log_driver = Some("json-file".into());
        spec.log_opts = BTreeMap::from([("max-size".into(), "10m".into())]);
        spec.memory_bytes = Some(512 * 1024 * 1024);
        spec.nano_cpus = Some(1_500_000_000);
        spec.readonly_rootfs = true;
        spec.init = true;
        spec.stop_signal = Some("SIGKILL".into());
        spec.stop_timeout = Some(15);
        spec.restart_policy = Some(RestartPolicySpec {
            name: RestartPolicyName::OnFailure,
            maximum_retry_count: Some(3),
        });

        let body = build_container_body(&spec);
        assert_eq!(body.domainname.as_deref(), Some("example.com"));
        assert_eq!(body.stop_signal.as_deref(), Some("SIGKILL"));
        assert_eq!(body.stop_timeout, Some(15));
        let host = body.host_config.expect("host config");
        assert_eq!(host.pid_mode.as_deref(), Some("host"));
        assert_eq!(host.ipc_mode.as_deref(), Some("shareable"));
        assert_eq!(host.uts_mode.as_deref(), Some("host"));
        assert_eq!(host.cgroupns_mode, Some(HostConfigCgroupnsModeEnum::HOST));
        assert_eq!(host.cgroup_parent.as_deref(), Some("/act"));
        let devices = host.devices.expect("devices");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].path_on_host.as_deref(), Some("/dev/null"));
        assert_eq!(devices[0].path_in_container.as_deref(), Some("/dev/null"));
        assert_eq!(devices[0].cgroup_permissions.as_deref(), Some("r"));
        assert_eq!(host.device_cgroup_rules, Some(vec!["c 1:3 rwm".to_owned()]));
        let requests = host.device_requests.expect("device requests");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].driver.as_deref(), Some("cdi"));
        assert_eq!(
            requests[0].device_ids,
            Some(vec!["vendor.com/class=name".to_owned()])
        );
        assert_eq!(host.volumes_from, Some(vec!["data".to_owned()]));
        assert_eq!(
            host.security_opt,
            Some(vec!["no-new-privileges".to_owned()])
        );
        assert_eq!(host.masked_paths, Some(vec!["/proc/kcore".to_owned()]));
        assert_eq!(host.readonly_paths, Some(vec!["/proc/sys".to_owned()]));
        let storage = host.storage_opt.expect("storage opt");
        assert_eq!(storage.get("size").map(String::as_str), Some("1G"));
        let log = host.log_config.expect("log config");
        assert_eq!(log.typ.as_deref(), Some("json-file"));
        assert_eq!(
            log.config
                .as_ref()
                .and_then(|config| config.get("max-size"))
                .map(String::as_str),
            Some("10m")
        );
        assert_eq!(host.memory, Some(512 * 1024 * 1024));
        assert_eq!(host.nano_cpus, Some(1_500_000_000));
        assert_eq!(host.readonly_rootfs, Some(true));
        assert_eq!(host.init, Some(true));
        let restart = host.restart_policy.expect("restart policy");
        assert_eq!(restart.name, Some(RestartPolicyNameEnum::ON_FAILURE));
        assert_eq!(restart.maximum_retry_count, Some(3));
    }

    #[test]
    fn build_container_body_omits_unset_optional_fields() {
        let spec = ContainerSpec::new(ImageRef::new("alpine:3").unwrap());
        let body = build_container_body(&spec);
        let host = body.host_config.expect("host config");
        assert!(host.devices.is_none());
        assert!(host.device_requests.is_none());
        assert!(host.device_cgroup_rules.is_none());
        assert!(host.storage_opt.is_none());
        assert!(host.log_config.is_none());
        assert!(host.restart_policy.is_none());
        assert!(host.readonly_rootfs.is_none());
        assert!(host.init.is_none());
        assert!(body.domainname.is_none());
        assert!(body.stop_signal.is_none());
        assert!(body.stop_timeout.is_none());
    }
}
