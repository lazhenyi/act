//! Composite action execution, context construction, and output propagation.

use super::*;

impl ActionStep {
    pub(super) async fn exec_as_composite(
        &mut self,
        rc: &mut RunContext,
        logger: &RunLogger,
        cancellation: &CancellationToken,
    ) -> Result<(), RunnerError> {
        // Pre stages run before earlier job steps, so a composite context built
        // there carries a stale snapshot of the parent's PATH and environment.
        // Refresh those inherited values before main so entries added by prior
        // job steps are not overwritten when the composite result is applied.
        if let Some(composite) = &mut self.composite {
            let mut extra_path = rc.extra_path.clone();
            for entry in &composite.rc.extra_path {
                if !extra_path.contains(entry) {
                    extra_path.push(entry.clone());
                }
            }
            composite.rc.extra_path = extra_path;
            if rc.is_environment_case_insensitive() {
                merge_into_map_case_insensitive(&mut composite.rc.global_env, &[&rc.global_env]);
            } else {
                merge_into_map_case_sensitive(&mut composite.rc.global_env, &[&rc.global_env]);
            }
        }
        // Outputs and env updates are mapped even when a composite step failed,
        // before returning the collected job error.
        let composite_result = self
            .run_composite(StepStage::Main, rc, logger, cancellation)
            .await;
        let Some(action) = self.action.clone() else {
            composite_result?;
            return Ok(());
        };
        let Some(composite) = &mut self.composite else {
            return Ok(());
        };
        let composite_evaluator = composite.rc.new_expression_evaluator();
        let mut outputs = Vec::new();
        for (name, output) in &action.outputs {
            outputs.push((name.clone(), composite_evaluator.interpolate(&output.value)));
        }
        let composite_global_env = composite.rc.global_env.clone();
        let composite_extra_path = composite.rc.extra_path.clone();
        for (name, value) in outputs {
            set_step_output(rc, logger, &name, &value, rc.current_step.clone());
        }
        if rc.is_environment_case_insensitive() {
            merge_into_map_case_insensitive(&mut rc.global_env, &[&composite_global_env]);
            let env = rc.get_env();
            merge_into_map_case_insensitive(env, &[&composite_global_env]);
        } else {
            merge_into_map_case_sensitive(&mut rc.global_env, &[&composite_global_env]);
            let env = rc.get_env();
            merge_into_map_case_sensitive(env, &[&composite_global_env]);
        }
        rc.extra_path = composite_extra_path;
        composite_result
    }

    pub(super) async fn run_composite(
        &mut self,
        stage: StepStage,
        rc: &mut RunContext,
        logger: &RunLogger,
        cancellation: &CancellationToken,
    ) -> Result<(), RunnerError> {
        let Some(action) = self.action.clone() else {
            return Err(RunnerError::Message {
                message: "missing steps in composite action".to_owned(),
            });
        };
        if self.composite.is_none() {
            self.build_composite_context(rc, &action)?;
        }
        let Some(mut composite) = self.composite.take() else {
            return Err(RunnerError::Message {
                message: "missing steps in composite action".to_owned(),
            });
        };
        let result = match (&mut composite.steps, stage) {
            (Err(message), StepStage::Main) => Err(RunnerError::Message {
                message: message.clone(),
            }),
            (Err(_), StepStage::Pre | StepStage::Post) => Err(RunnerError::Message {
                message: "missing steps in composite action".to_owned(),
            }),
            (Ok(steps), StepStage::Pre) => {
                // Child pre errors are logged and swallowed, recording the job
                // error.
                let composite_logger = logger.with_composite_step(&self.step.id);
                for step in steps.iter_mut() {
                    let child_logger = if let Some(id) = step_step_id(step) {
                        composite_logger.with_composite_step(id)
                    } else {
                        composite_logger.clone()
                    };
                    if let Err(error) = step
                        .run_stage(
                            StepStage::Pre,
                            &mut composite.rc,
                            &child_logger,
                            cancellation,
                        )
                        .await
                    {
                        child_logger.error(error.to_string());
                        rc.pending_job_error = Some(error.to_string());
                    }
                }
                Ok(())
            }
            (Ok(steps), StepStage::Main) => {
                let composite_logger = logger.with_composite_step(&self.step.id);
                let mut first_error = None;
                for step in steps.iter_mut() {
                    let child_logger = if let Some(id) = step_step_id(step) {
                        composite_logger.with_composite_step(id)
                    } else {
                        composite_logger.clone()
                    };
                    if let Err(error) = step
                        .run_stage(
                            StepStage::Main,
                            &mut composite.rc,
                            &child_logger,
                            cancellation,
                        )
                        .await
                    {
                        child_logger.error(error.to_string());
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
                match first_error {
                    Some(error) => Err(error),
                    None => Ok(()),
                }
            }
            (Ok(steps), StepStage::Post) => {
                if steps.is_empty() {
                    // A composite action without steps has no post executor.
                    return {
                        self.composite = Some(composite);
                        Err(RunnerError::Message {
                            message: "missing steps in composite action".to_owned(),
                        })
                    };
                }
                let composite_logger = logger.with_composite_step(&self.step.id);
                for step in steps.iter_mut().rev() {
                    let child_logger = if let Some(id) = step_step_id(step) {
                        composite_logger.with_composite_step(id)
                    } else {
                        composite_logger.clone()
                    };
                    if let Err(error) = step
                        .run_stage(
                            StepStage::Post,
                            &mut composite.rc,
                            &child_logger,
                            cancellation,
                        )
                        .await
                    {
                        child_logger.error(error.to_string());
                        rc.pending_job_error = Some(error.to_string());
                    }
                }
                Ok(())
            }
        };
        self.composite = Some(composite);
        result
    }

    pub(super) fn build_composite_context(
        &mut self,
        parent: &mut RunContext,
        action: &Action,
    ) -> Result<(), RunnerError> {
        let remote = self.remote.clone();
        let mut github = parent.get_github_context();
        if self.kind == ActionKind::Remote
            && let Some(remote) = &remote
        {
            github.action_repository = remote.repository();
            github.action_ref = remote.ref_.clone();
        }
        let step_env = self.env.clone();
        let input_evaluator = parent.new_step_expression_evaluator_ext(&step_env, false);
        let mut env = BTreeMap::new();
        for (key, value) in &step_env {
            if !key.starts_with("INPUT_") {
                env.insert(key.clone(), value.clone());
            }
        }
        for (input_id, input) in &action.inputs {
            let env_key = input_env_key(input_id);
            if self.step.with.contains_key(input_id) && step_env.contains_key(&env_key) {
                if let Some(value) = step_env.get(&env_key) {
                    env.insert(env_key, value.clone());
                }
            } else {
                env.insert(env_key, input_evaluator.interpolate(&input.default));
            }
        }
        env.insert(
            "GITHUB_ACTION_REPOSITORY".to_owned(),
            github.action_repository.clone(),
        );
        env.insert("GITHUB_ACTION_REF".to_owned(), github.action_ref.clone());

        let run = parent.run.clone().map(|run| ModelRun {
            job_id: run.job_id.clone(),
            workflow: Workflow {
                name: run.workflow.name.clone(),
                jobs: BTreeMap::from([(run.job_id.clone(), Job::default())]),
                ..Workflow::default()
            },
        });
        let mut config = parent.config.clone();
        config.secrets = BTreeMap::new();
        let mut ancestors = parent.composite_ancestors.clone();
        ancestors.push(parent.current_step.clone());
        let mut composite_rc = RunContext {
            name: parent.name.clone(),
            job_name: parent.job_name.clone(),
            run,
            config,
            env: Some(env),
            global_env: parent.global_env.clone(),
            extra_path: parent.extra_path.clone(),
            step_results: BTreeMap::new(),
            action_path: self.action_path_env.clone(),
            masks: parent.masks.clone(),
            host_env: parent.host_env.clone(),
            container_env: parent.container_env.clone(),
            event_json: parent.event_json.clone(),
            node_tool_full_path: parent.node_tool_full_path.clone(),
            composite_ancestors: ancestors,
            container_runtime: parent.container_runtime.clone(),
            local_repository_cache_dirs: parent.local_repository_cache_dirs.clone(),
            ..RunContext::default()
        };
        composite_rc.init_expression_evaluator();
        let mut steps = Vec::new();
        let mut error = None;
        for (index, mut step) in action.runs.steps.clone().into_iter().enumerate() {
            if step.id.is_empty() {
                step.id = index.to_string();
            }
            let executor = StepExecutor::from_step(step, &composite_rc);
            if let StepExecutor::Invalid(message) = &executor {
                error = Some(message.clone());
                break;
            }
            steps.push(executor);
        }
        self.composite = Some(CompositeState {
            rc: composite_rc,
            steps: match error {
                Some(message) => Err(message),
                None => Ok(steps),
            },
        });
        Ok(())
    }
}

fn step_step_id(step: &StepExecutor) -> Option<&str> {
    match step {
        StepExecutor::Run(step) | StepExecutor::DockerUrl { step, .. } => Some(&step.id),
        StepExecutor::Action(action) => Some(&action.step.id),
        StepExecutor::Invalid(_) => None,
    }
}

// --- Composite helpers ---

fn set_step_output(
    rc: &mut RunContext,
    logger: &RunLogger,
    name: &str,
    value: &str,
    current_step: String,
) {
    let mut step_id = current_step;
    let mut output_name = name.to_owned();
    if let Some((mapped_step, mapped_output)) = rc
        .output_mappings
        .get(&(step_id.clone(), output_name.clone()))
    {
        step_id = mapped_step.clone();
        output_name = mapped_output.clone();
    }
    if !rc.step_results.contains_key(&step_id) {
        logger.emit(
            LogLevel::Info,
            format!("  \u{2757}  no outputs used step '{step_id}'"),
        );
        return;
    }
    let extra = BTreeMap::from([
        ("command".to_owned(), serde_json::json!("set-output")),
        ("name".to_owned(), serde_json::json!(output_name)),
        ("arg".to_owned(), serde_json::json!(value)),
    ]);
    logger.emit_with_extra(
        LogLevel::Info,
        format!("  \u{2699}  ::set-output:: {output_name}={value}"),
        extra,
    );
    if let Some(result) = rc.step_results.get_mut(&step_id) {
        result.outputs.insert(output_name, value.to_owned());
    }
}
