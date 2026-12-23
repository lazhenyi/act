//! Project-file trust checks for `.env`/`.secrets`/`.vars`/`.input`.
//!
//! Mirrors `cmd/project_files.go:escapesWorkdir` @9ae6f10: a file the user
//! names inside the working directory must not resolve through a symlink to a
//! location outside it. Users may still name explicit paths outside the
//! workdir; those are trusted as given.

use std::path::{Component, Path, PathBuf};

/// Reports whether `path` resolves through symlinks to a location outside
/// `workdir`.
///
/// Mirrors `escapesWorkdir` (`cmd/project_files.go:12-37` @9ae6f10): an empty
/// path is not escaping, a path lexically outside `workdir` is a user-named
/// external path and is trusted (`false`), and a lexical path inside the
/// workdir is rejected when symlink resolution moves it outside or when the
/// workdir itself cannot be resolved while the file can.
#[must_use]
pub fn escapes_workdir(workdir: &Path, path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    let Some(abs_workdir) = absolute(path_clean(workdir)) else {
        return false;
    };
    let Some(abs_path) = absolute(path_clean(path)) else {
        return false;
    };
    let Ok(rel) = relative(&abs_workdir, &abs_path) else {
        return false;
    };
    if !is_local(&rel) {
        return false;
    }
    let Ok(real_path) = std::fs::canonicalize(&abs_path) else {
        return false;
    };
    let Ok(real_workdir) = std::fs::canonicalize(&abs_workdir) else {
        return true;
    };
    match relative(&real_workdir, &real_path) {
        Ok(rel) => !is_local(&rel),
        Err(()) => true,
    }
}

fn path_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                // A leading `..` in a relative path is preserved by
                // `filepath.Clean`; absolute paths pop toward the root.
                if !out.pop() && !path.is_absolute() {
                    out.push(component.as_os_str());
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(component.as_os_str());
            }
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn absolute(path: PathBuf) -> Option<PathBuf> {
    if path.is_absolute() {
        return Some(path);
    }
    std::env::current_dir()
        .ok()
        .map(|cwd| path_clean(&cwd.join(path)))
}

// Mirrors filepath.Rel: both paths are cleaned; different roots or Windows
// volume prefixes fail with an error.
fn relative(base: &Path, target: &Path) -> Result<PathBuf, ()> {
    let base = path_clean(base);
    let target = path_clean(target);
    let base_components: Vec<Component<'_>> = base.components().collect();
    let target_components: Vec<Component<'_>> = target.components().collect();
    if base_components.first().map(component_prefix)
        != target_components.first().map(component_prefix)
    {
        return Err(());
    }
    let mut common = 0;
    while common < base_components.len()
        && common < target_components.len()
        && base_components[common] == target_components[common]
    {
        common += 1;
    }
    let mut out = PathBuf::new();
    for component in &base_components[common..] {
        if matches!(component, Component::Normal(_)) {
            out.push("..");
        }
    }
    for component in &target_components[common..] {
        out.push(component.as_os_str());
    }
    if out.as_os_str().is_empty() {
        Ok(PathBuf::from("."))
    } else {
        Ok(out)
    }
}

fn component_prefix(component: &Component<'_>) -> Option<String> {
    match component {
        Component::Prefix(prefix) => Some(format!("{}", prefix.as_os_str().to_string_lossy())),
        Component::RootDir => Some("/".to_owned()),
        _ => None,
    }
}

// Mirrors filepath.IsLocal: non-empty, relative, and without `..` elements.
fn is_local(path: &Path) -> bool {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return false;
    }
    !path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
}

#[cfg(test)]
mod tests {
    use super::escapes_workdir;
    use std::path::Path;

    #[test]
    fn empty_and_missing_paths_do_not_escape() {
        assert!(!escapes_workdir(Path::new("/tmp/work"), Path::new("")));
        assert!(!escapes_workdir(
            Path::new("/tmp/work"),
            Path::new("/tmp/work/missing.env")
        ));
    }

    #[test]
    fn explicit_outside_path_is_trusted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = dir.path().join("outside.secrets");
        std::fs::write(&outside, "TOKEN=mine\n").expect("write");
        let workdir = dir.path().join("work");
        std::fs::create_dir_all(&workdir).expect("workdir");
        assert!(!escapes_workdir(&workdir, &outside));
    }

    #[test]
    fn symlink_outside_workdir_escapes_and_inside_link_does_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workdir = dir.path().join("work");
        std::fs::create_dir_all(&workdir).expect("workdir");
        let outside_file = dir.path().join("host.secrets");
        std::fs::write(&outside_file, "TOKEN=host-secret\n").expect("write outside");
        let link = workdir.join(".secrets");
        if !make_file_symlink(&outside_file, &link) {
            // Symlink creation may be unavailable to unprivileged Windows
            // accounts; the Go test skips in the same situation.
            return;
        }
        assert!(escapes_workdir(&workdir, &link));

        let inside_file = workdir.join(".env");
        std::fs::write(&inside_file, "A=1\n").expect("write inside");
        let inside_link = workdir.join(".vars");
        let _ = std::fs::remove_file(&inside_link);
        if make_file_symlink(&inside_file, &inside_link) {
            assert!(!escapes_workdir(&workdir, &inside_link));
        }
    }

    #[cfg(unix)]
    fn make_file_symlink(original: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(original, link).is_ok()
    }

    #[cfg(windows)]
    fn make_file_symlink(original: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_file(original, link).is_ok()
    }
}
