//! Execution engine for jobs and steps.
//!
//! Drives a job from its plan: builds expression contexts, runs steps,
//! interprets workflow commands, schedules post steps, and reports progress as
//! structured log events. Concurrency is expressed with async/await, `JoinSet`,
//! and `CancellationToken`; the Go reference's `Executor` chain is
//! deliberately not ported.
//!
//! This crate wires the pure models from `act-workflow` to the ports in
//! `act-container`, `act-actions`, and `act-artifacts`. It emits structured
//! `LogEvent`s through an `EventSink` and never formats user-facing text;
//! `act-cli` is the only crate allowed to depend on it.
