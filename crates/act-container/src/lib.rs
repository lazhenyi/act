//! Container execution port and its Docker adapter, plus host execution.
//!
//! Defines the `ContainerRuntime` port used by the runner, the `bollard`
//! adapter that implements it against the Docker daemon, and the pure logic
//! that supports it (socket discovery, platform parsing, image reference and
//! auth resolution, option parsing and policy, and tar/env helpers). Docker API
//! types stay inside this crate so the rest of the workspace only sees
//! `act-core` vocabulary and the domain types exported here.
//!
//! It sits beside `act-actions` and `act-artifacts` in the middle layer: it
//! may depend on `act-core`, and must never depend on `act-runner` or
//! `act-cli`.

pub mod archive;
pub mod bollard_runtime;
pub mod error;
pub mod image;
pub mod options;
pub mod runtime;
pub mod socket;
pub mod types;

pub use bollard_runtime::{BollardRuntime, DEFAULT_TIMEOUT};
pub use error::ContainerError;
pub use runtime::{ContainerRuntime, EnsureImageRequest};
pub use types::{
    BuildImageRequest, CancellationToken, ContainerId, ContainerInfo, ContainerName, ContainerPath,
    ContainerSpec, ContainerSummary, DaemonInfo, ExecRequest, ExitCode, FileEntry, Health,
    HealthCheckSpec, HostInfo, ImageInfo, ImageRef, LogSink, LogSinkRef, LogStream, LogsRequest,
    Mount, NetworkName, Platform, PortBinding, PullImageRequest, RegistryAuth,
    RemoveContainerRequest, RestartPolicyName, RestartPolicySpec, VolumeName, log_sink,
};
