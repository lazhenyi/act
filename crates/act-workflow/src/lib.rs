//! Workflow and action models, schema validation, planning, and trigger patterns.
//!
//! This crate turns workflow YAML into validated, immutable models and plans:
//! workflow and action definitions, schema checks that mirror GitHub Actions,
//! the planner deciding which jobs must run, and `workflowpattern` path
//! filters for `on:` triggers. Everything here is pure: it parses and
//! validates text and never starts containers, fetches actions, or touches
//! the network.
//!
//! It depends on `act-core` only and is consumed by `act-runner`, which
//! carries out the plans this crate produces.
