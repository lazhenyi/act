//! Workflow and action models, schema validation, planning, and trigger patterns.
//!
//! This crate turns workflow YAML into validated, immutable models and plans:
//! workflow and action definitions, schema checks that mirror GitHub Actions,
//! the planner deciding which jobs must run, and `workflowpattern` path
//! filters for `on:` triggers. Everything here is pure: it parses and
//! validates text and never starts containers, fetches actions, or touches
//! the network.
//!
//! The workflow and action YAML models plus their pure parsers
//! ([`parse_workflow`] and [`parse_action`]), backed by the embedded GitHub
//! Actions schema definitions in [`schema`]. Planning and trigger matching
//! are delivered by later steps.

pub mod action;
pub mod schema;
pub mod workflow;
pub mod yaml;

pub use action::{Action, ActionError, ActionRuns, ActionRunsUsing, Input, Output, parse_action};
pub use schema::{Schema, SchemaError};
pub use workflow::{
    ContainerSpec, Defaults, Job, JobType, Step, StepType, Strategy, Workflow, WorkflowError,
    parse_workflow,
};
pub use yaml::{RawValue, YamlError};
