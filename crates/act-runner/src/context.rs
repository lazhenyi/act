//! Runner context, environment, and pure helper calculations.
//!
//! Mirrors the context-related parts of `RunContext` in
//! `pkg/runner/run_context.go @9ae6f10`: GitHub context assembly, `env`
//! merging, runtime-action variables, job/step contexts, platform detection,
//! and job enablement checks. Container creation, mounts, and service
//! containers live in [`crate::container`].

use std::collections::BTreeMap;
use std::fmt;

use act_core::config::host_platform::is_host_platform;
use act_expr::Value;
use act_workflow::model::{GitInfo, GithubContext, JobContext, Run, StepResult};
use act_workflow::workflow::{Job, JobType, Step, runs_on_labels};

use crate::auth::create_signed_authorization_token;
use crate::container::ContainerEnvironment;
use crate::error::RunnerError;
use crate::expression::ExpressionEvaluator;
use crate::host::HostEnvironment;
use crate::log::MaskRegistry;
use crate::sha256::{hex, sha256};

pub use act_workflow::model::nested_map_lookup;

/// Runner configuration subset used by context and expression evaluation.
///
/// Mirrors the context-relevant fields of `Config` in
/// `pkg/runner/runner.go:33-83 @9ae6f10`. Container, caching, and execution
/// options are added by the container/step steps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    /// The user that triggered the event (`Actor`).
    pub actor: String,
    /// Path to the working directory (`Workdir`).
    pub workdir: String,
    /// Event name used for `github.event_name` (`EventName`).
    pub event_name: String,
    /// Default branch used when the event/git does not provide a ref.
    pub default_branch: String,
    /// Environment variables passed to `env` context assembly.
    pub env: BTreeMap<String, String>,
    /// Manually passed action inputs.
    pub inputs: BTreeMap<String, String>,
    /// Secrets exposed through the `secrets` context.
    pub secrets: BTreeMap<String, String>,
    /// Repository variables exposed through the `vars` context.
    pub vars: BTreeMap<String, String>,
    /// GitHub token exposed through `github.token`.
    pub token: String,
    /// Platform image overrides keyed by lowercase platform name.
    pub platforms: BTreeMap<String, String>,
    /// GitHub instance host (`github.com` or a GHES hostname).
    pub github_instance: String,
    /// Action repositories fetched from github.com instead of the configured
    /// GitHub Enterprise instance (`ReplaceGheActionWithGithubCom`).
    pub replace_ghe_action_with_github_com: Vec<String>,
    /// Token used when replacement fetches from github.com
    /// (`ReplaceGheActionTokenWithGithubCom`).
    pub replace_ghe_action_token_with_github_com: String,
    /// Git remote name used for repository discovery.
    pub remote_name: String,
    /// Artifact server storage path; non-empty enables runtime URLs.
    pub artifact_server_path: String,
    /// Artifact server bind address.
    pub artifact_server_addr: String,
    /// Artifact server bind port.
    pub artifact_server_port: String,
    /// HMAC key used to sign `ACTIONS_RUNTIME_TOKEN`.
    pub artifact_server_auth_key: Vec<u8>,
    /// Directory where the cache server stores caches (`CacheServerPath`);
    /// empty uses the user home default when the cache server is configured.
    pub cache_server_path: String,
    /// External base URL advertised by the cache server
    /// (`CacheServerExternalURL`).
    pub cache_server_external_url: String,
    /// Address the cache server binds and advertises (`CacheServerAddr`).
    pub cache_server_addr: String,
    /// Port the cache server binds; `0` selects an ephemeral port
    /// (`CacheServerPort`).
    pub cache_server_port: u16,
    /// Disable the cache server (`NoCacheServer`).
    pub no_cache_server: bool,
    /// Path to the event JSON file (`EventPath`).
    pub event_path: String,
    /// Log raw step output at info level when true (`LogOutput`).
    pub log_output: bool,
    /// Disable secret masking in presentation (`InsecureSecrets`).
    pub insecure_secrets: bool,
    /// User matrix filters keyed by matrix dimension (`Matrix`).
    pub matrix: BTreeMap<String, BTreeMap<String, bool>>,
    /// Maximum number of concurrent jobs; values below 1 use the CPU count
    /// (`ConcurrentJobs`).
    pub concurrent_jobs: i64,
    /// Remove the host working directory even when the job fails (`AutoRemove`).
    pub auto_remove: bool,
    /// Disable container creation (`--dryrun`).
    pub dryrun: bool,
    /// Snapshot of the process environment injected by the composition root.
    pub process_env: BTreeMap<String, String>,
    /// Runtime overrides and clock for `ACTIONS_RUNTIME_*` variables.
    pub runtime: RuntimeEnvironment,
    /// Base directory for per-run host scratch directories (`ActionCacheDir`).
    pub action_cache_dir: String,
    /// Shared mask registry visible to the presentation formatter.
    pub masks: MaskRegistry,
    /// Bind the working directory instead of mounting a named workspace
    /// volume (`BindWorkdir`).
    pub bind_workdir: bool,
    /// Pull container images even when a matching local image exists
    /// (`ForcePull`).
    pub force_pull: bool,
    /// Keep job and service containers after a successful job
    /// (`ReuseContainers`).
    pub reuse_containers: bool,
    /// Desired container platform in `os/arch` form (`ContainerArchitecture`).
    pub container_architecture: String,
    /// Daemon socket URI bind-mounted into job containers, or `-` to skip
    /// mounting it (`ContainerDaemonSocket`).
    pub container_daemon_socket: String,
    /// Network mode for job containers (`ContainerNetworkMode`, `--network`).
    pub container_network_mode: String,
    /// Run job and service containers privileged (`Privileged`).
    pub privileged: bool,
    /// User namespace mode for containers (`UsernsMode`).
    pub userns_mode: String,
    /// Capabilities added to containers (`ContainerCapAdd`).
    pub container_cap_add: Vec<String>,
    /// Capabilities dropped from containers (`ContainerCapDrop`).
    pub container_cap_drop: Vec<String>,
    /// Operator container options for the job container (`ContainerOptions`).
    pub container_options: String,
    /// Policy for workflow container options: `auto`, `restrict`, or `allow`
    /// (`ContainerOptionsPolicy`).
    pub container_options_policy: String,
    /// Use cached action content without refetching when possible
    /// (`ActionOfflineMode`).
    pub action_offline_mode: bool,
    /// Rebuild local Dockerfile action images (`ForceRebuild`).
    pub force_rebuild: bool,
    /// Apply `.gitignore` rules when copying directories (`UseGitIgnore`).
    pub use_gitignore: bool,
    /// Run `actions/checkout` instead of copying local files (`NoSkipCheckout`).
    pub no_skip_checkout: bool,
    /// Map of local repository overrides (`LocalRepositories`).
    pub local_repositories: BTreeMap<String, String>,
}

/// Process-level overrides read by `set_action_runtime_vars`.
///
/// Go reads `ACTIONS_RUNTIME_URL`, `ACTIONS_RUNTIME_TOKEN`, and the clock
/// through package/process globals. Passing this value explicitly keeps
/// tests deterministic; use [`RuntimeEnvironment::from_process`] at the
/// composition boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeEnvironment {
    /// `ACTIONS_RUNTIME_URL` override, treated as unset when empty or `None`.
    pub actions_runtime_url: Option<String>,
    /// `ACTIONS_RUNTIME_TOKEN` override, treated as unset when empty or `None`.
    pub actions_runtime_token: Option<String>,
    /// Current Unix time in seconds used for token issue time.
    pub now_unix: i64,
}

impl RuntimeEnvironment {
    /// Reads the runtime environment variables from the current process.
    ///
    /// Empty values are mapped to `None`, matching Go's `os.Getenv(...) == ""`
    /// fallback checks. `now_unix` is supplied by the caller so the clock
    /// remains injectable.
    #[must_use]
    pub fn from_process(now_unix: i64) -> Self {
        let read = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        Self {
            actions_runtime_url: read("ACTIONS_RUNTIME_URL"),
            actions_runtime_token: read("ACTIONS_RUNTIME_TOKEN"),
            now_unix,
        }
    }
}

/// State for one job execution (`RunContext` in `pkg/runner/run_context.go`).
///
/// Host scratch files live in [`RunContext::host_env`] and container job state
/// in [`RunContext::container_env`]; expression contexts and runner file
/// command state are shared by both execution modes.
#[derive(Default)]
pub struct RunContext {
    /// Context name used in container naming (`Name`).
    pub name: String,
    /// Runner configuration.
    pub config: Config,
    /// Matrix values for the current job (`Matrix`).
    pub matrix: BTreeMap<String, Value>,
    /// Current workflow run.
    pub run: Option<Run>,
    /// Raw JSON payload of the triggering event (`EventJSON`).
    pub event_json: String,
    /// Cached environment map; `None` triggers workflow/job/config merging.
    pub env: Option<BTreeMap<String, String>>,
    /// Environment changes that must survive per-step env copies.
    pub global_env: BTreeMap<String, String>,
    /// Extra `PATH` entries appended during execution.
    pub extra_path: Vec<String>,
    /// Id/name of the currently running step (`CurrentStep`).
    pub current_step: String,
    /// Results of completed steps keyed by step id (`StepResults`).
    pub step_results: BTreeMap<String, StepResult>,
    /// Expression evaluator installed on this context (`ExprEval`).
    pub expr_eval: Option<Box<ExpressionEvaluator>>,
    /// Job display name used by scheduling/logging.
    pub job_name: String,
    /// Action path exposed through `github.action_path`.
    pub action_path: String,
    /// Runner context values (`RUNNER_OS`, `RUNNER_ARCH`, ...).
    ///
    /// Populated by the container/host environment step; empty until then.
    pub runner: BTreeMap<String, Value>,
    /// Calling run context for reusable workflows.
    pub caller: Option<Box<RunContext>>,
    /// Whether the job/run was cancelled.
    pub cancelled: bool,
    /// `::add-mask::` values shared with the log formatter.
    pub masks: MaskRegistry,
    /// Action state saved with `::save-state` keyed by step id.
    pub intra_action_state: BTreeMap<String, BTreeMap<String, String>>,
    /// Output remapping for composite/action steps.
    pub output_mappings: BTreeMap<(String, String), (String, String)>,
    /// Host-mode scratch environment for the current job.
    pub host_env: Option<HostEnvironment>,
    /// Container-mode job/services environment for the current job.
    pub container_env: Option<ContainerEnvironment>,
    /// Cached full path of the `node` executable for JavaScript actions
    /// (`nodeToolFullPath` in Go).
    pub node_tool_full_path: String,
    /// Step-id chain of enclosing composite actions, outermost first.
    pub composite_ancestors: Vec<String>,
    /// Container runtime shared with the job, used by docker steps/actions in
    /// host jobs and by step containers.
    pub container_runtime: Option<std::sync::Arc<dyn act_container::ContainerRuntime>>,
    /// Shared `cacheDir@ref -> directory` map for `--local-repository`
    /// overrides. Clones share the same map so a fetch mapping is visible to
    /// later archive reads across actions, reusable workflows, and jobs.
    pub local_repository_cache_dirs:
        Option<std::sync::Arc<std::sync::Mutex<BTreeMap<String, String>>>>,
    /// Resolved reusable-workflow sources on the current call chain, used to
    /// detect cycles and nesting depth.
    pub reusable_sources: Vec<String>,
    /// Error swallowed by a composite post step so the job result still fails.
    ///
    /// Mirrors `newCompositeStepLogExecutor` calling `common.SetJobError`
    /// (`pkg/runner/action_composite.go:222-236 @9ae6f10`).
    pub pending_job_error: Option<String>,
}

impl fmt::Display for RunContext {
    // Mirrors RunContext.String (pkg/runner/run_context.go:70-78 @9ae6f10):
    // "<workflow>/<name>", prefixed with the caller job name for reusable
    // workflows.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let workflow_name = self
            .run
            .as_ref()
            .map(|run| run.workflow.name.as_str())
            .unwrap_or("");
        let name = format!("{workflow_name}/{}", self.name);
        if let Some(caller) = &self.caller {
            write!(f, "{}/{}", caller.name, name)
        } else {
            f.write_str(&name)
        }
    }
}

impl RunContext {
    /// Builds a snapshot for a callee's `caller` field.
    ///
    /// Go stores a pointer to the calling `RunContext` in each callee; Rust
    /// cannot share the mutable context, so a detached copy is built for
    /// expression evaluation, display names, and container naming. The
    /// expression evaluator is rebuilt from the copied state like Go's
    /// `newRunContext` evaluator.
    pub(crate) fn clone_for_caller(&self) -> Self {
        let mut snapshot = RunContext {
            name: self.name.clone(),
            config: self.config.clone(),
            matrix: self.matrix.clone(),
            run: self.run.clone(),
            event_json: self.event_json.clone(),
            env: self.env.clone(),
            global_env: self.global_env.clone(),
            extra_path: self.extra_path.clone(),
            current_step: self.current_step.clone(),
            step_results: self.step_results.clone(),
            expr_eval: None,
            job_name: self.job_name.clone(),
            action_path: self.action_path.clone(),
            runner: self.runner.clone(),
            caller: self
                .caller
                .as_ref()
                .map(|caller| Box::new(caller.clone_for_caller())),
            cancelled: self.cancelled,
            masks: self.masks.clone(),
            intra_action_state: self.intra_action_state.clone(),
            output_mappings: self.output_mappings.clone(),
            host_env: self.host_env.clone(),
            container_env: self.container_env.clone(),
            node_tool_full_path: self.node_tool_full_path.clone(),
            composite_ancestors: self.composite_ancestors.clone(),
            container_runtime: self.container_runtime.clone(),
            local_repository_cache_dirs: self.local_repository_cache_dirs.clone(),
            reusable_sources: self.reusable_sources.clone(),
            pending_job_error: self.pending_job_error.clone(),
        };
        snapshot.init_expression_evaluator();
        snapshot
    }

    /// Builds the script basename for `step_id`, applying Go's composite
    /// `getScriptName` prefix chain (`pkg/runner/step_run.go:88-94 @9ae6f10`).
    #[must_use]
    pub fn composite_script_name(&self, step_id: &str) -> String {
        let mut name = step_id.to_owned();
        for ancestor in self.composite_ancestors.iter().rev() {
            name = format!("{ancestor}-composite-{name}");
        }
        name
    }

    /// Returns the current job, if the run and job id are set.
    #[must_use]
    pub fn job(&self) -> Option<&Job> {
        self.run.as_ref().and_then(|run| run.job())
    }

    fn config_env(&self, key: &str) -> String {
        self.config.env.get(key).cloned().unwrap_or_default()
    }

    fn own_env(&self, key: &str) -> String {
        self.env
            .as_ref()
            .and_then(|env| env.get(key))
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the merged environment for the context.
    ///
    /// Mirrors `GetEnv` in `pkg/runner/run_context.go:80-93 @9ae6f10`: when
    /// `env` is `None`, it is initialized from workflow `env`, job `env`, and
    /// `Config.Env` in that order (later maps win), then `ACT=true` is always
    /// set.
    pub fn get_env(&mut self) -> &mut BTreeMap<String, String> {
        if self.env.is_none() {
            let merged = if let Some(run) = &self.run
                && let Some(job) = run.job()
            {
                let job_env = job.env_map();
                merge_maps(&[&run.workflow.env, &job_env, &self.config.env])
            } else {
                BTreeMap::new()
            };
            self.env = Some(merged);
        }
        let env = self.env.get_or_insert_with(BTreeMap::new);
        env.insert("ACT".to_owned(), "true".to_owned());
        env
    }

    /// Returns the container name for the current job.
    ///
    /// Mirrors `jobContainerName` (`pkg/runner/run_context.go:95-97`).
    #[must_use]
    pub fn job_container_name(&self) -> String {
        create_container_name(&["act", &self.to_string()])
    }

    /// Builds the `job` context from step results and cancellation state.
    ///
    /// Mirrors `getJobContext` (`pkg/runner/run_context.go:929-944 @9ae6f10`):
    /// `cancelled` wins, any failed step conclusion yields `failure`, and
    /// everything else is `success`.
    #[must_use]
    pub fn get_job_context(&self) -> JobContext {
        let status = if self.cancelled {
            "cancelled"
        } else if self
            .step_results
            .values()
            .any(|result| result.conclusion == act_workflow::model::StepStatus::Failure)
        {
            "failure"
        } else {
            "success"
        };
        JobContext {
            status: status.to_owned(),
            ..JobContext::default()
        }
    }

    /// Returns a copy of the completed step results.
    ///
    /// Mirrors `getStepsContext` (`pkg/runner/run_context.go:946-948`).
    #[must_use]
    pub fn get_steps_context(&self) -> BTreeMap<String, StepResult> {
        self.step_results.clone()
    }

    /// Returns the job matrix map (`matrix` in `pkg/runner/run_context.go:703`).
    #[must_use]
    pub fn matrix(&self) -> &BTreeMap<String, Value> {
        &self.matrix
    }

    /// Records the job result (`result` in `pkg/runner/run_context.go:707-709`).
    pub fn result(&mut self, result: &str) {
        if let Some(run) = &mut self.run {
            let job_id = run.job_id.clone();
            if let Some(job) = run.workflow.jobs.get_mut(&job_id) {
                job.result = result.to_owned();
            }
        }
    }

    /// Returns the steps of the current job, or an empty slice if none.
    #[must_use]
    pub fn steps(&self) -> &[Step] {
        self.job().map(|job| job.steps.as_slice()).unwrap_or(&[])
    }

    /// Evaluates platform names from the job `runs-on` node.
    ///
    /// Mirrors `runsOnPlatformNames` (`pkg/runner/run_context.go:769-782
    /// @9ae6f10`): the raw node is evaluated through the expression evaluator
    /// (so `${{ ... }}` can yield a scalar or sequence) and then decoded into
    /// labels. Evaluation errors yield an empty list.
    #[must_use]
    pub fn runs_on_platform_names(&self) -> Vec<String> {
        let Some(job) = self.job() else {
            return Vec::new();
        };
        if job.raw_runs_on.is_null() {
            return Vec::new();
        }
        let mut node = job.raw_runs_on.clone();
        if let Some(evaluator) = &self.expr_eval
            && evaluator.evaluate_yaml_node(&mut node).is_err()
        {
            return Vec::new();
        }
        runs_on_labels(&node)
    }

    /// Returns the interpolated job container image, or `""` when none is set.
    ///
    /// Mirrors `containerImage` (`pkg/runner/run_context.go:743-752`).
    #[must_use]
    pub fn container_image(&self) -> String {
        let Some(job) = self.job() else {
            return String::new();
        };
        let Some(container) = job.container() else {
            return String::new();
        };
        match &self.expr_eval {
            Some(evaluator) => evaluator.interpolate(&container.image),
            None => container.image.clone(),
        }
    }

    /// Returns the configured image for the first matching `runs-on` label.
    ///
    /// Mirrors `runsOnImage` (`pkg/runner/run_context.go:754-767`), including
    /// lowercase platform lookup.
    #[must_use]
    pub fn runs_on_image(&self) -> String {
        for platform_name in self.runs_on_platform_names() {
            let key = platform_name.to_lowercase();
            if let Some(image) = self.config.platforms.get(&key)
                && !image.is_empty()
            {
                return image.clone();
            }
        }
        String::new()
    }

    /// Returns the container image or the `runs-on` platform image.
    ///
    /// Mirrors `platformImage` (`pkg/runner/run_context.go:784-789`).
    #[must_use]
    pub fn platform_image(&self) -> String {
        let container_image = self.container_image();
        if container_image.is_empty() {
            self.runs_on_image()
        } else {
            container_image
        }
    }

    /// Reports whether this job should run on the host rather than a container.
    ///
    /// Mirrors `IsHostEnv` (`pkg/runner/run_context.go:684-688`): no container
    /// image may be set and the `runs-on` platform image must match the shared
    /// host-platform check in `act-core`.
    #[must_use]
    pub fn is_host_env(&self) -> bool {
        let platform = self.runs_on_image();
        let image = self.container_image();
        image.is_empty() && is_host_platform(&platform)
    }

    /// Evaluates the job `if` condition and platform availability.
    ///
    /// Mirrors `isEnabled` (`pkg/runner/run_context.go:862-894 @9ae6f10`).
    /// When the condition is false the job result is recorded as `skipped`.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::InvalidIfExpression`] when the `if` expression
    /// fails, [`RunnerError::JobType`] for an invalid reusable workflow
    /// reference, or [`RunnerError::MissingJob`] /
    /// [`RunnerError::MissingExpressionEvaluator`] when the run context is
    /// incomplete.
    pub fn is_enabled(&mut self) -> Result<bool, RunnerError> {
        let Some(job) = self.job() else {
            return Err(RunnerError::MissingJob {
                job_id: self
                    .run
                    .as_ref()
                    .map(|run| run.job_id.clone())
                    .unwrap_or_default(),
            });
        };
        let if_value = job.if_value();
        let job_type_result = job.job_type();
        let run_job = {
            let evaluator = self
                .expr_eval
                .as_deref()
                .ok_or(RunnerError::MissingExpressionEvaluator)?;
            crate::expression::eval_bool(
                evaluator,
                &if_value,
                act_expr::DefaultStatusCheck::Success,
            )
            .map_err(|err| RunnerError::InvalidIfExpression {
                value: if_value.clone(),
                message: err.to_string(),
            })?
        };
        let job_type = match job_type_result {
            Ok(job_type) => job_type,
            Err(err) => return Err(RunnerError::JobType(err)),
        };
        if job_type == JobType::Invalid {
            return Ok(false);
        }
        if !run_job {
            self.result("skipped");
            return Ok(false);
        }
        if job_type != JobType::Default {
            return Ok(true);
        }
        Ok(!self.platform_image().is_empty())
    }

    /// Builds the `github` context using local repository git information.
    ///
    /// Convenience wrapper equivalent to
    /// [`RunContext::get_github_context_with`] passing the runner's
    /// `RepositoryGitInfo` implementation, which reads the checked-out ref,
    /// revision, and remote slug through `gix`.
    #[must_use]
    pub fn get_github_context(&self) -> GithubContext {
        self.get_github_context_with(&crate::git_info::RepositoryGitInfo)
    }

    /// Builds the `github` context using the supplied git lookup port.
    ///
    /// Mirrors `getGithubContext` in `pkg/runner/run_context.go:950-1051
    /// @9ae6f10`: config/`GITHUB_*` defaults, event JSON unmarshalling,
    /// repository/ref/sha resolution, ref type/name, and server URL defaults.
    /// Event-unmarshal and git failure logging is omitted here; fallbacks run
    /// exactly as in Go. `github.event_path` and container-path workspace
    /// rewriting require the job container and remain empty until the
    /// container step installs them.
    #[must_use]
    pub fn get_github_context_with(&self, git: &dyn GitInfo) -> GithubContext {
        let mut github = GithubContext {
            event: BTreeMap::new(),
            workflow: self
                .run
                .as_ref()
                .map(|run| run.workflow.name.clone())
                .unwrap_or_default(),
            run_attempt: self.config_env("GITHUB_RUN_ATTEMPT"),
            run_id: self.config_env("GITHUB_RUN_ID"),
            run_number: self.config_env("GITHUB_RUN_NUMBER"),
            actor: self.config.actor.clone(),
            event_name: self.config.event_name.clone(),
            action: self.current_step.clone(),
            token: self.config.token.clone(),
            job: self
                .run
                .as_ref()
                .map(|run| run.job_id.clone())
                .unwrap_or_default(),
            action_path: self.action_path.clone(),
            action_repository: self.own_env("GITHUB_ACTION_REPOSITORY"),
            action_ref: self.own_env("GITHUB_ACTION_REF"),
            repository_owner: self.config_env("GITHUB_REPOSITORY_OWNER"),
            retention_days: self.config_env("GITHUB_RETENTION_DAYS"),
            runner_perflog: self.config_env("RUNNER_PERFLOG"),
            runner_tracking_id: self.config_env("RUNNER_TRACKING_ID"),
            repository: self.config_env("GITHUB_REPOSITORY"),
            git_ref: self.config_env("GITHUB_REF"),
            sha: self.config_env("SHA_REF"),
            ref_name: self.config_env("GITHUB_REF_NAME"),
            ref_type: self.config_env("GITHUB_REF_TYPE"),
            base_ref: self.config_env("GITHUB_BASE_REF"),
            head_ref: self.config_env("GITHUB_HEAD_REF"),
            workspace: self.config_env("GITHUB_WORKSPACE"),
            ..GithubContext::default()
        };
        if github.run_attempt.is_empty() {
            github.run_attempt = "1".to_owned();
        }
        if github.run_id.is_empty() {
            github.run_id = "1".to_owned();
        }
        if github.run_number.is_empty() {
            github.run_number = "1".to_owned();
        }
        if github.retention_days.is_empty() {
            github.retention_days = "0".to_owned();
        }
        if github.runner_perflog.is_empty() {
            github.runner_perflog = "/dev/null".to_owned();
        }
        if github.actor.is_empty() {
            github.actor = "nektos/act".to_owned();
        }
        if !self.event_json.is_empty()
            && let Ok(serde_json::Value::Object(object)) =
                serde_json::from_str::<serde_json::Value>(&self.event_json)
        {
            github.event = object.into_iter().collect();
        }
        github.set_base_and_head_ref();
        let repo_path = self.config.workdir.clone();
        github.set_repository_and_owner(
            &self.config.github_instance,
            &self.config.remote_name,
            &repo_path,
            git,
        );
        if github.git_ref.is_empty() {
            github.set_ref(&self.config.default_branch, &repo_path, git);
        }
        if github.sha.is_empty() {
            github.set_sha(&repo_path, git);
        }
        github.set_ref_type_and_name();
        github.server_url = "https://github.com".to_owned();
        github.api_url = "https://api.github.com".to_owned();
        github.graphql_url = "https://api.github.com/graphql".to_owned();
        if self.config.github_instance != "github.com" {
            github.server_url = format!("https://{}", self.config.github_instance);
            github.api_url = format!("https://{}/api/v3", self.config.github_instance);
            github.graphql_url = format!("https://{}/api/graphql", self.config.github_instance);
        }
        let server_override = self.config_env("GITHUB_SERVER_URL");
        if !server_override.is_empty() {
            github.server_url = server_override;
        }
        let api_override = self.config_env("GITHUB_API_URL");
        if !api_override.is_empty() {
            github.api_url = api_override;
        }
        let graphql_override = self.config_env("GITHUB_GRAPHQL_URL");
        if !graphql_override.is_empty() {
            github.graphql_url = graphql_override;
        }
        if let Some(host) = &self.host_env {
            github.event_path = format!("{}/workflow/event.json", host.act_path_string());
            github.workspace = host.to_container_path(&self.config.workdir);
        } else if let Some(container) = &self.container_env {
            // Mirrors pkg/runner/run_context.go:980-981 @9ae6f10: container jobs
            // see the container act path and workspace path, not host paths.
            github.event_path = format!("{}/workflow/event.json", container.act_path());
            github.workspace = container.workspace().to_owned();
        }
        github
    }

    /// Merges GitHub-derived variables into `env`.
    ///
    /// Mirrors `withGithubEnv` (`pkg/runner/run_context.go:1096-1144
    /// @9ae6f10`): fixed `GITHUB_*`/`CI` keys, optional runtime variables when
    /// the artifact server path is configured, and `ImageOS` derived from the
    /// evaluated `runs-on` labels.
    pub fn with_github_env(
        &self,
        github: &GithubContext,
        env: &mut BTreeMap<String, String>,
        runtime: &RuntimeEnvironment,
    ) {
        let mut set = |key: &str, value: &str| {
            env.insert(key.to_owned(), value.to_owned());
        };
        set("CI", "true");
        set("GITHUB_WORKFLOW", &github.workflow);
        set("GITHUB_RUN_ATTEMPT", &github.run_attempt);
        set("GITHUB_RUN_ID", &github.run_id);
        set("GITHUB_RUN_NUMBER", &github.run_number);
        set("GITHUB_ACTION", &github.action);
        set("GITHUB_ACTION_PATH", &github.action_path);
        set("GITHUB_ACTION_REPOSITORY", &github.action_repository);
        set("GITHUB_ACTION_REF", &github.action_ref);
        set("GITHUB_ACTIONS", "true");
        set("GITHUB_ACTOR", &github.actor);
        set("GITHUB_REPOSITORY", &github.repository);
        set("GITHUB_EVENT_NAME", &github.event_name);
        set("GITHUB_EVENT_PATH", &github.event_path);
        set("GITHUB_WORKSPACE", &github.workspace);
        set("GITHUB_SHA", &github.sha);
        set("GITHUB_REF", &github.git_ref);
        set("GITHUB_REF_NAME", &github.ref_name);
        set("GITHUB_REF_TYPE", &github.ref_type);
        set("GITHUB_JOB", &github.job);
        set("GITHUB_REPOSITORY_OWNER", &github.repository_owner);
        set("GITHUB_RETENTION_DAYS", &github.retention_days);
        set("RUNNER_PERFLOG", &github.runner_perflog);
        set("RUNNER_TRACKING_ID", &github.runner_tracking_id);
        set("GITHUB_BASE_REF", &github.base_ref);
        set("GITHUB_HEAD_REF", &github.head_ref);
        set("GITHUB_SERVER_URL", &github.server_url);
        set("GITHUB_API_URL", &github.api_url);
        set("GITHUB_GRAPHQL_URL", &github.graphql_url);
        if !self.config.artifact_server_path.is_empty() {
            set_action_runtime_vars(self, env, runtime);
        }
        for platform_name in self.runs_on_platform_names() {
            if platform_name.is_empty() {
                continue;
            }
            let image_os = if platform_name == "ubuntu-latest" {
                "ubuntu20".to_owned()
            } else {
                // Mirrors strings.SplitN(strings.Replace(platformName, "-", "", 1), ".", 2)[0].
                platform_name
                    .replacen('-', "", 1)
                    .split('.')
                    .next()
                    .unwrap_or("")
                    .to_owned()
            };
            env.insert("ImageOS".to_owned(), image_os);
        }
    }
}

/// Merges string maps left to right, with later maps winning.
///
/// Mirrors `mergeMaps` (`pkg/runner/run_context.go:896-904 @9ae6f10`).
#[must_use]
pub fn merge_maps(maps: &[&BTreeMap<String, String>]) -> BTreeMap<String, String> {
    let mut merged = BTreeMap::new();
    for map in maps {
        for (key, value) in *map {
            merged.insert(key.clone(), value.clone());
        }
    }
    merged
}

/// Builds a deterministic Docker-style container name from `parts`.
///
/// Mirrors `createContainerName` (`pkg/runner/run_context.go:906-917
/// @9ae6f10`): parts joined with `-`, non-alphanumeric characters replaced
/// with `-`, runs collapsed once like Go `strings.ReplaceAll("--", "-")`,
/// trimmed to 63 bytes, trimmed of `-`, then suffixed with the full SHA-256
/// hex digest of the sanitized name.
#[must_use]
pub fn create_container_name(parts: &[&str]) -> String {
    let joined = parts.join("-");
    let replaced: String = joined
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let name = replaced.replace("--", "-");
    let hash = hex(&sha256(name.as_bytes()));
    let trimmed = trim_to_len(&name, 63).trim_matches('-');
    format!("{trimmed}-{hash}")
}

/// Returns the prefix of `s` capped at `limit` bytes.
///
/// Mirrors `trimToLen` (`pkg/runner/run_context.go:919-927 @9ae6f10`), except
/// that a limit landing inside a multi-byte character backs up to the previous
/// character boundary instead of panicking.
#[must_use]
pub fn trim_to_len(s: &str, limit: i64) -> &str {
    let mut end = if limit < 0 {
        0
    } else {
        (limit as usize).min(s.len())
    };
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Writes action runtime URL/token variables into `env`.
///
/// Mirrors `setActionRuntimeVars` (`pkg/runner/run_context.go:1146-1167
/// @9ae6f10`): process-provided URL/token win, otherwise the artifact server
/// address builds `http://<addr>:<port>/` and an HS256 token is signed with
/// the run id from `Config.Env["GITHUB_RUN_ID"]` (default `1`, invalid numbers
/// parse as `0` like Go's ignored `strconv.ParseInt` error).
pub fn set_action_runtime_vars(
    rc: &RunContext,
    env: &mut BTreeMap<String, String>,
    runtime: &RuntimeEnvironment,
) {
    let url = match &runtime.actions_runtime_url {
        Some(value) if !value.is_empty() => value.clone(),
        _ => format!(
            "http://{}:{}/",
            rc.config.artifact_server_addr, rc.config.artifact_server_port
        ),
    };
    env.insert("ACTIONS_RUNTIME_URL".to_owned(), url.clone());
    env.insert("ACTIONS_RESULTS_URL".to_owned(), url);
    let token = match &runtime.actions_runtime_token {
        Some(value) if !value.is_empty() => value.clone(),
        _ => {
            let run_id = match rc.config.env.get("GITHUB_RUN_ID") {
                Some(value) => value.parse::<i64>().unwrap_or(0),
                None => 1,
            };
            create_signed_authorization_token(
                &rc.config.artifact_server_auth_key,
                run_id,
                run_id,
                run_id,
                runtime.now_unix,
            )
        }
    };
    env.insert("ACTIONS_RUNTIME_TOKEN".to_owned(), token);
}
