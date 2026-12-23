//! Secret and variable resolution mirroring `cmd/secrets.go:newSecrets`.
//!
//! Mirrors `cmd/secrets.go:14-38` @9ae6f10: keys uppercase, duplicate names
//! log an error, explicit `KEY=value` wins, bare `KEY` reads the host
//! environment when non-empty, and otherwise prompts on the terminal with
//! `term.ReadPassword` semantics (echo hidden, a newline after the attempt,
//! and a logged error plus exit 1 when reading fails).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{IsTerminal, Write};

use crate::error::CliError;
use crate::logging::RootLogger;

/// Source of hidden password input for one interactive prompt.
pub(crate) trait PasswordReader {
    /// Reads one password line from the terminal without echoing it.
    ///
    /// # Errors
    ///
    /// Returns a platform error message when the input is not a terminal or
    /// the read fails.
    fn read_hidden(&mut self) -> Result<String, String>;
}

/// Real terminal reader backed by `rpassword` with Go-compatible non-TTY
/// errors.
#[derive(Debug, Default)]
pub(crate) struct TerminalPasswordReader;

impl PasswordReader for TerminalPasswordReader {
    fn read_hidden(&mut self) -> Result<String, String> {
        if !std::io::stdin().is_terminal() {
            // Go's golang.org/x/term.ReadPassword calls the console API on
            // Windows and tcgetattr on Unix; both fail on a non-terminal.
            return Err(if cfg!(windows) {
                "The handle is invalid.".to_owned()
            } else {
                "inappropriate ioctl for device".to_owned()
            });
        }
        rpassword::read_password().map_err(|error| error.to_string())
    }
}

/// Resolves `--secret`/`--var` specifications.
///
/// Mirrors `newSecrets` (`cmd/secrets.go:14-38` @9ae6f10). `specs` are
/// processed in order; duplicate keys log
/// `Secret NAME is already defined (secrets are case insensitive)` at error
/// level without stopping. A failed interactive read logs
/// `failed to read input: <error>` and returns [`CliError::Exit1`].
///
/// # Errors
///
/// Returns [`CliError::Exit1`] when the terminal read fails after logging the
/// Go-compatible error line.
pub(crate) fn resolve_secret_values(
    specs: &[String],
    lookup: &dyn Fn(&str) -> Option<String>,
    logger: &RootLogger,
    reader: &mut dyn PasswordReader,
) -> Result<BTreeMap<String, String>, CliError> {
    let mut resolved: BTreeMap<String, String> = BTreeMap::new();
    for spec in specs {
        let (key, value) = match spec.split_once('=') {
            Some((key, value)) => (key.to_uppercase(), Some(value.to_owned())),
            None => (spec.to_uppercase(), None),
        };
        let existing = resolved.get(&key).cloned().unwrap_or_default();
        if existing.to_uppercase() == key {
            logger.error(format!(
                "Secret {key} is already defined (secrets are case insensitive)"
            ));
        }
        if let Some(value) = value {
            resolved.insert(key, value);
        } else if let Some(env) = lookup(&key).filter(|value| !value.is_empty()) {
            resolved.insert(key, env);
        } else {
            print!("Provide value for '{key}': ");
            let _ = std::io::stdout().flush();
            let read = reader.read_hidden();
            println!();
            match read {
                Ok(value) => {
                    resolved.insert(key, value);
                }
                Err(error) => {
                    logger.error(format!("failed to read input: {error}"));
                    return Err(CliError::Exit1);
                }
            }
        }
    }
    Ok(resolved)
}

/// Formats a matrix map the way Go's `fmt` prints
/// `map[string]map[string]bool` (`map[os:map[ubuntu:true]]`).
pub(crate) fn go_matrix_debug(matrix: &BTreeMap<String, BTreeMap<String, bool>>) -> String {
    let mut out = String::from("map[");
    for (index, (key, values)) in matrix.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let _ = write!(out, "{key}:map[");
        for (value_index, (value, enabled)) in values.iter().enumerate() {
            if value_index > 0 {
                out.push(' ');
            }
            let _ = write!(out, "{value}:{enabled}");
        }
        out.push(']');
    }
    out.push(']');
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{PasswordReader, go_matrix_debug, resolve_secret_values};
    use crate::logging::RootLogger;

    struct FakeReader {
        value: Result<String, String>,
        calls: usize,
    }

    impl PasswordReader for FakeReader {
        fn read_hidden(&mut self) -> Result<String, String> {
            self.calls += 1;
            self.value.clone()
        }
    }

    fn logger() -> RootLogger {
        RootLogger::with_colored(true, false, false)
    }

    #[test]
    fn explicit_values_and_environment_win_over_prompt() {
        let env: HashMap<&str, &str> = [("FROM_ENV", "env-value"), ("EMPTY", "")].into();
        let lookup = |key: &str| env.get(key).map(|value| (*value).to_owned());
        let mut reader = FakeReader {
            value: Ok("typed".to_owned()),
            calls: 0,
        };
        let specs = vec![
            "explicit=value".to_owned(),
            "from_env".to_owned(),
            "missing".to_owned(),
        ];
        let resolved = resolve_secret_values(&specs, &lookup, &logger(), &mut reader)
            .expect("resolve secrets");
        assert_eq!(resolved.get("EXPLICIT").map(String::as_str), Some("value"));
        assert_eq!(
            resolved.get("FROM_ENV").map(String::as_str),
            Some("env-value")
        );
        assert_eq!(resolved.get("MISSING").map(String::as_str), Some("typed"));
        assert_eq!(reader.calls, 1);
    }

    #[test]
    fn failed_prompt_returns_exit_one() {
        let lookup = |_key: &str| None;
        let mut reader = FakeReader {
            value: Err("The handle is invalid.".to_owned()),
            calls: 0,
        };
        let specs = vec!["TOKEN".to_owned()];
        let error = resolve_secret_values(&specs, &lookup, &logger(), &mut reader)
            .expect_err("must stop on read failure");
        assert_eq!(error, crate::error::CliError::Exit1);
    }

    #[test]
    fn matrix_debug_matches_go_fmt() {
        let matrix = std::collections::BTreeMap::from([(
            "os".to_owned(),
            std::collections::BTreeMap::from([("ubuntu".to_owned(), true)]),
        )]);
        assert_eq!(go_matrix_debug(&matrix), "map[os:map[ubuntu:true]]");
        assert_eq!(go_matrix_debug(&std::collections::BTreeMap::new()), "map[]");
    }
}
