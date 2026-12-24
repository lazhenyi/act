//! Pure execution planner for validated workflows.
//!
//! The planner turns validated [`Workflow`] models into [`Plan`] values: an
//! ordered list of [`Stage`]s, each holding [`Run`]s that may execute in
//! parallel. It performs no filesystem, network, clock, or process I/O;
//! loading workflow files belongs to the composition root (`act-cli`).
//!
//! Determinism: jobs are iterated in sorted job-id order (via `BTreeMap`),
//! making stage membership and run order within a stage reproducible.

use crate::trigger::{TriggerContext, TriggerFilterError, workflow_matches};
use crate::workflow::{Job, Workflow};
use crate::yaml::RawValue;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

/// Error raised while building the dependency graph for one workflow.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlannerError {
    /// At least one job depends on a job that cannot appear in an earlier
    /// stage (a cycle or a missing `needs` target).
    #[error("unable to build dependency graph for {workflow_name} ({workflow_file})")]
    DependencyGraph {
        /// Workflow display name (`Workflow::name`).
        workflow_name: String,
        /// Workflow source file (`Workflow::file`).
        workflow_file: String,
    },
}

/// One job from one workflow that must run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// Workflow that owns the job; shared so plans outlive the planner.
    pub workflow: Arc<Workflow>,
    /// Job id within [`Run::workflow`].
    pub job_id: String,
}

impl Run {
    /// Returns the job with workflow defaults applied.
    ///
    /// An empty `name` becomes `job_id` and an empty `if` becomes `success()`.
    /// The planner treats workflows as immutable, so this returns a borrow when
    /// no default is needed and an owned copy otherwise.
    #[must_use]
    pub fn job(&self) -> Option<Cow<'_, Job>> {
        let job = self.workflow.job(&self.job_id)?;
        defaulted_job(job, &self.job_id)
    }

    /// Returns the job name, falling back to the job id when the name is empty.
    #[must_use]
    pub fn name(&self) -> String {
        self.job()
            .map(|job| job.name.clone())
            .unwrap_or_else(|| self.job_id.clone())
    }
}

impl fmt::Display for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self.name();
        let label = if name.is_empty() { &self.job_id } else { &name };
        f.write_str(label)
    }
}

/// A group of runs that may execute in parallel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stage {
    /// Runs in this stage, ordered deterministically by job id.
    pub runs: Vec<Run>,
}

impl Stage {
    /// Returns the job ids of this stage's runs in run order.
    #[must_use]
    pub fn job_ids(&self) -> Vec<String> {
        self.runs.iter().map(|run| run.job_id.clone()).collect()
    }
}

/// Ordered stages to execute in series.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Stages to execute one after another.
    pub stages: Vec<Stage>,
}

impl Plan {
    /// Returns the longest run label in bytes across all stages.
    #[must_use]
    pub fn max_run_name_len(&self) -> usize {
        let mut max_len = 0;
        for stage in &self.stages {
            for run in &stage.runs {
                let run_len = run.to_string().len();
                if run_len > max_len {
                    max_len = run_len;
                }
            }
        }
        max_len
    }

    /// Merges stages into this plan by stage index.
    ///
    /// Existing runs come first, merged runs from `stages` are appended at the
    /// same index; missing stages on either side are kept unchanged.
    pub fn merge_stages(&mut self, stages: Vec<Stage>) {
        let old_stages = std::mem::take(&mut self.stages);
        let merged_len = old_stages.len().max(stages.len());
        let mut old_iter = old_stages.into_iter().map(Some);
        let mut new_iter = stages.into_iter().map(Some);
        let mut merged = Vec::with_capacity(merged_len);
        for _ in 0..merged_len {
            let mut runs = Vec::new();
            if let Some(Some(stage)) = old_iter.next() {
                runs.extend(stage.runs);
            }
            if let Some(Some(stage)) = new_iter.next() {
                runs.extend(stage.runs);
            }
            merged.push(Stage { runs });
        }
        self.stages = merged;
    }
}

/// Builds execution stages for `job_ids` and their transitive `needs`.
///
/// Only jobs that exist in `workflow` enter the graph; a missing dependency
/// therefore leaves an unsatisfiable edge and fails with
/// [`PlannerError::DependencyGraph`], as does a dependency cycle.
///
/// # Errors
///
/// Returns [`PlannerError::DependencyGraph`] when no remaining job can be
/// placed, either because of a cycle or because a `needs` target is absent.
// Dependency closure followed by topological stage rounds.
pub fn create_stages(
    workflow: &Arc<Workflow>,
    job_ids: &[String],
) -> Result<Vec<Stage>, PlannerError> {
    let mut dependencies: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut pending: Vec<String> = job_ids.to_vec();
    while !pending.is_empty() {
        let mut next = Vec::new();
        for job_id in pending.drain(..) {
            if dependencies.contains_key(&job_id) {
                continue;
            }
            if let Some(job) = workflow.job(&job_id) {
                let needs = job.needs();
                next.extend(needs.iter().cloned());
                dependencies.insert(job_id, needs);
            }
        }
        pending = next;
    }

    let mut stages: Vec<Stage> = Vec::new();
    let mut placed: BTreeSet<String> = BTreeSet::new();
    while !dependencies.is_empty() {
        let ready: Vec<String> = dependencies
            .iter()
            .filter(|(_, needs)| needs.iter().all(|need| placed.contains(need)))
            .map(|(job_id, _)| job_id.clone())
            .collect();
        if ready.is_empty() {
            return Err(PlannerError::DependencyGraph {
                workflow_name: workflow.name.clone(),
                workflow_file: workflow.file.clone(),
            });
        }
        let mut stage = Stage::default();
        for job_id in ready {
            dependencies.remove(&job_id);
            placed.insert(job_id.clone());
            stage.runs.push(Run {
                workflow: Arc::clone(workflow),
                job_id,
            });
        }
        stages.push(stage);
    }
    Ok(stages)
}

/// Planner over a set of validated workflows.
#[derive(Debug, Clone, Default)]
pub struct WorkflowPlanner {
    workflows: Vec<Arc<Workflow>>,
}

impl WorkflowPlanner {
    /// Creates a planner from owned workflows.
    #[must_use]
    pub fn new(workflows: Vec<Workflow>) -> Self {
        Self {
            workflows: workflows.into_iter().map(Arc::new).collect(),
        }
    }

    /// Returns the workflows in planner order.
    #[must_use]
    pub fn workflows(&self) -> &[Arc<Workflow>] {
        &self.workflows
    }

    /// Builds a plan for workflows triggered by `event_name`.
    ///
    /// Workflows without `on` events are skipped. A failing workflow records
    /// its error but does not prevent other workflows from being merged; the
    /// second return value is the last error encountered. With no workflows
    /// the plan is empty and no error is returned.
    pub fn plan_event(&self, event_name: &str) -> (Plan, Option<PlannerError>) {
        let mut plan = Plan::default();
        if self.workflows.is_empty() {
            return (plan, None);
        }
        let mut last_err = None;
        for workflow in &self.workflows {
            let events = workflow.on();
            if events.is_empty() {
                continue;
            }
            for event in events {
                if event == event_name {
                    match create_stages(workflow, &workflow.job_ids()) {
                        Ok(stages) => plan.merge_stages(stages),
                        Err(error) => last_err = Some(error),
                    }
                }
            }
        }
        (plan, last_err)
    }

    /// Builds a plan for workflows matching an event and its trigger filters.
    ///
    /// Unavailable filter inputs and invalid patterns are returned as errors;
    /// affected workflows are omitted rather than treated as matching. Every
    /// matching workflow whose dependency graph fails contributes an error.
    pub fn plan_event_filtered(
        &self,
        context: &TriggerContext,
    ) -> (Plan, Vec<TriggerFilterError>, Vec<PlannerError>) {
        let mut plan = Plan::default();
        let mut filter_errors = Vec::new();
        let mut graph_errors = Vec::new();
        for workflow in &self.workflows {
            match workflow_matches(workflow, context) {
                Ok(true) => match create_stages(workflow, &workflow.job_ids()) {
                    Ok(stages) => plan.merge_stages(stages),
                    Err(error) => graph_errors.push(error),
                },
                Ok(false) => {}
                Err(error) => filter_errors.push(error),
            }
        }
        (plan, filter_errors, graph_errors)
    }
    /// Builds a plan for one job id across all workflows.
    ///
    /// Unknown job ids produce no stages and no error. Each failing workflow
    /// records its error and the last one is returned.
    pub fn plan_job(&self, job_name: &str) -> (Plan, Option<PlannerError>) {
        let mut plan = Plan::default();
        let mut last_err = None;
        let job_ids = [job_name.to_owned()];
        for workflow in &self.workflows {
            match create_stages(workflow, &job_ids) {
                Ok(stages) => plan.merge_stages(stages),
                Err(error) => last_err = Some(error),
            }
        }
        (plan, last_err)
    }

    /// Builds a plan for every job in every workflow.
    ///
    /// # Errors
    ///
    /// The returned option holds the last [`PlannerError`] from workflows
    /// whose dependency graph could not be built; other workflows still
    /// contribute to the returned plan.
    pub fn plan_all(&self) -> (Plan, Option<PlannerError>) {
        let mut plan = Plan::default();
        if self.workflows.is_empty() {
            return (plan, None);
        }
        let mut last_err = None;
        for workflow in &self.workflows {
            match create_stages(workflow, &workflow.job_ids()) {
                Ok(stages) => plan.merge_stages(stages),
                Err(error) => last_err = Some(error),
            }
        }
        (plan, last_err)
    }

    /// Returns the sorted union of workflow events.
    ///
    /// A workflow's events are appended only when none of them already exist
    /// in the collected list, so a partially overlapping workflow contributes
    /// no new events.
    pub fn get_events(&self) -> Vec<String> {
        let mut events: Vec<String> = Vec::new();
        for workflow in &self.workflows {
            let workflow_events = workflow.on();
            let mut found = false;
            for existing in &events {
                if workflow_events.iter().any(|event| event == existing) {
                    found = true;
                    break;
                }
            }
            if !found {
                events.extend(workflow_events);
            }
        }
        events.sort();
        events
    }
}

fn defaulted_job<'a>(job: &'a Job, job_id: &str) -> Option<Cow<'a, Job>> {
    let needs_name = job.name.is_empty();
    let needs_if = job.if_value().is_empty();
    if !needs_name && !needs_if {
        return Some(Cow::Borrowed(job));
    }
    let mut owned = job.clone();
    if needs_name {
        owned.name = job_id.to_owned();
    }
    if needs_if {
        owned.if_condition = RawValue::String("success()".to_owned());
    }
    Some(Cow::Owned(owned))
}
