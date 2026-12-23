//! Error boundary between the CLI run path and `main`.
//!
//! Mirrors the two exit paths in Go: errors returned to cobra print
//! `Error: <message>` and exit 1, while `log.Fatal`/`os.Exit` diagnostics have
//! already printed their own line and exit 1 without the prefix.

use std::fmt;

/// Failure returned by a CLI operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CliError {
    /// Returned to cobra: `main` prints `Error: {message}` and exits 1.
    Message(String),
    /// A fatal diagnostic was already logged; exit 1 silently.
    Exit1,
}

impl CliError {
    /// Creates a cobra-visible error message.
    pub(crate) fn message(message: impl Into<String>) -> Self {
        Self::Message(message.into())
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(message) => f.write_str(message),
            Self::Exit1 => f.write_str(""),
        }
    }
}

impl std::error::Error for CliError {}

impl From<String> for CliError {
    fn from(value: String) -> Self {
        Self::Message(value)
    }
}

impl From<&str> for CliError {
    fn from(value: &str) -> Self {
        Self::Message(value.to_owned())
    }
}
