//! Artifact and cache service protocol, HTTP server, and persistence.
//!
//! Implements the subset of the GitHub Actions artifact and cache protocols
//! that jobs running in containers need: the wire contract, an `axum`-based
//! server answering upload and download requests from running jobs, and the
//! on-disk persistence behind it. It knows nothing about jobs, steps, or
//! containers.
//!
//! It depends on `act-core` only and is consumed by `act-runner`, which starts
//! and stops the service around a job run.
//!
//! The artifact server serves the v3 upload/download routes and the v4 JSON
//! API with signed URLs. The cache server implements `_apis/artifactcache`.
//! Runtime token signing and validation live in [`token`](crate::create_signed_authorization_token)
//! and are re-exported by `act-runner::auth`.

mod artifact;
mod cache;
mod error;
mod fsroot;
mod storage;
mod token;

pub use artifact::{
    ArtifactServer, ArtifactServerConfig, V4_CONTENT_ENCODING, V4_ROUTE_BASE, current_goos,
    listen_address, new_auth_key,
};
pub use cache::{API_PATH, CacheRetention, CacheServer, CacheServerConfig, start_cache_server};
pub use error::{ArtifactError, CacheError};
pub use storage::{
    StorageBackend, StorageConfig, StorageError, TransferMode, supported_storage_backends,
};
pub use token::{
    AuthError, create_signed_authorization_token, parse_unverified_claims,
    validate_authorization_token, validate_token,
};
