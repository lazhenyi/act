//! Structured event emission and shared mask storage for the runner.
//!
//! The runner never formats user-facing text: it builds [`LogEvent`] values
//! and hands them to an [`EventSink`]. Mask values registered through
//! `::add-mask::` are kept in a [`MaskRegistry`] shared between a job's run
//! context and the presentation formatter in `act-cli`, mirroring Go's
//! pointer-to-slice logger context (`pkg/runner/logger.go:74-112 @9ae6f10`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use act_core::logging::{EventSink, LogEvent, LogLevel, MatrixFields, Timestamp};
use serde_json::Value as JsonValue;

/// Thread-safe list of `::add-mask::` values for one runner scope.
///
/// Mirrors the `*[]string` masks pointer passed through the Go logger context
/// (`WithJobLogger`, `pkg/runner/logger.go:74-112 @9ae6f10`). Clones share the
/// same backing list so a mask added by a command handler is visible to the
/// formatter immediately.
#[derive(Debug, Clone, Default)]
pub struct MaskRegistry {
    values: Arc<Mutex<Vec<String>>>,
}

impl PartialEq for MaskRegistry {
    fn eq(&self, other: &Self) -> bool {
        self.snapshot() == other.snapshot()
    }
}

impl Eq for MaskRegistry {}

impl MaskRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a new mask value.
    ///
    /// Empty values are ignored, matching Go's `maskValues` filter.
    pub fn add(&self, value: impl Into<String>) {
        let value = value.into();
        if value.is_empty() {
            return;
        }
        if let Ok(mut values) = self.values.lock() {
            values.push(value);
        }
    }

    /// Returns a snapshot of the registered mask values.
    #[must_use]
    pub fn snapshot(&self) -> Vec<String> {
        self.values
            .lock()
            .map(|values| values.clone())
            .unwrap_or_default()
    }
}

/// Job- and step-scoped logger that emits structured [`LogEvent`]s.
///
/// Field propagation mirrors Go's `withJobLogger`, `withStepLogger`, and
/// `useStepLogger` context loggers (`pkg/runner/logger.go:74-143 @9ae6f10`).
#[derive(Clone, Default)]
pub struct RunLogger {
    sink: Option<Arc<dyn EventSink>>,
    job: Option<String>,
    job_id: Option<String>,
    step: Option<String>,
    step_id: Vec<String>,
    stage: Option<String>,
    matrix: Option<MatrixFields>,
    dryrun: bool,
    raw_output: bool,
}

impl RunLogger {
    /// Creates a logger that emits to `sink`.
    pub fn new(sink: Option<Arc<dyn EventSink>>) -> Self {
        Self {
            sink,
            ..Self::default()
        }
    }

    /// Returns a copy with the same sink and no job, step, or stage fields.
    ///
    /// Used when a reusable workflow starts a nested plan: Go creates a fresh
    /// job logger for each callee job instead of inheriting the caller job's
    /// fields (`WithJobLogger`, `pkg/runner/logger.go:74-112 @9ae6f10`).
    #[must_use]
    pub fn root(&self) -> Self {
        Self {
            sink: self.sink.clone(),
            ..Self::default()
        }
    }

    /// Returns a logger carrying the job fields used by Go's `WithJobLogger`.
    #[must_use]
    pub fn with_job(
        &self,
        job: String,
        job_id: String,
        matrix: Option<MatrixFields>,
        dryrun: bool,
    ) -> Self {
        let mut next = self.clone();
        next.job = Some(job);
        next.job_id = Some(job_id);
        next.matrix = matrix;
        next.dryrun = dryrun;
        next
    }

    /// Returns a logger carrying the step fields used by Go's `withStepLogger`.
    #[must_use]
    pub fn with_step(&self, step_id: &str, step: &str, stage: &str) -> Self {
        let mut next = self.clone();
        next.step = Some(step.to_owned());
        next.step_id = vec![step_id.to_owned()];
        next.stage = Some(stage.to_owned());
        next
    }

    /// Returns a logger with an appended composite step identifier.
    ///
    /// Mirrors `WithCompositeStepLogger`
    /// (`pkg/runner/logger.go:119-135 @9ae6f10`).
    #[must_use]
    pub fn with_composite_step(&self, step_id: &str) -> Self {
        let mut next = self.clone();
        next.step_id.push(step_id.to_owned());
        next
    }

    /// Returns a logger carrying only step fields, without a stage.
    ///
    /// Mirrors the `FieldExecutor` fields used for `Set up job` and
    /// `Complete job` (`pkg/runner/job_executor.go:133-154 @9ae6f10`).
    #[must_use]
    pub fn with_pseudo_step(&self, step_id: &str, step: &str) -> Self {
        let mut next = self.with_step(step_id, step, "");
        next.stage = None;
        next
    }

    /// Returns a copy whose messages are marked as raw step output.
    #[must_use]
    pub fn with_raw_output(&self) -> Self {
        let mut next = self.clone();
        next.raw_output = true;
        next
    }

    /// Emits one event without extra structured fields.
    pub fn emit(&self, level: LogLevel, message: impl Into<String>) {
        self.emit_with_extra(level, message, BTreeMap::new());
    }

    /// Emits one event with additional flattened JSON fields.
    pub fn emit_with_extra(
        &self,
        level: LogLevel,
        message: impl Into<String>,
        extra: BTreeMap<String, JsonValue>,
    ) {
        let Some(sink) = &self.sink else {
            return;
        };
        let mut event = LogEvent::new(Timestamp::now(), level, message);
        event.job.clone_from(&self.job);
        event.job_id.clone_from(&self.job_id);
        event.step.clone_from(&self.step);
        event.step_id.clone_from(&self.step_id);
        event.stage.clone_from(&self.stage);
        event.matrix.clone_from(&self.matrix);
        event.dryrun = self.dryrun;
        event.raw_output = self.raw_output;
        event.extra = extra;
        sink.emit(&event);
    }

    /// Emits an informational event.
    pub fn info(&self, message: impl Into<String>) {
        self.emit(LogLevel::Info, message);
    }

    /// Emits a debug event.
    pub fn debug(&self, message: impl Into<String>) {
        self.emit(LogLevel::Debug, message);
    }

    /// Emits a warning event.
    pub fn warn(&self, message: impl Into<String>) {
        self.emit(LogLevel::Warn, message);
    }

    /// Emits an error event.
    pub fn error(&self, message: impl Into<String>) {
        self.emit(LogLevel::Error, message);
    }

    /// Returns whether this logger has an attached sink.
    #[must_use]
    pub fn has_sink(&self) -> bool {
        self.sink.is_some()
    }
}
