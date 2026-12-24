//! Parsing and validation of remote action references
//! (`owner/repo[/path]@ref`).
//!
//! Rejects escaping repository paths and validates that action entrypoints
//! resolve inside the action checkout.

use std::path::Path;

use crate::error::ActionPathError;
use crate::path::clean_path;

/// A parsed remote action reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteAction {
    /// Server URL prefix (`https://github.com` by default).
    pub url: String,
    /// Repository owner or organization.
    pub org: String,
    /// Repository name.
    pub repo: String,
    /// Repository-relative action directory.
    pub path: String,
    /// Git ref, tag, or commit SHA.
    pub ref_: String,
}

impl RemoteAction {
    /// Parses `uses: owner/repo[/path]@ref` and the explicit-server form
    /// `uses: https://host/owner/repo[/path]@ref` supported by Gitea/Forgejo.
    ///
    /// The ref is mandatory, repository segments may not be `.`,
    /// `..`, or contain backslashes, and the subpath must stay inside the
    /// repository.
    #[must_use]
    pub fn parse(action: &str) -> Option<Self> {
        let (repo_part, ref_) = action.rsplit_once('@')?;
        if ref_.is_empty() || repo_part.is_empty() || repo_part.starts_with('/') {
            return None;
        }
        let (url, repo_path) = split_explicit_server(repo_part);
        let mut segments = repo_path.split('/');
        let org = segments.next()?;
        let repo = segments.next()?;
        let rest: Vec<&str> = segments.collect();
        if !is_repo_segment(org) || !is_repo_segment(repo) {
            return None;
        }
        let path = if rest.is_empty() {
            String::new()
        } else {
            rest.join("/")
        };
        if !is_local_action_path(&path) {
            return None;
        }
        Some(Self {
            url,
            org: org.to_owned(),
            repo: repo.to_owned(),
            path,
            ref_: ref_.to_owned(),
        })
    }

    /// Returns the repository clone URL.
    #[must_use]
    pub fn clone_url(&self) -> String {
        format!("{}/{}/{}", self.url, self.org, self.repo)
    }

    /// Reports whether the action is `actions/checkout`.
    #[must_use]
    pub fn is_checkout(&self) -> bool {
        self.org == "actions" && self.repo == "checkout"
    }

    /// Returns the `owner/repo` slug used for `GITHUB_ACTION_REPOSITORY`.
    #[must_use]
    pub fn repository(&self) -> String {
        format!("{}/{}", self.org, self.repo)
    }
}

/// Splits an explicit `https://host/...` prefix into the server origin and the
/// remaining `owner/repo...` path. Bare `owner/repo` references keep the
/// default GitHub origin.
fn split_explicit_server(repo_part: &str) -> (String, &str) {
    for scheme in ["https://", "http://"] {
        if let Some(rest) = repo_part.strip_prefix(scheme) {
            if let Some((host, path)) = rest.split_once('/')
                && !host.is_empty()
                && !path.is_empty()
            {
                return (format!("{scheme}{host}"), path);
            }
            return ("https://github.com".to_owned(), repo_part);
        }
    }
    ("https://github.com".to_owned(), repo_part)
}

fn is_repo_segment(segment: &str) -> bool {
    segment != "." && segment != ".." && !segment.contains('\\')
}

/// Returns `true` when `p`, a slash-separated path, stays inside a repository.
#[must_use]
pub fn is_local_action_path(p: &str) -> bool {
    if p.is_empty() {
        return true;
    }
    is_local_path(&normalize_platform_path(p))
}

/// Replaces Windows-reserved filename characters with `-`.
#[must_use]
pub fn safe_filename(s: &str) -> String {
    s.chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '-'
            } else {
                ch
            }
        })
        .collect()
}

/// Validates that action entrypoint paths resolve inside the action checkout.
///
/// # Errors
///
/// Returns [`ActionPathError`] when `runs.main`, `runs.pre`, `runs.post`, or a
/// non-`docker://` `runs.image` escapes the action repository.
pub fn validate_remote_action_paths(
    main: &str,
    pre: &str,
    post: &str,
    image: &str,
    action_path: &str,
) -> Result<(), ActionPathError> {
    let mut files: Vec<(&str, &str)> =
        vec![("runs.main", main), ("runs.pre", pre), ("runs.post", post)];
    if !image.starts_with("docker://") {
        files.push(("runs.image", image));
    }
    for (key, file) in files {
        if file.is_empty() {
            continue;
        }
        // Action files are joined onto the action directory, so a leading slash
        // does not make them absolute.
        let trimmed = file.trim_start_matches('/');
        let joined = if action_path.is_empty() {
            clean_path(trimmed)
        } else {
            clean_path(&format!("{action_path}/{trimmed}"))
        };
        if !is_local_action_path(&joined) {
            return Err(ActionPathError::RemoteEntrypointEscape {
                key,
                file: file.to_owned(),
            });
        }
    }
    Ok(())
}

/// Reports whether `path`, a slash-normalized path string, is local: non-empty,
/// relative, and not escaping its root after lexical normalization. On Windows,
/// drive prefixes are also rejected.
pub(crate) fn is_local_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    if path.starts_with('/') {
        return false;
    }
    if cfg!(windows) && path.len() >= 2 && path.as_bytes()[1] == b':' {
        return false;
    }
    let cleaned = clean_path(path);
    if cleaned == ".." || cleaned.starts_with("../") || cleaned.starts_with('/') {
        return false;
    }
    if cfg!(windows) {
        // Reject drive prefixes and reserved names on Windows.
        let p = Path::new(path);
        if p.is_absolute()
            || p.components()
                .any(|c| matches!(c, std::path::Component::Prefix(_)))
        {
            return false;
        }
    }
    true
}

fn normalize_platform_path(p: &str) -> String {
    p.replace('\\', "/")
}
