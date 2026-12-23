//! Project-file loading for `.env`, `.input`, `.secrets`, and `.vars`.
//!
//! Mirrors `readEnvsEx`/`readProjectEnvs` (`cmd/root.go:341-367`,
//! `cmd/project_files.go:39-45` @9ae6f10): symlink escapes are rejected with
//! a warning, YAML files (`.yml`/`.yaml`) decode as `map[string]string`,
//! every other extension is parsed with godotenv, secrets uppercase keys, and
//! existing CLI values always win because only missing keys are inserted.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use act_core::config::dotenv::parse_dotenv;
use act_core::config::project_files::escapes_workdir;
use act_workflow::yaml::parse_string_map_yaml;

use crate::error::CliError;
use crate::logging::RootLogger;

/// Lexically cleans a path like Go's `filepath.Clean`.
pub(crate) fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !path.is_absolute() {
                    out.push(component.as_os_str());
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(component.as_os_str());
            }
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Resolves `--directory` into an absolute working directory.
///
/// Mirrors `Input.resolve(".")` (`cmd/input.go:71-83,99-102` @9ae6f10): a
/// relative directory resolves against the process working directory and is
/// cleaned. Errors mirror Go's `log.Fatal` path via [`CliError::Exit1`].
pub(crate) fn resolve_workdir(directory: &str, logger: &RootLogger) -> Result<PathBuf, CliError> {
    let path = if directory.is_empty() {
        Path::new(".")
    } else {
        Path::new(directory)
    };
    if path.is_absolute() {
        return Ok(clean_path(path));
    }
    match std::env::current_dir() {
        Ok(cwd) => Ok(clean_path(&cwd.join(path))),
        Err(error) => {
            logger.fatal(error.to_string());
            Err(CliError::Exit1)
        }
    }
}

/// Resolves an input file path against the working directory.
///
/// Mirrors `Input.resolve` (`cmd/input.go:71-83` @9ae6f10): empty stays
/// empty, absolute paths are kept as given, and relative paths join the
/// absolute workdir and clean.
pub(crate) fn resolve_input_path(workdir: &Path, value: &str) -> PathBuf {
    if value.is_empty() {
        return PathBuf::new();
    }
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        clean_path(&workdir.join(path))
    }
}

/// Returns Go's `filepath.Ext` for a path string (including the dot).
fn file_extension(path: &Path) -> String {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return String::new();
    };
    match name.rfind('.') {
        Some(index) => name[index..].to_owned(),
        None => String::new(),
    }
}

/// Reads a project file into `envs`, preserving existing keys.
///
/// Mirrors `readProjectEnvs` + `readEnvsEx` (`cmd/project_files.go:39-45`,
/// `cmd/root.go:341-367` @9ae6f10). Returns `true` when the file exists and
/// was read, `false` when it is missing or rejected for escaping the workdir.
/// Parse/read failures log a fatal diagnostic and return [`CliError::Exit1`].
pub(crate) fn read_project_envs(
    workdir: &Path,
    path: &Path,
    envs: &mut BTreeMap<String, String>,
    case_insensitive: bool,
    logger: &RootLogger,
) -> Result<bool, CliError> {
    if escapes_workdir(workdir, path) {
        logger.warn(format!(
            "Ignoring {}: it links to a file outside {}",
            path.display(),
            workdir.display()
        ));
        return Ok(false);
    }
    read_envs_ex(path, envs, case_insensitive, logger)
}

fn read_envs_ex(
    path: &Path,
    envs: &mut BTreeMap<String, String>,
    case_insensitive: bool,
    logger: &RootLogger,
) -> Result<bool, CliError> {
    if std::fs::metadata(path).is_err() {
        return Ok(false);
    }
    let extension = file_extension(path);
    let parsed = if extension == ".yml" || extension == ".yaml" {
        let bytes = std::fs::read(path).map_err(|error| {
            logger.fatal(format!("Error loading from {}: {error}", path.display()));
            CliError::Exit1
        })?;
        let content = String::from_utf8_lossy(&bytes);
        parse_string_map_yaml(&content).map_err(|error| {
            logger.fatal(format!("Error loading from {}: {error}", path.display()));
            CliError::Exit1
        })?
    } else {
        let bytes = std::fs::read(path).map_err(|error| {
            logger.fatal(format!("Error loading from {}: {error}", path.display()));
            CliError::Exit1
        })?;
        let content = String::from_utf8_lossy(&bytes);
        parse_dotenv(&content).map_err(|error| {
            logger.fatal(format!("Error loading from {}: {error}", path.display()));
            CliError::Exit1
        })?
    };
    for (key, value) in parsed {
        let key = if case_insensitive {
            key.to_uppercase()
        } else {
            key
        };
        envs.entry(key).or_insert(value);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use act_core::logging::LogLevel;

    use super::{file_extension, read_project_envs, resolve_input_path};
    use crate::logging::{RootLogger, TextLogOptions, render_text_line};

    #[test]
    fn extension_matches_go_filepath_ext() {
        assert_eq!(file_extension(std::path::Path::new("a/b.yml")), ".yml");
        assert_eq!(file_extension(std::path::Path::new("a/b.yaml")), ".yaml");
        assert_eq!(file_extension(std::path::Path::new(".env")), ".env");
        assert_eq!(file_extension(std::path::Path::new("noext")), "");
    }

    #[test]
    fn dotenv_fills_missing_keys_and_secrets_uppercase() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env_file = dir.path().join(".env");
        std::fs::write(&env_file, "FOO=file\nBAR=file\n").expect("write");
        let logger = RootLogger::with_colored(false, false, false);
        let mut envs = BTreeMap::from([("FOO".to_owned(), "cli".to_owned())]);
        assert!(read_project_envs(dir.path(), &env_file, &mut envs, false, &logger).expect("read"));
        assert_eq!(envs.get("FOO").map(String::as_str), Some("cli"));
        assert_eq!(envs.get("BAR").map(String::as_str), Some("file"));

        let secrets_file = dir.path().join(".secrets.yml");
        std::fs::write(&secrets_file, "mysecret: value\n").expect("write");
        let mut secrets = BTreeMap::new();
        assert!(
            read_project_envs(dir.path(), &secrets_file, &mut secrets, true, &logger)
                .expect("read")
        );
        assert_eq!(secrets.get("MYSECRET").map(String::as_str), Some("value"));
    }

    #[test]
    fn missing_file_returns_false() {
        let dir = tempfile::tempdir().expect("tempdir");
        let logger = RootLogger::with_colored(false, false, false);
        let mut envs = BTreeMap::new();
        assert!(
            !read_project_envs(
                dir.path(),
                &dir.path().join(".env"),
                &mut envs,
                false,
                &logger
            )
            .expect("read")
        );
    }

    #[test]
    fn yaml_project_file_uppercases_secrets_and_keeps_env_case() {
        let dir = tempfile::tempdir().expect("tempdir");
        let content = "mysecret: |\n  line1\n  line2\n  line3\n";
        let secrets_file = dir.path().join("secrets.yml");
        std::fs::write(&secrets_file, content).expect("write secrets");
        let logger = RootLogger::with_colored(false, false, false);
        let mut secrets = BTreeMap::new();
        assert!(
            read_project_envs(dir.path(), &secrets_file, &mut secrets, true, &logger)
                .expect("read secrets")
        );
        assert_eq!(
            secrets.get("MYSECRET").map(String::as_str),
            Some("line1\nline2\nline3\n")
        );
        let env_file = dir.path().join("secrets.yml");
        let mut envs = BTreeMap::new();
        assert!(
            read_project_envs(dir.path(), &env_file, &mut envs, false, &logger).expect("read env")
        );
        assert_eq!(
            envs.get("mysecret").map(String::as_str),
            Some("line1\nline2\nline3\n")
        );
        assert!(!envs.contains_key("MYSECRET"));
    }

    #[test]
    fn memory_file_loader_matches_yaml_literal_fixture() {
        let parsed =
            act_workflow::yaml::parse_string_map_yaml("mysecret: |\n  line1\n  line2\n  line3\n")
                .expect("yaml map");
        assert_eq!(
            parsed.get("mysecret").map(String::as_str),
            Some("line1\nline2\nline3\n")
        );
    }

    #[test]
    fn resolve_input_path_matches_go() {
        let workdir = std::path::Path::new("/tmp/work");
        assert_eq!(resolve_input_path(workdir, ""), std::path::PathBuf::new());
        assert_eq!(
            resolve_input_path(workdir, ".secrets"),
            std::path::PathBuf::from("/tmp/work/.secrets")
        );
        assert_eq!(
            resolve_input_path(workdir, "/etc/act"),
            std::path::PathBuf::from("/etc/act")
        );
    }

    #[test]
    fn warning_renderer_formats_outside_link_warning() {
        let line = render_text_line(
            LogLevel::Warn,
            "Ignoring .secrets: it links to a file outside /work",
            &BTreeMap::new(),
            "t",
            0,
            &TextLogOptions::default(),
        );
        assert!(
            line.contains(
                "level=warning msg=\"Ignoring .secrets: it links to a file outside /work\""
            )
        );
    }
}
