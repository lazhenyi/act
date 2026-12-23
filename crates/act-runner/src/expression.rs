//! Expression evaluator construction and interpolation.
//!
//! Mirrors `pkg/runner/expression.go @9ae6f10`: evaluator assembly from
//! `RunContext` contexts, `rewriteSubExpression` format rewriting, YAML node
//! evaluation (scalar/mapping/sequence, including GitHub's `${{ insert }}`
//! and sequence-merge rules), `Interpolate`, `EvalBool`, and workflow
//! `inputs`/`secrets`/`vars` lookups.

use std::collections::BTreeMap;

use act_expr::{
    Config as ExprConfig, DefaultStatusCheck, EvalEnvironment, Evaluator, JobRunStatus, Needs,
    Value, WorkflowCallResult,
};
use act_workflow::RawValue;
use act_workflow::model::{GithubContext, json_to_expr_value, nested_map_lookup};

use crate::context::RunContext;
use crate::error::RunnerError;
use crate::hash_files::FsHashFilesSource;

/// Evaluates expressions against a snapshot of runner contexts.
///
/// Mirrors Go's `expressionEvaluator` wrapper around
/// `exprparser.Interpreter` (`pkg/runner/expression.go:231-244`): the
/// environment and configuration are captured when the evaluator is built,
/// matching Go's `NewExpressionEvaluator` snapshot semantics.
pub struct ExpressionEvaluator {
    env: EvalEnvironment,
    config: ExprConfig,
}

impl ExpressionEvaluator {
    fn new(env: EvalEnvironment, config: ExprConfig) -> Self {
        Self { env, config }
    }

    /// Evaluates one expression string with the given default status check.
    ///
    /// Mirrors `evaluate` (`pkg/runner/expression.go:235-244 @9ae6f10`); the
    /// debug logging and add-mask sanitization are deferred with the runner
    /// log sink.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::Expression`] for parse, context, or function
    /// evaluation failures.
    pub fn evaluate(
        &self,
        input: &str,
        default_status_check: DefaultStatusCheck,
    ) -> Result<Value, RunnerError> {
        Evaluator::new(&self.env, &self.config)
            .evaluate(input, default_status_check)
            .map_err(RunnerError::from)
    }

    /// Evaluates YAML node expressions in place.
    ///
    /// Mirrors `EvaluateYamlNode` (`pkg/runner/expression.go:369-378
    /// @9ae6f10`): scalar nodes containing `${{ ... }}` are rewritten and
    /// evaluated, mapping keys/values are evaluated recursively, `${{ insert }}`
    /// merges mapping entries, and sequence results are flattened into a
    /// non-sequence parent just like GitHub's undocumented merge behavior.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError`] when an expression fails or an `insert`
    /// directive receives a non-mapping value.
    pub fn evaluate_yaml_node(&self, node: &mut RawValue) -> Result<(), RunnerError> {
        let evaluated = self.evaluate_yaml_node_internal(node)?;
        if let Some(new_node) = evaluated {
            *node = new_node;
        }
        Ok(())
    }

    /// Interpolates every `${{ ... }}` sub-expression in `input`.
    ///
    /// Mirrors `Interpolate` (`pkg/runner/expression.go:380-398 @9ae6f10`):
    /// inputs without both `${{` and `}}` are returned unchanged; otherwise
    /// the string is force-rewritten into one `format(...)` call with
    /// [`DefaultStatusCheck::None`]. Evaluation failures yield `""` and
    /// non-string results yield `""` instead of Go's panic.
    #[must_use]
    pub fn interpolate(&self, input: &str) -> String {
        if !input.contains("${{") || !input.contains("}}") {
            return input.to_owned();
        }
        let expression = match rewrite_sub_expression(input, true) {
            Ok(expression) => expression,
            Err(_) => return String::new(),
        };
        let evaluated = match self.evaluate(&expression, DefaultStatusCheck::None) {
            Ok(value) => value,
            Err(_) => return String::new(),
        };
        match evaluated {
            Value::String(text) => text,
            _ => String::new(),
        }
    }

    /// Evaluates a boolean condition with [`rewrite_sub_expression`].
    ///
    /// Mirrors `EvalBool` (`pkg/runner/expression.go:400-410 @9ae6f10`).
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError`] when rewriting, parsing, or evaluation fails.
    pub fn eval_bool(
        &self,
        expr: &str,
        default_status_check: DefaultStatusCheck,
    ) -> Result<bool, RunnerError> {
        eval_bool(self, expr, default_status_check)
    }

    fn evaluate_scalar_yaml_node(&self, text: &str) -> Result<Option<RawValue>, RunnerError> {
        if !text.contains("${{") || !text.contains("}}") {
            return Ok(None);
        }
        let expr = rewrite_sub_expression(text, false)?;
        let value = self.evaluate(&expr, DefaultStatusCheck::None)?;
        Ok(Some(expression_value_to_raw_value(&value)))
    }

    fn evaluate_mapping_yaml_node(
        &self,
        entries: &[(String, RawValue)],
    ) -> Result<Option<RawValue>, RunnerError> {
        let mut ret: Option<Vec<(String, RawValue)>> = None;
        for (index, (key, raw_value)) in entries.iter().enumerate() {
            let evaluated_value = self.evaluate_yaml_node_internal(raw_value)?;
            let value_changed = evaluated_value.is_some();
            let value = evaluated_value.unwrap_or_else(|| raw_value.clone());
            if value_changed && ret.is_none() {
                ret = Some(entries[..index].to_vec());
            }
            if is_insert_directive(key) {
                let RawValue::Mapping(inserted) = value else {
                    return Err(RunnerError::YamlInsert {
                        message: format!(
                            "failed to insert node {value:?} into mapping {:?} unexpected type {:?} expected MappingNode",
                            RawValue::Mapping(entries.to_vec()),
                            yaml_kind_name(&value)
                        ),
                    });
                };
                if ret.is_none() {
                    ret = Some(entries[..index].to_vec());
                }
                if let Some(ret_entries) = ret.as_mut() {
                    ret_entries.extend(inserted);
                }
            } else {
                let evaluated_key =
                    self.evaluate_yaml_node_internal(&RawValue::String(key.clone()))?;
                let key_changed = evaluated_key.is_some();
                let key_value = evaluated_key.unwrap_or_else(|| RawValue::String(key.clone()));
                if key_changed && ret.is_none() {
                    ret = Some(entries[..index].to_vec());
                }
                let key_text = match scalar_text(&key_value) {
                    Some(text) => text,
                    None => {
                        return Err(RunnerError::Yaml(format!(
                            "unsupported non-scalar mapping key {key_value:?}"
                        )));
                    }
                };
                if let Some(ret_entries) = ret.as_mut() {
                    ret_entries.push((key_text, value));
                }
            }
        }
        Ok(ret.map(RawValue::Mapping))
    }

    fn evaluate_sequence_yaml_node(
        &self,
        items: &[RawValue],
    ) -> Result<Option<RawValue>, RunnerError> {
        let mut ret: Option<Vec<RawValue>> = None;
        for (index, item) in items.iter().enumerate() {
            let was_sequence = matches!(item, RawValue::Sequence(_));
            let evaluated = self.evaluate_yaml_node_internal(item)?;
            if let Some(value) = evaluated {
                if ret.is_none() {
                    ret = Some(items[..index].to_vec());
                }
                let ret_items = ret.as_mut().expect("ret was initialized above");
                // Mirrors GitHub's undocumented sequence merge: a nested
                // sequence produced by evaluating a non-sequence node is
                // flattened into the parent sequence.
                if matches!(value, RawValue::Sequence(_)) && !was_sequence {
                    if let RawValue::Sequence(inner) = value {
                        ret_items.extend(inner);
                    }
                } else {
                    ret_items.push(value);
                }
            } else if let Some(ret_items) = ret.as_mut() {
                ret_items.push(item.clone());
            }
        }
        Ok(ret.map(RawValue::Sequence))
    }

    fn evaluate_yaml_node_internal(
        &self,
        node: &RawValue,
    ) -> Result<Option<RawValue>, RunnerError> {
        match node {
            RawValue::String(text) => self.evaluate_scalar_yaml_node(text),
            RawValue::Mapping(entries) => self.evaluate_mapping_yaml_node(entries),
            RawValue::Sequence(items) => self.evaluate_sequence_yaml_node(items),
            RawValue::Null | RawValue::Bool(_) | RawValue::Number(_) => Ok(None),
        }
    }
}

/// Evaluates a condition string as a boolean.
///
/// Mirrors `EvalBool` (`pkg/runner/expression.go:400-410 @9ae6f10`):
/// [`rewrite_sub_expression`] with `force_format = false`, then evaluation
/// with `default_status_check`, then Go-style truthiness.
///
/// # Errors
///
/// Returns [`RunnerError`] when rewriting, parsing, or evaluation fails.
pub fn eval_bool(
    evaluator: &ExpressionEvaluator,
    expr: &str,
    default_status_check: DefaultStatusCheck,
) -> Result<bool, RunnerError> {
    let next_expr = rewrite_sub_expression(expr, false)?;
    let evaluated = evaluator.evaluate(&next_expr, default_status_check)?;
    Ok(act_expr::is_truthy(&evaluated))
}

/// Escapes `{` and `}` for an embedded `format()` format string.
///
/// Mirrors `escapeFormatString` (`pkg/runner/expression.go:412-414`).
#[must_use]
pub fn escape_format_string(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '{' => output.push_str("{{"),
            '}' => output.push_str("}}"),
            other => output.push(other),
        }
    }
    output
}

/// Rewrites `${{ ... }}` sub-expressions into a single `format(...)` call.
///
/// Mirrors `rewriteSubExpression` (`pkg/runner/expression.go:416-480
/// @9ae6f10`) byte for byte for the scanning state machine: quoted strings
/// (including doubled `''` escapes) protect `}}`, literal braces are escaped,
/// and a single standalone expression is returned unchanged unless
/// `force_format` is set.
///
/// # Errors
///
/// Returns [`RunnerError::UnclosedString`] or
/// [`RunnerError::UnclosedExpression`] where Go panics on malformed input.
pub fn rewrite_sub_expression(input: &str, force_format: bool) -> Result<String, RunnerError> {
    if !input.contains("${{") || !input.contains("}}") {
        return Ok(input.to_owned());
    }
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut expr_start: Option<usize> = None;
    let mut in_string = false;
    let mut results: Vec<String> = Vec::new();
    let mut format_out = String::new();

    while pos < input.len() {
        if in_string {
            // Mirrors strPattern `(?:''|[^'])*'`: skip doubled quotes and
            // stop after the closing single quote.
            let mut cursor = pos;
            let mut closed = false;
            while cursor < bytes.len() {
                if bytes[cursor] == b'\'' {
                    if cursor + 1 < bytes.len() && bytes[cursor + 1] == b'\'' {
                        cursor += 2;
                    } else {
                        cursor += 1;
                        closed = true;
                        break;
                    }
                } else {
                    cursor += 1;
                }
            }
            if !closed {
                return Err(RunnerError::UnclosedString);
            }
            pos = cursor;
            in_string = false;
        } else if let Some(start) = expr_start {
            let rest = &input[pos..];
            let mut expr_end = rest.find("}}");
            let mut str_start = rest.find('\'');
            if let (Some(end_offset), Some(quote_offset)) = (expr_end, str_start) {
                if end_offset < quote_offset {
                    str_start = None;
                } else {
                    expr_end = None;
                }
            }
            if let Some(end_offset) = expr_end {
                format_out.push_str(&format!("{{{}}}", results.len()));
                results.push(input[start..pos + end_offset].trim().to_owned());
                pos += end_offset + 2;
                expr_start = None;
            } else if let Some(quote_offset) = str_start {
                pos += quote_offset + 1;
                in_string = true;
            } else {
                return Err(RunnerError::UnclosedExpression);
            }
        } else if let Some(offset) = input[pos..].find("${{") {
            format_out.push_str(&escape_format_string(&input[pos..pos + offset]));
            expr_start = Some(pos + offset + 3);
            pos += offset + 3;
        } else {
            format_out.push_str(&escape_format_string(&input[pos..]));
            pos = input.len();
        }
    }
    if results.len() == 1 && format_out == "{0}" && !force_format {
        return Ok(input.to_owned());
    }
    Ok(format!(
        "format('{}', {})",
        format_out.replace('\'', "''"),
        results.join(", ")
    ))
}

/// Assembles the `inputs` context map.
///
/// Mirrors `getEvaluatorInputs` (`pkg/runner/expression.go:482-536 @9ae6f10`):
/// workflow-call inputs, `INPUT_*` environment keys lowercased into inputs,
/// `workflow_dispatch` inputs from event payload/defaults, and `workflow_call`
/// inputs from event payload/defaults. Boolean inputs are compared to the
/// string `"true"` exactly like Go's `value == "true"`.
#[must_use]
pub fn get_evaluator_inputs(
    rc: &mut RunContext,
    step_env: Option<&BTreeMap<String, String>>,
    github: &GithubContext,
) -> BTreeMap<String, Value> {
    let mut inputs = BTreeMap::new();
    setup_workflow_inputs(rc, &mut inputs);
    let env = match step_env {
        Some(env) => env.clone(),
        None => rc.get_env().clone(),
    };
    for (key, value) in env {
        if let Some(rest) = key.strip_prefix("INPUT_") {
            inputs.insert(rest.to_lowercase(), Value::String(value));
        }
    }
    if rc.caller.is_none()
        && github.event_name == "workflow_dispatch"
        && let Some(run) = &rc.run
        && let Some(config) = run.workflow.workflow_dispatch_config()
    {
        for (name, input) in config.inputs {
            let value = match nested_map_lookup(&github.event, &["inputs", &name]) {
                Some(value) => json_to_expr_value(value),
                None => Value::String(input.default.clone()),
            };
            let value = if input.input_type == "boolean" {
                Value::Bool(matches!(&value, Value::String(text) if text == "true"))
            } else {
                value
            };
            inputs.insert(name, value);
        }
    }
    if github.event_name == "workflow_call"
        && let Some(run) = &rc.run
    {
        let config = run.workflow.workflow_call_config();
        for (name, input) in config.inputs {
            let value = match nested_map_lookup(&github.event, &["inputs", &name]) {
                Some(value) => json_to_expr_value(value),
                None => {
                    let mut default = input.default;
                    if let Some(evaluator) = &rc.expr_eval {
                        let _ = evaluator.evaluate_yaml_node(&mut default);
                    }
                    raw_value_to_expr_value(&default)
                }
            };
            let value = if input.input_type == "boolean" {
                Value::Bool(matches!(&value, Value::String(text) if text == "true"))
            } else {
                value
            };
            inputs.insert(name, value);
        }
    }
    inputs
}

/// Populates workflow-call inputs from the caller's `with` values or defaults.
///
/// Mirrors `setupWorkflowInputs` (`pkg/runner/expression.go:538-567
/// @9ae6f10`): the caller job's `with` entry is evaluated with the caller's
/// evaluator, otherwise the `workflow_call` input default is evaluated with
/// this (called) context's evaluator. Non-call contexts add nothing.
pub fn setup_workflow_inputs(rc: &RunContext, inputs: &mut BTreeMap<String, Value>) {
    let Some(caller) = &rc.caller else {
        return;
    };
    let config = rc
        .run
        .as_ref()
        .map(|run| run.workflow.workflow_call_config())
        .unwrap_or_default();
    for (name, input) in &config.inputs {
        let mut value = caller
            .job()
            .and_then(|job| job.with.get(name).cloned())
            .map(|mut node| {
                if let Some(evaluator) = &caller.expr_eval {
                    let _ = evaluator.evaluate_yaml_node(&mut node);
                }
                raw_value_to_expr_value(&node)
            });
        if value.is_none() {
            let mut default = input.default.clone();
            if let Some(evaluator) = &rc.expr_eval {
                let _ = evaluator.evaluate_yaml_node(&mut default);
            }
            value = Some(raw_value_to_expr_value(&default));
        }
        inputs.insert(name.clone(), value.unwrap_or(Value::Null));
    }
}

/// Returns the `secrets` context for this run.
///
/// Mirrors `getWorkflowSecrets` (`pkg/runner/expression.go:569-590 @9ae6f10`):
/// reusable-workflow calls read the caller job's `secrets` (or inherit the
/// caller's config secrets when `secrets: inherit`), interpolating each value
/// with the caller's evaluator; other runs use this context's config secrets.
#[must_use]
pub fn get_workflow_secrets(rc: &RunContext) -> BTreeMap<String, String> {
    if let Some(caller) = &rc.caller {
        let job = caller.job();
        let mut secrets = job.and_then(act_workflow::workflow::Job::secrets);
        let inherit = job.is_some_and(act_workflow::workflow::Job::inherit_secrets);
        if secrets.is_none() && inherit {
            secrets = Some(caller.config.secrets.clone());
        }
        let mut secrets = secrets.unwrap_or_default();
        for value in secrets.values_mut() {
            if let Some(evaluator) = &caller.expr_eval {
                *value = evaluator.interpolate(value);
            }
        }
        secrets
    } else {
        rc.config.secrets.clone()
    }
}

/// Returns the `vars` context for this run.
///
/// Mirrors `getWorkflowVars` (`pkg/runner/expression.go:592-594 @9ae6f10`).
#[must_use]
pub fn get_workflow_vars(rc: &RunContext) -> BTreeMap<String, String> {
    rc.config.vars.clone()
}

fn strategy_map(run: Option<&act_workflow::model::Run>) -> BTreeMap<String, Value> {
    let mut strategy = BTreeMap::new();
    if let Some(job) = run.and_then(act_workflow::model::Run::job)
        && let Some(strategy_raw) = &job.strategy
    {
        strategy.insert("fail-fast".to_owned(), Value::Bool(strategy_raw.fail_fast));
        strategy.insert(
            "max-parallel".to_owned(),
            Value::Int(strategy_raw.max_parallel),
        );
    }
    strategy
}

fn needs_map(run: Option<&act_workflow::model::Run>) -> BTreeMap<String, Needs> {
    let mut using = BTreeMap::new();
    let Some(run) = run else {
        return using;
    };
    let Some(job) = run.job() else {
        return using;
    };
    for need in job.needs() {
        if let Some(needed) = run.workflow.jobs.get(&need) {
            using.insert(
                need,
                Needs {
                    outputs: needed.outputs.clone(),
                    result: needed.result.clone(),
                },
            );
        }
    }
    using
}

fn job_run_status(run: Option<&act_workflow::model::Run>) -> Option<JobRunStatus> {
    let run = run?;
    let mut results = BTreeMap::new();
    let mut needs = BTreeMap::new();
    for (job_id, job) in &run.workflow.jobs {
        results.insert(job_id.clone(), job.result.clone());
        needs.insert(job_id.clone(), job.needs());
    }
    let current_job_needs = run.job().map(|job| job.needs()).unwrap_or_default();
    Some(JobRunStatus {
        results,
        current_job_needs,
        needs,
    })
}

fn raw_value_to_expr_value(value: &RawValue) -> Value {
    match value {
        RawValue::Null => Value::Null,
        RawValue::Bool(flag) => Value::Bool(*flag),
        RawValue::Number(number) => {
            if let Ok(int) = number.parse::<i64>() {
                Value::Int(int)
            } else if let Ok(float) = number.parse::<f64>() {
                Value::Float(float)
            } else {
                Value::String(number.clone())
            }
        }
        RawValue::String(text) => Value::String(text.clone()),
        RawValue::Sequence(items) => {
            Value::Array(items.iter().map(raw_value_to_expr_value).collect())
        }
        RawValue::Mapping(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, value)| (key.clone(), raw_value_to_expr_value(value)))
                .collect(),
        ),
    }
}

fn expression_value_to_raw_value(value: &Value) -> RawValue {
    match value {
        Value::Null => RawValue::Null,
        Value::Bool(flag) => RawValue::Bool(*flag),
        Value::Int(int) => RawValue::Number(int.to_string()),
        Value::Float(float) => {
            if float.is_nan() {
                RawValue::Number(".nan".to_owned())
            } else if *float == f64::INFINITY {
                RawValue::Number(".inf".to_owned())
            } else if *float == f64::NEG_INFINITY {
                RawValue::Number("-.inf".to_owned())
            } else {
                RawValue::Number(format!("{float}"))
            }
        }
        Value::String(text) => RawValue::String(text.clone()),
        Value::Array(items) => {
            RawValue::Sequence(items.iter().map(expression_value_to_raw_value).collect())
        }
        Value::Object(entries) => RawValue::Mapping(
            entries
                .iter()
                .map(|(key, value)| (key.clone(), expression_value_to_raw_value(value)))
                .collect(),
        ),
        Value::Struct { fields, .. } => RawValue::Mapping(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), expression_value_to_raw_value(value)))
                .collect(),
        ),
        Value::Pointer { target, .. } => target
            .as_deref()
            .map(expression_value_to_raw_value)
            .unwrap_or(RawValue::Null),
    }
}

fn scalar_text(value: &RawValue) -> Option<String> {
    match value {
        RawValue::Null => Some(String::new()),
        RawValue::Bool(flag) => Some(flag.to_string()),
        RawValue::Number(number) => Some(number.clone()),
        RawValue::String(text) => Some(text.clone()),
        RawValue::Sequence(_) | RawValue::Mapping(_) => None,
    }
}

fn yaml_kind_name(value: &RawValue) -> &'static str {
    match value {
        RawValue::Null | RawValue::Bool(_) | RawValue::Number(_) | RawValue::String(_) => {
            "ScalarNode"
        }
        RawValue::Sequence(_) => "SequenceNode",
        RawValue::Mapping(_) => "MappingNode",
    }
}

fn is_regex_space(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

fn is_insert_directive(key: &str) -> bool {
    // Mirrors regexp.MustCompile(`\${{\s*insert\s*}}`) in
    // pkg/runner/expression.go:269 @9ae6f10.
    let bytes = key.as_bytes();
    let mut search_from = 0usize;
    while let Some(offset) = key[search_from..].find("${{") {
        let start = search_from + offset;
        let mut pos = start + 3;
        while pos < bytes.len() && is_regex_space(bytes[pos]) {
            pos += 1;
        }
        if key[pos..].starts_with("insert") {
            let mut after = pos + "insert".len();
            while after < bytes.len() && is_regex_space(bytes[after]) {
                after += 1;
            }
            if key[after..].starts_with("}}") {
                return true;
            }
        }
        search_from = start + 1;
    }
    false
}

impl RunContext {
    /// Installs a fresh evaluator built from the current context.
    ///
    /// Convenience for tests and the runner setup path; equivalent to
    /// assigning `new_expression_evaluator()` into [`RunContext::expr_eval`].
    pub fn init_expression_evaluator(&mut self) {
        let evaluator = self.new_expression_evaluator();
        self.expr_eval = Some(Box::new(evaluator));
    }

    /// Creates an evaluator using the merged context environment.
    ///
    /// Mirrors `NewExpressionEvaluator` (`pkg/runner/expression.go:29-32`).
    pub fn new_expression_evaluator(&mut self) -> ExpressionEvaluator {
        let env = self.get_env().clone();
        self.new_expression_evaluator_with_env(env)
    }

    /// Creates an evaluator with an explicit `env` context map.
    ///
    /// Mirrors `NewExpressionEvaluatorWithEnv`
    /// (`pkg/runner/expression.go:34-104 @9ae6f10`): assembles `github`,
    /// `env`, `job`, `jobs`, `steps`, `runner`, `secrets`, `vars`, `strategy`,
    /// `matrix`, `needs`, and `inputs`, and installs the filesystem
    /// `hashFiles` adapter.
    pub fn new_expression_evaluator_with_env(
        &mut self,
        env: BTreeMap<String, String>,
    ) -> ExpressionEvaluator {
        let github = self.get_github_context();
        let inputs = get_evaluator_inputs(self, None, &github);
        let mut jobs = BTreeMap::new();
        if self.caller.is_some()
            && self.expr_eval.is_some()
            && let Some(run) = &self.run
        {
            for (job_name, job) in &run.workflow.jobs {
                jobs.insert(
                    job_name.clone(),
                    WorkflowCallResult {
                        outputs: job.outputs.clone(),
                    },
                );
            }
        }
        let job_context = self.get_job_context();
        let eval_env = EvalEnvironment {
            github: Some((&github).into()),
            env,
            job: Some((&job_context).into()),
            jobs: Some(jobs),
            steps: self
                .get_steps_context()
                .into_iter()
                .map(|(id, result)| (id, (&result).into()))
                .collect(),
            runner: self.runner.clone(),
            secrets: get_workflow_secrets(self),
            vars: get_workflow_vars(self),
            strategy: strategy_map(self.run.as_ref()),
            matrix: self.matrix.clone(),
            needs: needs_map(self.run.as_ref()),
            inputs,
        };
        ExpressionEvaluator::new(eval_env, self.eval_config("job"))
    }

    /// Creates an evaluator for step-level expressions.
    ///
    /// Mirrors `NewStepExpressionEvaluator` (`pkg/runner/expression.go:109-112
    /// @9ae6f10`) with `rc_inputs = false`.
    pub fn new_step_expression_evaluator(
        &mut self,
        step_env: &BTreeMap<String, String>,
    ) -> ExpressionEvaluator {
        self.new_step_expression_evaluator_ext(step_env, false)
    }

    /// Creates a step evaluator, optionally using job-level inputs.
    ///
    /// Mirrors `NewStepExpressionEvaluatorExt`
    /// (`pkg/runner/expression.go:114-168 @9ae6f10`): `jobs` is unavailable,
    /// `env` is the step environment, and `Config.Context` is `"step"`.
    pub fn new_step_expression_evaluator_ext(
        &mut self,
        step_env: &BTreeMap<String, String>,
        rc_inputs: bool,
    ) -> ExpressionEvaluator {
        let github = self.get_github_context();
        let inputs =
            get_evaluator_inputs(self, if rc_inputs { None } else { Some(step_env) }, &github);
        let job_context = self.get_job_context();
        let eval_env = EvalEnvironment {
            github: Some((&github).into()),
            env: step_env.clone(),
            job: Some((&job_context).into()),
            jobs: None,
            steps: self
                .get_steps_context()
                .into_iter()
                .map(|(id, result)| (id, (&result).into()))
                .collect(),
            runner: self.runner.clone(),
            secrets: get_workflow_secrets(self),
            vars: get_workflow_vars(self),
            strategy: strategy_map(self.run.as_ref()),
            matrix: self.matrix.clone(),
            needs: needs_map(self.run.as_ref()),
            inputs,
        };
        ExpressionEvaluator::new(eval_env, self.eval_config("step"))
    }

    fn eval_config(&self, context: &str) -> ExprConfig {
        ExprConfig {
            working_dir: self.config.workdir.clone(),
            context: context.to_owned(),
            run: job_run_status(self.run.as_ref()),
            hash_files: Some(Box::new(FsHashFilesSource)),
        }
    }
}
