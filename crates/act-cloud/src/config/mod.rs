//! Strict runner configuration for cloud `runs-on` mappings and host pools.
//!
//! Configuration is loaded from YAML, resolved with inheritance/overrides, and
//! validated against per-provider option allowlists before the scheduler
//! starts. Any field unsupported by the final `kind` is rejected immediately.
use crate::CloudError;
use crate::credentials::{CredentialConfig, CredentialSource};
use crate::target::{CloudLabel, parse_cloud_label};
use act_workflow::yaml::{RawValue, parse_yaml_value};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

mod helpers;
mod parse;
mod profile;

#[cfg(test)]
mod tests;

pub(crate) use helpers::profile_tags;
pub use profile::{
    AliyunOptions, AwsOptions, ConfigError, GcpOptions, HostKeyChecking, Limits, NetworkConfig,
    ProviderKind, ProviderOptions, ProviderProfile, ResolvedJobTarget, ResolvedPool, RunnerConfig,
    SshConfig, TargetMode, TencentOptions,
};
