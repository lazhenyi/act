//! Parsers for repeated CLI options such as `--env`, `--secret`, and `--matrix`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// One `KEY=VALUE` or bare `KEY` option value.
///
/// A bare `KEY` keeps its missing-value state so later stages can decide
/// whether to read the host environment or prompt for a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assignment {
    /// `KEY=VALUE`; the value may be empty when written as `KEY=`.
    Value {
        /// Option key.
        key: String,
        /// Option value.
        value: String,
    },
    /// Bare `KEY` with no `=`.
    MissingValue {
        /// Option key.
        key: String,
    },
}

impl Assignment {
    /// Parses one option value, splitting on the first `=`.
    pub fn parse(spec: &str) -> Self {
        match spec.split_once('=') {
            Some((key, value)) => Self::Value {
                key: key.to_owned(),
                value: value.to_owned(),
            },
            None => Self::MissingValue {
                key: spec.to_owned(),
            },
        }
    }

    /// Returns the key portion.
    pub fn key(&self) -> &str {
        match self {
            Self::Value { key, .. } | Self::MissingValue { key } => key,
        }
    }

    /// Returns the value portion, or `None` for a bare key.
    pub fn value(&self) -> Option<&str> {
        match self {
            Self::Value { value, .. } => Some(value),
            Self::MissingValue { .. } => None,
        }
    }
}

/// Parses `KEY=VALUE` / bare `KEY` specifications, preserving missing values.
pub fn parse_assignments(specs: &[String]) -> Vec<Assignment> {
    specs.iter().map(|spec| Assignment::parse(spec)).collect()
}

/// Parses repeated env/input options into a map, mapping bare keys to `""`.
///
/// Mirrors `parseEnvs` in `cmd/root.go:316-327` @9ae6f10. Later entries
/// overwrite earlier ones with the same key.
pub fn parse_envs(specs: &[String]) -> BTreeMap<String, String> {
    let mut envs = BTreeMap::new();
    for spec in specs {
        let assignment = Assignment::parse(spec);
        envs.insert(
            assignment.key().to_owned(),
            assignment.value().unwrap_or_default().to_owned(),
        );
    }
    envs
}

/// Resolution of secret or variable options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretResolution {
    /// Resolved values keyed by uppercased name.
    pub values: BTreeMap<String, String>,
    /// Bare keys whose host environment value was missing or empty; Go prompts
    /// for these interactively, which is deferred to a later step.
    pub missing: Vec<String>,
    /// Keys flagged by Go's case-insensitive duplicate check.
    pub duplicates: Vec<String>,
}

/// Resolves secret/var options, uppercasing keys and falling back to the host
/// environment for bare keys.
///
/// Mirrors `newSecrets` in `cmd/secrets.go:14-38` @9ae6f10, except that a
/// missing value is recorded in [`SecretResolution::missing`] instead of
/// reading from the terminal.
pub fn resolve_secrets<F>(specs: &[String], lookup: &F) -> SecretResolution
where
    F: Fn(&str) -> Option<String> + ?Sized,
{
    let mut resolution = SecretResolution::default();
    for spec in specs {
        let (key, value) = match spec.split_once('=') {
            Some((key, value)) => (key.to_uppercase(), Some(value.to_owned())),
            None => (spec.to_uppercase(), None),
        };
        // Mirrors Go's check `strings.ToUpper(s[key]) == key`: absent keys
        // read as the empty string, so only an empty key matches on absence.
        let existing = resolution
            .values
            .get(&key)
            .map(|v| v.to_uppercase())
            .unwrap_or_default();
        if existing == key {
            resolution.duplicates.push(key.clone());
        }
        if let Some(value) = value {
            resolution.values.insert(key, value);
        } else if let Some(env) = lookup(&key).filter(|v| !v.is_empty()) {
            resolution.values.insert(key, env);
        } else {
            resolution.missing.push(key);
        }
    }
    resolution
}

/// Default platform images before user overrides.
///
/// Mirrors `newPlatforms` in `cmd/platforms.go:8-13` @9ae6f10.
pub fn default_platforms() -> BTreeMap<String, String> {
    [
        ("ubuntu-latest", "node:16-buster-slim"),
        ("ubuntu-22.04", "node:16-bullseye-slim"),
        ("ubuntu-20.04", "node:16-buster-slim"),
        ("ubuntu-18.04", "node:16-buster-slim"),
    ]
    .into_iter()
    .map(|(platform, image)| (platform.to_owned(), image.to_owned()))
    .collect()
}

/// Parses `--platform` / `-P` overrides, lowercasing keys.
///
/// Mirrors `newPlatforms` in `cmd/platforms.go:15-20` @9ae6f10: entries whose
/// `=` split does not yield exactly two parts are ignored.
pub fn parse_platforms(specs: &[String]) -> BTreeMap<String, String> {
    let mut platforms = BTreeMap::new();
    for spec in specs {
        let parts: Vec<&str> = spec.split('=').collect();
        if parts.len() == 2 {
            platforms.insert(parts[0].to_lowercase(), parts[1].to_owned());
        }
    }
    platforms
}

/// Returns the default platform map with user overrides applied.
pub fn platforms_with_defaults(specs: &[String]) -> BTreeMap<String, String> {
    let mut platforms = default_platforms();
    platforms.extend(parse_platforms(specs));
    platforms
}

/// Error returned when a `--matrix` entry is missing its `:` separator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixParseError {
    entry: String,
}

impl MatrixParseError {
    /// Returns the rejected matrix entry.
    pub fn entry(&self) -> &str {
        &self.entry
    }
}

impl fmt::Display for MatrixParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Invalid matrix format. Failed to parse {}", self.entry)
    }
}

impl std::error::Error for MatrixParseError {}

/// Parses `--matrix key:value` specifications into `key -> allowed values`.
///
/// Mirrors `parseMatrix` in `cmd/root.go:369-384` @9ae6f10: only the first
/// `:` splits the entry and repeated keys accumulate values.
///
/// # Errors
///
/// Returns [`MatrixParseError`] for the first entry that lacks a `:`.
pub fn parse_matrix(
    specs: &[String],
) -> Result<BTreeMap<String, BTreeSet<String>>, MatrixParseError> {
    let mut matrix: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for spec in specs {
        let Some((key, value)) = spec.split_once(':') else {
            return Err(MatrixParseError {
                entry: spec.clone(),
            });
        };
        matrix
            .entry(key.to_owned())
            .or_default()
            .insert(value.to_owned());
    }
    Ok(matrix)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{
        Assignment, default_platforms, parse_assignments, parse_envs, parse_matrix,
        parse_platforms, platforms_with_defaults, resolve_secrets,
    };

    #[test]
    fn assignment_preserves_missing_and_empty_values() {
        assert_eq!(
            Assignment::parse("FOO=bar=baz"),
            Assignment::Value {
                key: "FOO".to_owned(),
                value: "bar=baz".to_owned(),
            }
        );
        assert_eq!(
            Assignment::parse("FOO="),
            Assignment::Value {
                key: "FOO".to_owned(),
                value: String::new(),
            }
        );
        assert_eq!(
            Assignment::parse("FOO"),
            Assignment::MissingValue {
                key: "FOO".to_owned(),
            }
        );
        assert_eq!(Assignment::parse("FOO").value(), None);
        assert_eq!(Assignment::parse("FOO=1").value(), Some("1"));
        assert_eq!(Assignment::parse("FOO=1").key(), "FOO");
    }

    #[test]
    fn parse_assignments_keeps_each_entry() {
        let specs = vec!["A=1".to_owned(), "B".to_owned(), "C=2".to_owned()];
        let parsed = parse_assignments(&specs);
        assert_eq!(parsed.len(), 3);
        assert_eq!(
            parsed[1],
            Assignment::MissingValue {
                key: "B".to_owned()
            }
        );
    }

    #[test]
    fn parse_envs_maps_bare_keys_to_empty_strings() {
        let specs = vec![
            "FOO=bar".to_owned(),
            "HOME".to_owned(),
            "FOO=baz".to_owned(),
            "EMPTY=".to_owned(),
        ];
        let envs = parse_envs(&specs);
        assert_eq!(envs.get("FOO").map(String::as_str), Some("baz"));
        assert_eq!(envs.get("HOME").map(String::as_str), Some(""));
        assert_eq!(envs.get("EMPTY").map(String::as_str), Some(""));
    }

    #[test]
    fn resolve_secrets_uppercases_and_reads_environment() {
        let env: HashMap<&str, &str> = [("MY_SECRET", "from-env"), ("EMPTY", "")].into();
        let lookup = |k: &str| env.get(k).map(|v| (*v).to_owned());
        let specs = vec![
            "my_secret".to_owned(),
            "OTHER=explicit".to_owned(),
            "empty".to_owned(),
            "later".to_owned(),
        ];
        let resolved = resolve_secrets(&specs, &lookup);
        assert_eq!(
            resolved.values.get("MY_SECRET").map(String::as_str),
            Some("from-env")
        );
        assert_eq!(
            resolved.values.get("OTHER").map(String::as_str),
            Some("explicit")
        );
        assert_eq!(
            resolved.missing,
            vec!["EMPTY".to_owned(), "LATER".to_owned()]
        );
    }

    #[test]
    fn resolve_secrets_reports_duplicates_like_go() {
        // Go compares strings.ToUpper(existing value) with the key before
        // assigning the new value; an existing value equal to the key (case
        // insensitively) triggers the duplicate report.
        let env: HashMap<&str, &str> = HashMap::new();
        let lookup = |k: &str| env.get(k).map(|v| (*v).to_owned());
        let specs = vec![
            "TOKEN=token".to_owned(),
            "TOKEN=other".to_owned(),
            "PLAIN=value".to_owned(),
        ];
        let resolved = resolve_secrets(&specs, &lookup);
        assert_eq!(
            resolved.values.get("TOKEN").map(String::as_str),
            Some("other")
        );
        assert_eq!(resolved.duplicates, vec!["TOKEN".to_owned()]);

        // Bare env-backed keys are inserted after the check, so they do not
        // report as duplicates on the first occurrence.
        let env: HashMap<&str, &str> = [("A", "from-env"), ("B", "b")].into();
        let lookup = |k: &str| env.get(k).map(|v| (*v).to_owned());
        let specs = vec!["A".to_owned(), "A=other".to_owned(), "B".to_owned()];
        let resolved = resolve_secrets(&specs, &lookup);
        assert_eq!(resolved.values.get("A").map(String::as_str), Some("other"));
        assert!(resolved.duplicates.is_empty());
    }

    #[test]
    fn platforms_merge_defaults_and_lowercase_keys() {
        let defaults = default_platforms();
        assert_eq!(
            defaults.get("ubuntu-latest").map(String::as_str),
            Some("node:16-buster-slim")
        );
        assert_eq!(
            defaults.get("ubuntu-22.04").map(String::as_str),
            Some("node:16-bullseye-slim")
        );

        let specs = vec![
            "Ubuntu-Latest=user/image".to_owned(),
            "SELF=-self-hosted".to_owned(),
            "ignored=a=b".to_owned(),
            "noequals".to_owned(),
        ];
        let overrides = parse_platforms(&specs);
        assert_eq!(
            overrides.get("ubuntu-latest").map(String::as_str),
            Some("user/image")
        );
        assert_eq!(
            overrides.get("self").map(String::as_str),
            Some("-self-hosted")
        );
        assert_eq!(overrides.len(), 2);

        let merged = platforms_with_defaults(&specs);
        assert_eq!(
            merged.get("ubuntu-latest").map(String::as_str),
            Some("user/image")
        );
        assert_eq!(
            merged.get("ubuntu-22.04").map(String::as_str),
            Some("node:16-bullseye-slim")
        );
    }

    #[test]
    fn matrix_splits_on_first_colon_and_accumulates() {
        let specs = vec![
            "java:13".to_owned(),
            "os:ubuntu-latest".to_owned(),
            "java:17".to_owned(),
            "bad:with:colons".to_owned(),
        ];
        let matrix = parse_matrix(&specs).expect("valid matrix");
        assert_eq!(
            matrix
                .get("java")
                .map(|v| v.iter().cloned().collect::<Vec<_>>()),
            Some(vec!["13".to_owned(), "17".to_owned()])
        );
        assert_eq!(
            matrix
                .get("os")
                .map(|v| v.iter().cloned().collect::<Vec<_>>()),
            Some(vec!["ubuntu-latest".to_owned()])
        );
        assert_eq!(
            matrix
                .get("bad")
                .map(|v| v.iter().cloned().collect::<Vec<_>>()),
            Some(vec!["with:colons".to_owned()])
        );
    }

    #[test]
    fn matrix_reports_entry_without_colon() {
        let specs = vec!["java:13".to_owned(), "broken".to_owned()];
        let err = parse_matrix(&specs).expect_err("missing colon must fail");
        assert_eq!(err.entry(), "broken");
        assert_eq!(
            err.to_string(),
            "Invalid matrix format. Failed to parse broken"
        );
    }
}
