//! Built-in functions for GitHub Actions expressions.
//!
//! Mirrors `functions.go` and the dispatch tail of `evaluateFuncCall` in
//! `interpreter.go:611-655` @9ae6f10: `contains`, `startsWith`, `endsWith`,
//! `join`, `toJSON`, `fromJSON`, `format`, `hashFiles`, and the status
//! functions `always`, `success`, `failure`, `cancelled`.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::ast::{CompareOp, Expr};
use crate::env::JobRunStatus;
use crate::eval::{EvalError, Evaluator};
use crate::gitignore::{Matcher, Pattern};
use crate::json;
use crate::sha256::Sha256;
use crate::value::{Value, go_lower};

impl Evaluator<'_> {
    /// Mirrors `evaluateFuncCall` (`interpreter.go:611-655` @9ae6f10):
    /// all arguments are evaluated first, then dispatch is case-insensitive.
    pub(crate) fn evaluate_func_call(
        &self,
        callee: &str,
        args: &[Expr],
    ) -> Result<Value, EvalError> {
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            values.push(self.evaluate_node(arg)?);
        }

        match callee.to_ascii_lowercase().as_str() {
            "contains" => {
                require_args(callee, &values, 2)?;
                Ok(Value::Bool(self.fn_contains(&values[0], &values[1])?))
            }
            "startswith" => {
                require_args(callee, &values, 2)?;
                Ok(Value::Bool(fn_starts_with(&values[0], &values[1])))
            }
            "endswith" => {
                require_args(callee, &values, 2)?;
                Ok(Value::Bool(fn_ends_with(&values[0], &values[1])))
            }
            "format" => {
                require_args(callee, &values, 1)?;
                fn_format(&values[0], &values[1..])
            }
            "join" => {
                require_args(callee, &values, 1)?;
                let separator = if values.len() == 1 {
                    Value::String(",".to_string())
                } else {
                    values[1].clone()
                };
                Ok(fn_join(&values[0], &separator))
            }
            "tojson" => {
                require_args(callee, &values, 1)?;
                fn_to_json(&values[0])
            }
            "fromjson" => {
                require_args(callee, &values, 1)?;
                fn_from_json(&values[0])
            }
            "hashfiles" => self.fn_hash_files(&values),
            "always" => Ok(Value::Bool(true)),
            "success" => self.fn_success(),
            "failure" => self.fn_failure(),
            "cancelled" => Ok(Value::Bool(self.job_status_is("cancelled"))),
            // Go reports the callee with its original spelling.
            _ => Err(EvalError::UnknownFunction(callee.to_string())),
        }
    }

    // Mirrors contains (pkg/exprparser/functions.go:22-45 @9ae6f10).
    fn fn_contains(&self, search: &Value, item: &Value) -> Result<bool, EvalError> {
        match search {
            Value::String(_) | Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Null => {
                let haystack = go_lower(&search.coerce_to_string());
                let needle = go_lower(&item.coerce_to_string());
                Ok(haystack.contains(&needle))
            }
            Value::Array(items) => {
                for element in items {
                    if self.compare_values(element, item, CompareOp::Eq)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            // Go's switch has no case for maps, structs, or pointers and
            // falls through to false.
            Value::Object(_) | Value::Struct { .. } | Value::Pointer { .. } => Ok(false),
        }
    }

    fn fn_hash_files(&self, args: &[Value]) -> Result<Value, EvalError> {
        let mut patterns = Vec::with_capacity(args.len());
        for arg in args {
            let Value::String(raw) = arg else {
                return Err(EvalError::HashFilesNonStringPath);
            };
            // Mirrors the `./` and `!./` prefix cleanup in
            // `hashFiles` (pkg/exprparser/functions.go:183-241 @9ae6f10,
            // using `/` like Go on Unix).
            let mut cleaned = raw.clone();
            if let Some(rest) = raw.strip_prefix("./") {
                cleaned = rest.to_string();
            } else if let Some(rest) = raw.strip_prefix("!./") {
                cleaned = format!("!{rest}");
            }
            patterns.push(Pattern::parse(&cleaned));
        }

        let source = self
            .config()
            .hash_files
            .as_deref()
            .ok_or(EvalError::HashFilesSourceMissing)?;
        let matcher = Matcher::new(patterns);
        let root = self.config().working_dir.as_str();

        let mut files = Vec::new();
        source
            .walk(root, &mut |path, is_dir| {
                if is_dir {
                    return;
                }
                let parts: Vec<&str> = path.split('/').collect();
                if matcher.matches(&parts, false) {
                    files.push(path.to_string());
                }
            })
            .map_err(EvalError::HashFilesWalk)?;

        if files.is_empty() {
            return Ok(Value::String(String::new()));
        }

        let mut hasher = Sha256::new();
        for file in files {
            let contents = source.read(root, &file).map_err(EvalError::HashFilesOpen)?;
            hasher.update(&contents);
        }
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for byte in digest {
            let _ = write!(hex, "{byte:02x}");
        }
        Ok(Value::String(hex))
    }

    fn fn_success(&self) -> Result<Value, EvalError> {
        let result = match self.config().context.as_str() {
            "job" => job_success(self.config().run.as_ref())?,
            "step" => self.job_status_is("success"),
            other => return Err(EvalError::InvalidStatusContext(other.to_string())),
        };
        Ok(Value::Bool(result))
    }

    fn fn_failure(&self) -> Result<Value, EvalError> {
        let result = match self.config().context.as_str() {
            "job" => job_failure(self.config().run.as_ref())?,
            "step" => self.job_status_is("failure"),
            other => return Err(EvalError::InvalidStatusContext(other.to_string())),
        };
        Ok(Value::Bool(result))
    }

    /// Go reads `impl.env.Job.Status` directly, which panics when `Job` is
    /// nil; this port treats a missing job as a non-matching status.
    fn job_status_is(&self, expected: &str) -> bool {
        self.env()
            .job
            .as_ref()
            .is_some_and(|job| job.status == expected)
    }
}

fn require_args(callee: &str, args: &[Value], min: usize) -> Result<(), EvalError> {
    if args.len() < min {
        return Err(EvalError::MissingArguments {
            function: callee.to_string(),
            min,
            actual: args.len(),
        });
    }
    Ok(())
}

// Mirrors startsWith/endsWith (pkg/exprparser/functions.go:47-59 @9ae6f10).
fn fn_starts_with(search_string: &Value, search_value: &Value) -> bool {
    go_lower(&search_string.coerce_to_string())
        .starts_with(&go_lower(&search_value.coerce_to_string()))
}

fn fn_ends_with(search_string: &Value, search_value: &Value) -> bool {
    go_lower(&search_string.coerce_to_string())
        .ends_with(&go_lower(&search_value.coerce_to_string()))
}

// Mirrors join (pkg/exprparser/functions.go:140-153 @9ae6f10).
fn fn_join(array: &Value, sep: &Value) -> Value {
    let separator = sep.coerce_to_string();
    match array {
        Value::Array(items) => {
            let joined = items
                .iter()
                .map(Value::coerce_to_string)
                .collect::<Vec<_>>()
                .join(&separator);
            Value::String(joined)
        }
        // Go wraps non-slice values in a single-element slice, so the
        // separator never appears.
        other => Value::String(other.coerce_to_string()),
    }
}

// Mirrors toJSON/fromJSON (pkg/exprparser/functions.go:155-181 @9ae6f10).
fn fn_to_json(value: &Value) -> Result<Value, EvalError> {
    if matches!(value, Value::Null) {
        return Ok(Value::String("null".to_string()));
    }
    json::to_json_indent(value)
        .map(Value::String)
        .map_err(EvalError::ToJson)
}

fn fn_from_json(value: &Value) -> Result<Value, EvalError> {
    match value {
        Value::String(text) => json::parse_json(text).map_err(EvalError::FromJson),
        other => Err(EvalError::FromJsonNonString(other.kind_name())),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormatState {
    PassThrough,
    BracketOpen,
    BracketClose,
}

/// Mirrors `format` (`functions.go:67-138` @9ae6f10): a small state machine
/// over `{`, `}`, `{{`, `}}`, and `{N}` placeholders with an int32 index.
fn fn_format(format_value: &Value, args: &[Value]) -> Result<Value, EvalError> {
    let input = format_value.coerce_to_string();
    let mut output = String::new();
    let mut replacement_index = String::new();
    let mut state = FormatState::PassThrough;

    for ch in input.chars() {
        match state {
            FormatState::PassThrough => match ch {
                '{' => state = FormatState::BracketOpen,
                '}' => state = FormatState::BracketClose,
                other => output.push(other),
            },
            FormatState::BracketOpen => match ch {
                '{' => {
                    output.push('{');
                    replacement_index.clear();
                    state = FormatState::PassThrough;
                }
                '}' => {
                    let Some(index) = parse_format_index(&replacement_index) else {
                        return Err(EvalError::FormatInvalid(input.clone()));
                    };
                    replacement_index.clear();
                    if index < 0 {
                        // Go indexes the slice with a negative number and
                        // panics; return the closest structured error.
                        return Err(EvalError::FormatMissingArguments(input.clone()));
                    }
                    let Some(value) = args.get(index as usize) else {
                        return Err(EvalError::FormatMissingArguments(input.clone()));
                    };
                    output.push_str(&value.coerce_to_string());
                    state = FormatState::PassThrough;
                }
                other => replacement_index.push(other),
            },
            FormatState::BracketClose => match ch {
                '}' => {
                    output.push('}');
                    replacement_index.clear();
                    state = FormatState::PassThrough;
                }
                // Go panics with "Invalid format parser state" here.
                _ => return Err(EvalError::FormatInvalid(input.clone())),
            },
        }
    }

    match state {
        FormatState::PassThrough => Ok(Value::String(output)),
        FormatState::BracketOpen => Err(EvalError::FormatUnclosed(input)),
        FormatState::BracketClose => Err(EvalError::FormatUnmatchedClose(input)),
    }
}

/// Parses a `{N}` index like Go `strconv.ParseInt(s, 10, 32)`: an optional
/// sign followed by decimal digits, within the int32 range.
fn parse_format_index(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let magnitude: i64 = digits.parse().ok()?;
    let value = if negative { -magnitude } else { magnitude };
    if value < i64::from(i32::MIN) || value > i64::from(i32::MAX) {
        return None;
    }
    Some(value)
}

fn job_success(run: Option<&JobRunStatus>) -> Result<bool, EvalError> {
    let run = run.ok_or(EvalError::MissingJobRunStatus)?;
    for need in transitive_needs(run) {
        let result = run.results.get(&need).map(String::as_str).unwrap_or("");
        if result != "success" {
            return Ok(false);
        }
    }
    Ok(true)
}

fn job_failure(run: Option<&JobRunStatus>) -> Result<bool, EvalError> {
    let run = run.ok_or(EvalError::MissingJobRunStatus)?;
    for need in transitive_needs(run) {
        if run.results.get(&need).map(String::as_str) == Some("failure") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Expands `current_job_needs` transitively through `run.needs`, mirroring
/// `getNeedsTransitive` in `functions.go:244-253` @9ae6f10 while guarding
/// against cycles that would make Go recurse forever.
fn transitive_needs(run: &JobRunStatus) -> Vec<String> {
    let mut needs = run.current_job_needs.clone();
    let mut seen: BTreeSet<String> = needs.iter().cloned().collect();
    let mut index = 0;
    while index < needs.len() {
        let need = needs[index].clone();
        index += 1;
        if let Some(parents) = run.needs.get(&need) {
            for parent in parents {
                if seen.insert(parent.clone()) {
                    needs.push(parent.clone());
                }
            }
        }
    }
    needs
}
