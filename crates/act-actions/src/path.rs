//! Path containment and lexical normalization helpers.
//!
//! Mirrors `pkg/runner/action_path.go`, `getContainerActionPaths`,
//! `getOsSafeRelativePath`, and `symlinkJoin` from
//! `pkg/runner/action.go`/`step.go` at `9ae6f10`.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::error::ActionPathError;
use crate::remote::{is_local_action_path, is_local_path};

/// Normalizes a slash-separated path like Go's `path.Clean`.
#[must_use]
pub fn clean_path(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let rooted = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if let Some(last) = parts.last()
                    && *last != ".."
                {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if rooted {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    }
}

fn path_dir(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_owned(),
        Some(index) => path[..index].to_owned(),
        None => ".".to_owned(),
    }
}

fn path_split(path: &str) -> (String, String) {
    match path.rfind('/') {
        Some(index) => (path[..=index].to_owned(), path[index + 1..].to_owned()),
        None => (String::new(), path.to_owned()),
    }
}

pub(crate) fn clean_os_path(path: &Path) -> PathBuf {
    let mut parts: Vec<Component<'_>> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(Component::Normal(_))) {
                    parts.pop();
                } else if matches!(
                    parts.first(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    // Stay at the root.
                } else {
                    parts.push(component);
                }
            }
            other => parts.push(other),
        }
    }
    let mut result = PathBuf::new();
    for part in parts {
        result.push(part.as_os_str());
    }
    if result.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        result
    }
}

fn to_slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Returns the lexical relative path from `root` to `target` when `target`
/// stays inside `root`.
fn lexical_relative(root: &Path, target: &Path) -> Option<PathBuf> {
    let root = clean_os_path(root);
    let target = clean_os_path(target);
    target.strip_prefix(&root).ok().map(Path::to_path_buf)
}

fn ensure_inside(root: &Path, target: &Path) -> Result<(), ActionPathError> {
    match lexical_relative(root, target) {
        Some(rel) if rel.as_os_str().is_empty() || rel == Path::new(".") => Ok(()),
        Some(rel) => {
            if rel.components().next() == Some(Component::ParentDir)
                || rel.is_absolute()
                || !is_local_path(&to_slash(&rel))
            {
                Err(ActionPathError::OutsideRoot {
                    path: to_slash(target),
                    root: to_slash(root),
                })
            } else {
                Ok(())
            }
        }
        None => Err(ActionPathError::OutsideRoot {
            path: to_slash(target),
            root: to_slash(root),
        }),
    }
}

/// Joins `rel` onto `root`, keeping the result lexically inside `root`.
///
/// Mirrors `joinUnder` (`pkg/runner/action_path.go:14-29 @9ae6f10`).
///
/// # Errors
///
/// Returns [`ActionPathError::OutsideRoot`] when the joined path escapes.
pub fn join_under(root: &str, rel: &str) -> Result<PathBuf, ActionPathError> {
    let cleaned_root = clean_os_path(Path::new(root));
    let normalized = rel.replace('\\', "/");
    let trimmed = normalized.trim_start_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return Ok(cleaned_root);
    }
    let cleaned_rel = clean_path(trimmed);
    if !is_local_action_path(&cleaned_rel) {
        return Err(ActionPathError::OutsideRoot {
            path: cleaned_rel,
            root: root.to_owned(),
        });
    }
    let rel_os: PathBuf = if cfg!(windows) {
        PathBuf::from(cleaned_rel.replace('/', "\\"))
    } else {
        PathBuf::from(cleaned_rel)
    };
    let target = clean_os_path(&cleaned_root.join(rel_os));
    ensure_inside(&cleaned_root, &target)?;
    Ok(target)
}

/// Resolves a local action directory (`uses: ./...`) inside `workdir`.
///
/// Mirrors `resolveLocalActionDir` (`pkg/runner/action_path.go:44-46
/// @9ae6f10`).
///
/// # Errors
///
/// Returns [`ActionPathError::OutsideRoot`] when the reference escapes.
pub fn resolve_local_action_dir(workdir: &str, uses: &str) -> Result<PathBuf, ActionPathError> {
    let rel = uses.strip_prefix("./").unwrap_or(uses);
    join_under(workdir, rel)
}

/// Writes `data` to `filename` when it stays inside `root`.
///
/// Mirrors `rootedWriter` (`pkg/runner/action_path.go:63-79 @9ae6f10`): the
/// destination is checked lexically and through its existing ancestors so a
/// symlink cannot redirect the write outside the root.
///
/// # Errors
///
/// Returns [`ActionPathError::RefuseWrite`] when the file escapes `root`, or
/// [`ActionPathError::Io`] when writing fails.
pub fn rooted_write(
    root: &str,
    filename: &str,
    data: &[u8],
    mode: u32,
) -> Result<(), ActionPathError> {
    let root_path = clean_os_path(Path::new(root));
    let target = clean_os_path(Path::new(filename));
    if ensure_inside(&root_path, &target).is_err() {
        return Err(ActionPathError::RefuseWrite {
            filename: filename.to_owned(),
            root: root.to_owned(),
        });
    }
    let canonical_root =
        fs::canonicalize(&root_path).map_err(|err| ActionPathError::Io(err.to_string()))?;
    let mut ancestor = target.parent().unwrap_or(&root_path).to_path_buf();
    loop {
        if ancestor.exists() {
            break;
        }
        match ancestor.parent() {
            Some(parent) => ancestor = parent.to_path_buf(),
            None => break,
        }
    }
    let canonical_ancestor =
        fs::canonicalize(&ancestor).map_err(|err| ActionPathError::Io(err.to_string()))?;
    if !canonical_ancestor.starts_with(&canonical_root) {
        return Err(ActionPathError::RefuseWrite {
            filename: filename.to_owned(),
            root: root.to_owned(),
        });
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|err| ActionPathError::Io(err.to_string()))?;
    }
    fs::write(&target, data).map_err(|err| ActionPathError::Io(err.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode(mode))
            .map_err(|err| ActionPathError::Io(err.to_string()))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

/// Splits `runs.image` into a build context directory and Dockerfile name.
///
/// Mirrors `resolveDockerContext` (`pkg/runner/action_path.go:87-112
/// @9ae6f10`). For local actions the returned directory is absolute and
/// cleaned; for remote actions the returned directory keeps Go's trailing
/// slash form and stays relative to the repository root.
///
/// # Errors
///
/// Returns [`ActionPathError::DockerContextEscape`] when the context escapes
/// the action directory or checkout.
pub fn resolve_docker_context(
    action_path: &str,
    image: &str,
    local: bool,
) -> Result<(String, String), ActionPathError> {
    let rel_image = image.replace('\\', "/");
    let rel_image = rel_image.trim_start_matches('/');
    let joined_raw = if action_path.is_empty() {
        rel_image.to_owned()
    } else {
        format!("{action_path}/{rel_image}")
    };
    let joined = clean_path(&joined_raw);
    if local {
        let root = clean_path(action_path);
        let (raw_dir, file) = path_split(&joined);
        let dir = clean_path(&raw_dir);
        if file.is_empty() || !slash_within(&root, &dir) {
            return Err(ActionPathError::DockerContextEscape {
                image: image.to_owned(),
                scope: "action directory",
            });
        }
        return Ok((dir, file));
    }
    if !is_local_action_path(&joined) {
        return Err(ActionPathError::DockerContextEscape {
            image: image.to_owned(),
            scope: "action checkout",
        });
    }
    let (dir, file) = path_split(&joined);
    if file.is_empty() {
        return Err(ActionPathError::DockerContextEscape {
            image: image.to_owned(),
            scope: "action checkout",
        });
    }
    let rel_dir = dir.trim_end_matches('/').to_owned();
    if !rel_dir.is_empty() && !is_local_action_path(&rel_dir) {
        return Err(ActionPathError::DockerContextEscape {
            image: image.to_owned(),
            scope: "action checkout",
        });
    }
    Ok((dir, file))
}

/// Reports whether `target` is equal to or inside `root` (slash paths).
///
/// Mirrors `slashWithin` (`pkg/runner/action_path.go:114-124 @9ae6f10`).
#[must_use]
pub fn slash_within(root: &str, target: &str) -> bool {
    let root = clean_path(root);
    let target = clean_path(target);
    if target == root {
        return true;
    }
    if root == "/" {
        return target.starts_with('/');
    }
    target.starts_with(&format!("{root}/"))
}

/// Verifies a host docker build context stays inside `root`, following
/// symlinks.
///
/// Mirrors `rejectHostContextEscape` (`pkg/runner/action_path.go:129-154
/// @9ae6f10`). A root that is not an existing host directory is ignored so
/// container paths on another volume are left to the lexical check.
///
/// # Errors
///
/// Returns [`ActionPathError::OutsideRoot`] or
/// [`ActionPathError::HostContextEscape`] on escape.
pub fn reject_host_context_escape(root: &str, full: &str) -> Result<(), ActionPathError> {
    let root_path = clean_os_path(Path::new(root));
    let full_path = clean_os_path(Path::new(full));
    let rel = match lexical_relative(&root_path, &full_path) {
        Some(rel) => rel,
        None => {
            return Err(ActionPathError::OutsideRoot {
                path: to_slash(&full_path),
                root: root.to_owned(),
            });
        }
    };
    if !rel.as_os_str().is_empty() && rel != Path::new(".") && !is_local_path(&to_slash(&rel)) {
        return Err(ActionPathError::HostContextEscape {
            full: full.to_owned(),
            root: root.to_owned(),
            message: "path is not local".to_owned(),
        });
    }
    let is_dir = fs::metadata(&root_path)
        .map(|meta| meta.is_dir())
        .unwrap_or(false);
    if !is_dir {
        return Ok(());
    }
    let rel_slash = to_slash(&rel).trim_end_matches('/').to_owned();
    if rel_slash.is_empty() || rel_slash == "." {
        return Ok(());
    }
    let canonical_root =
        fs::canonicalize(&root_path).map_err(|err| ActionPathError::Io(err.to_string()))?;
    let canonical_full =
        fs::canonicalize(&full_path).map_err(|err| ActionPathError::HostContextEscape {
            full: full.to_owned(),
            root: root.to_owned(),
            message: err.to_string(),
        })?;
    if !canonical_full.starts_with(&canonical_root) {
        return Err(ActionPathError::HostContextEscape {
            full: full.to_owned(),
            root: root.to_owned(),
            message: "resolves outside of root".to_owned(),
        });
    }
    Ok(())
}

/// Resolves a symlink target relative to `filename` while staying under
/// `parent`.
///
/// Mirrors `symlinkJoin` (`pkg/runner/step.go:389-401 @9ae6f10`).
///
/// # Errors
///
/// Returns [`ActionPathError::SymlinkEscape`] when the destination leaves
/// `parent`.
pub fn symlink_join(filename: &str, sym: &str, parent: &str) -> Result<String, ActionPathError> {
    let dir = path_dir(filename);
    let dest = clean_path(&if dir == "." {
        sym.to_owned()
    } else {
        format!("{dir}/{sym}")
    });
    let prefix = format!("{}/", clean_path(parent));
    let escape = || ActionPathError::SymlinkEscape {
        dest: dest.replace('\'', "''"),
        parent: parent.replace('\'', "''"),
    };
    if prefix == "./" {
        if is_local_action_path(&dest) {
            return Ok(dest);
        }
    } else if dest.starts_with(&prefix) {
        return Ok(dest);
    }
    Err(escape())
}

/// Returns the relative action name used for container action paths.
///
/// Mirrors `getContainerActionPaths`'s relative name helper and
/// `getOsSafeRelativePath` (`pkg/runner/action.go:483-512 @9ae6f10`).
#[must_use]
pub fn os_safe_relative_path(s: &str, prefix: &str) -> String {
    let trimmed = s.strip_prefix(prefix).unwrap_or(s);
    let normalized = if cfg!(windows) {
        trimmed.replace('\\', "/")
    } else {
        trimmed.to_owned()
    };
    normalized.trim_start_matches('/').to_owned()
}
