//! Pure `${{ }}` expression engine for GitHub Actions.
//!
//! Owns lexing, parsing, evaluation, and the value and coercion rules that
//! turn an expression such as `${{ github.event_name == 'push' }}` into a
//! value. The engine performs no I/O and reads no clock or environment:
//! callers pass every input explicitly, which keeps evaluation deterministic
//! and cheap to test. The one I/O-dependent built-in, `hashFiles`, reads
//! through the [`HashFilesSource`] port installed on [`Config::hash_files`].
//!
//! The behavior mirrors Go `pkg/exprparser` (`interpreter.go`, `functions.go`)
//! at `nektos/act` `9ae6f10`; syntax mirrors actionlint v1.7.7 since Go
//! delegates lexing and parsing to that library. In the workspace it depends
//! on no other `act-*` crate and is consumed by `act-runner` for step
//! conditions, interpolation, and trigger evaluation, and by `act-workflow`
//! schema validation through [`parse_expression_prefix`] and the AST query
//! helpers on [`Expr`].

mod ast;
mod env;
mod eval;
mod functions;
mod gitignore;
mod json;
mod lexer;
mod parser;
mod sha256;
mod value;

pub use ast::{
    CompareOp, Expr, ExprKind, FunctionCall, LiteralKind, LogicalOp, ParseError, Position,
    VariableAccess,
};
pub use env::{
    Config, DefaultStatusCheck, EvalEnvironment, GithubContext, HashFilesSource, JobContainer,
    JobContext, JobRunStatus, JobService, Needs, StepResult, StepStatus, WorkflowCallResult,
};
pub use eval::{EvalError, Evaluator};
pub use parser::{parse_expression, parse_expression_prefix};
pub use value::Value;

/// Truthiness helper mirroring Go's exported `exprparser.IsTruthy`.
///
/// Equivalent to [`Value::is_truthy`]; provided as a free function because
/// the Go runner calls `exprparser.IsTruthy(evaluated)` after evaluation.
pub fn is_truthy(value: &Value) -> bool {
    value.is_truthy()
}
