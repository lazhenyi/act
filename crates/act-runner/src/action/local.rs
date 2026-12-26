//! Local action preparation and host checkout helpers.

use super::*;

impl ActionStep {
    pub(super) async fn prepare_local(
        &mut self,
        rc: &mut RunContext,
        logger: &RunLogger,
    ) -> Result<(), RunnerError> {
        let action_dir =
            resolve_local_action_dir(&rc.config.workdir, &self.step.uses).map_err(|error| {
                RunnerError::Message {
                    message: error.to_string(),
                }
            })?;
        self.action_dir = action_dir.to_string_lossy().into_owned();
        logger.emit_with_extra(
            LogLevel::Debug,
            format!(
                "Resolved local action '{}' to {}",
                self.step.uses, self.action_dir
            ),
            BTreeMap::from([
                ("actionKind".to_owned(), serde_json::json!("local")),
                ("actionDir".to_owned(), serde_json::json!(self.action_dir)),
            ]),
        );

        let workspace_root = rc.config.workdir.clone();
        let relative = os_safe_relative_path(&self.action_dir, &workspace_root);
        let is_host = rc.host_env.is_some();
        let container_action_dir = if is_host {
            let host = rc.host_env.as_ref().unwrap();
            let base = host.to_container_path(&rc.config.workdir);
            if relative.is_empty() {
                // A local action at the workspace root reads from the copied
                // workspace root, where earlier steps may have written
                // action.yml/Dockerfile.
                base
            } else {
                lets_copy_host_action(rc, &action_dir, &self.step)?;
                format!("{base}/{relative}")
            }
        } else {
            let container = rc.container_env.as_ref().unwrap();
            if relative.is_empty() {
                container.workspace().to_owned()
            } else {
                format!("{}/{relative}", container.workspace())
            }
        };

        let reader_root = container_action_dir.clone();
        let host_mode = is_host;
        let mut prefetched: BTreeMap<String, Result<Vec<u8>, std::io::Error>> = BTreeMap::new();
        if !host_mode && let Some(container) = rc.container_env.clone() {
            for filename in ["action.yml", "action.yaml", "Dockerfile"] {
                let path = posix_join(&reader_root, filename);
                let result = match container.read_archive(&path).await {
                    Ok(archive) => act_container::archive::read_first_file_bytes_from_tar(&archive)
                        .map_err(|error| {
                            std::io::Error::new(std::io::ErrorKind::NotFound, error.to_string())
                        }),
                    Err(error) => Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        error.to_string(),
                    )),
                };
                prefetched.insert(filename.to_owned(), result);
            }
        }
        let read_file = move |filename: &str| -> Result<Vec<u8>, std::io::Error> {
            if host_mode {
                let full_path = posix_join(&reader_root, filename);
                std::fs::read(Path::new(&full_path)).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("lstat {full_path}: no such file or directory"),
                        )
                    } else {
                        error
                    }
                })
            } else {
                match prefetched.get(filename) {
                    Some(Ok(bytes)) => Ok(bytes.clone()),
                    Some(Err(error)) => Err(std::io::Error::new(error.kind(), error.to_string())),
                    None => Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "not found",
                    )),
                }
            }
        };
        let root_for_write = workspace_root.clone();
        let write_file = move |filename: &str, data: &[u8], mode: u32| -> Result<(), RunnerError> {
            rooted_write(&root_for_write, filename, data, mode).map_err(|error| {
                RunnerError::Message {
                    message: error.to_string(),
                }
            })
        };
        let action = read_action_impl(&self.step, &self.action_dir, "", read_file, write_file)?;
        self.action_path_env = container_action_dir;
        self.action = Some(action);
        Ok(())
    }

    pub(super) async fn maybe_copy_to_action_dir(
        &self,
        rc: &RunContext,
        logger: &RunLogger,
        action_path: &str,
        container_action_dir: &str,
    ) -> Result<(), RunnerError> {
        if self.kind != ActionKind::Remote {
            if self.kind == ActionKind::Local
                && let Some(host) = &rc.host_env
            {
                // Local actions execute from the copied host scratch path.
                let action_dir = PathBuf::from(&self.action_dir);
                let action_name = os_safe_relative_path(&self.action_dir, &rc.config.workdir);
                let action_name = if action_name.is_empty() {
                    action_dir
                        .file_name()
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    action_name
                };
                let dest =
                    PathBuf::from(host.to_container_path(&rc.config.workdir)).join(action_name);
                copy_dir_filtered(&action_dir, &dest, rc.config.use_gitignore)?;
            }
            return Ok(());
        }
        let mut dest = container_action_dir
            .strip_suffix(action_path)
            .unwrap_or(container_action_dir)
            .to_owned();
        if !dest.ends_with('/') {
            dest.push('/');
        }
        if rc.config.dryrun {
            return Ok(());
        }
        let cache = self.cache(rc, logger);
        let sha = self.resolved_sha.as_deref().unwrap_or("");
        let archive = cache
            .get_tar_archive(&self.cache_dir, sha, "")
            .map_err(|error| RunnerError::Message {
                message: error.to_string(),
            })?;
        if let Some(host) = &rc.host_env {
            host.extract_tar(Path::new(dest.trim_end_matches('/')), &archive)
                .map_err(|error| RunnerError::Message {
                    message: error.to_string(),
                })?;
        } else if let Some(container) = &rc.container_env {
            container.copy_archive_to_dir(&dest, &archive).await?;
            container.chown_path(logger, &dest).await;
        }
        Ok(())
    }
}

// --- Local helpers used above ---

pub(super) fn is_local_checkout(github: &act_workflow::model::GithubContext, step: &Step) -> bool {
    if step.step_type() != StepType::UsesActionRemote {
        return false;
    }
    let Some(remote) = RemoteAction::parse(&step.uses) else {
        return false;
    };
    if !remote.is_checkout() {
        return false;
    }
    if let Some(repository) = step.with.get("repository")
        && repository != &github.repository
    {
        return false;
    }
    if let Some(reference) = step.with.get("ref")
        && reference != &github.git_ref
    {
        return false;
    }
    true
}

pub(super) fn copy_dir_filtered(
    source: &Path,
    dest: &Path,
    _use_gitignore: bool,
) -> Result<(), RunnerError> {
    let _ = std::fs::remove_dir_all(dest);
    copy_dir_recursive(source, dest).map_err(|error| RunnerError::Message {
        message: error.to_string(),
    })
}

fn copy_dir_recursive(source: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    let mut entries: Vec<_> = std::fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let target = dest.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else if meta.file_type().is_symlink() {
            let link = std::fs::read_link(&path)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(link, &target)?;
            #[cfg(not(unix))]
            {
                let _ = link;
            }
        } else {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn lets_copy_host_action(
    rc: &mut RunContext,
    action_dir: &Path,
    step: &Step,
) -> Result<(), RunnerError> {
    if !action_dir.exists() {
        return Ok(());
    }
    let rel = os_safe_relative_path(&action_dir.to_string_lossy(), &rc.config.workdir);
    if rel.is_empty() {
        return Ok(());
    }
    let host = rc.host_env.as_ref().unwrap();
    let dest = PathBuf::from(host.to_container_path(&rc.config.workdir)).join(rel);
    let _ = step;
    copy_dir_filtered(action_dir, &dest, rc.config.use_gitignore)
}
