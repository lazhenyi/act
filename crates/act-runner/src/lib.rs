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
//! S08 adds the host-mode execution MVP: workflow command and runner
//! file-command processing, host run-step execution, plan/matrix
//! orchestration, and structured event logging. Container lifecycle,
//! JavaScript/docker actions, reusable workflows, and artifact services
//! remain for later steps.

pub mod auth;
pub mod commands;
pub mod context;
pub mod error;
pub mod expression;
pub mod hash_files;
pub mod host;
pub mod log;
pub mod runner;
mod sha256;
pub mod step;

pub use auth::{
    AuthError, create_signed_authorization_token, parse_unverified_claims,
    validate_authorization_token, validate_token,
};
pub use commands::{
    CommandFileError, CommandHandler, EnvFileError, EnvFileTarget, ParsedCommand,
    is_blocked_env_name, parse_env_file, parse_key_value_pairs, parse_path_file,
    process_env_file_command, process_github_env_file_command, process_summary_file_command,
    read_env_file, try_parse_raw_action_command, unescape_command_data, unescape_command_property,
    update_extra_path_from_file,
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
pub use host::{HostEnvironment, StepFiles};
pub use log::{MaskRegistry, RunLogger};
pub use runner::{Runner, select_matrixes};
pub use step::{
    StepStage, format_go_duration, is_continue_on_error, is_step_enabled,
    merge_into_map_case_insensitive, merge_into_map_case_sensitive, parse_timeout_minutes,
    run_step, setup_env, split_shell_words,
};
