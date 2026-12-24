//! Workflow and action models, schema validation, planning, and trigger patterns.
//!
//! This crate turns workflow YAML into validated, immutable models and plans:
//! workflow and action definitions, schema checks that mirror GitHub Actions,
//! the planner deciding which jobs must run, and `workflowpattern` path
//! filters for `on:` triggers. Everything here is pure: it parses, validates,
//! and plans text and never starts containers, fetches actions, touches the
//! filesystem, or accesses the network.

pub mod action;
pub mod model;
pub mod planner;
pub mod schema;
pub mod trigger;
pub mod workflow;
pub mod workflow_pattern;
pub mod yaml;

pub use action::{Action, ActionError, ActionRuns, ActionRunsUsing, Input, Output, parse_action};
pub use model::{
    GitInfo, GitRevision, GithubContext, JobContainer, JobContext, JobService, NoGitInfo,
    StepResult, StepStatus, StepStatusError, nested_map_lookup,
};
pub use planner::{Plan, PlannerError, Run, Stage, WorkflowPlanner, create_stages};
pub use schema::{Schema, SchemaError};
pub use trigger::{RefKind, TriggerContext, TriggerFilterError, workflow_matches};
pub use workflow::{
    ContainerSpec, Defaults, Job, JobType, Step, StepType, Strategy, Workflow, WorkflowError,
    parse_workflow, runs_on_labels,
};
pub use workflow_pattern::{
    EmptyTraceWriter, PatternError, TraceWriter, WorkflowPattern, compile_pattern,
    compile_patterns, filter, pattern_to_regex, skip,
};
pub use yaml::{RawValue, YamlError};
