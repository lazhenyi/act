//! Error boundary between the CLI run path and `main`.
//!
//! The CLI has two failure exit paths: [`CliError::Message`] carries errors
//! that `main` prints as `Error: <message>` before exiting 1, while
//! [`CliError::Exit1`] signals that a fatal diagnostic has already been logged
//! and the process should exit 1 silently.

use std::fmt;

/// Failure returned by a CLI operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CliError {
    /// Error returned to `main`, which prints `Error: {message}` and exits 1.
    Message(String),
    /// A fatal diagnostic was already logged; exit 1 silently.
    Exit1,
}

impl CliError {
    /// Creates an error that `main` reports with the `Error: ` prefix.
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
