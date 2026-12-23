//! Local-repository overrides on top of the action cache.
//!
//! Mirrors `LocalRepositoryCache` and `localPrefixWithinRoot`
//! (`pkg/runner/local_repository_cache.go @9ae6f10`): matching
//! `<url>@<ref>` or `<url path>@<ref>` entries map a cache fetch to a host
//! directory and return the ref itself as the resolved revision. Archive
//! reads then build a tar from that directory while refusing prefixes that
//! escape it lexically or through symlinks.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::cache::ActionCache;
use crate::error::ActionCacheError;
use crate::path::clean_os_path;
use crate::remote::is_local_path;

/// Action cache layer that serves selected repositories from local directories.
#[derive(Clone)]
pub struct LocalRepositoryCache {
    parent: Arc<dyn ActionCache>,
    local_repositories: BTreeMap<String, String>,
    cache_dir_cache: Arc<Mutex<BTreeMap<String, String>>>,
}

impl std::fmt::Debug for LocalRepositoryCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalRepositoryCache")
            .field("local_repositories", &self.local_repositories)
            .finish_non_exhaustive()
    }
}

impl LocalRepositoryCache {
    /// Wraps `parent` with repository overrides keyed by `<url>@<ref>` or
    /// `<path>@<ref>`.
    #[must_use]
    pub fn new(parent: Arc<dyn ActionCache>, local_repositories: BTreeMap<String, String>) -> Self {
        Self {
            parent,
            local_repositories,
            cache_dir_cache: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Creates a wrapper sharing an existing cache-dir mapping state.
    #[must_use]
    pub fn with_cache_dirs(
        parent: Arc<dyn ActionCache>,
        local_repositories: BTreeMap<String, String>,
        cache_dir_cache: Arc<Mutex<BTreeMap<String, String>>>,
    ) -> Self {
        Self {
            parent,
            local_repositories,
            cache_dir_cache,
        }
    }

    /// Returns the shared `cacheDir@ref -> destination` mapping state.
    #[must_use]
    pub fn cache_dir_cache(&self) -> Arc<Mutex<BTreeMap<String, String>>> {
        Arc::clone(&self.cache_dir_cache)
    }

    /// Checks `url` and its parsed path against the local overrides.
    ///
    /// On a match the `cacheDir@ref` mapping is recorded and the destination
    /// directory is returned. Mirrors the two lookup forms of
    /// `LocalRepositoryCache.Fetch` (`pkg/runner/local_repository_cache.go:25-45
    /// @9ae6f10`).
    #[must_use]
    pub fn match_local(&self, cache_dir: &str, url: &str, ref_: &str) -> Option<String> {
        let by_url = format!("{url}@{ref_}");
        let destination = if let Some(destination) = self.local_repositories.get(&by_url) {
            Some(destination.clone())
        } else {
            let path = url_path(url);
            let by_path = format!("{}@{ref_}", path.trim_start_matches('/'));
            self.local_repositories.get(&by_path).cloned()
        };
        let destination = destination?;
        if let Ok(mut cache) = self.cache_dir_cache.lock() {
            cache.insert(format!("{cache_dir}@{ref_}"), destination.clone());
        }
        Some(destination)
    }

    /// Returns the destination recorded for `cacheDir@sha`, if any.
    #[must_use]
    pub fn matched_destination(&self, cache_dir: &str, sha: &str) -> Option<String> {
        self.cache_dir_cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(&format!("{cache_dir}@{sha}")).cloned())
    }

    /// Builds a tar archive from a local repository directory.
    ///
    /// `include_prefix` is a repository-relative slash path; an empty prefix
    /// or `.` selects the repository root. Mirrors the local branch of
    /// `LocalRepositoryCache.GetTarArchive`
    /// (`pkg/runner/local_repository_cache.go:44-110 @9ae6f10`), including the
    /// `filepath.IsLocal` rejection and the symlink-resolution containment
    /// check performed by `localPrefixWithinRoot`.
    ///
    /// # Errors
    ///
    /// Returns [`ActionCacheError`] when the prefix escapes the repository,
    /// when the target does not exist, or when an archive entry cannot be read.
    pub fn read_local_tar_archive(
        &self,
        cache_dir: &str,
        sha: &str,
        include_prefix: &str,
    ) -> Result<Vec<u8>, ActionCacheError> {
        let destination = self
            .matched_destination(cache_dir, sha)
            .ok_or_else(|| ActionCacheError::Message {
                message: format!(
                    "LocalRepositoryCache not matched cachedir {cache_dir} with Ref {sha} and subpath '{include_prefix}'"
                ),
            })?;
        read_local_archive(&destination, include_prefix)
    }
}

impl ActionCache for LocalRepositoryCache {
    fn fetch(
        &self,
        cache_dir: &str,
        url: &str,
        ref_: &str,
        token: &str,
    ) -> Result<String, ActionCacheError> {
        if self.match_local(cache_dir, url, ref_).is_some() {
            return Ok(ref_.to_owned());
        }
        self.parent.fetch(cache_dir, url, ref_, token)
    }

    fn get_tar_archive(
        &self,
        cache_dir: &str,
        sha: &str,
        include_prefix: &str,
    ) -> Result<Vec<u8>, ActionCacheError> {
        if self.matched_destination(cache_dir, sha).is_some() {
            return self.read_local_tar_archive(cache_dir, sha, include_prefix);
        }
        self.parent.get_tar_archive(cache_dir, sha, include_prefix)
    }
}

/// Builds a tar archive rooted at `destination` filtered by `include_prefix`.
///
/// # Errors
///
/// Returns [`ActionCacheError`] on escaping prefixes, missing paths, or I/O
/// failures while collecting entries.
pub fn read_local_archive(
    destination: &str,
    include_prefix: &str,
) -> Result<Vec<u8>, ActionCacheError> {
    if !include_prefix.is_empty() && !is_local_path(include_prefix) {
        return Err(ActionCacheError::Message {
            message: format!("refusing to read {include_prefix:?} outside of {destination:?}"),
        });
    }
    let dest_path = Path::new(destination);
    let relative = include_prefix.replace('\\', "/");
    let joined = if relative.is_empty() || relative == "." {
        PathBuf::from(destination)
    } else {
        dest_path.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR))
    };
    let src_path = clean_os_path(&joined);
    let metadata = fs::symlink_metadata(&src_path).map_err(|error| ActionCacheError::Message {
        message: error.to_string(),
    })?;
    // Stat through an open root before reading: an intermediate symlink in
    // the prefix must not resolve outside the local repository.
    if !metadata.file_type().is_symlink() {
        local_prefix_within_root(destination, include_prefix)?;
    }

    let mut builder = tar::Builder::new(Vec::new());
    if metadata.is_dir() {
        let mut entries = Vec::new();
        collect_local_entries(&src_path, &src_path, &mut entries)?;
        for entry in entries {
            append_local_entry(&mut builder, &entry)?;
        }
    } else if metadata.file_type().is_symlink() {
        let name = src_path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        let link = fs::read_link(&src_path).map_err(|error| ActionCacheError::Message {
            message: error.to_string(),
        })?;
        append_local_symlink(&mut builder, &name, &link.to_string_lossy())?;
    } else if metadata.is_file() {
        let name = src_path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        let bytes = fs::read(&src_path).map_err(|error| ActionCacheError::Message {
            message: error.to_string(),
        })?;
        append_local_regular(&mut builder, &name, file_mode(&metadata), &bytes)?;
    } else {
        return Err(ActionCacheError::Message {
            message: format!("unsupported local repository entry {}", src_path.display()),
        });
    }
    builder
        .into_inner()
        .map_err(|error| ActionCacheError::archive(error.to_string()))
}

/// Rejects `include_prefix` when symlink resolution leaves `destination`.
///
/// Mirrors `localPrefixWithinRoot`
/// (`pkg/runner/local_repository_cache.go:114-129 @9ae6f10`).
fn local_prefix_within_root(
    destination: &str,
    include_prefix: &str,
) -> Result<(), ActionCacheError> {
    let trimmed = include_prefix.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return Ok(());
    }
    let root = fs::canonicalize(destination).map_err(|error| ActionCacheError::Message {
        message: format!("refusing to read {include_prefix:?} outside of {destination:?}: {error}"),
    })?;
    let candidate = clean_os_path(
        &Path::new(destination).join(trimmed.replace('/', std::path::MAIN_SEPARATOR_STR)),
    );
    match fs::canonicalize(&candidate) {
        Ok(canonical) if canonical.starts_with(&root) => Ok(()),
        Ok(_) => Err(ActionCacheError::Message {
            message: format!(
                "refusing to read {include_prefix:?} outside of {destination:?}: path resolves outside"
            ),
        }),
        Err(error) => Err(ActionCacheError::Message {
            message: format!(
                "refusing to read {include_prefix:?} outside of {destination:?}: {error}"
            ),
        }),
    }
}

enum LocalEntry {
    Regular {
        name: String,
        mode: u32,
        content: Vec<u8>,
    },
    Symlink {
        name: String,
        link: String,
    },
}

fn collect_local_entries(
    root: &Path,
    directory: &Path,
    entries: &mut Vec<LocalEntry>,
) -> Result<(), ActionCacheError> {
    let mut names = Vec::new();
    for entry in fs::read_dir(directory).map_err(|error| ActionCacheError::Message {
        message: error.to_string(),
    })? {
        let entry = entry.map_err(|error| ActionCacheError::Message {
            message: error.to_string(),
        })?;
        names.push(entry.file_name());
    }
    names.sort();
    for name in names {
        let path = directory.join(&name);
        let metadata = fs::symlink_metadata(&path).map_err(|error| ActionCacheError::Message {
            message: error.to_string(),
        })?;
        if metadata.file_type().is_dir() {
            collect_local_entries(root, &path, entries)?;
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if metadata.file_type().is_symlink() {
            let link = fs::read_link(&path).map_err(|error| ActionCacheError::Message {
                message: error.to_string(),
            })?;
            entries.push(LocalEntry::Symlink {
                name: relative,
                link: link.to_string_lossy().into_owned(),
            });
        } else if metadata.is_file() {
            let content = fs::read(&path).map_err(|error| ActionCacheError::Message {
                message: error.to_string(),
            })?;
            entries.push(LocalEntry::Regular {
                name: relative,
                mode: file_mode(&metadata),
                content,
            });
        }
    }
    Ok(())
}

fn append_local_entry(
    builder: &mut tar::Builder<Vec<u8>>,
    entry: &LocalEntry,
) -> Result<(), ActionCacheError> {
    match entry {
        LocalEntry::Regular {
            name,
            mode,
            content,
        } => append_local_regular(builder, name, *mode, content),
        LocalEntry::Symlink { name, link } => append_local_symlink(builder, name, link),
    }
}

fn append_local_regular(
    builder: &mut tar::Builder<Vec<u8>>,
    name: &str,
    mode: u32,
    content: &[u8],
) -> Result<(), ActionCacheError> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(mode);
    header.set_size(content.len() as u64);
    header.set_mtime(0);
    header.set_cksum();
    builder
        .append_data(&mut header, name.trim_start_matches('/'), content)
        .map_err(|error| ActionCacheError::archive(error.to_string()))
}

fn append_local_symlink(
    builder: &mut tar::Builder<Vec<u8>>,
    name: &str,
    link: &str,
) -> Result<(), ActionCacheError> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_mode(0o777);
    header.set_size(0);
    header.set_mtime(0);
    header
        .set_link_name(link)
        .map_err(|error| ActionCacheError::archive(error.to_string()))?;
    header.set_cksum();
    builder
        .append_data(&mut header, name.trim_start_matches('/'), std::io::empty())
        .map_err(|error| ActionCacheError::archive(error.to_string()))
}

fn file_mode(metadata: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0o644
    }
}

fn url_path(url: &str) -> &str {
    if let Some(scheme) = url.find("://") {
        let authority_start = scheme + 3;
        match url[authority_start..].find('/') {
            Some(offset) => &url[authority_start + offset..],
            None => "",
        }
    } else {
        url
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    struct FailingParent;

    impl ActionCache for FailingParent {
        fn fetch(
            &self,
            _cache_dir: &str,
            _url: &str,
            _ref_: &str,
            _token: &str,
        ) -> Result<String, ActionCacheError> {
            Err(ActionCacheError::Message {
                message: "parent fetch".to_owned(),
            })
        }

        fn get_tar_archive(
            &self,
            _cache_dir: &str,
            _sha: &str,
            _include_prefix: &str,
        ) -> Result<Vec<u8>, ActionCacheError> {
            Err(ActionCacheError::Message {
                message: "parent archive".to_owned(),
            })
        }
    }

    fn tar_names(archive: &[u8]) -> Vec<String> {
        let mut archive = tar::Archive::new(archive);
        archive
            .entries()
            .expect("entries")
            .map(|entry| {
                entry
                    .expect("entry")
                    .path()
                    .expect("path")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    fn tar_contents(archive: &[u8]) -> BTreeMap<String, String> {
        let mut archive = tar::Archive::new(archive);
        let mut out = BTreeMap::new();
        for entry in archive.entries().expect("entries") {
            let mut entry = entry.expect("entry");
            let name = entry.path().expect("path").to_string_lossy().into_owned();
            let mut content = String::new();
            entry.read_to_string(&mut content).expect("content");
            out.insert(name, content);
        }
        out
    }

    #[test]
    fn matches_url_and_repository_path_overrides() {
        let cache = LocalRepositoryCache::new(
            Arc::new(FailingParent),
            BTreeMap::from([("org/repo@main".to_owned(), "/tmp/repo".to_owned())]),
        );
        assert_eq!(
            cache
                .fetch("org/repo", "https://github.com/org/repo", "main", "")
                .unwrap(),
            "main"
        );
        assert_eq!(
            cache.matched_destination("org/repo", "main").as_deref(),
            Some("/tmp/repo")
        );
        assert!(
            cache
                .fetch("other/repo", "https://github.com/other/repo", "main", "")
                .is_err()
        );
    }

    #[test]
    fn matches_reusable_cache_dir_keys() {
        let cache = LocalRepositoryCache::new(
            Arc::new(FailingParent),
            BTreeMap::from([("org/repo@v1".to_owned(), "/tmp/repo".to_owned())]),
        );
        assert_eq!(
            cache
                .fetch("org/repo@v1", "https://github.com/org/repo", "v1", "")
                .unwrap(),
            "v1"
        );
        assert_eq!(
            cache.matched_destination("org/repo@v1", "v1").as_deref(),
            Some("/tmp/repo")
        );
    }

    // Mirrors TestLocalRepositoryCacheRejectsEscapingPrefix
    // (pkg/runner/action_path_test.go:91-106 @9ae6f10).
    #[test]
    fn rejects_escaping_prefix() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(dir.path().join("secret"), "x").unwrap();
        fs::write(repo.join("action.yml"), "runs: {using: node20, main: a.js}").unwrap();
        let cache = LocalRepositoryCache::new(Arc::new(FailingParent), BTreeMap::new());
        cache.cache_dir_cache.lock().unwrap().insert(
            "org/repo@sha".to_owned(),
            repo.to_string_lossy().into_owned(),
        );
        let error = cache
            .get_tar_archive("org/repo", "sha", "../secret")
            .expect_err("escape must fail");
        assert!(error.to_string().contains("refusing to read"), "{error}");
        let archive = cache
            .get_tar_archive("org/repo", "sha", "action.yml")
            .expect("action file archive");
        let contents = tar_contents(&archive);
        assert!(contents["action.yml"].contains("node20"));
    }

    // Mirrors TestLocalRepositoryCacheRejectsSymlinkPrefix
    // (pkg/runner/action_path_test.go:108-138 @9ae6f10).
    #[cfg(unix)]
    #[test]
    fn rejects_symlink_prefix_escape_and_allows_internal_symlink() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        let outside = dir.path().join("outside");
        fs::create_dir_all(outside.join("sub")).unwrap();
        fs::write(outside.join("sub").join("SECRET.txt"), "host-secret").unwrap();
        fs::create_dir_all(repo.join("real").join("sub")).unwrap();
        fs::write(repo.join("real").join("sub").join("ok.txt"), "ok").unwrap();
        symlink("../outside", repo.join("escape")).unwrap();
        symlink("real", repo.join("link")).unwrap();

        let cache = LocalRepositoryCache::new(Arc::new(FailingParent), BTreeMap::new());
        cache.cache_dir_cache.lock().unwrap().insert(
            "org/repo@sha".to_owned(),
            repo.to_string_lossy().into_owned(),
        );
        for prefix in ["escape/sub", "escape/sub/SECRET.txt"] {
            let error = cache
                .get_tar_archive("org/repo", "sha", prefix)
                .expect_err("symlink escape must fail");
            assert!(
                error.to_string().contains("refusing to read"),
                "{prefix}: {error}"
            );
        }
        for prefix in ["real/sub", "link/sub"] {
            let archive = cache
                .get_tar_archive("org/repo", "sha", prefix)
                .expect("internal symlink allowed");
            assert_eq!(tar_names(&archive), vec!["ok.txt".to_owned()]);
        }
    }

    #[test]
    fn directory_archive_contains_sorted_relative_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join("sub")).unwrap();
        fs::write(repo.join("b.txt"), "b").unwrap();
        fs::write(repo.join("sub").join("a.txt"), "a").unwrap();
        let archive = read_local_archive(&repo.to_string_lossy(), "").expect("archive");
        assert_eq!(
            tar_names(&archive),
            vec!["b.txt".to_owned(), "sub/a.txt".to_owned()]
        );
        let contents = tar_contents(&archive);
        assert_eq!(contents["sub/a.txt"], "a");
        assert_eq!(contents["b.txt"], "b");
    }
}
