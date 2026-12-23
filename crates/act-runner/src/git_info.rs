//! Real [`GitInfo`] implementation backed by `gix`.
//!
//! Mirrors the git lookups in `pkg/common/git/git.go @9ae6f10` used to populate
//! the `github` context (`ref`, `sha`, `repository`) from the local checkout.
//! Keeping this implementation in the runner preserves the pure-logic boundary
//! of `act-workflow`.

use std::path::Path;

use act_workflow::model::{GitInfo, GitRevision};

/// Resolves local git metadata for the `github` context.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RepositoryGitInfo;

fn discover(repo_path: &str) -> Result<gix::Repository, String> {
    gix::discover(Path::new(repo_path)).map_err(|error| format!("unable to find git repo: {error}"))
}

impl GitInfo for RepositoryGitInfo {
    fn find_git_ref(&self, repo_path: &str) -> Result<String, String> {
        let repo = discover(repo_path)?;
        let full_sha = self.find_git_revision(repo_path)?.sha;
        let mut ref_tag: Option<String> = None;
        let mut ref_branch: Option<String> = None;
        let platform = repo.references().map_err(|error| error.to_string())?;
        let iter = platform.all().map_err(|error| error.to_string())?;
        for reference in iter {
            let reference = reference.map_err(|error| error.to_string())?;
            let target = reference.target();
            let Some(id) = target.try_id() else {
                continue;
            };
            let id_hex = id.to_hex().to_string();
            if id_hex != full_sha {
                continue;
            }
            let name = reference.name().to_string();
            if name.starts_with("refs/tags/") {
                ref_tag = Some(name);
            } else if name.starts_with("refs/heads/") {
                ref_branch = Some(name);
            }
            if ref_tag.is_some() && ref_branch.is_some() {
                break;
            }
        }
        if let Some(tag) = ref_tag {
            return Ok(tag);
        }
        if let Some(branch) = ref_branch {
            return Ok(branch);
        }
        Err(format!(
            "failed to identify reference (tag/branch) for the checked-out revision '{full_sha}'"
        ))
    }

    fn find_git_revision(&self, repo_path: &str) -> Result<GitRevision, String> {
        let repo = discover(repo_path)?;
        let head = repo.head_id().map_err(|error| error.to_string())?;
        let full = head.to_hex().to_string();
        let short = full.chars().take(7).collect();
        Ok(GitRevision {
            short_sha: short,
            sha: full,
        })
    }

    fn find_github_repo(
        &self,
        repo_path: &str,
        github_instance: &str,
        remote_name: &str,
    ) -> Result<String, String> {
        let remote_name = if remote_name.is_empty() {
            "origin"
        } else {
            remote_name
        };
        let repo = discover(repo_path)?;
        let remote = repo
            .find_remote(remote_name)
            .map_err(|error| error.to_string())?;
        let url = remote
            .url(gix::remote::Direction::Fetch)
            .ok_or_else(|| format!("remote '{remote_name}' exists but has no URL"))?
            .to_bstring()
            .to_string();
        find_github_slug(&url, github_instance)
    }
}

/// Extracts `owner/repo` from a remote URL, falling back to the raw URL.
///
/// Mirrors `findGitSlug` (`pkg/common/git/git.go:223-254 @9ae6f10`): CodeCommit
/// URLs return the path after `/v1/repos/`, GitHub URLs return `owner/repo`,
/// and unrecognized URLs return the URL unchanged.
fn find_github_slug(url: &str, github_instance: &str) -> Result<String, String> {
    let strip_suffix = |value: &str| -> String {
        let trimmed = value.trim_end_matches('/');
        trimmed.strip_suffix(".git").unwrap_or(trimmed).to_owned()
    };
    let parse_host = |pattern: &str| -> Option<String> {
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .or_else(|| url.strip_prefix("git+ssh://"))
            .or_else(|| url.strip_prefix("ssh://"))
            .or_else(|| url.strip_prefix("git://"));
        if let Some(rest) = rest {
            let rest = rest.rsplit_once('@').map_or(rest, |(_, tail)| tail);
            let (host, path) = rest.split_once('/')?;
            let host = host.split(':').next().unwrap_or(host);
            if host != pattern && !(pattern == "github.com" && host == "ssh.github.com") {
                return None;
            }
            let segments: Vec<&str> = path.split('/').collect();
            if segments.len() == 2 && !segments[0].is_empty() && !segments[1].is_empty() {
                return Some(format!("{}/{}", segments[0], strip_suffix(segments[1])));
            }
            return None;
        }
        // scp-like `[user@]host:owner/repo`
        if let Some((host_part, path)) = url.split_once(':') {
            let host_part = host_part
                .rsplit_once('@')
                .map_or(host_part, |(_, tail)| tail);
            if host_part == pattern {
                let segments: Vec<&str> = path.split('/').collect();
                if segments.len() == 2 && !segments[0].is_empty() && !segments[1].is_empty() {
                    return Some(format!("{}/{}", segments[0], strip_suffix(segments[1])));
                }
            }
        }
        None
    };
    if let Some(rest) = url
        .strip_prefix("https://git-codecommit.")
        .or_else(|| url.strip_prefix("http://git-codecommit."))
        && let Some((_, path)) = rest.split_once(".amazonaws.com/v1/repos/")
    {
        return Ok(strip_suffix(path));
    }
    if let Some(rest) = url
        .strip_prefix("ssh://git-codecommit.")
        .or_else(|| url.strip_prefix("git-codecommit."))
        && let Some((_, path)) = rest.split_once(".amazonaws.com/v1/repos/")
    {
        return Ok(strip_suffix(path));
    }
    if let Some(slug) = parse_host("github.com") {
        return Ok(slug);
    }
    if github_instance != "github.com" {
        let host = github_instance.split(':').next().unwrap_or(github_instance);
        if let Some(slug) = parse_host(host) {
            return Ok(slug);
        }
    }
    Ok(url.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{RepositoryGitInfo, find_github_slug};
    use act_workflow::model::GitInfo;
    use std::process::Command;

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "act")
            .env("GIT_AUTHOR_EMAIL", "act@example.invalid")
            .env("GIT_COMMITTER_NAME", "act")
            .env("GIT_COMMITTER_EMAIL", "act@example.invalid")
            .status()
            .expect("git available");
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn github_slug_parsing_matches_go_patterns() {
        assert_eq!(
            find_github_slug("https://github.com/nektos/act.git", "github.com").unwrap(),
            "nektos/act"
        );
        assert_eq!(
            find_github_slug("git@github.com:nektos/act.git", "github.com").unwrap(),
            "nektos/act"
        );
        assert_eq!(
            find_github_slug("ssh://git@ssh.github.com:443/nektos/act", "github.com").unwrap(),
            "nektos/act"
        );
        assert_eq!(
            find_github_slug("https://example.com/a/b", "github.com").unwrap(),
            "https://example.com/a/b"
        );
    }

    #[test]
    fn repository_git_info_reads_head_ref_and_origin() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        git(dir.path(), &["init", "-q", "-b", "master"]);
        std::fs::write(dir.path().join("file.txt"), "content").unwrap();
        git(dir.path(), &["add", "file.txt"]);
        git(dir.path(), &["commit", "-q", "-m", "seed"]);
        git(
            dir.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/nektos/act.git",
            ],
        );
        let info = RepositoryGitInfo;
        let path = dir.path().to_string_lossy();
        let revision = info.find_git_revision(&path).expect("revision");
        assert_eq!(revision.sha.len(), 40);
        assert_eq!(revision.short_sha, revision.sha[..7]);
        assert_eq!(info.find_git_ref(&path).expect("ref"), "refs/heads/master");
        assert_eq!(
            info.find_github_repo(&path, "github.com", "origin")
                .expect("repo"),
            "nektos/act"
        );
    }
}
