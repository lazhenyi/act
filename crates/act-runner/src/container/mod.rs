//! Container job and service-container lifecycle and configuration helpers.
//!
//! Daemon access goes through [`act_container::ContainerRuntime`]; this module
//! decides *what* to run and *how* to translate runner defaults.
//!
//! The Linux container environment constants are fixed: the act path is
//! `/var/run/act`, the workspace is the host workdir translated to a Linux
//! path, and `RUNNER_*` values use the defaults below.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use act_container::options::{
    ContainerOptionMerge, HostConfigPatch, MountSpec as OptionMountSpec, merge_container_options,
};
use act_container::{
    ContainerError, ContainerId, ContainerName, ContainerPath, ContainerRuntime, ContainerSpec,
    EnsureImageRequest, FileEntry, Health, HealthCheckSpec, ImageRef, LogStream, Mount,
    NetworkName, Platform, PortBinding, RegistryAuth, RemoveContainerRequest, VolumeName, log_sink,
};
use act_workflow::workflow::ContainerSpec as WorkflowContainerSpec;
use act_workflow::workflow::Job;

use crate::context::{Config, RunContext, create_container_name};
use crate::error::RunnerError;
use crate::expression::ExpressionEvaluator;
use crate::log::RunLogger;

// --- Linux container environment extensions ---

/// Act's runner files directory inside Linux containers.
pub const CONTAINER_ACT_PATH: &str = "/var/run/act";

/// Default path used when a container image exposes no `PATH` variable.
pub const DEFAULT_CONTAINER_PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Default daemon socket path used when no socket is configured.
pub const DEFAULT_DOCKER_SOCKET: &str = "/var/run/docker.sock";

const RUNNER_TOOL_CACHE: &str = "/opt/hostedtoolcache";
const RUNNER_TEMP: &str = "/tmp";
const SERVICE_HEALTH_TIMEOUT: Duration = Duration::from_secs(5 * 60);

mod options;
mod paths;
mod ports;
mod services;

#[cfg(test)]
mod tests;

pub(crate) use options::{apply_container_options, container_options_restricted};
use paths::is_abs_host_path;
use ports::expand_exposed_ports;
use services::chown_if_non_root;

pub use paths::{
    get_binds_and_mounts, get_docker_daemon_socket_mount_path, get_service_binds_and_mounts,
    job_container_network_mode, parse_container_platform, resolve_network_name, to_container_path,
};
pub use ports::parse_port_specs;
pub use services::start_job_container;
pub(crate) use services::{log_create_or_run, log_pull, pull_auth};

// --- environment state and lifecycle ---

#[derive(Debug, Clone)]
struct ServiceContainer {
    id: Option<ContainerId>,
}

/// Container-mode environment for one job.
///
/// Owns the job container and service container identifiers plus the network
/// created for services, and forwards copy/exec operations to the runtime.
/// Dry-run environments carry no ids and skip all daemon operations.
#[derive(Clone)]
pub struct ContainerEnvironment {
    runtime: Option<Arc<dyn ContainerRuntime>>,
    job_container_id: Option<ContainerId>,
    job_container_name: ContainerName,
    workspace: String,
    act_path: String,
    image: ImageRef,
    platform: Option<Platform>,
    image_path: String,
    arch: String,
    service_containers: Vec<ServiceContainer>,
    network_name: String,
    create_and_delete_network: bool,
    dryrun: bool,
    node_tool_full_path: String,
}

impl ContainerEnvironment {
    /// Returns the act runner-files directory inside the container.
    #[must_use]
    pub fn act_path(&self) -> &str {
        &self.act_path
    }

    /// Returns the working directory inside the container.
    #[must_use]
    pub fn workspace(&self) -> &str {
        &self.workspace
    }

    /// Returns the job container identifier, if a container exists.
    #[must_use]
    pub fn job_container_id(&self) -> Option<&ContainerId> {
        self.job_container_id.as_ref()
    }

    /// Reports whether this environment is a dry-run placeholder.
    #[must_use]
    pub fn is_dry_run(&self) -> bool {
        self.dryrun
    }

    /// Returns the container `PATH` value resolved from the job image.
    #[must_use]
    pub fn image_path(&self) -> &str {
        &self.image_path
    }

    /// Returns the resolved `node` executable path inside the job container.
    #[must_use]
    pub fn node_tool_full_path(&self) -> &str {
        &self.node_tool_full_path
    }

    /// Returns the job container name.
    #[must_use]
    pub fn job_container_name(&self) -> &ContainerName {
        &self.job_container_name
    }

    /// Uploads a tar archive and extracts it into `destination`.
    ///
    /// # Errors
    ///
    /// Propagates container copy and archive errors.
    pub(crate) async fn copy_archive_to_dir(
        &self,
        destination: &str,
        archive: &[u8],
    ) -> Result<(), RunnerError> {
        if self.dryrun {
            return Ok(());
        }
        let runtime = self.require_runtime()?;
        let id = self.require_job_id()?;
        runtime
            .copy_archive_to_dir(id, &ContainerPath::new(destination)?, archive)
            .await?;
        Ok(())
    }

    /// Chowns `path` to the container user when that user is not root.
    ///
    /// Errors from the chown operation are ignored.
    pub(crate) async fn chown_path(&self, logger: &RunLogger, path: &str) {
        if self.dryrun {
            return;
        }
        if let (Some(runtime), Some(id)) = (self.runtime.as_ref(), self.job_container_id.as_ref()) {
            chown_if_non_root(runtime, id, logger, path).await;
        }
    }

    /// Downloads a container path's archive bytes.
    ///
    /// # Errors
    ///
    /// Propagates container download errors.
    pub(crate) async fn read_archive(&self, path: &str) -> Result<Vec<u8>, RunnerError> {
        let runtime = self.require_runtime()?;
        let id = self.require_job_id()?;
        Ok(runtime
            .copy_from_container(id, &ContainerPath::new(path)?)
            .await?)
    }

    /// Returns the `runner` expression context for a Linux container job.
    #[must_use]
    pub fn runner_context(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("os".to_owned(), "Linux".to_owned()),
            ("arch".to_owned(), self.arch.clone()),
            ("temp".to_owned(), RUNNER_TEMP.to_owned()),
            ("tool_cache".to_owned(), RUNNER_TOOL_CACHE.to_owned()),
        ])
    }

    pub(crate) fn runtime(&self) -> Option<&Arc<dyn ContainerRuntime>> {
        self.runtime.as_ref()
    }

    pub(crate) async fn copy_files(
        &self,
        destination: &str,
        entries: &[FileEntry],
    ) -> Result<(), RunnerError> {
        if self.dryrun {
            return Ok(());
        }
        let runtime = self.require_runtime()?;
        let id = self.require_job_id()?;
        runtime
            .copy_files(id, &ContainerPath::new(destination)?, entries)
            .await?;
        Ok(())
    }

    /// Downloads a container file and returns its text content.
    ///
    /// # Errors
    ///
    /// Propagates container download and archive extraction failures.
    pub(crate) async fn read_file_text(&self, path: &str) -> Result<String, RunnerError> {
        let runtime = self.require_runtime()?;
        let id = self.require_job_id()?;
        let archive = runtime
            .copy_from_container(id, &ContainerPath::new(path)?)
            .await?;
        let content = act_container::archive::read_first_file_from_tar(&archive)?;
        Ok(content)
    }

    /// Downloads a file, returning `Ok(None)` when the archive download fails.
    ///
    /// Tar extraction failures are propagated.
    pub(crate) async fn read_env_file_text(
        &self,
        path: &str,
    ) -> Result<Option<String>, RunnerError> {
        let runtime = self.require_runtime()?;
        let id = self.require_job_id()?;
        let archive = match runtime
            .copy_from_container(id, &ContainerPath::new(path)?)
            .await
        {
            Ok(archive) => archive,
            Err(_) => return Ok(None),
        };
        let content = act_container::archive::read_first_file_from_tar(&archive)?;
        Ok(Some(content))
    }

    fn require_runtime(&self) -> Result<&Arc<dyn ContainerRuntime>, RunnerError> {
        self.runtime.as_ref().ok_or_else(|| RunnerError::Message {
            message: "container runtime is not available (no Docker-compatible daemon connection; check DOCKER_HOST or --container-daemon-socket)".to_owned(),
        })
    }

    fn require_job_id(&self) -> Result<&ContainerId, RunnerError> {
        self.job_container_id
            .as_ref()
            .ok_or_else(|| RunnerError::Message {
                message: "job container is not running".to_owned(),
            })
    }

    /// Removes the job container, its volumes, services, and network.
    ///
    /// `reuse` skips removal entirely.
    pub(crate) async fn cleanup(&self, logger: &RunLogger, job_name: &str, reuse: bool) {
        if reuse || self.dryrun {
            return;
        }
        let Some(runtime) = &self.runtime else {
            return;
        };
        if let Some(id) = &self.job_container_id
            && let Err(error) = runtime
                .remove_container(id, &RemoveContainerRequest::default())
                .await
        {
            logger.error(format!("failed to remove container: {error}"));
        }
        if let Ok(volume) = VolumeName::new(self.job_container_name.as_str().to_owned())
            && let Err(error) = runtime.remove_volume(&volume, false).await
        {
            logger.error(format!("Error while stop job container: {error}"));
        }
        if let Ok(volume) = VolumeName::new(format!("{}-env", self.job_container_name.as_str()))
            && let Err(error) = runtime.remove_volume(&volume, false).await
        {
            logger.error(format!("Error while stop job container: {error}"));
        }
        if !self.service_containers.is_empty() {
            logger.info(format!("Cleaning up services for job {job_name}"));
            for service in &self.service_containers {
                if let Some(id) = &service.id
                    && let Err(error) = runtime
                        .remove_container(id, &RemoveContainerRequest::default())
                        .await
                {
                    logger.error(format!("Error while cleaning services: {error}"));
                }
            }
            if self.create_and_delete_network {
                logger.info(format!(
                    "Cleaning up network for job {job_name}, and network name is: {}",
                    self.network_name
                ));
                if let Ok(name) = NetworkName::new(self.network_name.clone())
                    && let Err(error) = runtime.remove_network(&name).await
                {
                    logger.error(format!("Error while cleaning network: {error}"));
                }
            }
        }
    }
}
