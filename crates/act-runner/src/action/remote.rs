//! Remote action resolution, caching, and metadata reading.

use super::*;

const MAX_SYMLINK_DEPTH: usize = 10;
const TRAMPOLINE_JS: &str = include_str!("../../assets/trampoline.js");

/// Action cache wrapper that emits cache info logs.
///
/// Wraps the remote action cache (optionally offline) and the local repository
/// cache so matched local repositories and parent fetches log in lookup order.
pub(crate) struct LoggedCache<'a> {
    base: GoGitActionCache,
    offline: Option<GoGitActionCacheOfflineMode>,
    local: Option<LocalRepositoryCache>,
    logger: &'a RunLogger,
    cache_root: String,
}

impl LoggedCache<'_> {
    fn git_path(&self, cache_dir: &str) -> PathBuf {
        Path::new(&self.cache_root).join(format!("{}.git", safe_filename(cache_dir)))
    }
}

/// Builds a logged cache honoring offline mode and `--local-repository`.
///
/// Offline mode wraps the bare git cache, and local repository overrides wrap
/// the result and share the cache-dir mapping state.
pub(crate) fn logged_action_cache<'a>(rc: &RunContext, logger: &'a RunLogger) -> LoggedCache<'a> {
    let cache_root = action_cache_root(rc);
    let base = GoGitActionCache::new(cache_root.clone());
    let offline = if rc.config.action_offline_mode {
        Some(GoGitActionCacheOfflineMode::new(base.clone()))
    } else {
        None
    };
    let local = if rc.config.local_repositories.is_empty() {
        None
    } else {
        let dirs = rc
            .local_repository_cache_dirs
            .clone()
            .unwrap_or_else(|| Arc::new(Mutex::new(BTreeMap::new())));
        Some(LocalRepositoryCache::with_cache_dirs(
            Arc::new(base.clone()),
            rc.config.local_repositories.clone(),
            dirs,
        ))
    };
    logger.emit_with_extra(
        LogLevel::Debug,
        format!("Prepared action cache at {cache_root}"),
        BTreeMap::from([
            (
                "actionCacheLayout".to_owned(),
                serde_json::json!(if rc.config.use_new_action_cache {
                    "v2"
                } else {
                    "legacy"
                }),
            ),
            (
                "actionOfflineMode".to_owned(),
                serde_json::json!(rc.config.action_offline_mode),
            ),
            (
                "localRepositoryCount".to_owned(),
                serde_json::json!(rc.config.local_repositories.len()),
            ),
        ]),
    );
    LoggedCache {
        base,
        offline,
        local,
        logger,
        cache_root,
    }
}

impl ActionCache for LoggedCache<'_> {
    fn fetch(
        &self,
        cache_dir: &str,
        url: &str,
        ref_: &str,
        token: &str,
    ) -> Result<String, ActionCacheError> {
        if let Some(local) = &self.local {
            self.logger
                .debug(format!("LocalRepositoryCache fetch {url} with ref {ref_}"));
            if let Some(destination) = local.match_local(cache_dir, url, ref_) {
                self.logger.info(format!(
                    "LocalRepositoryCache matched {url} with ref {ref_} to {destination}"
                ));
                return Ok(ref_.to_owned());
            }
            self.logger.info(format!(
                "LocalRepositoryCache not matched {url} with Ref {ref_}"
            ));
        }
        let git_path = self.git_path(cache_dir);
        if self.offline.is_some() {
            self.logger.info(format!(
                "GoGitActionCacheOfflineMode fetch content {url} with ref {ref_} at {}",
                git_path.display()
            ));
        }
        self.logger.info(format!(
            "GoGitActionCache fetch {url} with ref {ref_} at {}",
            git_path.display()
        ));
        match self.base.fetch(cache_dir, url, ref_, token) {
            Ok(sha) => {
                self.logger.info(format!(
                    "GoGitActionCache fetch {url} with ref {ref_} at {} resolved to {sha}",
                    git_path.display()
                ));
                if let Some(offline) = &self.offline
                    && offline.cached_sha(cache_dir, ref_).as_deref() != Some(sha.as_str())
                {
                    offline.store_sha(cache_dir, ref_, &sha)?;
                }
                Ok(sha)
            }
            Err(error) => {
                if let Some(offline) = &self.offline
                    && let Some(sha) = offline.cached_sha(cache_dir, ref_)
                {
                    self.logger.emit_with_extra(
                        LogLevel::Debug,
                        format!("Reused cached ref {ref_} for {url} after offline fetch failure"),
                        BTreeMap::from([
                            ("cacheDir".to_owned(), serde_json::json!(cache_dir)),
                            ("resolvedSha".to_owned(), serde_json::json!(sha)),
                        ]),
                    );
                    return Ok(sha);
                }
                Err(error)
            }
        }
    }

    fn get_tar_archive(
        &self,
        cache_dir: &str,
        sha: &str,
        include_prefix: &str,
    ) -> Result<Vec<u8>, ActionCacheError> {
        if let Some(local) = &self.local {
            if let Some(destination) = local.matched_destination(cache_dir, sha) {
                self.logger.info(format!(
                    "LocalRepositoryCache read cachedir {cache_dir} with ref {sha} and subpath '{include_prefix}' from {destination}"
                ));
                return local.read_local_tar_archive(cache_dir, sha, include_prefix);
            }
            self.logger.info(format!(
                "LocalRepositoryCache not matched cachedir {cache_dir} with Ref {sha} and subpath '{include_prefix}'"
            ));
        }
        let git_path = self.git_path(cache_dir);
        self.logger.info(format!(
            "GoGitActionCache get content {cache_dir} with sha {sha} subpath '{include_prefix}' at {}",
            git_path.display()
        ));
        self.base.get_tar_archive(cache_dir, sha, include_prefix)
    }
}

impl ActionStep {
    pub(super) async fn prepare_remote(
        &mut self,
        rc: &mut RunContext,
        logger: &RunLogger,
    ) -> Result<(), RunnerError> {
        if self.remote.is_some() && self.action.is_some() {
            return Ok(());
        }
        let remote = RemoteAction::parse(&self.step.uses).ok_or_else(|| RunnerError::Message {
            message: format!(
                "Expected format {{org}}/{{repo}}[/path]@ref. Actual '{}' Input string was not in a correct format",
                self.step.uses
            ),
        })?;
        let github = rc.get_github_context();
        let mut remote = remote;
        if !(self.step.uses.starts_with("https://") || self.step.uses.starts_with("http://")) {
            remote.url = github.server_url.clone();
        }
        let mut fetch_token = github.token.clone();
        let public_github_url = if rc
            .config
            .replace_ghe_action_github_com_url
            .trim()
            .is_empty()
        {
            "https://github.com".to_owned()
        } else {
            rc.config
                .replace_ghe_action_github_com_url
                .trim_end_matches('/')
                .to_owned()
        };
        // Matching GHE actions are fetched from github.com with the configured
        // token.
        let mut replaced_ghe = false;
        for action in &rc.config.replace_ghe_action_with_github_com {
            if format!("{}/{}", remote.org, remote.repo).eq_ignore_ascii_case(action) {
                remote.url = public_github_url.clone();
                fetch_token = rc.config.replace_ghe_action_token_with_github_com.clone();
                replaced_ghe = true;
            }
        }
        if remote.is_checkout()
            && is_local_checkout(&github, &self.step)
            && !rc.config.no_skip_checkout
        {
            logger.emit_with_extra(
                LogLevel::Debug,
                format!(
                    "Skipping remote fetch for local actions/checkout '{}'",
                    self.step.uses
                ),
                BTreeMap::from([("noSkipCheckout".to_owned(), serde_json::json!(false))]),
            );
            self.remote = Some(remote);
            return Ok(());
        }
        let cache_dir = format!("{}/{}", remote.org, remote.repo);
        let repo_url = format!("{}/{}", remote.url, cache_dir);
        logger.emit_with_extra(
            LogLevel::Debug,
            format!("Fetching remote action {repo_url} at ref {}", remote.ref_),
            BTreeMap::from([
                ("remoteUrl".to_owned(), serde_json::json!(repo_url)),
                ("remoteRef".to_owned(), serde_json::json!(remote.ref_)),
                ("replacedGhe".to_owned(), serde_json::json!(replaced_ghe)),
                (
                    "tokenProvided".to_owned(),
                    serde_json::json!(!fetch_token.is_empty()),
                ),
            ]),
        );
        let cache = self.cache(rc, logger);
        let sha = cache
            .fetch(&cache_dir, &repo_url, &remote.ref_, &fetch_token)
            .map_err(|error| RunnerError::Message {
                message: format!(
                    "failed to fetch \"{repo_url}\" version \"{}\": {error}",
                    remote.ref_
                ),
            })?;
        self.cache_dir = cache_dir.clone();
        self.resolved_sha = Some(sha.clone());
        self.remote = Some(remote.clone());
        self.action_repository = remote.repository();
        self.action_ref = remote.ref_.clone();
        self.action_dir = format!(
            "{}/{}",
            action_cache_root(rc),
            safe_filename(&self.step.uses)
        );

        let read_file = |filename: &str| -> Result<Vec<u8>, std::io::Error> {
            read_remote_action_file(&cache, &cache_dir, &sha, &remote.path, filename)
        };
        let action_dir = self.action_dir.clone();
        let write_file = |filename: &str, data: &[u8], mode: u32| -> Result<(), RunnerError> {
            if Path::new(&action_dir).is_dir() {
                rooted_write(&action_dir, filename, data, mode).map_err(|error| {
                    RunnerError::Message {
                        message: error.to_string(),
                    }
                })
            } else {
                if let Some(parent) = Path::new(filename).parent() {
                    std::fs::create_dir_all(parent).map_err(|error| RunnerError::Message {
                        message: error.to_string(),
                    })?;
                }
                std::fs::write(filename, data).map_err(|error| RunnerError::Message {
                    message: error.to_string(),
                })
            }
        };
        let action = read_action_impl(
            &self.step,
            &self.action_dir,
            &remote.path,
            read_file,
            write_file,
        )?;
        validate_remote_action_paths(
            &action.runs.main,
            &action.runs.pre,
            &action.runs.post,
            &action.runs.image,
            &remote.path,
        )
        .map_err(|error| RunnerError::Message {
            message: error.to_string(),
        })?;
        self.action_path_env = self
            .container_action_dir(rc, &remote_action_location(&self.action_dir, &remote.path))
            .1;
        self.action = Some(action);
        Ok(())
    }
}

// --- Action metadata reading ---

pub(crate) fn read_action_impl(
    step: &Step,
    action_dir: &str,
    action_path: &str,
    mut read_file: impl FnMut(&str) -> Result<Vec<u8>, std::io::Error>,
    mut write_file: impl FnMut(&str, &[u8], u32) -> Result<(), RunnerError>,
) -> Result<Action, RunnerError> {
    let mut all_errors: Vec<String> = Vec::new();
    let display = step.display_name();
    let mut add_error = |file_name: &str, error: Option<&std::io::Error>| {
        if let Some(error) = error {
            all_errors.push(format!(
                "failed to read '{file_name}' from action '{display}' with path '{action_path}' of step: {error}"
            ));
        } else {
            all_errors.clear();
        }
    };
    let mut content = None;
    let read_yml = read_file("action.yml");
    add_error("action.yml", read_yml.as_ref().err());
    let mut is_not_exist = read_yml
        .as_ref()
        .err()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    if let Ok(bytes) = &read_yml {
        content = Some(bytes.clone());
    }
    if is_not_exist {
        let read_yaml = read_file("action.yaml");
        add_error("action.yaml", read_yaml.as_ref().err());
        is_not_exist = read_yaml
            .as_ref()
            .err()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        if let Ok(bytes) = &read_yaml {
            content = Some(bytes.clone());
        }
        if is_not_exist {
            let read_dockerfile = read_file("Dockerfile");
            add_error("Dockerfile", read_dockerfile.as_ref().err());
            if read_dockerfile.is_ok() {
                return Ok(Action {
                    name: "(Synthetic)".to_owned(),
                    author: String::new(),
                    description: String::new(),
                    inputs: BTreeMap::new(),
                    outputs: BTreeMap::new(),
                    runs: act_workflow::action::ActionRuns {
                        using: ActionRunsUsing::Docker,
                        env: BTreeMap::new(),
                        main: String::new(),
                        pre: String::new(),
                        pre_if: "always()".to_owned(),
                        post: String::new(),
                        post_if: "always()".to_owned(),
                        image: "Dockerfile".to_owned(),
                        pre_entrypoint: String::new(),
                        entrypoint: String::new(),
                        post_entrypoint: String::new(),
                        args: Vec::new(),
                        steps: Vec::new(),
                    },
                    branding: act_workflow::action::Branding::default(),
                });
            }
            if let Some(value) = step.with.get("args") {
                let dest_rel = if action_path.is_empty() {
                    "trampoline.js".to_owned()
                } else {
                    format!(
                        "{}/trampoline.js",
                        action_path.replace('\\', "/").trim_end_matches('/')
                    )
                };
                let dest =
                    join_under(action_dir, &dest_rel).map_err(|error| RunnerError::Message {
                        message: error.to_string(),
                    })?;
                write_file(&dest.to_string_lossy(), TRAMPOLINE_JS.as_bytes(), 0o400)?;
                let default_cwd = if action_path.is_empty() {
                    action_dir.to_owned()
                } else {
                    format!("{action_dir}/{action_path}")
                };
                let mut inputs = BTreeMap::new();
                inputs.insert(
                    "cwd".to_owned(),
                    act_workflow::action::Input {
                        description: "(Actual working directory)".to_owned(),
                        required: false,
                        default: default_cwd,
                    },
                );
                inputs.insert(
                    "command".to_owned(),
                    act_workflow::action::Input {
                        description: "(Actual program)".to_owned(),
                        required: false,
                        default: value.clone(),
                    },
                );
                return Ok(Action {
                    name: "(Synthetic)".to_owned(),
                    author: String::new(),
                    description: String::new(),
                    inputs,
                    outputs: BTreeMap::new(),
                    runs: act_workflow::action::ActionRuns {
                        using: ActionRunsUsing::Node12,
                        env: BTreeMap::new(),
                        main: "trampoline.js".to_owned(),
                        pre: String::new(),
                        pre_if: "always()".to_owned(),
                        post: String::new(),
                        post_if: "always()".to_owned(),
                        image: String::new(),
                        pre_entrypoint: String::new(),
                        entrypoint: String::new(),
                        post_entrypoint: String::new(),
                        args: Vec::new(),
                        steps: Vec::new(),
                    },
                    branding: act_workflow::action::Branding::default(),
                });
            }
        }
    }
    if !all_errors.is_empty() {
        return Err(RunnerError::Message {
            message: all_errors.join("\n"),
        });
    }
    let Some(content) = content else {
        return Err(RunnerError::Message {
            message: format!(
                "failed to read 'action.yml' from action '{display}' with path '{action_path}' of step: not found"
            ),
        });
    };
    let text = String::from_utf8_lossy(&content);
    parse_action(&text).map_err(|error| RunnerError::Message {
        message: error.to_string(),
    })
}

fn read_remote_action_file(
    cache: &dyn ActionCache,
    cache_dir: &str,
    sha: &str,
    action_path: &str,
    filename: &str,
) -> Result<Vec<u8>, std::io::Error> {
    let mut spath = if action_path.is_empty() {
        filename.to_owned()
    } else {
        posix_join(action_path, filename)
    };
    for _ in 0..MAX_SYMLINK_DEPTH {
        let archive = cache
            .get_tar_archive(cache_dir, sha, &spath)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::NotFound, "not found"))?;
        let mut tar = tar::Archive::new(archive.as_slice());
        let mut entries = tar.entries().map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::NotFound, error.to_string())
        })?;
        let Some(entry) = entries.next() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "not found",
            ));
        };
        let mut entry = entry.map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::NotFound, error.to_string())
        })?;
        if entry.header().entry_type() == tar::EntryType::Symlink {
            let link = entry
                .link_name()
                .ok()
                .flatten()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            spath = act_actions::symlink_join(&spath, &link, ".")
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            continue;
        }
        let mut bytes = Vec::new();
        use std::io::Read;
        entry.read_to_end(&mut bytes).map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::NotFound, error.to_string())
        })?;
        return Ok(bytes);
    }
    Err(std::io::Error::other(format!(
        "max depth {MAX_SYMLINK_DEPTH} of symlinks exceeded while reading {spath}"
    )))
}
