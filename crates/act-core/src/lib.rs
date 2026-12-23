//! Core vocabulary shared by every crate in the workspace.
//!
//! This crate owns the types that cross crate boundaries: error types, the
//! immutable configuration model, structured log events and the `EventSink`
//! seam, path helpers, secret masking, and tool discovery. It sits at the
//! bottom of the dependency graph and never depends on another `act-*` crate,
//! so every layer can rely on it without creating cycles.
//!
//! Keep this crate free of process-wide mutable state. Anything that needs
//! I/O (clock, environment, filesystem) is exposed through narrow traits or
//! explicit input parameters so higher layers stay deterministic under test.

pub mod config;
pub mod logging;
pub mod mask;
pub mod net;
pub mod sanitize;
