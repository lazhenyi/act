//! Action metadata YAML model and pure parser.
//!
//! Mirrors `pkg/model/action.go @9ae6f10`. The parser accepts an in-memory
//! string and performs no filesystem, environment, clock, or network access.

mod parse;

use crate::schema::SchemaError;
use crate::workflow::Step;
use crate::yaml::YamlError;
use std::collections::BTreeMap;
use std::fmt;

/// Errors produced while parsing action metadata.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActionError {
    /// Underlying YAML syntax, alias, or merge-key failure.
    #[error(transparent)]
    Yaml(#[from] YamlError),
    /// Action metadata failed schema validation against `action-root`.
    #[error(transparent)]
    Schema(#[from] SchemaError),
    /// A field had a YAML shape the model cannot consume.
    #[error("expected {expected} for `{field}`")]
    Expected {
        /// Field or context name being decoded.
        field: String,
        /// Human-readable expectation such as `a mapping`.
        expected: &'static str,
    },
    /// `runs.using` is not one of the recognized runner kinds.
    #[error(
        "The runs.using key in action.yml must be one of: [composite docker node12 node16 node20 node24], got {got}"
    )]
    InvalidRunsUsing {
        /// Lowercased value that was rejected.
        got: String,
    },
    /// `runs.using` was absent.
    #[error("missing field `runs.using` in action metadata")]
    MissingRunsUsing,
    /// A composite step defined neither or both of `run` and `uses`.
    #[error("invalid step: expected exactly one of `run` or `uses`")]
    InvalidStep,
    /// A workflow-level model error surfaced while decoding a shared type.
    #[error("{0}")]
    Message(String),
}

/// Parses an `action.yml`/`action.yaml` document into the model.
///
/// Mirrors `ReadAction` from `pkg/model/action.go:133 @9ae6f10`, including the
/// `pre-if`/`post-if` defaults of `always()`.
///
/// # Errors
///
/// Returns [`ActionError`] when YAML is malformed, schema validation against
/// `action-root` fails, `runs.using` is unknown, or a composite step does not
/// define exactly one of `run`/`uses`.
pub fn parse_action(input: &str) -> Result<Action, ActionError> {
    parse::parse_action_impl(input)
}

/// Runner kind selected by `runs.using`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionRunsUsing {
    /// Node 12 JavaScript action.
    Node12,
    /// Node 16 JavaScript action.
    Node16,
    /// Node 20 JavaScript action.
    Node20,
    /// Node 24 JavaScript action.
    Node24,
    /// Docker container action.
    Docker,
    /// Composite action with steps.
    Composite,
}

impl ActionRunsUsing {
    /// Parses a `runs.using` value case-insensitively like Go `UnmarshalYAML`.
    ///
    /// # Errors
    ///
    /// Returns [`ActionError::InvalidRunsUsing`] for any other value.
    pub fn parse(value: &str) -> Result<Self, ActionError> {
        let normalized = value.to_ascii_lowercase();
        match normalized.as_str() {
            "node12" => Ok(Self::Node12),
            "node16" => Ok(Self::Node16),
            "node20" => Ok(Self::Node20),
            "node24" => Ok(Self::Node24),
            "docker" => Ok(Self::Docker),
            "composite" => Ok(Self::Composite),
            _ => Err(ActionError::InvalidRunsUsing { got: normalized }),
        }
    }

    /// Returns the canonical lowercase `runs.using` spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Node12 => "node12",
            Self::Node16 => "node16",
            Self::Node20 => "node20",
            Self::Node24 => "node24",
            Self::Docker => "docker",
            Self::Composite => "composite",
        }
    }

    /// Returns true for any supported Node runner version.
    #[must_use]
    pub fn is_node(self) -> bool {
        matches!(
            self,
            Self::Node12 | Self::Node16 | Self::Node20 | Self::Node24
        )
    }

    /// Returns true for the Docker runner kind.
    #[must_use]
    pub fn is_docker(self) -> bool {
        self == Self::Docker
    }

    /// Returns true for the composite runner kind.
    #[must_use]
    pub fn is_composite(self) -> bool {
        self == Self::Composite
    }
}

impl fmt::Display for ActionRunsUsing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One input declared by an action.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Input {
    /// Input description.
    pub description: String,
    /// Whether the input is required.
    pub required: bool,
    /// Default value rendered as text.
    pub default: String,
}

/// One output declared by an action.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// Output description.
    pub description: String,
    /// Expression computing the output value.
    pub value: String,
}

/// Action branding metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Branding {
    /// Branding color.
    pub color: String,
    /// Branding icon name.
    pub icon: String,
}

/// Execution entrypoints under `runs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRuns {
    /// Runner kind (`using`).
    pub using: ActionRunsUsing,
    /// Environment variables (`env`).
    pub env: BTreeMap<String, String>,
    /// Main JavaScript entrypoint (`main`).
    pub main: String,
    /// Pre-action entrypoint (`pre`).
    pub pre: String,
    /// Default pre-step condition (`pre-if`).
    pub pre_if: String,
    /// Post-action entrypoint (`post`).
    pub post: String,
    /// Default post-step condition (`post-if`).
    pub post_if: String,
    /// Docker image (`image`).
    pub image: String,
    /// Docker pre-entrypoint (`pre-entrypoint`).
    pub pre_entrypoint: String,
    /// Docker entrypoint (`entrypoint`).
    pub entrypoint: String,
    /// Docker post-entrypoint (`post-entrypoint`).
    pub post_entrypoint: String,
    /// Docker arguments (`args`).
    pub args: Vec<String>,
    /// Composite steps (`steps`).
    pub steps: Vec<Step>,
}

/// Action metadata document root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    /// Action name.
    pub name: String,
    /// Action author.
    pub author: String,
    /// Action description.
    pub description: String,
    /// Inputs keyed by input name.
    pub inputs: BTreeMap<String, Input>,
    /// Outputs keyed by output name.
    pub outputs: BTreeMap<String, Output>,
    /// Execution configuration.
    pub runs: ActionRuns,
    /// Branding metadata.
    pub branding: Branding,
}
