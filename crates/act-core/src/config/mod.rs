//! Configuration primitives shared by the CLI and the runner.
//!
//! This module owns the pure helpers behind `.actrc` loading, environment
//! variable expansion, repeated option parsing, platform resolution, and
//! default configuration paths. Filesystem access is abstracted through
//! [`args_file::ConfigFs`] so tests can inject paths, environments, and
//! working directories without touching the real user profile.

pub mod args_file;
pub mod dotenv;
pub mod env_expand;
pub mod forge;
pub mod host_platform;
pub mod paths;
pub mod project_files;
pub mod values;
