//! Error types for the artifact and cache services.

use std::io;
use std::path::PathBuf;

use crate::storage::StorageError;

/// Failure while starting or configuring the artifact server.
#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    /// Underlying filesystem or socket I/O failure.
    #[error("artifact server I/O error: {0}")]
    Io(#[from] io::Error),
    /// The configured bind address or port could not be resolved.
    #[error("invalid artifact server address: {0}")]
    Address(String),
    /// The artifact server socket could not be bound.
    #[error("bind artifact server: {0}")]
    Bind(String),
    /// The operating system random source failed while generating an auth key.
    #[error("generate artifact server auth key: {0}")]
    AuthKey(String),
    /// The server task failed to join during shutdown.
    #[error("artifact server task failed: {0}")]
    Task(String),
    /// The configured storage backend failed to initialize or operate.
    #[error("artifact storage error: {0}")]
    Storage(#[from] StorageError),
}

/// Failure while starting or persisting the cache service.
#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    /// Underlying filesystem or socket I/O failure.
    #[error("cache server I/O error: {0}")]
    Io(#[from] io::Error),
    /// A filesystem operation failed for a specific cache path.
    #[error("cache path error at {path}: {source}")]
    Path {
        /// Path that failed.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The user home directory could not be resolved for the default cache path.
    #[error("resolve user home directory: {0}")]
    HomeDir(String),
    /// The machine outbound address could not be determined.
    #[error("unable to determine outbound IP address")]
    OutboundIp,
    /// The cache server socket could not be bound.
    #[error("bind cache server: {0}")]
    Bind(String),
    /// The metadata store was malformed or could not be encoded.
    #[error("cache metadata error: {0}")]
    Metadata(String),
    /// The operating system random source failed while generating the URL token.
    #[error("generate cache server token: {0}")]
    Token(String),
    /// The server task failed to join during shutdown.
    #[error("cache server task failed: {0}")]
    Task(String),
    /// The configured storage backend failed to initialize or operate.
    #[error("cache storage error: {0}")]
    Storage(#[from] StorageError),
}

impl CacheError {
    /// Wraps `source` with the filesystem `path` that failed.
    pub(crate) fn path(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Path {
            path: path.into(),
            source,
        }
    }
}
