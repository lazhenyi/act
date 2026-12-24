//! Cloud execution targets for the split scheduler/worker mode.
//!
//! The crate owns the operator-facing runner configuration, built-in
//! `runs-on` target grammar, unified credential resolution, and provider
//! adapters for on-demand cloud instances. Scheduling, SSH transport, and
//! host-pool orchestration live in `act-scheduler`; this crate remains free of
//! scheduler state and only performs provider control-plane I/O.
pub mod config;
pub mod credentials;
pub mod providers;
pub mod target;

pub use config::{
    ConfigError, ProviderKind, ProviderProfile, ResolvedJobTarget, ResolvedPool, RunnerConfig,
    SshConfig,
};
pub use credentials::{AccessKeyPair, CredentialSource, ProviderCredentials};
pub use target::{CloudLabel, parse_cloud_label};

/// Errors raised while loading runner configuration or calling cloud APIs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CloudError {
    /// Configuration is invalid or contains an option unsupported by the
    /// selected provider kind.
    #[error("runner configuration: {0}")]
    Config(String),
    /// A `runs-on` label resolves to an unusable or unsupported cloud target.
    #[error("runs-on target: {0}")]
    Target(String),
    /// Credentials could not be resolved from any configured source.
    #[error("cloud credentials: {0}")]
    Credential(String),
    /// A cloud provider API request failed.
    #[error("cloud provider: {0}")]
    Provider(String),
}
