//! Error types for runner context and expression evaluation.
//!
//! Messages that surface in job condition failures keep the Go wording from
//! `pkg/runner/expression.go` and `pkg/runner/run_context.go`.

use act_container::ContainerError;
use act_expr::EvalError;
use act_workflow::WorkflowError;

/// Failure raised while evaluating expressions, building contexts, or
/// managing job containers.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    /// Underlying expression parse/evaluation error from `act-expr`.
    #[error(transparent)]
    Expression(#[from] EvalError),
    /// Container daemon or container option failure from `act-container`.
    #[error(transparent)]
    Container(#[from] ContainerError),
    /// An expression string opened with `'` but never closed.
    #[error("unclosed string.")]
    UnclosedString,
    /// An expression opened with `${{` but no closing `}}` was found before a
    /// quote or end of input.
    #[error("unclosed expression.")]
    UnclosedExpression,
    /// A `${{ insert }}` mapping directive received a non-mapping value.
    #[error("{message}")]
    YamlInsert {
        /// Diagnostic mirroring the Go format string.
        message: String,
    },
    /// A YAML node could not be represented or decoded.
    #[error("{0}")]
    Yaml(String),
    /// The job `if` expression failed to evaluate.
    #[error("  \u{274c}  Error in if-expression: \"if: {value}\" ({message})")]
    InvalidIfExpression {
        /// Source text of the job `if` condition.
        value: String,
        /// Underlying error message.
        message: String,
    },
    /// `Job::Type()` rejected a reusable workflow reference.
    #[error(transparent)]
    JobType(#[from] WorkflowError),
    /// The current run context has no job matching `Run::job_id`.
    #[error("job '{job_id}' not found in workflow")]
    MissingJob {
        /// Missing job id.
        job_id: String,
    },
    /// A job-level operation required an expression evaluator that was not
    /// initialized on the run context.
    #[error("expression evaluator is not initialized on RunContext")]
    MissingExpressionEvaluator,
    /// A step `continue-on-error` expression failed to evaluate.
    #[error(
        "  \u{274c}  Error in continue-on-error-expression: \"continue-on-error: {value}\" ({message})"
    )]
    InvalidContinueOnError {
        /// Source text of the `continue-on-error` value.
        value: String,
        /// Underlying error message.
        message: String,
    },
    /// A step or plan execution error with Go-compatible message text.
    #[error("{message}")]
    Message {
        /// Diagnostic text.
        message: String,
    },
    /// An I/O operation failed while preparing or running a step.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
