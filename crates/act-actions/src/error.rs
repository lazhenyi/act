//! Error types for action resolution, path containment, and caching.

/// Errors returned while resolving or containing action paths.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActionPathError {
    /// A relative path resolved outside its root directory.
    #[error("path {path:?} resolves outside of {root:?}")]
    OutsideRoot {
        /// Path that escaped.
        path: String,
        /// Root that should contain it.
        root: String,
    },
    /// A write was refused because the target is outside the root.
    #[error("refusing to write {filename:?} outside of {root:?}")]
    RefuseWrite {
        /// Target file name.
        filename: String,
        /// Root that should contain it.
        root: String,
    },
    /// A docker build context in `runs.image` escaped the action directory.
    #[error("docker build context {image:?} resolves outside of the {scope}")]
    DockerContextEscape {
        /// Original `runs.image` value.
        image: String,
        /// `action directory` or `action checkout`.
        scope: &'static str,
    },
    /// A symlink target escaped the action directory.
    #[error("symlink tries to access file '{dest}' outside of '{parent}'")]
    SymlinkEscape {
        /// Resolved destination.
        dest: String,
        /// Allowed parent directory.
        parent: String,
    },
    /// The docker context could not be checked on the host filesystem.
    #[error("docker build context {full:?} resolves outside of {root:?}: {message}")]
    HostContextEscape {
        /// Host context directory.
        full: String,
        /// Allowed root.
        root: String,
        /// Underlying filesystem message.
        message: String,
    },
    /// A remote action entrypoint escaped the action repository.
    #[error("{key} {file:?} resolves outside of the action repository")]
    RemoteEntrypointEscape {
        /// Action metadata field name.
        key: &'static str,
        /// Raw field value.
        file: String,
    },
    /// An I/O operation failed.
    #[error("action path I/O error: {0}")]
    Io(String),
}

/// Errors returned by the action cache implementation.
#[derive(Debug, thiserror::Error)]
pub enum ActionCacheError {
    /// A git operation failed.
    #[error("{message}")]
    Git {
        /// Human-readable git failure.
        message: String,
    },
    /// The requested commit or tree is missing or malformed.
    #[error("{message}")]
    Object {
        /// Human-readable object failure.
        message: String,
    },
    /// An I/O operation failed.
    #[error("action cache I/O error: {source}")]
    Io {
        /// Operation that failed.
        operation: &'static str,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// An archive could not be built.
    #[error("action cache archive error: {message}")]
    Archive {
        /// Human-readable failure.
        message: String,
    },
    /// The cache directory layout could not be prepared.
    #[error("action cache error: {message}")]
    Message {
        /// Human-readable failure.
        message: String,
    },
}

impl ActionCacheError {
    pub(crate) fn git(message: impl Into<String>) -> Self {
        Self::Git {
            message: message.into(),
        }
    }

    pub(crate) fn object(message: impl Into<String>) -> Self {
        Self::Object {
            message: message.into(),
        }
    }

    pub(crate) fn archive(message: impl Into<String>) -> Self {
        Self::Archive {
            message: message.into(),
        }
    }

    pub(crate) fn io(operation: &'static str, source: std::io::Error) -> Self {
        Self::Io { operation, source }
    }
}
