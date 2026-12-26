//! Path and cache-directory helpers for action steps.

use super::*;

/// Subdirectory added to the action cache root by `--use-new-action-cache`.
const NEW_ACTION_CACHE_SUBDIR: &str = "v2";

fn action_cache_base(rc: &RunContext) -> String {
    if !rc.config.action_cache_dir.is_empty() {
        return rc.config.action_cache_dir.clone();
    }
    if let Some(xdg) = rc
        .config
        .process_env
        .get("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
    {
        return format!("{xdg}/act");
    }
    if let Some(home) = rc
        .config
        .process_env
        .get("HOME")
        .or_else(|| rc.config.process_env.get("USERPROFILE"))
        .filter(|value| !value.is_empty())
    {
        return format!("{home}/.cache/act");
    }
    std::env::temp_dir()
        .join("act")
        .to_string_lossy()
        .into_owned()
}

pub(super) fn action_cache_root(rc: &RunContext) -> String {
    let base = action_cache_base(rc);
    if !rc.config.use_new_action_cache {
        return base;
    }
    // Keep the legacy layout as the default and isolate the alternate layout
    // in a versioned subdirectory so the two never share bare repositories or
    // extracted action directories.
    Path::new(&base)
        .join(NEW_ACTION_CACHE_SUBDIR)
        .to_string_lossy()
        .into_owned()
}

pub(super) fn posix_join(base: &str, rel: &str) -> String {
    // Cleans action entry points such as `./main.js`, collapsing `.` and
    // duplicate separators.
    let joined = if base.is_empty() {
        rel.to_owned()
    } else if rel.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{rel}")
    };
    let absolute = joined.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let cleaned = parts.join("/");
    if absolute {
        format!("/{cleaned}")
    } else if cleaned.is_empty() {
        ".".to_owned()
    } else {
        cleaned
    }
}

pub(super) fn remote_action_location(action_dir: &str, action_path: &str) -> String {
    if action_path.is_empty() {
        action_dir.to_owned()
    } else {
        posix_join(action_dir, action_path)
    }
}

pub(super) fn get_container_action_paths(
    step: &Step,
    action_dir: &str,
    rc: &RunContext,
) -> (String, String) {
    let mut action_name;
    let container_action_dir;
    if step.step_type() != StepType::UsesActionRemote {
        action_name = os_safe_relative_path(action_dir, &rc.config.workdir);
        let base = if let Some(host) = &rc.host_env {
            host.to_container_path(&rc.config.workdir)
        } else if let Some(container) = &rc.container_env {
            container.workspace().to_owned()
        } else {
            rc.config.workdir.clone()
        };
        container_action_dir = format!("{base}/{action_name}");
        action_name = format!("./{action_name}");
    } else {
        let cache_root = action_cache_root(rc);
        action_name = os_safe_relative_path(action_dir, &cache_root);
        let base = if let Some(host) = &rc.host_env {
            host.act_path_string()
        } else if let Some(container) = &rc.container_env {
            container.act_path().to_owned()
        } else {
            CONTAINER_ACT_PATH.to_owned()
        };
        container_action_dir = format!("{base}/actions/{action_name}");
    }
    if action_name.is_empty() {
        action_name = Path::new(action_dir)
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    (action_name, container_action_dir)
}
