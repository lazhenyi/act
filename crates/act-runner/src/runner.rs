//! Plan-level orchestration of jobs in host and container mode.
//!
//! Stages run sequentially, runs within a stage run concurrently using
//! async/await, `JoinSet`, and `Semaphore`, and matrix members run
//! concurrently up to the resolved `max-parallel`. Container jobs and service
//! containers are wired through [`crate::container`]; action steps through
//! `action.rs` and `act-actions`; reusable workflow calls through the
//! `reusable` module.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use act_container::ContainerRuntime;
use act_core::logging::{EventSink, LogLevel, MatrixFields};
use act_expr::Value;
use act_workflow::RawValue;
use act_workflow::model::Run as ModelRun;
use act_workflow::planner::{Plan, Run as PlanRun};
use act_workflow::workflow::Step;
use serde_json::json;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::action::{StepExecutor, initialize_node_tool};
use crate::container::start_job_container;
use crate::context::{Config, RunContext};
use crate::error::RunnerError;
use crate::host::HostEnvironment;
use crate::log::RunLogger;
use crate::step::{StepStage, matrix_value_to_json};

/// Result of one job matrix member execution.
#[derive(Debug, Clone)]
pub(crate) struct JobExecution {
    /// Aggregated job result recorded in the plan (`success`, `failure`,
    /// `skipped`), or `None` when the job produced no result (empty steps or
    /// unsupported platform).
    pub(crate) result: Option<String>,
    /// Result before job-level `continue-on-error` and for matrix fail-fast.
    pub(crate) raw_result: Option<String>,
}

impl JobExecution {
    fn from_result(result: &str) -> Self {
        Self {
            result: Some(result.to_owned()),
            raw_result: Some(result.to_owned()),
        }
    }
}

/// Result of running one planner `Run` (all of its matrix members).
#[derive(Debug)]
struct RunGroupOutcome {
    run_index: usize,
    results: Vec<(usize, JobExecution)>,
    /// Final shared job outputs after in-place interpolation across matrix
    /// members.
    outputs: BTreeMap<String, String>,
}

type StageOutcome = Result<RunGroupOutcome, RunnerError>;

/// Prepared matrix member ready to execute.
#[derive(Debug, Clone)]
struct PreparedMember {
    matrix: BTreeMap<String, Value>,
    matrix_fields: MatrixFields,
    name: String,
    job_name: String,
    full_name: String,
}

/// Prepared expansion of one planner `Run`.
#[derive(Debug, Clone)]
struct PreparedRun {
    max_parallel: usize,
    fail_fast: bool,
    members: Vec<PreparedMember>,
}

/// Executes plans for a fixed runner configuration.
#[derive(Clone)]
pub struct Runner {
    config: Config,
    event_json: String,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    local_repository_cache_dirs: Option<Arc<Mutex<BTreeMap<String, String>>>>,
    concurrency: Arc<crate::concurrency::ConcurrencyCoordinator>,
}

impl fmt::Debug for Runner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Runner")
            .field("config", &self.config)
            .field("event_json", &self.event_json)
            .field("has_container_runtime", &self.runtime.is_some())
            .field(
                "has_local_repository_cache",
                &self.local_repository_cache_dirs.is_some(),
            )
            .finish()
    }
}

impl Runner {
    /// Creates a runner, loading event JSON from `Config::event_path` or
    /// synthesizing `{"inputs": ...}` from `Config::inputs`.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::Message`] when the event path cannot be read.
    pub fn new(config: Config) -> Result<Self, RunnerError> {
        let mut event_json = "{}".to_owned();
        if !config.event_path.is_empty() {
            event_json = std::fs::read_to_string(&config.event_path).map_err(|error| {
                RunnerError::Message {
                    message: error.to_string(),
                }
            })?;
        } else if !config.inputs.is_empty() {
            event_json = json!({ "inputs": config.inputs }).to_string();
        }
        let local_repository_cache_dirs = if config.local_repositories.is_empty() {
            None
        } else {
            Some(Arc::new(Mutex::new(BTreeMap::new())))
        };
        Ok(Self {
            config,
            event_json,
            runtime: None,
            local_repository_cache_dirs,
            concurrency: Arc::new(crate::concurrency::ConcurrencyCoordinator::default()),
        })
    }

    /// Builds a runner for a nested reusable-workflow plan, sharing the
    /// caller's local-repository cache mappings and container runtime.
    pub(crate) fn nested(
        config: Config,
        event_json: String,
        runtime: Option<Arc<dyn ContainerRuntime>>,
        local_repository_cache_dirs: Option<Arc<Mutex<BTreeMap<String, String>>>>,
    ) -> Self {
        Self {
            config,
            event_json,
            runtime,
            local_repository_cache_dirs,
            concurrency: Arc::new(crate::concurrency::ConcurrencyCoordinator::default()),
        }
    }

    /// Attaches the container runtime used for non-host jobs and services.
    ///
    /// The CLI composition root constructs the daemon adapter and passes it
    /// here; tests inject a fake [`ContainerRuntime`] through the same seam.
    #[must_use]
    pub fn with_container_runtime(mut self, runtime: Arc<dyn ContainerRuntime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    /// Returns the immutable runner configuration.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Executes every stage in `plan`, writing job results and outputs back
    /// into the plan's workflow jobs.
    ///
    /// Stages run sequentially, runs within a stage run concurrently up to
    /// `Config::get_concurrent_jobs`, and matrix members run concurrently up
    /// to the resolved `max-parallel`. After all stages a failed job produces
    /// `Job '<run>' failed`.
    ///
    /// # Errors
    ///
    /// Returns job setup/evaluation errors immediately, or the final failed
    /// job error from `handleFailure`.
    pub async fn run_plan(
        &self,
        plan: &mut Plan,
        sink: Arc<dyn EventSink>,
    ) -> Result<(), RunnerError> {
        self.run_plan_with_cancellation(plan, sink, CancellationToken::new())
            .await
    }

    /// Executes `plan` with an explicit cancellation token.
    ///
    /// # Errors
    ///
    /// Same as [`Runner::run_plan`].
    pub async fn run_plan_with_cancellation(
        &self,
        plan: &mut Plan,
        sink: Arc<dyn EventSink>,
        cancellation: CancellationToken,
    ) -> Result<(), RunnerError> {
        let logger = RunLogger::new(Some(sink));
        let (services, cache_url) =
            crate::services::RunningServices::start_with_logger(&self.config, &logger).await?;
        let result = if let Some(cache_url) = cache_url {
            let mut effective = self.clone();
            effective
                .config
                .env
                .insert("ACTIONS_CACHE_URL".to_owned(), cache_url);
            effective
                .run_plan_inner(plan, logger.clone(), cancellation, None)
                .await
        } else {
            self.run_plan_inner(plan, logger.clone(), cancellation, None)
                .await
        };
        services.shutdown_with_logger(&logger).await;
        result
    }

    /// Executes `plan` without starting in-process artifact or cache servers.
    ///
    /// Distributed workers call this entry point because a remote scheduler
    /// owns the artifact/cache services and supplies their URLs and tokens in
    /// [`Config::runtime`]. Local execution keeps using
    /// [`Runner::run_plan_with_cancellation`], which starts those services.
    ///
    /// # Errors
    ///
    /// Same as [`Runner::run_plan`].
    pub async fn run_plan_without_services(
        &self,
        plan: &mut Plan,
        sink: Arc<dyn EventSink>,
        cancellation: CancellationToken,
    ) -> Result<(), RunnerError> {
        let logger = RunLogger::new(Some(sink));
        self.run_plan_inner(plan, logger, cancellation, None).await
    }

    /// Runs `plan` with an optional calling context for reusable workflows.
    ///
    /// Every callee `RunContext` sees the caller job through `rc.caller`. The
    /// nested plan keeps its own `max_job_name_len` and logs through a fresh
    /// root logger.
    pub(crate) async fn run_plan_inner(
        &self,
        plan: &mut Plan,
        base_logger: RunLogger,
        cancellation: CancellationToken,
        caller: Option<Box<RunContext>>,
    ) -> Result<(), RunnerError> {
        let concurrent_jobs = self.config.get_concurrent_jobs().max(1);
        let event_json = self.event_json.clone();
        let runtime = self.runtime.clone();
        let local_cache_dirs = self.local_repository_cache_dirs.clone();
        let mut max_job_name_len = 0usize;

        for stage_index in 0..plan.stages.len() {
            // Matrices and names are evaluated when the stage executor runs,
            // then the running maximum job-name width is applied to this
            // stage's jobs.
            let stage_prepared = self.prepare_stage(
                &plan.stages[stage_index].runs,
                &base_logger,
                caller.as_deref(),
                local_cache_dirs.as_ref(),
            );
            for prepared_run in &stage_prepared {
                for member in &prepared_run.members {
                    if member.full_name.len() > max_job_name_len {
                        max_job_name_len = member.full_name.len();
                    }
                }
            }

            // Executors start in planner order and up to `concurrent_jobs` run
            // at a time; max-parallel 1 therefore stays strictly ordered.
            let mut stage_tasks: JoinSet<StageOutcome> = JoinSet::new();
            let mut next_run = 0usize;
            let mut stage_results: Vec<Option<RunGroupOutcome>> =
                (0..stage_prepared.len()).map(|_| None).collect();
            let mut first_error: Option<RunnerError> = None;
            loop {
                while stage_tasks.len() < concurrent_jobs && next_run < stage_prepared.len() {
                    let run_index = next_run;
                    next_run += 1;
                    let prepared_run = stage_prepared[run_index].clone();
                    let plan_run = plan.stages[stage_index].runs[run_index].clone();
                    let config = self.config.clone();
                    let base_logger = base_logger.clone();
                    let event_json = event_json.clone();
                    let runtime = runtime.clone();
                    let local_cache_dirs = local_cache_dirs.clone();
                    let caller = caller
                        .as_deref()
                        .map(|ctx| Box::new(ctx.clone_for_caller()));
                    let token = cancellation.child_token();
                    let concurrency = Arc::clone(&self.concurrency);
                    stage_tasks.spawn(async move {
                        execute_run_group(
                            run_index,
                            prepared_run,
                            plan_run,
                            config,
                            base_logger,
                            event_json,
                            runtime,
                            token,
                            max_job_name_len,
                            caller,
                            local_cache_dirs,
                            concurrency,
                        )
                        .await
                    });
                }
                if stage_tasks.is_empty() {
                    break;
                }
                match stage_tasks.join_next().await {
                    Some(Ok(Ok(outcome))) => {
                        let run_index = outcome.run_index;
                        stage_results[run_index] = Some(outcome);
                    }
                    Some(Ok(Err(error))) => {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                    Some(Err(error)) => {
                        if first_error.is_none() {
                            first_error = Some(RunnerError::Message {
                                message: error.to_string(),
                            });
                        }
                    }
                    None => break,
                }
            }
            if let Some(error) = first_error {
                return Err(error);
            }

            for (run_index, outcome) in stage_results.into_iter().enumerate() {
                let Some(outcome) = outcome else {
                    continue;
                };
                let outputs = outcome.outputs;
                let mut any_failure = false;
                let mut any_success = false;
                let mut any_skipped = false;
                for (_, execution) in &outcome.results {
                    match execution.result.as_deref() {
                        Some("failure") => any_failure = true,
                        Some("success") => any_success = true,
                        Some("skipped") => any_skipped = true,
                        _ => {}
                    }
                }
                let aggregated = if any_failure {
                    Some("failure".to_owned())
                } else if any_skipped && !any_success {
                    Some("skipped".to_owned())
                } else if any_success {
                    Some("success".to_owned())
                } else {
                    None
                };
                apply_run_outcome(plan, stage_index, run_index, aggregated, Some(outputs));
            }
        }
        handle_failure(plan)
    }

    fn prepare_stage(
        &self,
        runs: &[PlanRun],
        base_logger: &RunLogger,
        caller: Option<&RunContext>,
        local_cache_dirs: Option<&Arc<Mutex<BTreeMap<String, String>>>>,
    ) -> Vec<PreparedRun> {
        let mut prepared_stage = Vec::with_capacity(runs.len());
        for run in runs {
            let workflow_name = run.workflow.name.clone();
            let mut job = run.job().map(|job| job.into_owned()).unwrap_or_default();
            if job.strategy.is_some() {
                let mut strategy_rc = build_run_context(
                    &self.config,
                    run,
                    &BTreeMap::new(),
                    &self.event_json,
                    caller,
                    local_cache_dirs,
                );
                strategy_rc.init_expression_evaluator();
                let mut raw_matrix = job
                    .strategy
                    .as_ref()
                    .map(|strategy| strategy.raw_matrix.clone())
                    .unwrap_or(RawValue::Null);
                if let Some(evaluator) = strategy_rc.expr_eval.as_ref()
                    && let Err(error) = evaluator.evaluate_yaml_node(&mut raw_matrix)
                {
                    base_logger.emit(
                        LogLevel::Error,
                        format!("Error while evaluating matrix: {error}"),
                    );
                }
                if let Some(strategy) = job.strategy.as_mut() {
                    if let Some(evaluator) = strategy_rc.expr_eval.as_ref() {
                        strategy.fail_fast_string =
                            evaluator.interpolate(&strategy.fail_fast_string);
                    }
                    strategy.raw_matrix = raw_matrix;
                }
            }
            let raw_matrixes = match job.matrixes() {
                Ok(matrixes) => matrixes,
                Err(error) => {
                    base_logger.emit(
                        LogLevel::Error,
                        format!("Error while get job's matrix: {error}"),
                    );
                    Vec::new()
                }
            };
            let selected = select_matrixes(&raw_matrixes, &self.config.matrix);
            let mut max_parallel = job
                .strategy
                .as_ref()
                .map_or(4, |strategy| strategy.max_parallel);
            if (selected.len() as i64) < max_parallel {
                max_parallel = selected.len() as i64;
            }
            let max_parallel = if max_parallel <= 0 {
                0
            } else {
                max_parallel as usize
            };
            let mut members = Vec::with_capacity(selected.len());
            for (index, raw_matrix) in selected.iter().enumerate() {
                let matrix: BTreeMap<String, Value> = raw_matrix
                    .iter()
                    .map(|(key, value)| (key.clone(), raw_value_to_value(value)))
                    .collect();
                let matrix_fields: MatrixFields = matrix
                    .iter()
                    .map(|(key, value)| (key.clone(), matrix_value_to_json(value)))
                    .collect();
                let mut rc = build_run_context(
                    &self.config,
                    run,
                    &matrix,
                    &self.event_json,
                    caller,
                    local_cache_dirs,
                );
                rc.init_expression_evaluator();
                let mut name = rc.new_expression_evaluator().interpolate(&run.to_string());
                let job_name = name.clone();
                if selected.len() > 1 {
                    name = format!("{}-{}", name, index + 1);
                }
                let full_name = if let Some(caller) = caller {
                    format!("{}/{workflow_name}/{name}", caller.name)
                } else if workflow_name.is_empty() {
                    name.clone()
                } else {
                    format!("{workflow_name}/{name}")
                };
                members.push(PreparedMember {
                    matrix,
                    matrix_fields,
                    name,
                    job_name,
                    full_name,
                });
            }
            let fail_fast = job
                .strategy
                .as_ref()
                .is_none_or(|strategy| bool_text(&strategy.fail_fast_string, true));
            prepared_stage.push(PreparedRun {
                max_parallel,
                fail_fast,
                members,
            });
        }
        prepared_stage
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_run_group(
    run_index: usize,
    prepared_run: PreparedRun,
    plan_run: PlanRun,
    config: Config,
    base_logger: RunLogger,
    event_json: String,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    token: CancellationToken,
    max_job_name_len: usize,
    caller: Option<Box<RunContext>>,
    local_cache_dirs: Option<Arc<Mutex<BTreeMap<String, String>>>>,
    concurrency: Arc<crate::concurrency::ConcurrencyCoordinator>,
) -> Result<RunGroupOutcome, RunnerError> {
    let shared_outputs: Arc<Mutex<BTreeMap<String, String>>> = Arc::new(Mutex::new(
        plan_run
            .job()
            .map(|job| job.outputs.clone())
            .unwrap_or_default(),
    ));
    let max_parallel = prepared_run.max_parallel.max(1);
    let fail_fast = prepared_run.fail_fast;
    let members = prepared_run.members;
    let mut tasks: JoinSet<(usize, Result<JobExecution, RunnerError>)> = JoinSet::new();
    let mut next_member = 0usize;
    let mut results: Vec<Option<JobExecution>> = (0..members.len()).map(|_| None).collect();
    let mut first_error: Option<RunnerError> = None;
    let mut fail_fast_tripped = false;
    let group_cancel = token.child_token();
    loop {
        while !fail_fast_tripped && tasks.len() < max_parallel && next_member < members.len() {
            let index = next_member;
            next_member += 1;
            let member = members[index].clone();
            let plan_run = plan_run.clone();
            let config = config.clone();
            let base_logger = base_logger.clone();
            let event_json = event_json.clone();
            let runtime = runtime.clone();
            let token = group_cancel.child_token();
            let shared_outputs = Arc::clone(&shared_outputs);
            let concurrency = Arc::clone(&concurrency);
            let member_caller = caller.as_deref().map(|ctx| ctx.clone_for_caller());
            let member_cache_dirs = local_cache_dirs.clone();
            tasks.spawn(async move {
                let mut rc = build_run_context(
                    &config,
                    &plan_run,
                    &member.matrix,
                    &event_json,
                    member_caller.as_ref(),
                    member_cache_dirs.as_ref(),
                );
                rc.name.clone_from(&member.name);
                rc.job_name.clone_from(&member.job_name);
                let job_display = format!("{:<width$}", member.full_name, width = max_job_name_len);
                let logger = base_logger.with_job(
                    job_display,
                    plan_run.job_id.clone(),
                    Some(member.matrix_fields.clone()),
                    config.dryrun,
                );
                rc.init_expression_evaluator();
                let group = evaluate_concurrency(&mut rc);
                let result = if let Some((group, cancel_in_progress)) = group {
                    match concurrency.acquire(group, cancel_in_progress, &token).await {
                        Some(_guard) => {
                            execute_job(
                                rc,
                                logger,
                                token,
                                &config,
                                &event_json,
                                runtime,
                                shared_outputs,
                            )
                            .await
                        }
                        None => Ok(JobExecution::from_result("cancelled")),
                    }
                } else {
                    execute_job(
                        rc,
                        logger,
                        token,
                        &config,
                        &event_json,
                        runtime,
                        shared_outputs,
                    )
                    .await
                };
                (index, result)
            });
        }
        if tasks.is_empty() {
            break;
        }
        match tasks.join_next().await {
            Some(Ok((index, Ok(execution)))) => {
                if fail_fast
                    && !fail_fast_tripped
                    && execution.raw_result.as_deref() == Some("failure")
                {
                    fail_fast_tripped = true;
                    group_cancel.cancel();
                }
                results[index] = Some(execution);
            }
            Some(Ok((_, Err(error)))) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
            Some(Err(error)) => {
                if first_error.is_none() {
                    first_error = Some(RunnerError::Message {
                        message: error.to_string(),
                    });
                }
            }
            None => break,
        }
    }
    if fail_fast_tripped {
        for result in &mut results {
            if result.is_none() {
                *result = Some(JobExecution::from_result("cancelled"));
            }
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    let results = results
        .into_iter()
        .enumerate()
        .filter_map(|(index, execution)| execution.map(|execution| (index, execution)))
        .collect();
    let outputs = shared_outputs
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    Ok(RunGroupOutcome {
        run_index,
        results,
        outputs,
    })
}

impl Config {
    /// Returns the maximum number of concurrent jobs.
    ///
    /// Explicit values `>= 1` win; otherwise the CPU count is used with a
    /// floor of 1.
    #[must_use]
    pub fn get_concurrent_jobs(&self) -> usize {
        if self.concurrent_jobs >= 1 {
            return self.concurrent_jobs as usize;
        }
        std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .max(1)
    }
}

fn build_run_context(
    config: &Config,
    run: &PlanRun,
    matrix: &BTreeMap<String, Value>,
    event_json: &str,
    caller: Option<&RunContext>,
    local_cache_dirs: Option<&Arc<Mutex<BTreeMap<String, String>>>>,
) -> RunContext {
    let workflow = (*run.workflow).clone();
    RunContext {
        config: config.clone(),
        run: Some(ModelRun {
            job_id: run.job_id.clone(),
            workflow,
        }),
        event_json: event_json.to_owned(),
        matrix: matrix.clone(),
        masks: config.masks.clone(),
        caller: caller.map(|ctx| Box::new(ctx.clone_for_caller())),
        reusable_sources: caller
            .map(|ctx| ctx.reusable_sources.clone())
            .unwrap_or_default(),
        local_repository_cache_dirs: local_cache_dirs.cloned(),
        ..RunContext::default()
    }
}

// Writes a job's result and outputs into every planner `Run` that shares the
// same workflow object, keeping mutations from one stage visible to later
// stages; `Arc<Workflow>` clones would otherwise diverge.
fn apply_run_outcome(
    plan: &mut Plan,
    stage_index: usize,
    run_index: usize,
    result: Option<String>,
    outputs: Option<BTreeMap<String, String>>,
) {
    let job_id = plan.stages[stage_index].runs[run_index].job_id.clone();
    let old_ptr = Arc::as_ptr(&plan.stages[stage_index].runs[run_index].workflow);
    let mut workflow = (*plan.stages[stage_index].runs[run_index].workflow).clone();
    if let Some(job) = workflow.jobs.get_mut(&job_id) {
        if let Some(result) = result {
            job.result = result;
        }
        if let Some(outputs) = outputs {
            job.outputs = outputs;
        }
    }
    let new_workflow = Arc::new(workflow);
    for stage in &mut plan.stages {
        for run in &mut stage.runs {
            if Arc::as_ptr(&run.workflow) == old_ptr {
                run.workflow = Arc::clone(&new_workflow);
            }
        }
    }
}

fn raw_value_to_value(value: &RawValue) -> Value {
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
        RawValue::Sequence(items) => Value::Array(items.iter().map(raw_value_to_value).collect()),
        RawValue::Mapping(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, value)| (key.clone(), raw_value_to_value(value)))
                .collect(),
        ),
    }
}

fn go_fmt_raw_value(value: &RawValue) -> String {
    match value {
        RawValue::Null => "<nil>".to_owned(),
        RawValue::Bool(flag) => flag.to_string(),
        RawValue::Number(number) => number.clone(),
        RawValue::String(text) => text.clone(),
        RawValue::Sequence(items) => {
            let parts: Vec<String> = items.iter().map(go_fmt_raw_value).collect();
            format!("[{}]", parts.join(" "))
        }
        RawValue::Mapping(entries) => {
            let mut sorted: BTreeMap<&str, &RawValue> = BTreeMap::new();
            for (key, value) in entries {
                sorted.insert(key.as_str(), value);
            }
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(key, value)| format!("{key}:{}", go_fmt_raw_value(value)))
                .collect();
            format!("map[{}]", parts.join(" "))
        }
    }
}

fn go_fmt_value(value: &Value) -> String {
    match value {
        Value::Null => "<nil>".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Int(number) => number.to_string(),
        Value::Float(number) => format!("{number}"),
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(go_fmt_value).collect();
            format!("[{}]", parts.join(" "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(key, value)| format!("{key}:{}", go_fmt_value(value)))
                .collect();
            format!("map[{}]", parts.join(" "))
        }
        Value::Struct { .. } | Value::Pointer { .. } => String::new(),
    }
}

fn format_matrix_map(matrix: &BTreeMap<String, Value>) -> String {
    let parts: Vec<String> = matrix
        .iter()
        .map(|(key, value)| format!("{key}:{}", go_fmt_value(value)))
        .collect();
    format!("map[{}]", parts.join(" "))
}

/// Converts a raw matrix combination into expression values.
#[must_use]
pub fn matrix_values_from_raw(raw_matrix: &BTreeMap<String, RawValue>) -> BTreeMap<String, Value> {
    raw_matrix
        .iter()
        .map(|(key, value)| (key.clone(), raw_value_to_value(value)))
        .collect()
}

/// Returns the matrix filter key used by [`select_matrixes`] for one value.
#[must_use]
pub fn matrix_filter_key(value: &RawValue) -> String {
    go_fmt_raw_value(value)
}

/// Evaluates a job's `runs-on` labels for one matrix combination.
///
/// The expression context is built without touching containers or executing
/// steps so a scheduler can match dynamic `runs-on` values such as
/// `matrix.os` or `inputs.runner` before dispatch.
#[must_use]
pub fn evaluate_runs_on_labels(
    config: &Config,
    workflow: &Arc<act_workflow::Workflow>,
    job_id: &str,
    raw_matrix: &BTreeMap<String, RawValue>,
    event_json: &str,
) -> Vec<String> {
    let mut rc = RunContext {
        config: config.clone(),
        run: Some(ModelRun {
            job_id: job_id.to_owned(),
            workflow: (**workflow).clone(),
        }),
        event_json: event_json.to_owned(),
        matrix: matrix_values_from_raw(raw_matrix),
        masks: config.masks.clone(),
        ..RunContext::default()
    };
    rc.init_expression_evaluator();
    rc.runs_on_platform_names()
}

/// Filters matrix combinations by user matrix inclusions.
///
/// For every dimension present in `target_matrix_values`, the original
/// combination's formatted value must be present in the allowed set;
/// combinations with another value are dropped.
#[must_use]
pub fn select_matrixes(
    original_matrixes: &[BTreeMap<String, RawValue>],
    target_matrix_values: &BTreeMap<String, BTreeMap<String, bool>>,
) -> Vec<BTreeMap<String, RawValue>> {
    let mut matrixes = Vec::new();
    for original in original_matrixes {
        let mut keep = true;
        for (key, value) in original {
            if let Some(allowed) = target_matrix_values.get(key) {
                let formatted = go_fmt_raw_value(value);
                if !allowed.get(&formatted).copied().unwrap_or(false) {
                    keep = false;
                }
            }
        }
        if keep {
            matrixes.push(original.clone());
        }
    }
    matrixes
}

fn handle_failure(plan: &Plan) -> Result<(), RunnerError> {
    for stage in &plan.stages {
        for run in &stage.runs {
            if let Some(job) = run.job()
                && job.result == "failure"
            {
                return Err(RunnerError::Message {
                    message: format!("Job '{run}' failed"),
                });
            }
        }
    }
    Ok(())
}

fn bool_text(text: &str, default: bool) -> bool {
    match text.trim() {
        "" => default,
        "1" | "t" | "T" | "TRUE" | "true" | "True" => true,
        "0" | "f" | "F" | "FALSE" | "false" | "False" => false,
        _ => default,
    }
}

fn evaluate_raw_bool(rc: &RunContext, value: &RawValue, default: bool) -> bool {
    let text = match value {
        RawValue::Bool(flag) => return *flag,
        RawValue::String(text) => text.clone(),
        RawValue::Number(number) => number.clone(),
        RawValue::Null | RawValue::Sequence(_) | RawValue::Mapping(_) => return default,
    };
    let interpolated = rc
        .expr_eval
        .as_ref()
        .map_or(text.clone(), |evaluator| evaluator.interpolate(&text));
    bool_text(&interpolated, default)
}

fn job_timeout_minutes(rc: &RunContext) -> Result<Option<f64>, RunnerError> {
    let Some(job) = rc.job() else {
        return Ok(None);
    };
    let raw = job.timeout_minutes.clone();
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let interpolated = rc
        .expr_eval
        .as_ref()
        .map_or(raw.clone(), |evaluator| evaluator.interpolate(&raw));
    match interpolated.trim().parse::<f64>() {
        Ok(minutes) if minutes.is_finite() && minutes > 0.0 => Ok(Some(minutes)),
        _ => Err(RunnerError::Message {
            message: format!(
                "invalid timeout-minutes value `{raw}` for job `{}`",
                job.name
            ),
        }),
    }
}

fn evaluate_concurrency(rc: &mut RunContext) -> Option<(String, bool)> {
    rc.init_expression_evaluator();
    let concurrency = rc
        .job()
        .and_then(|job| job.concurrency.clone())
        .or_else(|| {
            rc.run
                .as_ref()
                .and_then(|run| run.workflow.concurrency.clone())
        })?;
    let evaluator = rc.expr_eval.as_ref()?;
    let group = evaluator.interpolate(&concurrency.group).trim().to_owned();
    if group.is_empty() {
        return None;
    }
    let cancel_in_progress = concurrency
        .cancel_in_progress
        .as_ref()
        .map(|value| match value {
            RawValue::Bool(flag) => *flag,
            RawValue::String(text) => bool_text(&evaluator.interpolate(text), false),
            RawValue::Number(number) => number != "0",
            RawValue::Null | RawValue::Sequence(_) | RawValue::Mapping(_) => false,
        })
        .unwrap_or(false);
    Some((group, cancel_in_progress))
}

fn access_label(access: crate::job_policy::Access) -> &'static str {
    match access {
        crate::job_policy::Access::None => "none",
        crate::job_policy::Access::Read => "read",
        crate::job_policy::Access::Write => "write",
    }
}

fn permissions_summary(permissions: &crate::job_policy::PermissionSet) -> serde_json::Value {
    let scopes: BTreeMap<String, &'static str> = permissions
        .scopes
        .iter()
        .map(|(scope, access)| (scope.clone(), access_label(*access)))
        .collect();
    json!({
        "all": access_label(permissions.all),
        "scopes": scopes,
    })
}

fn apply_job_policy(rc: &mut RunContext, logger: &RunLogger) {
    let workflow_permissions = rc
        .run
        .as_ref()
        .and_then(|run| run.workflow.permissions.clone());
    let job_permissions = rc.job().and_then(|job| job.permissions.clone());
    let ceiling = rc.config.permission_ceiling.clone();
    let permissions = crate::job_policy::effective_permissions(
        workflow_permissions.as_ref(),
        job_permissions.as_ref(),
        ceiling.as_ref(),
    );
    let token_allowed = permissions
        .as_ref()
        .is_none_or(crate::job_policy::PermissionSet::allows_any);
    let narrowed_permissions = permissions
        .as_ref()
        .filter(|set| set.all == crate::job_policy::Access::None)
        .map(|set| {
            let scope_list = set
                .scopes
                .iter()
                .map(|(scope, access)| format!("{scope}: {}", access_label(*access)))
                .collect::<Vec<_>>();
            (scope_list, permissions_summary(set))
        });
    rc.config.permission_ceiling = permissions;
    if !token_allowed {
        rc.config.token.clear();
    }
    let environment = rc.job().and_then(|job| job.environment.clone());
    if let Some(environment) = environment {
        let (name, url) = if let Some(evaluator) = rc.expr_eval.as_ref() {
            (
                evaluator.interpolate(&environment.name).trim().to_owned(),
                environment
                    .url
                    .as_deref()
                    .map(|url| evaluator.interpolate(url)),
            )
        } else {
            (environment.name.trim().to_owned(), environment.url)
        };
        if !name.is_empty() {
            if let Some(url) = url.as_deref().filter(|url| !url.trim().is_empty()) {
                logger.info(format!("Using deployment environment '{name}' ({url})"));
            } else {
                logger.info(format!("Using deployment environment '{name}'"));
            }
            if let Some(variables) = rc.config.environment_variables.get(&name).cloned() {
                rc.config.vars.extend(variables);
            }
            if let Some(secrets) = rc.config.environment_secrets.get(&name).cloned() {
                for value in secrets.values() {
                    rc.config.masks.add(value.clone());
                }
                rc.config.secrets.extend(secrets);
            }
        }
    }
    let reserved: Vec<String> = rc
        .config
        .secrets
        .keys()
        .filter(|key| key.eq_ignore_ascii_case("GITHUB_TOKEN"))
        .cloned()
        .collect();
    for key in reserved {
        rc.config.secrets.remove(&key);
    }
    if token_allowed && !rc.config.token.is_empty() {
        rc.config
            .secrets
            .insert("GITHUB_TOKEN".to_owned(), rc.config.token.clone());
    }
    let token_exposed = token_allowed && !rc.config.token.is_empty();
    if token_exposed {
        logger.emit_with_extra(
            LogLevel::Debug,
            "GITHUB_TOKEN is exposed to the job",
            BTreeMap::from([
                ("tokenExposed".to_owned(), json!(true)),
                ("tokenSource".to_owned(), json!("github.token")),
            ]),
        );
    } else if !token_allowed {
        logger.emit_with_extra(
            LogLevel::Debug,
            "GITHUB_TOKEN exposure suppressed because effective permissions allow no scopes",
            BTreeMap::from([
                ("tokenExposed".to_owned(), json!(false)),
                ("tokenSuppressionReason".to_owned(), json!("permissions")),
            ]),
        );
    } else {
        logger.emit_with_extra(
            LogLevel::Debug,
            "GITHUB_TOKEN is not exposed because no configured token is available",
            BTreeMap::from([
                ("tokenExposed".to_owned(), json!(false)),
                ("tokenSuppressionReason".to_owned(), json!("no-token")),
            ]),
        );
    }
    if let Some((scope_list, summary)) = narrowed_permissions {
        let message = if scope_list.is_empty() {
            "Effective permissions declare no scopes; GITHUB_TOKEN exposure is suppressed and an opaque local token cannot be narrowed".to_owned()
        } else {
            format!(
                "Effective permissions are limited to [{}]; a local runner cannot narrow an opaque token per scope",
                scope_list.join(", ")
            )
        };
        logger.emit_with_extra(
            LogLevel::Debug,
            message,
            BTreeMap::from([
                ("effectivePermissions".to_owned(), summary),
                ("tokenExposed".to_owned(), json!(token_exposed)),
                ("tokenNarrowingEnforced".to_owned(), json!(false)),
            ]),
        );
    }
}

async fn execute_job(
    mut rc: RunContext,
    logger: RunLogger,
    cancellation: CancellationToken,
    config: &Config,
    event_json: &str,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    shared_outputs: Arc<Mutex<BTreeMap<String, String>>>,
) -> Result<JobExecution, RunnerError> {
    if rc.expr_eval.is_none() {
        rc.init_expression_evaluator();
    }
    apply_job_policy(&mut rc, &logger);
    // The evaluator snapshots vars/secrets, so rebuild it after environment
    // policy has selected the job-scoped values.
    rc.expr_eval = None;
    rc.init_expression_evaluator();
    logger.emit_with_extra(
        LogLevel::Debug,
        "Initialized expression context for job",
        BTreeMap::from([
            ("secretCount".to_owned(), json!(rc.config.secrets.len())),
            ("variableCount".to_owned(), json!(rc.config.vars.len())),
        ]),
    );
    let continue_on_error = rc
        .job()
        .and_then(|job| job.continue_on_error.clone())
        .map(|value| evaluate_raw_bool(&rc, &value, false))
        .unwrap_or(false);
    let timeout_minutes = job_timeout_minutes(&rc)?;
    logger.emit_with_extra(
        LogLevel::Debug,
        format!("Starting job '{}'", rc.job_name),
        BTreeMap::from([
            ("continueOnError".to_owned(), json!(continue_on_error)),
            ("timeoutMinutes".to_owned(), json!(timeout_minutes)),
        ]),
    );
    let job_cancellation = cancellation.child_token();
    let timed_out = Arc::new(AtomicBool::new(false));
    let timer = timeout_minutes.map(|minutes| {
        let token = job_cancellation.clone();
        let flag = Arc::clone(&timed_out);
        tokio::spawn(async move {
            let duration = std::time::Duration::from_secs_f64((minutes * 60.0).max(0.001));
            tokio::select! {
                () = token.cancelled() => {}
                () = tokio::time::sleep(duration) => {
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    token.cancel();
                }
            }
        })
    });
    let result = execute_job_inner(
        rc,
        logger.clone(),
        job_cancellation,
        config,
        event_json,
        runtime,
        shared_outputs,
    )
    .await;
    if let Some(timer) = timer {
        timer.abort();
    }
    let was_timed_out = timed_out.load(std::sync::atomic::Ordering::SeqCst);
    let mut execution = match result {
        Ok(execution) => execution,
        Err(error) if was_timed_out => {
            logger.error(format!(
                "Job timed out after {timeout_minutes:?} minutes: {error}"
            ));
            JobExecution::from_result("failure")
        }
        Err(error) => return Err(error),
    };
    if was_timed_out {
        logger.error("Job timed out");
        execution.result = Some("failure".to_owned());
        execution.raw_result = Some("failure".to_owned());
    }
    if continue_on_error && execution.raw_result.as_deref() == Some("failure") {
        execution.result = Some("success".to_owned());
        logger.emit_with_extra(
            LogLevel::Debug,
            "Job continue-on-error converted failure to success",
            BTreeMap::from([
                ("rawResult".to_owned(), json!("failure")),
                ("result".to_owned(), json!("success")),
            ]),
        );
    }
    logger.emit_with_extra(
        LogLevel::Debug,
        "Job execution finished",
        BTreeMap::from([
            ("result".to_owned(), json!(execution.result)),
            ("rawResult".to_owned(), json!(execution.raw_result)),
        ]),
    );
    Ok(execution)
}

async fn execute_job_inner(
    mut rc: RunContext,
    logger: RunLogger,
    cancellation: CancellationToken,
    config: &Config,
    event_json: &str,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    shared_outputs: Arc<Mutex<BTreeMap<String, String>>>,
) -> Result<JobExecution, RunnerError> {
    if rc.expr_eval.is_none() {
        rc.init_expression_evaluator();
    }
    let enabled = rc.is_enabled()?;
    if !enabled {
        let job_result = rc
            .run
            .as_ref()
            .and_then(|run| run.job().map(|job| job.result.clone()))
            .unwrap_or_default();
        if job_result == "skipped" {
            if let Some(job) = rc.job() {
                let extra = BTreeMap::from([("jobResult".to_owned(), json!("skipped"))]);
                logger.emit_with_extra(
                    LogLevel::Debug,
                    format!("Skipping job '{}' due to '{}'", job.name, job.if_value()),
                    extra,
                );
            }
            return Ok(JobExecution::from_result("skipped"));
        }
        for platform_name in rc.runs_on_platform_names() {
            logger.info(format!(
                "\u{1f6a7}  Skipping unsupported platform -- Try running with `-P {platform_name}=...`"
            ));
        }
        return Ok(JobExecution {
            result: None,
            raw_result: None,
        });
    }

    let job_type = rc
        .job()
        .map(act_workflow::workflow::Job::job_type)
        .transpose()
        .map_err(RunnerError::JobType)?
        .unwrap_or(act_workflow::workflow::JobType::Default);
    if job_type != act_workflow::workflow::JobType::Default {
        return crate::reusable::execute_reusable_workflow(
            rc,
            logger,
            cancellation,
            config,
            event_json,
            runtime,
            shared_outputs,
        )
        .await;
    }

    let run_label = rc
        .run
        .as_ref()
        .map(|run| {
            let name = run.job().map(|job| job.name.clone()).unwrap_or_default();
            if name.is_empty() {
                run.job_id.clone()
            } else {
                name
            }
        })
        .unwrap_or_default();
    let mut steps: Vec<Step> = rc.job().map(|job| job.steps.clone()).unwrap_or_default();
    if steps.is_empty() {
        logger.debug("No steps found");
        return Ok(JobExecution {
            result: None,
            raw_result: None,
        });
    }
    for (index, step) in steps.iter_mut().enumerate() {
        if step.id.is_empty() {
            step.id = index.to_string();
        }
    }
    for step in steps.iter() {
        let has_run = !step.run.is_empty();
        let has_uses = !step.uses.is_empty();
        if has_run && has_uses {
            return Err(RunnerError::Message {
                message: format!(
                    "Invalid run/uses syntax for job:{run_label} step:{}",
                    step.display_name()
                ),
            });
        }
        if !has_run && !has_uses {
            return Err(RunnerError::Message {
                message: format!(
                    "Invalid run/uses syntax for job:{run_label} step:{}",
                    step.display_name()
                ),
            });
        }
    }

    let setup_logger = logger.with_pseudo_step("--setup-job", "Set up job");
    setup_logger.info("\u{2b50} Run Set up job");
    rc.container_runtime = runtime.clone();
    let host_environment = rc.is_host_env();
    logger.emit_with_extra(
        LogLevel::Debug,
        if host_environment {
            "Selected host environment for job"
        } else {
            "Selected container environment for job"
        },
        BTreeMap::from([(
            "environment".to_owned(),
            json!(if host_environment {
                "host"
            } else {
                "container"
            }),
        )]),
    );
    if host_environment {
        let host = HostEnvironment::create(&config.action_cache_dir, &config.workdir)?;
        host.prepare_job_files(event_json)?;
        let runner_values = host.runner_context();
        rc.runner = runner_values
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect();
        rc.host_env = Some(host);
        let env = rc.get_env();
        for (key, value) in runner_values {
            env.insert(format!("RUNNER_{}", key.to_uppercase()), value);
        }
        for (key, value) in &config.process_env {
            if !env.contains_key(key) {
                env.insert(key.clone(), value.clone());
            }
        }
    } else {
        match start_job_container(&mut rc, config, &setup_logger, runtime.clone(), event_json).await
        {
            Ok(container) => {
                rc.runner = container
                    .runner_context()
                    .into_iter()
                    .map(|(key, value)| (key, Value::String(value)))
                    .collect();
                rc.container_env = Some(container);
            }
            Err(error) => {
                logger.error(error.to_string());
                let extra = BTreeMap::from([("stepResult".to_owned(), json!("failure"))]);
                setup_logger.emit_with_extra(
                    LogLevel::Info,
                    "  \u{274c}  Failure - Set up job",
                    extra,
                );
                return Ok(JobExecution::from_result("failure"));
            }
        }
    }
    {
        let extra = BTreeMap::from([("stepResult".to_owned(), json!("success"))]);
        setup_logger.emit_with_extra(LogLevel::Info, "  \u{2705}  Success - Set up job", extra);
    }
    initialize_node_tool(&mut rc).await;
    let mut executors: Vec<StepExecutor> = steps
        .iter()
        .cloned()
        .map(|step| StepExecutor::from_step(step, &rc))
        .collect();

    let mut job_error: Option<RunnerError> = None;
    if rc.run.is_some() {
        rc.init_expression_evaluator();
        let evaluator = rc.new_expression_evaluator();
        let _ = rc.get_env();
        if let Some(env) = rc.env.as_mut() {
            let keys: Vec<String> = env.keys().cloned().collect();
            for key in keys {
                if let Some(value) = env.get(&key).cloned() {
                    env.insert(key, evaluator.interpolate(&value));
                }
            }
        }
    }
    let mut pre_failed = false;
    for executor in &mut executors {
        if let Err(error) = executor
            .run_stage(StepStage::Pre, &mut rc, &logger, &cancellation)
            .await
        {
            logger.error(error.to_string());
            job_error.get_or_insert(error);
            pre_failed = true;
            break;
        }
    }
    if !pre_failed && !rc.matrix.is_empty() {
        logger.info(format!(
            "\u{1f9ea}  Matrix: {}",
            format_matrix_map(&rc.matrix)
        ));
    }
    if !pre_failed {
        for executor in &mut executors {
            match executor
                .run_stage(StepStage::Main, &mut rc, &logger, &cancellation)
                .await
            {
                Ok(()) => {
                    if cancellation.is_cancelled() && job_error.is_none() {
                        let error = RunnerError::Message {
                            message: "context canceled".to_owned(),
                        };
                        logger.error(error.to_string());
                        job_error = Some(error);
                    }
                }
                Err(error) => {
                    logger.error(error.to_string());
                    job_error.get_or_insert(error);
                }
            }
        }
    }
    let mut post_error: Option<RunnerError> = None;
    for index in (0..executors.len()).rev() {
        if let Err(error) = executors[index]
            .run_stage(StepStage::Post, &mut rc, &logger, &cancellation)
            .await
        {
            logger.error(error.to_string());
            if post_error.is_none() {
                post_error = Some(RunnerError::Message {
                    message: error.to_string(),
                });
            }
            job_error.get_or_insert(error);
        }
        if let Some(message) = rc.pending_job_error.take()
            && job_error.is_none()
        {
            job_error = Some(RunnerError::Message { message });
        }
    }
    if let Some(message) = rc.pending_job_error.take()
        && job_error.is_none()
    {
        job_error = Some(RunnerError::Message { message });
    }

    let complete_logger = logger.with_pseudo_step("--complete-job", "Complete job");
    complete_logger.info("\u{2b50} Run Complete job");
    if config.auto_remove || job_error.is_none() {
        complete_logger.info(format!("Cleaning up container for job {}", rc.job_name));
        if let Some(host) = &rc.host_env {
            host.remove();
        }
        if let Some(container) = rc.container_env.clone() {
            container
                .cleanup(&complete_logger, &rc.job_name, config.reuse_containers)
                .await;
        }
    }
    // Mutates the shared outputs map in place, so with max-parallel 1 the
    // first matrix member replaces each expression and later members see the
    // already-interpolated value. A mutex reproduces that read-modify-write
    // order without a data race.
    if let Ok(mut guard) = shared_outputs.lock() {
        let entries: Vec<(String, String)> = guard
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if !entries.is_empty() {
            let evaluator = rc.new_expression_evaluator();
            for (key, value) in entries {
                let interpolated = evaluator.interpolate(&value);
                if interpolated != value {
                    guard.insert(key, interpolated);
                }
            }
        }
    }
    {
        let extra = BTreeMap::from([("stepResult".to_owned(), json!("success"))]);
        complete_logger.emit_with_extra(
            LogLevel::Info,
            "  \u{2705}  Success - Complete job",
            extra,
        );
    }
    let mut job_result = if job_error.is_some() {
        "failure".to_owned()
    } else {
        "success".to_owned()
    };
    let existing_result = rc.job().map(|job| job.result.clone()).unwrap_or_default();
    if !rc.matrix.is_empty() && !existing_result.is_empty() {
        job_result = existing_result;
    }
    if job_error.is_some() {
        job_result = "failure".to_owned();
    }
    let message = if job_result == "success" {
        "\u{1f3c1}  Job succeeded"
    } else {
        "\u{1f3c1}  Job failed"
    };
    let extra = BTreeMap::from([("jobResult".to_owned(), json!(job_result))]);
    logger.emit_with_extra(LogLevel::Info, message, extra);
    if pre_failed {
        // Pre-stage failures abort remaining steps and propagate the original
        // error to the CLI instead of the generic `Job '<id>' failed`.
        if let Some(error) = job_error {
            return Err(error);
        }
    }
    if let Some(error) = post_error {
        // Wraps a post-stage error when the main pipeline returned nil.
        return Err(RunnerError::Message {
            message: format!("Error occurred running finally: {error} (original error: <nil>)"),
        });
    }
    Ok(JobExecution {
        result: Some(job_result.clone()),
        raw_result: Some(job_result),
    })
}
