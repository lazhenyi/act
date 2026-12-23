//! Error type shared by the container port and its adapters.
//!
//! Adapters translate backend-specific failures (including `bollard` errors)
//! into [`ContainerError`] so that no Docker API type crosses the crate
//! boundary.

use thiserror::Error;

/// Errors returned by [`ContainerRuntime`](crate::ContainerRuntime) operations.
///
/// The variants describe *what* failed in domain terms; the backend message
/// is preserved as text so callers never depend on Docker client types.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ContainerError {
    /// The requested container, image, network, or volume does not exist.
    #[error("{resource} not found: {name}")]
    NotFound {
        /// Kind of resource that was looked up.
        resource: &'static str,
        /// Name or identifier that was not found.
        name: String,
    },
    /// An argument, identifier, path, or option value is malformed.
    #[error("invalid container argument: {message}")]
    InvalidArgument {
        /// Human-readable explanation of the rejected value.
        message: String,
    },
    /// The container daemon or transport reported an error.
    #[error("container daemon error during {operation}: {message}")]
    Daemon {
        /// Operation that failed.
        operation: &'static str,
        /// Backend error rendered as text.
        message: String,
    },
    /// The operation was cancelled through its cancellation token.
    #[error("container operation cancelled")]
    Cancelled,
    /// The operation exceeded its deadline.
    #[error("container operation timed out during {operation}")]
    Timeout {
        /// Operation that timed out.
        operation: &'static str,
    },
    /// A local filesystem or archive operation failed.
    #[error("container I/O error during {operation}: {source}")]
    Io {
        /// Operation that failed.
        operation: &'static str,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A container option string could not be split, parsed, or applied.
    #[error("container options error: {0}")]
    Options(String),
}

impl ContainerError {
    /// Creates an [`InvalidArgument`](ContainerError::InvalidArgument) error.
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::InvalidArgument {
            message: message.into(),
        }
    }

    /// Creates an [`Io`](ContainerError::Io) error.
    pub fn io(operation: &'static str, source: std::io::Error) -> Self {
        Self::Io { operation, source }
    }
}
