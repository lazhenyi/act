//! Reusable workflow job execution.
//!
//! Local (`./.github/workflows/...`) and remote
//! (`owner/repo/.github/workflows/...@ref`) calls resolve their workflow,
//! plan `workflow_call`, and run the callee jobs with a `caller` context that
//! exposes `with` inputs, secret mappings or `secrets: inherit`, caller
//! display prefixes, and `on.workflow_call.outputs` remapping into the caller
//! job's outputs. Result and output propagation walks up every call level, so
//! an outermost caller receives values remapped by intermediate reusable jobs.
//! Active sources are tracked on the caller chain, rejecting cycles and
//! excessive nesting with a clear error instead of overflowing the stack.

use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::io::Read;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use act_actions::ActionCache;
use act_container::ContainerRuntime;
use act_core::logging::LogLevel;
use act_workflow::model::Run as ModelRun;
use act_workflow::planner::WorkflowPlanner;
use act_workflow::workflow::Workflow;
use act_workflow::{WorkflowError, YamlError, parse_workflow};
use tokio_util::sync::CancellationToken;

use crate::action::logged_action_cache;
use crate::context::{Config, RunContext};
use crate::error::RunnerError;
use crate::log::RunLogger;
use crate::runner::{JobExecution, Runner};

const MAX_REUSABLE_WORKFLOW_DEPTH: usize = 10;

struct RemoteReusableWorkflow {
    /// Explicit server origin (`https://host`) when the reference used a URL.
    url: Option<String>,
    org: String,
    repo: String,
    /// Workflow directory (`<platform>/workflows`) inside the repository.
    workflow_dir: String,
    filename: String,
    ref_: String,
}

/// Runs one reusable-workflow job call and returns its caller-side result.
///
/// # Errors
///
/// Returns a [`RunnerError`] when the `uses` reference is invalid, the path
/// escapes the repository, the workflow cannot be loaded or planned, the
/// nesting guard trips, or a callee job fails.
pub(crate) async fn execute_reusable_workflow(
    rc: RunContext,
    logger: RunLogger,
    cancellation: CancellationToken,
    config: &Config,
    event_json: &str,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    shared_outputs: Arc<Mutex<BTreeMap<String, String>>>,
) -> Result<JobExecution, RunnerError> {
    let job = rc.job().ok_or_else(|| RunnerError::MissingJob {
        job_id: rc
            .run
            .as_ref()
            .map(|run| run.job_id.clone())
            .unwrap_or_default(),
    })?;
    let job_type = job.job_type().map_err(RunnerError::JobType)?;
    let uses = job.uses.clone();
    logger.emit_with_extra(
        LogLevel::Debug,
        format!("Executing reusable workflow '{uses}'"),
        BTreeMap::from([
            (
                "reusableKind".to_owned(),
                serde_json::json!(match &job_type {
                    act_workflow::workflow::JobType::ReusableWorkflowLocal => "local",
                    act_workflow::workflow::JobType::ReusableWorkflowRemote => "remote",
                    act_workflow::workflow::JobType::Default
                    | act_workflow::workflow::JobType::Invalid => "invalid",
                }),
            ),
            (
                "reusableDepth".to_owned(),
                serde_json::json!(rc.reusable_sources.len()),
            ),
        ]),
    );
    let (source_key, workflow) = match job_type {
        act_workflow::workflow::JobType::ReusableWorkflowLocal => {
            let relative = uses.strip_prefix("./").unwrap_or(&uses);
            let path = act_actions::join_under(&config.workdir, relative).map_err(|error| {
                RunnerError::Message {
                    message: error.to_string(),
                }
            })?;
            let source_key = format!("local:{}", path.display());
            check_reusable_chain(&rc.reusable_sources, &source_key, &uses)?;
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let contents = fs::read_to_string(&path).map_err(|error| RunnerError::Message {
                message: error.to_string(),
            })?;
            let workflow = parse_loaded_workflow(&name, &contents)?;
            (source_key, workflow)
        }
        act_workflow::workflow::JobType::ReusableWorkflowRemote => {
            let remote = parse_remote_reusable_workflow(&uses).ok_or_else(|| {
                RunnerError::Message {
                    message: format!(
                        "expected format {{owner}}/{{repo}}/{{.github|.gitea|.forgejo}}/workflows/{{filename}}@{{ref}} (or an explicit https://host URL). Actual '{uses}' Input string was not in a correct format"
                    ),
                }
            })?;
            let source_key = format!(
                "remote:{}/{}@{}:{}",
                remote.org, remote.repo, remote.ref_, remote.filename
            );
            check_reusable_chain(&rc.reusable_sources, &source_key, &uses)?;
            let workflow = load_remote_reusable_workflow(&rc, &remote, &logger)?;
            (source_key, workflow)
        }
        act_workflow::workflow::JobType::Default | act_workflow::workflow::JobType::Invalid => {
            return Err(RunnerError::Message {
                message: format!("job '{}' is not a reusable workflow", uses),
            });
        }
    };

    logger.emit_with_extra(
        LogLevel::Debug,
        format!("Resolved reusable workflow '{uses}' from {source_key}"),
        BTreeMap::from([("reusableSource".to_owned(), serde_json::json!(source_key))]),
    );
    validate_reusable_call(&rc, &workflow)?;
    let planner = WorkflowPlanner::new(vec![workflow]);
    let (mut callee_plan, planner_error) = planner.plan_event("workflow_call");
    if let Some(error) = planner_error {
        return Err(RunnerError::Message {
            message: error.to_string(),
        });
    }

    let mut caller_snapshot = rc.clone_for_caller();
    let mut chain = rc.reusable_sources.clone();
    chain.push(source_key);
    caller_snapshot.reusable_sources.clone_from(&chain);

    let effective_config = rc.config.clone();
    let inner = Runner::nested(
        effective_config,
        event_json.to_owned(),
        runtime,
        rc.local_repository_cache_dirs.clone(),
    );
    // Erase the nested future type: reusable workflows can call reusable
    // workflows, and Rust's async-fn opaque type cycle checker requires a
    // boxed trait object at the recursive boundary.
    run_nested_plan(
        &inner,
        &mut callee_plan,
        logger.root(),
        cancellation.child_token(),
        Some(Box::new(caller_snapshot.clone_for_caller())),
    )
    .await?;

    let mut any_ran = false;
    let mut caller_result: Option<String> = None;
    let mut last_ran: Option<(String, Arc<Workflow>)> = None;
    for stage in &callee_plan.stages {
        for run in &stage.runs {
            let Some(job) = run.job() else {
                continue;
            };
            // Reusable callee jobs already had their result and outputs
            // applied to this plan by their own nested run, so they propagate
            // outward exactly like default jobs.
            if job.result == "success" || job.result == "failure" {
                any_ran = true;
                caller_result = Some(job.result.clone());
                last_ran = Some((run.job_id.clone(), Arc::clone(&run.workflow)));
            }
        }
    }
    if !any_ran {
        return Ok(JobExecution {
            result: None,
            raw_result: None,
        });
    }

    let caller_outputs = if let Some((job_id, workflow)) = last_ran {
        let mut eval_rc = RunContext {
            config: rc.config.clone(),
            run: Some(ModelRun {
                job_id,
                workflow: (*workflow).clone(),
            }),
            event_json: event_json.to_owned(),
            matrix: BTreeMap::new(),
            masks: config.masks.clone(),
            caller: Some(Box::new(caller_snapshot)),
            reusable_sources: chain,
            local_repository_cache_dirs: rc.local_repository_cache_dirs.clone(),
            ..RunContext::default()
        };
        eval_rc.init_expression_evaluator();
        let evaluator = eval_rc.new_expression_evaluator();
        let call_config = eval_rc
            .run
            .as_ref()
            .map(|run| run.workflow.workflow_call_config())
            .unwrap_or_default();
        let mut outputs = BTreeMap::new();
        for (name, output) in call_config.outputs {
            let once = evaluator.interpolate(&output.value);
            let twice = evaluator.interpolate(&once);
            outputs.insert(name, twice);
        }
        outputs
    } else {
        BTreeMap::new()
    };
    if let Ok(mut guard) = shared_outputs.lock() {
        guard.clear();
        guard.extend(caller_outputs);
    }
    Ok(JobExecution {
        result: caller_result.clone(),
        raw_result: caller_result,
    })
}

fn validate_reusable_call(rc: &RunContext, workflow: &Workflow) -> Result<(), RunnerError> {
    let config = workflow.workflow_call_config();
    let Some(job) = rc.job() else {
        return Ok(());
    };
    for key in job.with.keys() {
        if !config.inputs.contains_key(key) {
            return Err(RunnerError::Message {
                message: format!(
                    "Invalid input, {key} is not defined in the referenced workflow '{}'",
                    workflow.file
                ),
            });
        }
    }
    for (name, input) in &config.inputs {
        let Some(mut node) = job.with.get(name).cloned() else {
            if input.required && matches!(&input.default, act_workflow::RawValue::Null) {
                return Err(RunnerError::Message {
                    message: format!("Input required and not supplied: {name}"),
                });
            }
            continue;
        };
        if let Some(evaluator) = &rc.expr_eval {
            let _ = evaluator.evaluate_yaml_node(&mut node);
        }
        if !workflow_input_type_matches(&input.input_type, &node) {
            return Err(RunnerError::Message {
                message: format!(
                    "The type of the input '{name}' is not valid; expected type '{}'",
                    input.input_type
                ),
            });
        }
    }
    let passed_secrets = job.secrets();
    let inherit = job.inherit_secrets();
    for (name, secret) in &config.secrets {
        if !secret.required {
            continue;
        }
        let available = if inherit {
            rc.config
                .secrets
                .keys()
                .any(|candidate| candidate.eq_ignore_ascii_case(name))
        } else {
            passed_secrets
                .as_ref()
                .is_some_and(|secrets| secrets.keys().any(|key| key.eq_ignore_ascii_case(name)))
        };
        if !available {
            return Err(RunnerError::Message {
                message: format!("Secret {name} is required, but not provided"),
            });
        }
    }
    Ok(())
}

fn workflow_input_type_matches(input_type: &str, value: &act_workflow::RawValue) -> bool {
    use act_workflow::RawValue;
    match input_type {
        "boolean" => match value {
            RawValue::Bool(_) => true,
            RawValue::String(text) => {
                text.eq_ignore_ascii_case("true") || text.eq_ignore_ascii_case("false")
            }
            _ => false,
        },
        "number" => match value {
            RawValue::Number(_) => true,
            RawValue::String(text) => text.trim().parse::<f64>().is_ok(),
            _ => false,
        },
        "string" | "" => !matches!(
            value,
            RawValue::Mapping(_) | RawValue::Sequence(_) | RawValue::Null
        ),
        _ => true,
    }
}

// Boxes the nested future so recursive reusable-workflow calls do not form an
// async-fn opaque type cycle.
fn run_nested_plan<'a>(
    inner: &'a Runner,
    plan: &'a mut act_workflow::Plan,
    logger: RunLogger,
    cancellation: CancellationToken,
    caller: Option<Box<RunContext>>,
) -> Pin<Box<dyn Future<Output = Result<(), RunnerError>> + Send + 'a>> {
    Box::pin(inner.run_plan_inner(plan, logger, cancellation, caller))
}

fn check_reusable_chain(chain: &[String], source_key: &str, uses: &str) -> Result<(), RunnerError> {
    if let Some(position) = chain.iter().position(|source| source == source_key) {
        return Err(RunnerError::Message {
            message: format!(
                "reusable workflow cycle detected calling '{uses}' (already active at depth {})",
                position + 1
            ),
        });
    }
    if chain.len() >= MAX_REUSABLE_WORKFLOW_DEPTH {
        return Err(RunnerError::Message {
            message: format!(
                "reusable workflow nesting depth limit of {MAX_REUSABLE_WORKFLOW_DEPTH} exceeded at '{uses}'"
            ),
        });
    }
    Ok(())
}

fn parse_remote_reusable_workflow(uses: &str) -> Option<RemoteReusableWorkflow> {
    let (repo_part, ref_) = uses.rsplit_once('@')?;
    if ref_.is_empty() {
        return None;
    }
    let (url, path) = match repo_part
        .strip_prefix("https://")
        .or_else(|| repo_part.strip_prefix("http://"))
    {
        Some(rest) => {
            let (host, path) = rest.split_once('/')?;
            let scheme = if repo_part.starts_with("https://") {
                "https://"
            } else {
                "http://"
            };
            (Some(format!("{scheme}{host}")), path)
        }
        None => (None, repo_part),
    };
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() < 5 {
        return None;
    }
    let org = segments[0];
    let repo = segments[1];
    let platform_dir = segments[2];
    if segments[3] != "workflows" || !matches!(platform_dir, ".github" | ".gitea" | ".forgejo") {
        return None;
    }
    let filename = segments[4..].join("/");
    Some(RemoteReusableWorkflow {
        url,
        org: org.to_owned(),
        repo: repo.to_owned(),
        workflow_dir: format!("{platform_dir}/workflows"),
        filename,
        ref_: ref_.to_owned(),
    })
}

fn load_remote_reusable_workflow(
    rc: &RunContext,
    remote: &RemoteReusableWorkflow,
    logger: &RunLogger,
) -> Result<Workflow, RunnerError> {
    let github = rc.get_github_context();
    let cache_dir = format!("{}/{}@{}", remote.org, remote.repo, remote.ref_);
    let server_url = remote.url.as_deref().unwrap_or(&github.server_url);
    let repo_url = format!("{}/{}/{}", server_url, remote.org, remote.repo);
    let include_prefix = format!("{}/{}", remote.workflow_dir, remote.filename);
    logger.emit_with_extra(
        LogLevel::Debug,
        format!("Fetching remote reusable workflow from {repo_url}"),
        BTreeMap::from([
            ("remoteUrl".to_owned(), serde_json::json!(repo_url)),
            ("remoteRef".to_owned(), serde_json::json!(remote.ref_)),
            ("workflowPath".to_owned(), serde_json::json!(include_prefix)),
        ]),
    );
    let archive = {
        let cache = logged_action_cache(rc, logger);
        let sha = cache
            .fetch(&cache_dir, &repo_url, &remote.ref_, &github.token)
            .map_err(|error| RunnerError::Message {
                message: error.to_string(),
            })?;
        cache
            .get_tar_archive(&cache_dir, &sha, &include_prefix)
            .map_err(|error| RunnerError::Message {
                message: error.to_string(),
            })?
    };
    let mut archive = tar::Archive::new(archive.as_slice());
    let mut entries = archive.entries().map_err(|error| RunnerError::Message {
        message: error.to_string(),
    })?;
    let Some(entry) = entries.next() else {
        return Err(RunnerError::Message {
            message: "unexpected EOF reading reusable workflow archive".to_owned(),
        });
    };
    let mut entry = entry.map_err(|error| RunnerError::Message {
        message: error.to_string(),
    })?;
    let mut content = Vec::new();
    entry
        .read_to_end(&mut content)
        .map_err(|error| RunnerError::Message {
            message: error.to_string(),
        })?;
    let text = String::from_utf8_lossy(&content);
    parse_loaded_workflow(&remote.filename, &text)
}

fn parse_loaded_workflow(name: &str, contents: &str) -> Result<Workflow, RunnerError> {
    match parse_workflow(contents, false) {
        Ok(mut workflow) => {
            workflow.file = name.to_owned();
            if workflow.name.is_empty() {
                workflow.name = name.to_owned();
            }
            workflow
                .validate_job_names()
                .map_err(|error| RunnerError::Message {
                    message: error.to_string(),
                })?;
            Ok(workflow)
        }
        Err(WorkflowError::Yaml(YamlError::EmptyDocument)) => Err(RunnerError::Message {
            message: format!("unable to read workflow '{name}': file is empty: EOF"),
        }),
        Err(error) => Err(RunnerError::Message {
            message: format!("workflow is not valid. '{name}': {error}"),
        }),
    }
}

#[cfg(test)]
mod validation_tests {
    use super::workflow_input_type_matches;
    use act_workflow::RawValue;

    #[test]
    fn validates_declared_input_types() {
        assert!(workflow_input_type_matches(
            "boolean",
            &RawValue::Bool(true)
        ));
        assert!(workflow_input_type_matches(
            "boolean",
            &RawValue::String("false".to_owned())
        ));
        assert!(!workflow_input_type_matches(
            "boolean",
            &RawValue::String("yes".to_owned())
        ));
        assert!(workflow_input_type_matches(
            "number",
            &RawValue::Number("7".to_owned())
        ));
        assert!(!workflow_input_type_matches(
            "number",
            &RawValue::String("many".to_owned())
        ));
        assert!(workflow_input_type_matches(
            "string",
            &RawValue::String("ok".to_owned())
        ));
        assert!(!workflow_input_type_matches("string", &RawValue::Null));
    }
}
