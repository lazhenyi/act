//! Container execution port and its Docker adapter, plus host execution.
//!
//! Defines the `ContainerRuntime` port used by the runner, the `bollard`
//! adapter that implements it against the Docker daemon, and the host
//! execution environment for jobs that run directly on the host. Docker API
//! types stay inside this crate so the rest of the workspace only sees
//! `act-core` vocabulary.
//!
//! It sits beside `act-actions` and `act-artifacts` in the middle layer: it
//! may depend on `act-core`, and must never depend on `act-runner` or
//! `act-cli`.
