//! Bare-repository action cache backed by `gix`.
//!
//! Mirrors `GoGitActionCache` and `GoGitActionCacheOfflineMode`
//! (`pkg/runner/action_cache.go`, `action_cache_offline_mode.go @9ae6f10`):
//! each `owner/repo` maps to `<cache>/<safe owner/repo>.git`, fetched refs are
//! resolved to a commit SHA, and `get_tar_archive` streams files at that
//! commit filtered by an optional subpath prefix.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use gix::bstr::ByteSlice;

use crate::error::ActionCacheError;
use crate::remote::safe_filename;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Abstract action content cache consumed by the runner.
pub trait ActionCache: Send + Sync {
    /// Fetches `url` at `ref_` into `cache_dir` and returns the commit SHA.
    ///
    /// # Errors
    ///
    /// Returns [`ActionCacheError`] when the repository cannot be opened,
    /// fetched, or resolved.
    fn fetch(
        &self,
        cache_dir: &str,
        url: &str,
        ref_: &str,
        token: &str,
    ) -> Result<String, ActionCacheError>;

    /// Builds a tar archive of files at `sha`, filtered to `include_prefix`.
    ///
    /// # Errors
    ///
    /// Returns [`ActionCacheError`] when the repository, commit, tree, or
    /// archive cannot be read.
    fn get_tar_archive(
        &self,
        cache_dir: &str,
        sha: &str,
        include_prefix: &str,
    ) -> Result<Vec<u8>, ActionCacheError>;
}

/// Action cache storing one bare git repository per `owner/repo`.
#[derive(Debug, Clone)]
pub struct GoGitActionCache {
    /// Directory containing `<safe cache_dir>.git` bare repositories.
    pub path: PathBuf,
}

impl GoGitActionCache {
    /// Creates a cache rooted at `path`.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn git_path(&self, cache_dir: &str) -> PathBuf {
        self.path.join(format!("{}.git", safe_filename(cache_dir)))
    }
}

fn scratch_branch() -> String {
    let counter = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let pid = u64::from(std::process::id());
    let mut state = nanos ^ (pid << 32) ^ counter.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut out = String::with_capacity(24);
    for _ in 0..12 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push_str(&format!("{:02x}", (state as u8)));
    }
    out
}

fn inject_token(url: &str, token: &str) -> String {
    if token.is_empty() {
        return url.to_owned();
    }
    for prefix in ["https://", "http://"] {
        if let Some(rest) = url.strip_prefix(prefix) {
            return format!("{prefix}token:{token}@{rest}");
        }
    }
    url.to_owned()
}

fn map_git_error(context: &str, error: impl std::fmt::Display) -> ActionCacheError {
    ActionCacheError::git(format!("{context}: {error}"))
}

impl ActionCache for GoGitActionCache {
    fn fetch(
        &self,
        cache_dir: &str,
        url: &str,
        ref_: &str,
        token: &str,
    ) -> Result<String, ActionCacheError> {
        fs::create_dir_all(&self.path)
            .map_err(|err| ActionCacheError::io("create cache dir", err))?;
        let git_path = self.git_path(cache_dir);
        // Concurrent jobs can resolve the same remote action/reusable workflow.
        // Go's cache relies on job scheduling, while gix can observe a bare repo
        // while another thread is still initializing or fetching it; serialize
        // per repository with an OS file lock shared by every cache instance.
        let lock_path = git_path.with_extension("git.lock");
        let lock_file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|err| ActionCacheError::io("open action cache lock", err))?;
        lock_file
            .lock()
            .map_err(|err| ActionCacheError::io("lock action cache", err))?;
        let repo = if git_path.exists() {
            gix::open(&git_path).map_err(|err| {
                map_git_error(
                    &format!(
                        "GoGitActionCache failed to open bare git {url} with ref {ref_} at {}",
                        git_path.display()
                    ),
                    err,
                )
            })?
        } else {
            gix::init_bare(&git_path).map_err(|err| {
                map_git_error(
                    &format!(
                        "GoGitActionCache failed to init bare git {url} with ref {ref_} at {}",
                        git_path.display()
                    ),
                    err,
                )
            })?
        };
        let branch = scratch_branch();
        let destination = format!("refs/action-cache-tmp/{branch}");
        let refspec = format!("+{ref_}:{destination}");
        let fetch_url = inject_token(url, token);

        let remote = repo.remote_at(fetch_url.as_str()).map_err(|err| {
            map_git_error(
                &format!(
                    "GoGitActionCache failed to create remote {url} with ref {ref_} at {}",
                    git_path.display()
                ),
                err,
            )
        })?;
        let remote = remote
            .with_fetch_tags(gix::remote::fetch::Tags::None)
            .with_refspecs([refspec.as_str()], gix::remote::Direction::Fetch)
            .map_err(|err| {
                map_git_error(
                    &format!(
                        "GoGitActionCache failed to configure refspec {ref_} at {}",
                        git_path.display()
                    ),
                    err,
                )
            })?;
        let connection = remote
            .connect(gix::remote::Direction::Fetch)
            .map_err(|err| {
                map_git_error(
                    &format!(
                        "GoGitActionCache failed to fetch {url} with ref {ref_} at {}",
                        git_path.display()
                    ),
                    err,
                )
            })?;
        let mut progress = gix::progress::Discard;
        let options = gix::remote::ref_map::Options::default();
        let prepare = connection
            .prepare_fetch(&mut progress, options)
            .map_err(|err| {
                map_git_error(
                    &format!(
                        "GoGitActionCache failed to fetch {url} with ref {ref_} at {}",
                        git_path.display()
                    ),
                    err,
                )
            })?;
        let depth = NonZeroU32::new(1).expect("one is non-zero");
        let prepare = prepare.with_shallow(gix::remote::fetch::Shallow::DepthAtRemote(depth));
        let interrupt = std::sync::atomic::AtomicBool::new(false);
        let _outcome = prepare.receive(&mut progress, &interrupt).map_err(|err| {
            map_git_error(
                &format!(
                    "GoGitActionCache failed to fetch {url} with ref {ref_} at {}",
                    git_path.display()
                ),
                err,
            )
        })?;
        let sha = repo
            .rev_parse_single(destination.as_str())
            .map(|id| id.to_hex().to_string())
            .map_err(|err| {
                map_git_error(
                    &format!(
                        "GoGitActionCache failed to resolve sha {url} with ref {ref_} at {}",
                        git_path.display()
                    ),
                    err,
                )
            });
        let _ = remove_loose_ref(&git_path, &destination);
        sha
    }

    fn get_tar_archive(
        &self,
        cache_dir: &str,
        sha: &str,
        include_prefix: &str,
    ) -> Result<Vec<u8>, ActionCacheError> {
        let git_path = self.git_path(cache_dir);
        let repo = gix::open(&git_path).map_err(|err| {
            map_git_error(
                &format!(
                    "GoGitActionCache failed to open bare git {cache_dir} with sha {sha} subpath '{include_prefix}' at {}",
                    git_path.display()
                ),
                err,
            )
        })?;
        let oid = gix::ObjectId::from_hex(sha.as_bytes()).map_err(|err| {
            ActionCacheError::object(format!("invalid commit sha {sha:?}: {err}"))
        })?;
        let commit = repo.find_commit(oid).map_err(|err| {
            map_git_error(
                &format!(
                    "GoGitActionCache failed to get commit {cache_dir} with sha {sha} subpath '{include_prefix}' at {}",
                    git_path.display()
                ),
                err,
            )
        })?;
        let tree = commit.tree().map_err(|err| {
            map_git_error(
                &format!(
                    "GoGitActionCache failed to open git tree {cache_dir} with sha {sha} subpath '{include_prefix}' at {}",
                    git_path.display()
                ),
                err,
            )
        })?;

        let mut files: BTreeMap<String, (u32, Vec<u8>)> = BTreeMap::new();
        collect_tree(&tree, "", &mut files)?;

        let cleaned_prefix = crate::path::clean_path(include_prefix);
        let mut builder = tar::Builder::new(Vec::new());
        let mut emitted_paths: Vec<String> = Vec::new();
        for (path, (mode, content)) in &files {
            let output_name = if path.starts_with(&format!("{cleaned_prefix}/")) {
                path[cleaned_prefix.len() + 1..].to_owned()
            } else if cleaned_prefix != "." && path != &cleaned_prefix {
                continue;
            } else {
                path.clone()
            };
            if emitted_paths.contains(&output_name) {
                continue;
            }
            emitted_paths.push(output_name.clone());
            if (mode & 0o170000) == 0o120000 {
                let link = String::from_utf8_lossy(content).into_owned();
                let dir = path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or(".");
                let dest = crate::path::clean_path(&if dir == "." {
                    link
                } else {
                    format!("{dir}/{link}")
                });
                if let Some((target_mode, target_content)) = files.get(&dest) {
                    append_tar_entry(&mut builder, &output_name, *target_mode, target_content)?;
                } else {
                    let subtree_prefix = format!("{dest}/");
                    let mut found = false;
                    for (sub_path, (sub_mode, sub_content)) in &files {
                        if let Some(suffix) = sub_path.strip_prefix(&subtree_prefix) {
                            found = true;
                            let name = format!("{output_name}/{suffix}");
                            append_tar_entry(&mut builder, &name, *sub_mode, sub_content)?;
                        }
                    }
                    if !found {
                        return Err(ActionCacheError::object(format!(
                            "{dest} ({path}): file not found"
                        )));
                    }
                }
            } else {
                append_tar_entry(&mut builder, &output_name, *mode, content)?;
            }
        }
        builder
            .into_inner()
            .map_err(|err| ActionCacheError::archive(err.to_string()))
    }
}

fn remove_loose_ref(git_path: &Path, full_ref: &str) -> std::io::Result<()> {
    let path = git_path.join(full_ref);
    if path.exists() {
        fs::remove_file(&path)?;
    }
    // Remove empty parent directories left behind by the temporary ref.
    if let Some(parent) = path.parent() {
        let _ = fs::remove_dir(parent);
    }
    Ok(())
}

fn collect_tree(
    tree: &gix::Tree<'_>,
    prefix: &str,
    files: &mut BTreeMap<String, (u32, Vec<u8>)>,
) -> Result<(), ActionCacheError> {
    for entry in tree.iter() {
        let entry = entry.map_err(|err| ActionCacheError::object(err.to_string()))?;
        let name = entry.filename().to_str_lossy().into_owned();
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let mode = entry.mode();
        let kind = mode.kind();
        match kind {
            gix::object::tree::EntryKind::Tree => {
                let subtree = entry
                    .object()
                    .map_err(|err| ActionCacheError::object(err.to_string()))?
                    .try_into_tree()
                    .map_err(|err| ActionCacheError::object(err.to_string()))?;
                collect_tree(&subtree, &path, files)?;
            }
            gix::object::tree::EntryKind::Blob | gix::object::tree::EntryKind::BlobExecutable => {
                let bytes = entry
                    .object()
                    .map_err(|err| ActionCacheError::object(err.to_string()))?
                    .into_blob()
                    .data
                    .clone();
                let mode = if matches!(kind, gix::object::tree::EntryKind::BlobExecutable) {
                    0o100755
                } else {
                    0o100644
                };
                files.insert(path, (mode, bytes));
            }
            gix::object::tree::EntryKind::Link => {
                let bytes = entry
                    .object()
                    .map_err(|err| ActionCacheError::object(err.to_string()))?
                    .into_blob()
                    .data
                    .clone();
                files.insert(path, (0o120000, bytes));
            }
            gix::object::tree::EntryKind::Commit => {}
        }
    }
    Ok(())
}

fn append_tar_entry(
    builder: &mut tar::Builder<Vec<u8>>,
    name: &str,
    mode: u32,
    content: &[u8],
) -> Result<(), ActionCacheError> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(if (mode & 0o170000) == 0o120000 {
        0o777
    } else if (mode & 0o111) != 0 {
        0o755
    } else {
        0o644
    });
    header.set_size(content.len() as u64);
    header.set_mtime(0);
    header.set_cksum();
    builder
        .append_data(&mut header, name.trim_start_matches('/'), content)
        .map_err(|err| ActionCacheError::archive(err.to_string()))
}

/// Reads a stored offline ref created by [`GoGitActionCacheOfflineMode`].
fn offline_ref_path(cache: &GoGitActionCache, cache_dir: &str, ref_: &str) -> PathBuf {
    cache
        .git_path(cache_dir)
        .join("refs")
        .join("action-cache-offline")
        .join(ref_)
}

fn read_offline_ref(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let sha = content.trim().to_owned();
    if sha.is_empty() { None } else { Some(sha) }
}

fn write_offline_ref(path: &Path, sha: &str) -> Result<(), ActionCacheError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| ActionCacheError::io("create offline ref dir", err))?;
    }
    let mut file =
        fs::File::create(path).map_err(|err| ActionCacheError::io("write offline ref", err))?;
    file.write_all(format!("{sha}\n").as_bytes())
        .map_err(|err| ActionCacheError::io("write offline ref", err))
}

/// Offline wrapper remembering the last successfully fetched SHA per ref.
///
/// Mirrors `GoGitActionCacheOfflineMode.Fetch`
/// (`pkg/runner/action_cache_offline_mode.go:17-43 @9ae6f10`): a successful
/// fetch updates `refs/action-cache-offline/<ref>`, and a failed fetch falls
/// back to the recorded SHA when present.
#[derive(Debug, Clone)]
pub struct GoGitActionCacheOfflineMode {
    /// Underlying cache that performs actual fetches and archive reads.
    pub parent: GoGitActionCache,
}

impl GoGitActionCacheOfflineMode {
    /// Wraps `parent` with offline fallback.
    #[must_use]
    pub fn new(parent: GoGitActionCache) -> Self {
        Self { parent }
    }

    /// Returns the SHA recorded for `ref_`, if any.
    #[must_use]
    pub fn cached_sha(&self, cache_dir: &str, ref_: &str) -> Option<String> {
        read_offline_ref(&offline_ref_path(&self.parent, cache_dir, ref_))
    }

    /// Records `sha` for `ref_` in the offline ref namespace.
    ///
    /// # Errors
    ///
    /// Returns [`ActionCacheError`] when the ref file cannot be written.
    pub fn store_sha(
        &self,
        cache_dir: &str,
        ref_: &str,
        sha: &str,
    ) -> Result<(), ActionCacheError> {
        write_offline_ref(&offline_ref_path(&self.parent, cache_dir, ref_), sha)
    }

    /// Returns the cache path used for `cache_dir`.
    #[must_use]
    pub fn git_path(&self, cache_dir: &str) -> PathBuf {
        self.parent.git_path(cache_dir)
    }
}

impl ActionCache for GoGitActionCacheOfflineMode {
    fn fetch(
        &self,
        cache_dir: &str,
        url: &str,
        ref_: &str,
        token: &str,
    ) -> Result<String, ActionCacheError> {
        let git_path = self.parent.git_path(cache_dir);
        let ref_path = offline_ref_path(&self.parent, cache_dir, ref_);
        let fetch_result = self.parent.fetch(cache_dir, url, ref_, token);
        if !git_path.exists() {
            return fetch_result;
        }
        let existing = read_offline_ref(&ref_path);
        match fetch_result {
            Ok(sha) => {
                if existing.as_deref() != Some(sha.as_str()) {
                    write_offline_ref(&ref_path, &sha)?;
                }
                Ok(sha)
            }
            Err(error) => {
                if let Some(sha) = existing {
                    Ok(sha)
                } else {
                    Err(error)
                }
            }
        }
    }

    fn get_tar_archive(
        &self,
        cache_dir: &str,
        sha: &str,
        include_prefix: &str,
    ) -> Result<Vec<u8>, ActionCacheError> {
        self.parent.get_tar_archive(cache_dir, sha, include_prefix)
    }
}
