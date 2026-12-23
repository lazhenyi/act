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
//!
//! S07 provides the context/expression layer only: `RunContext` context and
//! environment calculation, the expression evaluator and YAML interpolation,
//! `hashFiles` filesystem adapter, and `ACTIONS_RUNTIME_TOKEN` signing.
//! Container lifecycle and step execution arrive in later steps.

pub mod auth;
pub mod context;
pub mod error;
pub mod expression;
pub mod hash_files;
mod sha256;

pub use auth::{
    AuthError, create_signed_authorization_token, parse_unverified_claims,
    validate_authorization_token, validate_token,
};
pub use context::{
    Config, RunContext, RuntimeEnvironment, create_container_name, merge_maps, nested_map_lookup,
    set_action_runtime_vars, trim_to_len,
};
pub use error::RunnerError;
pub use expression::{
    ExpressionEvaluator, escape_format_string, eval_bool, get_evaluator_inputs,
    get_workflow_secrets, get_workflow_vars, rewrite_sub_expression, setup_workflow_inputs,
};
pub use hash_files::FsHashFilesSource;
