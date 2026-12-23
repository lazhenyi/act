//! Expression evaluator.
//!
//! Mirrors `interpreter.go` from Go `pkg/exprparser` @9ae6f10: input
//! preprocessing (`${{` stripping, `}}` termination, default status-check
//! injection), variable and property lookup, coercion rules, comparisons,
//! short-circuiting logical operators that return operands, and dispatch to
//! the built-in functions in `functions.rs`.

use crate::ast::{CompareOp, Expr, LogicalOp};
use crate::env::{Config, DefaultStatusCheck, EvalEnvironment};
use crate::parser::{SYNTHETIC_POSITION, parse_source};
use crate::value::{Value, go_lower};

/// Failure raised while parsing or evaluating an expression.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvalError {
    /// Parse error; message matches Go `Failed to parse: <actionlint message>`.
    #[error("Failed to parse: {0}")]
    Parse(String),
    /// Unknown context variable; message matches `Unavailable context: <name>`.
    #[error("Unavailable context: {0}")]
    UnavailableContext(String),
    /// Unknown function; Go's placeholder message is preserved verbatim.
    #[error("TODO: '{0}' not implemented")]
    UnknownFunction(String),
    /// Too few arguments for a built-in function.
    ///
    /// Go panics with an index-out-of-range error in this situation; this
    /// port returns a structured error instead of panicking.
    #[error("Function '{function}' requires at least {min} argument(s), got {actual}")]
    MissingArguments {
        /// Callee name as written in the expression.
        function: String,
        /// Minimum argument count Go indexes directly.
        min: usize,
        /// Argument count supplied.
        actual: usize,
    },
    /// Both operands were `null`-mismatched in `compareValues`.
    #[error("Compare params of Invalid type: left: {left}, right: {right}")]
    CompareInvalidTypes {
        /// Kind name of the left operand.
        left: &'static str,
        /// Kind name of the right operand.
        right: &'static str,
    },
    /// Comparison of same-kind values that Go does not implement (maps,
    /// slices, structs).
    #[error("Compare not implemented for types: left: {left}, right: {right}")]
    CompareNotImplemented {
        /// Kind name of the left operand.
        left: &'static str,
        /// Kind name of the right operand.
        right: &'static str,
    },
    /// `success()` or `failure()` used outside `"job"`/`"step"` context.
    #[error("Context '{0}' must be one of 'job' or 'step'")]
    InvalidStatusContext(String),
    /// Job-level status function without [`Config::run`].
    ///
    /// Go dereferences a nil `Config.Run` and panics; this port returns an
    /// error instead.
    #[error("Job run status is required for job-level status checks")]
    MissingJobRunStatus,
    /// Format placeholder contains something other than an int32 index.
    #[error("The following format string is invalid: '{0}'")]
    FormatInvalid(String),
    /// Format placeholder references an argument that was not supplied (or a
    /// negative index, which panics in Go).
    #[error("The following format string references more arguments than were supplied: '{0}'")]
    FormatMissingArguments(String),
    /// Format string ended while a `{` placeholder was open.
    #[error("Unclosed brackets. The following format string is invalid: '{0}'")]
    FormatUnclosed(String),
    /// Format string ended right after a stray `}`.
    #[error("Closing bracket without opening one. The following format string is invalid: '{0}'")]
    FormatUnmatchedClose(String),
    /// `toJSON` could not serialize the value (for example `NaN`).
    #[error("Cannot convert value to JSON. Cause: {0}")]
    ToJson(String),
    /// `fromJSON` argument was not a string.
    #[error("Cannot parse non-string type {0} as JSON")]
    FromJsonNonString(&'static str),
    /// `fromJSON` input was not valid JSON.
    #[error("Invalid JSON: {0}")]
    FromJson(String),
    /// `hashFiles` received a non-string path argument.
    #[error("Non-string path passed to hashFiles")]
    HashFilesNonStringPath,
    /// `hashFiles` needs an I/O source but [`Config::hash_files`] is `None`.
    #[error("hashFiles requires a HashFilesSource in Config")]
    HashFilesSourceMissing,
    /// `HashFilesSource::walk` failed.
    #[error("Unable to filepath.Walk: {0}")]
    HashFilesWalk(String),
    /// `HashFilesSource::read` failed.
    #[error("Unable to os.Open: {0}")]
    HashFilesOpen(String),
}

/// Evaluates expressions against an [`EvalEnvironment`] and [`Config`].
///
/// Borrows its inputs so repeated evaluations for the same step do not clone
/// the environment. Mirrors Go `NewInterpeter(env, config)`.
pub struct Evaluator<'a> {
    env: &'a EvalEnvironment,
    config: &'a Config,
}

impl<'a> Evaluator<'a> {
    /// Creates an evaluator borrowing `env` and `config`.
    pub fn new(env: &'a EvalEnvironment, config: &'a Config) -> Self {
        Self { env, config }
    }

    /// Parses and evaluates `input` with actionlint/Go `Evaluate` semantics.
    ///
    /// A single leading `${{` is stripped. When `default_status_check` is not
    /// [`DefaultStatusCheck::None`], an empty input becomes `success()` and an
    /// expression that contains no `success`/`always`/`cancelled`/`failure`
    /// call is wrapped as `<check>() && <expr>`, so the check short-circuits
    /// before the user expression runs.
    ///
    /// # Errors
    /// Returns a parse error (`Failed to parse: ...`), an unavailable context
    /// error, or any evaluation error from built-in functions.
    pub fn evaluate(
        &self,
        input: &str,
        default_status_check: DefaultStatusCheck,
    ) -> Result<Value, EvalError> {
        let stripped = input.strip_prefix("${{").unwrap_or(input);
        let effective_input =
            if default_status_check != DefaultStatusCheck::None && stripped.is_empty() {
                "success()"
            } else {
                stripped
            };

        // Mirrors Go `Evaluate` exactly: append `}}` to the already-trimmed
        // input and parse it. A second leading `${{` is therefore a lex error,
        // not a second prefix strip.
        let mut source = String::with_capacity(effective_input.len() + 2);
        source.push_str(effective_input);
        source.push_str("}}");
        let (mut expr, _) =
            parse_source(&source).map_err(|err| EvalError::Parse(err.message().to_string()))?;

        if default_status_check != DefaultStatusCheck::None && !has_status_check_call(&expr) {
            expr = Expr::Logical {
                op: LogicalOp::And,
                left: Box::new(Expr::FuncCall {
                    callee: default_status_check.as_str().to_string(),
                    args: Vec::new(),
                    span: SYNTHETIC_POSITION,
                }),
                right: Box::new(expr),
            };
        }

        self.evaluate_node(&expr)
    }

    pub(crate) fn env(&self) -> &'a EvalEnvironment {
        self.env
    }

    pub(crate) fn config(&self) -> &'a Config {
        self.config
    }

    pub(crate) fn evaluate_node(&self, expr: &Expr) -> Result<Value, EvalError> {
        match expr {
            Expr::Variable { name, .. } => self.evaluate_variable(name),
            Expr::Null { .. } => Ok(Value::Null),
            Expr::Bool { value, .. } => Ok(Value::Bool(*value)),
            Expr::Int { value, .. } => Ok(Value::Int(*value)),
            Expr::Float { value, .. } => Ok(Value::Float(*value)),
            Expr::String { value, .. } => Ok(Value::String(value.clone())),
            Expr::IndexAccess { operand, index } => self.evaluate_index_access(operand, index),
            Expr::ObjectDeref { receiver, property } => {
                let left = self.evaluate_node(receiver)?;
                let receiver_is_deref = matches!(receiver.as_ref(), Expr::ArrayDeref { .. });
                if receiver_is_deref {
                    Ok(left.get_property_dereferenced(property))
                } else {
                    Ok(left.get_property(property))
                }
            }
            Expr::ArrayDeref { receiver } => {
                let left = self.evaluate_node(receiver)?;
                Ok(left.safe_value())
            }
            Expr::Not { operand, .. } => {
                let value = self.evaluate_node(operand)?;
                Ok(Value::Bool(!value.is_truthy()))
            }
            Expr::Compare { op, left, right } => {
                let left_value = self.evaluate_node(left)?;
                let right_value = self.evaluate_node(right)?;
                Ok(Value::Bool(self.compare_values(
                    &left_value,
                    &right_value,
                    *op,
                )?))
            }
            Expr::Logical { op, left, right } => self.evaluate_logical(*op, left, right),
            Expr::FuncCall { callee, args, .. } => self.evaluate_func_call(callee, args),
        }
    }

    // Mirrors evaluateVariable (pkg/exprparser/interpreter.go:153-189 @9ae6f10).
    fn evaluate_variable(&self, name: &str) -> Result<Value, EvalError> {
        let lowered = name.to_lowercase();
        match lowered.as_str() {
            "github" => Ok(self
                .env
                .github
                .as_ref()
                .map(Value::from)
                .unwrap_or_else(|| {
                    // Typed nil `*model.GithubContext`: still Kind Ptr in Go.
                    Value::Pointer {
                        type_name: crate::env::GITHUB_CONTEXT_POINTER_TYPE.to_string(),
                        target: None,
                    }
                })),
            "env" => Ok(Value::from(self.env.env.clone())),
            "job" => Ok(self.env.job.as_ref().map(Value::from).unwrap_or_else(|| {
                // Typed nil `*model.JobContext`: still Kind Ptr in Go.
                Value::Pointer {
                    type_name: crate::env::JOB_CONTEXT_POINTER_TYPE.to_string(),
                    target: None,
                }
            })),
            "jobs" => match &self.env.jobs {
                None => Err(EvalError::UnavailableContext("jobs".to_string())),
                Some(jobs) => {
                    // Go's `EvaluationEnvironment.Jobs` is
                    // `*map[string]*model.WorkflowCallResult`: a pointer to a
                    // map, so it is falsy and stringifies as the pointer type
                    // while property lookup and JSON see the map.
                    let entries = jobs
                        .iter()
                        .map(|(name, result)| (name.clone(), Value::from(result)))
                        .collect();
                    Ok(Value::Pointer {
                        type_name: crate::env::JOBS_MAP_POINTER_TYPE.to_string(),
                        target: Some(Box::new(Value::Object(entries))),
                    })
                }
            },
            "steps" => Ok(Value::Object(
                self.env
                    .steps
                    .iter()
                    .map(|(name, result)| (name.clone(), Value::from(result)))
                    .collect(),
            )),
            "runner" => Ok(Value::Object(self.env.runner.clone())),
            "secrets" => Ok(Value::from(self.env.secrets.clone())),
            "vars" => Ok(Value::from(self.env.vars.clone())),
            "strategy" => Ok(Value::Object(self.env.strategy.clone())),
            "matrix" => Ok(Value::Object(self.env.matrix.clone())),
            "needs" => Ok(Value::Object(
                self.env
                    .needs
                    .iter()
                    .map(|(name, needs)| (name.clone(), Value::from(needs)))
                    .collect(),
            )),
            "inputs" => Ok(Value::Object(self.env.inputs.clone())),
            "infinity" => Ok(Value::Float(f64::INFINITY)),
            "nan" => Ok(Value::Float(f64::NAN)),
            _ => Err(EvalError::UnavailableContext(lowered)),
        }
    }

    // Mirrors evaluateIndexAccess (pkg/exprparser/interpreter.go:191-224 @9ae6f10).
    fn evaluate_index_access(&self, operand: &Expr, index: &Expr) -> Result<Value, EvalError> {
        let left = self.evaluate_node(operand)?;
        let right = self.evaluate_node(index)?;
        match right {
            Value::String(property) => Ok(left.get_property(&property)),
            Value::Int(index) => {
                if let Value::Array(items) = &left {
                    if index < 0 || (index as usize) >= items.len() {
                        return Ok(Value::Null);
                    }
                    return Ok(items[index as usize].clone());
                }
                Ok(Value::Null)
            }
            _ => Ok(Value::Null),
        }
    }

    // Mirrors evaluateLogicalCompare (pkg/exprparser/interpreter.go:581-609 @9ae6f10).
    fn evaluate_logical(
        &self,
        op: LogicalOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<Value, EvalError> {
        let left_value = self.evaluate_node(left)?;
        if left_value.is_truthy() == (op == LogicalOp::Or) {
            return Ok(left_value.safe_value());
        }
        let right_value = self.evaluate_node(right)?;
        match op {
            LogicalOp::And | LogicalOp::Or => Ok(right_value.safe_value()),
        }
    }

    /// Mirrors `compareValues` (`interpreter.go:381-422` @9ae6f10).
    pub(crate) fn compare_values(
        &self,
        left: &Value,
        right: &Value,
        op: CompareOp,
    ) -> Result<bool, EvalError> {
        let mut left_value = left.clone();
        let mut right_value = right.clone();

        if left_value.kind_name() != right_value.kind_name() {
            if !is_number(&left_value) {
                left_value = self.coerce_to_number(&left_value);
            }
            if !is_number(&right_value) {
                right_value = self.coerce_to_number(&right_value);
            }
        }

        match (&left_value, &right_value) {
            (Value::Bool(left), Value::Bool(right)) => {
                let left = if *left { 1.0 } else { 0.0 };
                let right = if *right { 1.0 } else { 0.0 };
                Ok(compare_number(left, right, op))
            }
            (Value::String(left), Value::String(right)) => {
                Ok(compare_string(&go_lower(left), &go_lower(right), op))
            }
            (Value::Int(left), Value::Int(right)) => {
                Ok(compare_number(*left as f64, *right as f64, op))
            }
            (Value::Int(left), Value::Float(right)) => Ok(compare_number(*left as f64, *right, op)),
            (Value::Float(left), Value::Int(right)) => Ok(compare_number(*left, *right as f64, op)),
            (Value::Float(left), Value::Float(right)) => Ok(compare_number(*left, *right, op)),
            // Go returns `true` for null against null regardless of the
            // operator, including `!=`.
            (Value::Null, Value::Null) => Ok(true),
            (left, right) => {
                let left_kind = left.kind_name();
                let right_kind = right.kind_name();
                if left_kind == "invalid" || right_kind == "invalid" {
                    Err(EvalError::CompareInvalidTypes {
                        left: left_kind,
                        right: right_kind,
                    })
                } else {
                    Err(EvalError::CompareNotImplemented {
                        left: left_kind,
                        right: right_kind,
                    })
                }
            }
        }
    }

    /// Mirrors `coerceToNumber` (`interpreter.go:424-454` @9ae6f10).
    ///
    /// Strings are re-evaluated as expressions; anything that does not yield
    /// an integer or float becomes `NaN`.
    pub(crate) fn coerce_to_number(&self, value: &Value) -> Value {
        match value {
            Value::Null => Value::Int(0),
            Value::Bool(true) => Value::Int(1),
            Value::Bool(false) => Value::Int(0),
            Value::String(string) => {
                if string.is_empty() {
                    return Value::Int(0);
                }
                match self.evaluate(string, DefaultStatusCheck::None) {
                    Ok(evaluated) if is_number(&evaluated) => evaluated,
                    _ => Value::Float(f64::NAN),
                }
            }
            _ => Value::Float(f64::NAN),
        }
    }
}

fn has_status_check_call(expr: &Expr) -> bool {
    expr.function_calls().iter().any(|call| {
        call.callee.eq_ignore_ascii_case("success")
            || call.callee.eq_ignore_ascii_case("always")
            || call.callee.eq_ignore_ascii_case("cancelled")
            || call.callee.eq_ignore_ascii_case("failure")
    })
}

pub(crate) fn is_number(value: &Value) -> bool {
    matches!(value, Value::Int(_) | Value::Float(_))
}

pub(crate) fn compare_number(left: f64, right: f64, op: CompareOp) -> bool {
    match op {
        CompareOp::Less => left < right,
        CompareOp::LessEq => left <= right,
        CompareOp::Greater => left > right,
        CompareOp::GreaterEq => left >= right,
        CompareOp::Eq => left == right,
        CompareOp::NotEq => left != right,
    }
}

pub(crate) fn compare_string(left: &str, right: &str, op: CompareOp) -> bool {
    match op {
        CompareOp::Less => left < right,
        CompareOp::LessEq => left <= right,
        CompareOp::Greater => left > right,
        CompareOp::GreaterEq => left >= right,
        CompareOp::Eq => left == right,
        CompareOp::NotEq => left != right,
    }
}
