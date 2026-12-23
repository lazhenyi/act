//! The `ContainerRuntime` port consumed by the runner.
//!
//! The trait is object-safe (`Arc<dyn ContainerRuntime>`) and expressed only
//! in domain types from [`crate::types`]. Blocking operations accept a
//! [`CancellationToken`] so the runner can cancel waits, log follows, and exec
//! commands through its own cancellation tree.

use async_trait::async_trait;

use crate::archive::{dir_tar_archive, tar_archive_from_entries};
use crate::error::ContainerError;
use crate::image::image_matches_platform;
use crate::types::{
    BuildImageRequest, CancellationToken, ContainerId, ContainerInfo, ContainerName, ContainerPath,
    ContainerSpec, ContainerSummary, DaemonInfo, ExecRequest, ExitCode, FileEntry, ImageInfo,
    ImageRef, LogSinkRef, LogsRequest, NetworkName, Platform, PullImageRequest, RegistryAuth,
    RemoveContainerRequest, VolumeName,
};

/// Request to pull an image only when it is not already available locally.
#[derive(Debug, Clone)]
pub struct EnsureImageRequest {
    /// Image reference to ensure.
    pub image: ImageRef,
    /// Optional target platform.
    pub platform: Option<Platform>,
    /// Pull even when a matching local image exists.
    pub force: bool,
    /// Optional registry credentials.
    pub auth: Option<RegistryAuth>,
}

/// Operations the runner needs from a Docker-compatible daemon.
///
/// Implementations must be cheap to clone/share behind `Arc`; all methods take
/// `&self` and are safe to call concurrently. Backends translate their native
/// errors into [`ContainerError`].
#[async_trait]
pub trait ContainerRuntime: Send + Sync {
    /// Pings the daemon and returns its version information.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] when the connection or request fails.
    async fn ping(&self) -> Result<DaemonInfo, ContainerError>;

    /// Inspects an image in the local store, optionally scoped to a platform.
    ///
    /// Returns `Ok(None)` when the image is absent (mirroring a not-found
    /// inspect). A platform-scoped inspect falls back to an unscoped inspect
    /// when the daemon predates API 1.49.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] for transport or daemon failures.
    async fn inspect_image(
        &self,
        image: &ImageRef,
        platform: Option<&Platform>,
    ) -> Result<Option<ImageInfo>, ContainerError>;

    /// Reports whether the image exists locally for the requested platform.
    ///
    /// Mirrors `ImageExistsLocally` in `pkg/container/docker_images.go @9ae6f10`: a
    /// `None` platform matches any architecture, otherwise `os/arch` must match.
    ///
    /// # Errors
    ///
    /// Propagates [`Self::inspect_image`] errors.
    async fn image_exists(
        &self,
        image: &ImageRef,
        platform: Option<&Platform>,
    ) -> Result<bool, ContainerError> {
        match self.inspect_image(image, platform).await? {
            None => Ok(false),
            Some(info) => Ok(image_matches_platform(&info, platform)),
        }
    }

    /// Pulls an image, normalizing the reference and applying platform/auth.
    ///
    /// Mirrors `NewDockerPullExecutor` in `pkg/container/docker_pull.go @9ae6f10`:
    /// pulls with credentials, retries once without them on an `unauthorized`
    /// error, and reports stream errors from the daemon.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] for pull failures and
    /// [`ContainerError::InvalidArgument`] for invalid image references.
    async fn pull_image(&self, request: &PullImageRequest) -> Result<(), ContainerError>;

    /// Ensures an image is present locally, pulling when needed.
    ///
    /// Mirrors the `ForcePull` decision in `NewDockerPullExecutor`.
    ///
    /// # Errors
    ///
    /// Propagates [`Self::image_exists`] and [`Self::pull_image`] errors.
    async fn ensure_image(&self, request: &EnsureImageRequest) -> Result<(), ContainerError> {
        if !request.force
            && self
                .image_exists(&request.image, request.platform.as_ref())
                .await?
        {
            return Ok(());
        }
        self.pull_image(&PullImageRequest {
            image: request.image.clone(),
            platform: request.platform.clone(),
            auth: request.auth.clone(),
        })
        .await
    }

    /// Removes an image from the local store.
    ///
    /// Mirrors `RemoveImage` in `pkg/container/docker_images.go @9ae6f10`: a missing
    /// image returns `Ok(false)` instead of an error.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] when inspection or removal fails.
    async fn remove_image(
        &self,
        image: &ImageRef,
        force: bool,
        prune_children: bool,
    ) -> Result<bool, ContainerError>;

    /// Builds an image from a tar build context.
    ///
    /// Mirrors `NewDockerBuildExecutor` in `pkg/container/docker_build.go
    /// @9ae6f10`. Runtimes without build support return an
    /// [`ContainerError::InvalidArgument`].
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError`] when the daemon rejects the build or the
    /// stream reports an error.
    async fn build_image(&self, request: &BuildImageRequest) -> Result<(), ContainerError> {
        let _ = request;
        Err(ContainerError::invalid_argument(
            "image build is not supported by this container runtime",
        ))
    }

    /// Creates a container from `spec` and returns its identifier.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::NotFound`] when the image is missing and
    /// [`ContainerError::Daemon`] for other daemon failures.
    async fn create_container(&self, spec: &ContainerSpec) -> Result<ContainerId, ContainerError>;

    /// Starts a created container.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::NotFound`] when the container is missing and
    /// [`ContainerError::Daemon`] for other daemon failures.
    async fn start_container(&self, id: &ContainerId) -> Result<(), ContainerError>;

    /// Inspects a container, including its state and health.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::NotFound`] when the container is missing and
    /// [`ContainerError::Daemon`] for other daemon failures.
    async fn inspect_container(&self, id: &ContainerId) -> Result<ContainerInfo, ContainerError>;

    /// Waits for a container to stop and returns its exit code.
    ///
    /// Mirrors `wait` in `pkg/container/docker_run.go @9ae6f10` (condition
    /// `not-running`). Cancelling `cancel` returns
    /// [`ContainerError::Cancelled`].
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] on wait failures and
    /// [`ContainerError::Cancelled`] when cancelled.
    async fn wait_container(
        &self,
        id: &ContainerId,
        cancel: &CancellationToken,
    ) -> Result<ExitCode, ContainerError>;

    /// Streams container logs to `sink` until the end of the log or cancellation.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] for stream failures and
    /// [`ContainerError::Cancelled`] when cancelled while following.
    async fn logs(
        &self,
        id: &ContainerId,
        options: &LogsRequest,
        sink: &LogSinkRef,
        cancel: &CancellationToken,
    ) -> Result<(), ContainerError>;

    /// Uploads a tar archive to `destination` inside the container.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::NotFound`] or [`ContainerError::Daemon`] for
    /// daemon failures.
    async fn copy_to_container(
        &self,
        id: &ContainerId,
        destination: &ContainerPath,
        archive: &[u8],
    ) -> Result<(), ContainerError>;

    /// Downloads a tar archive of `source` from the container.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::NotFound`] or [`ContainerError::Daemon`] for
    /// daemon failures.
    async fn copy_from_container(
        &self,
        id: &ContainerId,
        source: &ContainerPath,
    ) -> Result<Vec<u8>, ContainerError>;

    /// Creates the destination directory then extracts `archive` into it.
    ///
    /// Mirrors `CopyTarStream` in `pkg/container/docker_run.go @9ae6f10`: a directory
    /// entry tar is uploaded to `/` before the content archive is uploaded to
    /// `destination`.
    ///
    /// # Errors
    ///
    /// Propagates archive construction and upload errors.
    async fn copy_archive_to_dir(
        &self,
        id: &ContainerId,
        destination: &ContainerPath,
        archive: &[u8],
    ) -> Result<(), ContainerError> {
        let mkdir = dir_tar_archive(destination.as_str())?;
        self.copy_to_container(id, &ContainerPath::root(), &mkdir)
            .await?;
        self.copy_to_container(id, destination, archive).await
    }

    /// Builds a tar archive from entries and uploads it to `destination`.
    ///
    /// Mirrors `Copy`/`copyContent` in `pkg/container/docker_run.go @9ae6f10`.
    ///
    /// # Errors
    ///
    /// Propagates archive construction and upload errors.
    async fn copy_files(
        &self,
        id: &ContainerId,
        destination: &ContainerPath,
        entries: &[FileEntry],
    ) -> Result<(), ContainerError> {
        let archive = tar_archive_from_entries(entries, 0, 0)?;
        self.copy_to_container(id, destination, &archive).await
    }

    /// Runs a command inside a running container and streams its output.
    ///
    /// Mirrors `exec` in `pkg/container/docker_run.go @9ae6f10`: create the exec,
    /// attach stdout/stderr, wait for the stream to close, inspect the exit
    /// code. Cancelling `cancel` returns [`ContainerError::Cancelled`].
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] for daemon failures and
    /// [`ContainerError::Cancelled`] when cancelled.
    async fn exec(
        &self,
        id: &ContainerId,
        request: &ExecRequest,
        sink: &LogSinkRef,
        cancel: &CancellationToken,
    ) -> Result<ExitCode, ContainerError>;

    /// Force-removes a container and optionally its anonymous volumes.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] when removal fails; missing
    /// containers are reported as `NotFound` so callers can treat cleanup as
    /// idempotent.
    async fn remove_container(
        &self,
        id: &ContainerId,
        request: &RemoveContainerRequest,
    ) -> Result<(), ContainerError>;

    /// Lists containers, including stopped ones when `all` is true.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] for daemon failures.
    async fn list_containers(&self, all: bool) -> Result<Vec<ContainerSummary>, ContainerError>;

    /// Finds a container by name, mirroring `find` in
    /// `pkg/container/docker_run.go @9ae6f10` (all containers, leading `/` stripped).
    ///
    /// # Errors
    ///
    /// Propagates [`Self::list_containers`] errors.
    async fn find_container(
        &self,
        name: &ContainerName,
    ) -> Result<Option<ContainerId>, ContainerError> {
        for container in self.list_containers(true).await? {
            for listed in container.names {
                if listed.strip_prefix('/').unwrap_or(&listed) == name.as_str() {
                    return Ok(Some(container.id));
                }
            }
        }
        Ok(None)
    }

    /// Ensures a bridge network exists, mirroring
    /// `NewDockerNetworkCreateExecutor` in `pkg/container/docker_network.go @9ae6f10`.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] for daemon failures.
    async fn create_network(&self, name: &NetworkName) -> Result<(), ContainerError>;

    /// Removes networks with `name` that have no active endpoints.
    ///
    /// Mirrors `NewDockerNetworkRemoveExecutor` in
    /// `pkg/container/docker_network.go @9ae6f10`.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] for daemon failures.
    async fn remove_network(&self, name: &NetworkName) -> Result<(), ContainerError>;

    /// Removes a volume if it exists, mirroring
    /// `NewDockerVolumeRemoveExecutor` in `pkg/container/docker_volume.go @9ae6f10`.
    ///
    /// # Errors
    ///
    /// Returns [`ContainerError::Daemon`] for daemon failures.
    async fn remove_volume(&self, name: &VolumeName, force: bool) -> Result<(), ContainerError>;
}
