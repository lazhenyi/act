//! Resolution and fetching of GitHub Actions, with the action cache.
//!
//! Owns everything about where an action's files come from: parsing local and
//! remote action references, fetching repositories with `gix`, and caching
//! checkouts so repeated runs and sibling steps reuse one copy. Deciding
//! *when* to run an action's steps belongs to `act-runner`; this crate only
//! answers *what* files make up an action.
//!
//! It depends on `act-core` alone and is consumed by `act-runner`.
