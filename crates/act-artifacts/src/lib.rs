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
