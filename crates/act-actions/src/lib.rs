//! Resolution and fetching of GitHub Actions, with the action cache.
//!
//! Owns everything about where an action's files come from: parsing local and
//! remote action references, containing local/remote/docker paths, fetching
//! repositories with `gix`, and caching bare repositories so repeated runs
//! reuse one copy. Deciding *when* to run an action's steps belongs to
//! `act-runner`; this crate only answers *what* files make up an action.
//!
//! It depends on `act-core` alone and is consumed by `act-runner`.

pub mod cache;
pub mod error;
pub mod local_repository;
pub mod path;
pub mod remote;

pub use cache::{ActionCache, GoGitActionCache, GoGitActionCacheOfflineMode};
pub use error::{ActionCacheError, ActionPathError};
pub use local_repository::LocalRepositoryCache;
pub use path::{
    clean_path, join_under, os_safe_relative_path, reject_host_context_escape,
    resolve_docker_context, resolve_local_action_dir, rooted_write, slash_within, symlink_join,
};
pub use remote::{RemoteAction, is_local_action_path, safe_filename, validate_remote_action_paths};
