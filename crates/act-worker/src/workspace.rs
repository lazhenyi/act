//! Workspace materialization for a single job attempt.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use act_protocol::WorkspaceSpec;

/// Materializes `spec` into the empty directory `target`.
///
/// # Errors
///
/// Returns a diagnostic message when copying or git checkout fails.
pub(crate) fn materialize(spec: &WorkspaceSpec, target: &Path) -> Result<(), String> {
    match spec {
        WorkspaceSpec::LocalPath { path } => copy_directory(Path::new(path), target),
        WorkspaceSpec::Git {
            url,
            sha,
            ref_name,
            token,
        } => clone_git(url, sha, ref_name, token, target),
    }
}

fn copy_directory(source: &Path, target: &Path) -> Result<(), String> {
    if !source.is_dir() {
        return Err(format!(
            "workspace source {} is not a directory",
            source.display()
        ));
    }
    copy_entries(source, target)
}

fn copy_entries(source: &Path, target: &Path) -> Result<(), String> {
    fs::create_dir_all(target).map_err(|error| format!("create {}: {error}", target.display()))?;
    let entries =
        fs::read_dir(source).map_err(|error| format!("read {}: {error}", source.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let destination = target.join(entry.file_name());
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_dir() {
            copy_entries(&path, &destination)?;
        } else if file_type.is_symlink() {
            copy_symlink(&path, &destination)?;
        } else {
            fs::copy(&path, &destination).map_err(|error| {
                format!(
                    "copy {} to {}: {error}",
                    path.display(),
                    destination.display()
                )
            })?;
        }
    }
    Ok(())
}

fn copy_symlink(source: &Path, target: &Path) -> Result<(), String> {
    let link = fs::read_link(source).map_err(|error| format!("read link: {error}"))?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(link, target)
            .map_err(|error| format!("create symlink {}: {error}", target.display()))
    }
    #[cfg(windows)]
    {
        if source.is_dir() {
            std::os::windows::fs::symlink_dir(link, target)
                .map_err(|error| format!("create symlink {}: {error}", target.display()))
        } else {
            std::os::windows::fs::symlink_file(link, target)
                .map_err(|error| format!("create symlink {}: {error}", target.display()))
        }
    }
}

fn authenticated_url(url: &str, token: &str) -> String {
    if token.is_empty() {
        return url.to_owned();
    }
    if let Some(rest) = url.strip_prefix("https://")
        && !rest.contains('@')
    {
        return format!("https://x-access-token:{token}@{rest}");
    }
    if let Some(rest) = url.strip_prefix("http://")
        && !rest.contains('@')
    {
        return format!("http://x-access-token:{token}@{rest}");
    }
    url.to_owned()
}

fn normalize_git_url(url: &str) -> String {
    if url.contains("://") {
        return url.to_owned();
    }
    let path = std::path::absolute(url).unwrap_or_else(|_| PathBuf::from(url));
    let slash = path.to_string_lossy().replace('\\', "/");
    if slash.starts_with('/') {
        format!("file://{slash}")
    } else {
        format!("file:///{slash}")
    }
}

fn clone_git(
    url: &str,
    sha: &str,
    ref_name: &str,
    token: &str,
    target: &Path,
) -> Result<(), String> {
    let wanted = if !sha.is_empty() { sha } else { ref_name };
    if wanted.is_empty() {
        return Err("workspace git source requires sha or ref_name".to_owned());
    }
    let remote = normalize_git_url(&authenticated_url(url, token));
    let mut prepare = gix::prepare_clone(remote, target)
        .map_err(|error| format!("prepare clone of {url}: {error}"))?;
    if !sha.is_empty() {
        prepare = prepare
            .with_revision(Some(sha.to_owned()))
            .map_err(|error| format!("configure revision {sha}: {error}"))?;
    } else {
        let partial = gix::refs::PartialName::try_from(ref_name.to_owned())
            .map_err(|error| format!("invalid ref name {ref_name}: {error}"))?;
        prepare = prepare
            .with_ref_name(Some(partial.as_ref()))
            .map_err(|error| format!("configure ref {ref_name}: {error}"))?;
    }
    let interrupt = AtomicBool::new(false);
    let (mut checkout, _outcome) = prepare
        .fetch_then_checkout(gix::progress::Discard, &interrupt)
        .map_err(|error| format!("fetch {url}: {error}"))?;
    let (repo, _outcome) = checkout
        .main_worktree(gix::progress::Discard, &interrupt)
        .map_err(|error| format!("checkout {url}: {error}"))?;
    drop(repo);
    Ok(())
}

/// Produces a filesystem-safe path component for a run or job key.
pub(crate) fn sanitize_component(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "job".to_owned()
    } else {
        cleaned
    }
}

/// Returns the per-attempt scratch root under `workspace_root`.
pub(crate) fn attempt_root(
    workspace_root: &Path,
    run_id: &str,
    job_key: &str,
    attempt: u32,
) -> PathBuf {
    workspace_root
        .join(sanitize_component(run_id))
        .join(sanitize_component(job_key))
        .join(format!("attempt-{attempt}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_components() {
        assert_eq!(sanitize_component("ci/build:1"), "ci_build_1");
        assert_eq!(sanitize_component(".."), "job");
        assert_eq!(sanitize_component(""), "job");
    }

    #[test]
    fn copies_local_workspace_tree() {
        let source = tempfile::tempdir().expect("source");
        let target = tempfile::tempdir().expect("target");
        fs::write(source.path().join("file.txt"), "hello").expect("write");
        fs::create_dir(source.path().join("nested")).expect("mkdir");
        fs::write(source.path().join("nested").join("a.txt"), "world").expect("write");
        materialize(
            &WorkspaceSpec::LocalPath {
                path: source.path().to_string_lossy().into_owned(),
            },
            target.path(),
        )
        .expect("materialize");
        assert_eq!(
            fs::read_to_string(target.path().join("file.txt")).expect("read"),
            "hello"
        );
        assert_eq!(
            fs::read_to_string(target.path().join("nested").join("a.txt")).expect("read"),
            "world"
        );
    }

    fn git(target: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(target)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn clones_git_commit_from_local_repository() {
        let repo = tempfile::tempdir().expect("repo");
        git(repo.path(), &["init", "--quiet"]);
        git(
            repo.path(),
            &["config", "user.email", "test@example.invalid"],
        );
        git(repo.path(), &["config", "user.name", "Test"]);
        fs::write(repo.path().join("file.txt"), "first").expect("write");
        git(repo.path(), &["add", "file.txt"]);
        git(repo.path(), &["commit", "--quiet", "-m", "first"]);
        let sha = String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(repo.path())
                .output()
                .expect("rev-parse")
                .stdout,
        )
        .expect("utf8");
        let sha = sha.trim().to_owned();

        let target = tempfile::tempdir().expect("target");
        clone_git(&repo.path().to_string_lossy(), &sha, "", "", target.path()).expect("clone git");
        assert_eq!(
            fs::read_to_string(target.path().join("file.txt")).expect("read"),
            "first"
        );
    }

    #[test]
    fn authenticated_url_injects_token_once() {
        assert_eq!(
            authenticated_url("https://github.com/o/r.git", "abc"),
            "https://x-access-token:abc@github.com/o/r.git"
        );
        assert_eq!(
            authenticated_url("https://github.com/o/r.git", ""),
            "https://github.com/o/r.git"
        );
    }
}
