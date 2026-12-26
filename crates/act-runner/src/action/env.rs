//! Action environment setup and host/container command execution helpers.

use super::*;

pub(super) fn input_env_key(input_id: &str) -> String {
    let upper = input_id.to_uppercase();
    let mut key = String::from("INPUT_");
    for ch in upper.chars() {
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '-' {
            key.push(ch);
        } else {
            key.push('_');
        }
    }
    key.to_uppercase()
}

pub(super) fn setup_action_env(
    rc: &mut RunContext,
    step: &Step,
    env: &mut BTreeMap<String, String>,
    action: &Action,
    github: &act_workflow::model::GithubContext,
) -> Result<(), RunnerError> {
    rc.with_github_env(github, env, &rc.config.runtime);
    populate_saved_state(rc, &step.id, env);
    populate_inputs(rc, env, action);
    Ok(())
}

pub(super) fn populate_saved_state(
    rc: &RunContext,
    step_id: &str,
    env: &mut BTreeMap<String, String>,
) {
    if let Some(state) = rc.intra_action_state.get(step_id) {
        for (name, value) in state {
            env.insert(format!("STATE_{name}"), value.clone());
        }
    }
}

pub(super) fn populate_inputs(
    rc: &mut RunContext,
    env: &mut BTreeMap<String, String>,
    action: &Action,
) {
    let evaluator = rc.new_expression_evaluator();
    for (input_id, input) in &action.inputs {
        let key = input_env_key(input_id);
        env.entry(key)
            .or_insert_with(|| evaluator.interpolate(&input.default));
    }
}

pub(super) fn node_tool(rc: &RunContext, _env: &BTreeMap<String, String>) -> String {
    if rc.node_tool_full_path.is_empty() {
        "node".to_owned()
    } else {
        rc.node_tool_full_path.clone()
    }
}

pub(super) fn apply_extra_path_for(rc: &RunContext, env: &mut BTreeMap<String, String>) {
    if let Some(container) = &rc.container_env {
        apply_extra_path_container(rc, container, env);
    } else {
        apply_extra_path(rc, env);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn exec_in_job_container(
    rc: &mut RunContext,
    step: &Step,
    command: &[String],
    env: &BTreeMap<String, String>,
    workdir: &str,
    logger: &RunLogger,
    cancellation: &CancellationToken,
    timeout_minutes: Option<i64>,
    if_expression: &str,
    stage: StepStage,
) -> Result<(), RunnerError> {
    if let Some(host) = rc.host_env.clone() {
        let mut resolved = command.to_vec();
        let Some(program) = resolved.first().cloned() else {
            return Err(RunnerError::Message {
                message: "Cannot find:  in PATH".to_owned(),
            });
        };
        let path = if Path::new(&program).is_absolute() {
            PathBuf::from(&program)
        } else {
            find_in_path(&program, env).ok_or_else(|| RunnerError::Message {
                message: format!("Cannot find: {program} in PATH"),
            })?
        };
        resolved[0] = path.to_string_lossy().into_owned();
        let working_directory = effective_working_directory(&host, workdir);
        execute_host_command(
            rc,
            &resolved,
            env,
            &working_directory,
            logger,
            cancellation,
            timeout_minutes,
            if_expression,
            stage,
            step,
        )
        .await
    } else if let Some(container) = rc.container_env.clone() {
        execute_container_command(
            rc,
            &container,
            command,
            env,
            workdir,
            logger,
            cancellation,
            timeout_minutes,
            if_expression,
            stage,
        )
        .await
    } else {
        Err(RunnerError::Message {
            message: "host environment is not initialized".to_owned(),
        })
    }
}
