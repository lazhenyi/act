//! Pure parsing of the `--container-options` string and its safety policy.
//!
//! Covers option validation and the restricted-option policy plus the pure
//! helpers the runner needs (`--device`, `--security-opt`, logging/storage
//! options, publish-option conversion).
//!
//! The full Docker CLI flag surface (health checks, ulimits, sysctls, etc.) is
//! intentionally reduced to the flags act exposes and the policy covers.

use std::collections::BTreeMap;
use std::io;

use crate::error::ContainerError;

/// Hint appended to restricted-option errors.
pub const UNSAFE_OPTIONS_HINT: &str = "pass --container-options-policy=allow to permit it";

mod devices;
mod parse;
mod policy;
mod units;

#[cfg(test)]
mod tests;

pub use devices::*;
pub use parse::*;
pub use policy::*;
pub use units::*;
