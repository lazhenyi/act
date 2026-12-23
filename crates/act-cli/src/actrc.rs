//! Thin CLI wrapper that loads `.actrc` files before clap parses arguments.
//!
//! The loading rules live in `act_core::config::args_file`; this module only
//! supplies the real process environment, home directory, and working
//! directory, and renders structured warnings.

use std::path::{Path, PathBuf};

use act_core::config::args_file::{
    ActrcWarning, ConfigFs, FlagTable, LoadedActrc, ProjectLineRejection, StdFs, actrc_args,
};
use act_core::config::paths::{PlatformOs, config_home_dir, config_locations, user_home_dir};

/// Result of merging config-file arguments with command-line arguments.
pub(crate) struct MergedArgs {
    pub(crate) loaded: LoadedActrc,
}

/// Loads `.actrc` arguments using the real environment and working directory.
pub(crate) fn load_args(cli_args: &[String], table: &FlagTable<'_>) -> MergedArgs {
    let lookup = |key: &str| std::env::var(key).ok();
    let fs = StdFs::from_current_dir().unwrap_or_else(|_| StdFs::new(PathBuf::from(".")));
    let os = PlatformOs::CURRENT;
    let home = user_home_dir(os, &lookup).unwrap_or_default();
    let config_home = config_home_dir(os, &home, &lookup);
    let locations = config_locations(&home, Some(&config_home));
    let loaded = merge_with(table, &fs, &locations, cli_args, &lookup);
    MergedArgs { loaded }
}

/// Merges injected locations with CLI arguments; separated for tests.
pub(crate) fn merge_with<F>(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    locations: &[PathBuf; 3],
    cli_args: &[String],
    lookup: &F,
) -> LoadedActrc
where
    F: Fn(&str) -> Option<String> + ?Sized,
{
    actrc_args(table, fs, &locations[0..2], &locations[2], cli_args, lookup)
}

/// Renders one structured warning the way Go logs it for `.actrc` loading.
pub(crate) fn format_warning(warning: &ActrcWarning) -> String {
    match warning {
        ActrcWarning::IgnoredProjectLine { line, file, reason } => format!(
            "Ignoring {:?} from {}: {}. Set it in your user config or on the command line, or pass --trust-project-actrc.",
            line,
            file.display(),
            reason_text(reason)
        ),
        ActrcWarning::ProjectFileRestricted { file } => format!(
            "{} is a project file. It may only set flags that do not reach host resources.",
            file.display()
        ),
    }
}

fn reason_text(reason: &ProjectLineRejection) -> String {
    match reason {
        ProjectLineRejection::FlagNotAllowed => {
            "this flag is not allowed in a project .actrc".to_owned()
        }
        ProjectLineRejection::SelfHostedPlatform => {
            "self-hosted platforms run steps on the host".to_owned()
        }
        ProjectLineRejection::HostEnvironmentValue => {
            "a value without = is read from the host environment".to_owned()
        }
        ProjectLineRejection::PathOutsideProject => {
            "the path must stay inside the project directory".to_owned()
        }
        ProjectLineRejection::PathResolvesOutsideProject => {
            "the path resolves outside the project directory".to_owned()
        }
        ProjectLineRejection::FlagNeedsValue => "flag needs a value on the same line".to_owned(),
        ProjectLineRejection::UnexpectedToken(token) => {
            format!("unexpected extra token {token:?}")
        }
        ProjectLineRejection::BooleanValue => {
            "a boolean flag value must be true or false".to_owned()
        }
        ProjectLineRejection::ClusteredValueFlag => {
            "clustered shorthand includes a flag that takes a value".to_owned()
        }
    }
}

/// Returns whether `path` exists, used by tests and future callers.
#[allow(dead_code)]
pub(crate) fn path_exists(path: &Path) -> bool {
    path.exists()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use act_core::config::args_file::{ActrcWarning, StdFs};
    use act_core::config::paths::config_locations;

    use super::{format_warning, merge_with};
    use crate::options::{
        RuntimeDefaults, build_command, flag_table, get_bool, get_string, get_string_array,
    };

    fn defaults() -> RuntimeDefaults {
        RuntimeDefaults {
            action_cache_path: "/tmp/act".to_owned(),
            cache_server_path: "/tmp/actcache".to_owned(),
            cache_server_addr: "127.0.0.1".to_owned(),
        }
    }

    fn write(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, content).expect("write fixture");
        path
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        locations: [PathBuf; 3],
        fs: StdFs,
    }

    fn fixture(user_content: Option<&str>, project_content: &str) -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let config_home = root.join("xdg-config");
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("home dir");
        if let Some(content) = user_content {
            write(&home, ".actrc", content);
        }
        write(root, ".actrc", project_content);
        let locations = config_locations(&home, Some(&config_home));
        let fs = StdFs::new(root);
        Fixture {
            _dir: dir,
            locations,
            fs,
        }
    }

    #[test]
    fn legitimate_project_lines_reach_clap_and_override_in_order() {
        let content = "\
# --privileged

--reuse
--verbose
--env FOO=bar
--env=BAR=baz
--env MSG=hello world
-P ubuntu-latest=node:16
--platform=ubuntu-22.04=node:16-bullseye-slim
-P=ubuntu-18.04=node:16
-Pubuntu-20.04=node:16
--secret-file .secrets
-W .github/workflows/ci.yml
-W=.github/workflows/push.yml
--actor Ada Lovelace
-rq
--json
--concurrent-jobs 2
--matrix os:ubuntu
-j build
-e event.json
--reuse=false
";
        let fx = fixture(None, content);
        let env: HashMap<String, String> = HashMap::new();
        let lookup = |k: &str| env.get(k).cloned();
        let table = flag_table();
        let merged = merge_with(&table, &fx.fs, &fx.locations, &[], &lookup);
        assert!(merged.warnings.is_empty());
        let cmd = build_command(&defaults());
        let matches = cmd
            .try_get_matches_from(
                std::iter::once("act".to_owned()).chain(merged.args.iter().cloned()),
            )
            .expect("parse merged args");
        assert!(get_bool(&matches, "verbose"));
        assert!(!get_bool(&matches, "reuse"));
        assert!(get_bool(&matches, "quiet"));
        assert!(get_bool(&matches, "json"));
        assert!(!get_bool(&matches, "privileged"));
        assert_eq!(
            get_string(&matches, "actor").as_deref(),
            Some("Ada Lovelace")
        );
        assert_eq!(
            get_string(&matches, "secret-file").as_deref(),
            Some(".secrets")
        );
        assert_eq!(
            get_string(&matches, "workflows").as_deref(),
            Some(".github/workflows/push.yml")
        );
        assert_eq!(
            get_string(&matches, "eventpath").as_deref(),
            Some("event.json")
        );
        assert_eq!(matches.get_one::<i64>("concurrent-jobs"), Some(&2));
        assert_eq!(get_string(&matches, "job").as_deref(), Some("build"));
        assert_eq!(
            get_string_array(&matches, "matrix"),
            vec!["os:ubuntu".to_owned()]
        );
        assert_eq!(
            get_string_array(&matches, "env"),
            vec![
                "FOO=bar".to_owned(),
                "BAR=baz".to_owned(),
                "MSG=hello world".to_owned()
            ]
        );
        assert_eq!(
            get_string_array(&matches, "platform"),
            vec![
                "ubuntu-latest=node:16".to_owned(),
                "ubuntu-22.04=node:16-bullseye-slim".to_owned(),
                "ubuntu-18.04=node:16".to_owned(),
                "ubuntu-20.04=node:16".to_owned()
            ]
        );
        assert!(get_string(&matches, "container-options").as_deref() == Some(""));
    }

    #[test]
    fn cli_arguments_override_project_config() {
        let fx = fixture(None, "--env FOO=project\n-P ubuntu-latest=project/image\n");
        let env: HashMap<String, String> = HashMap::new();
        let lookup = |k: &str| env.get(k).cloned();
        let table = flag_table();
        let cli = vec![
            "--env".to_owned(),
            "FOO=cli".to_owned(),
            "-P".to_owned(),
            "ubuntu-latest=cli/image".to_owned(),
        ];
        let merged = merge_with(&table, &fx.fs, &fx.locations, &cli, &lookup);
        let cmd = build_command(&defaults());
        let matches = cmd
            .try_get_matches_from(
                std::iter::once("act".to_owned()).chain(merged.args.iter().cloned()),
            )
            .expect("parse merged args");
        assert_eq!(
            get_string_array(&matches, "env"),
            vec!["FOO=project".to_owned(), "FOO=cli".to_owned()]
        );
        assert_eq!(
            get_string_array(&matches, "platform"),
            vec![
                "ubuntu-latest=project/image".to_owned(),
                "ubuntu-latest=cli/image".to_owned()
            ]
        );
    }

    #[test]
    fn trust_project_actrc_false_on_cli_disables_user_config_trust() {
        let fx = fixture(
            Some("--trust-project-actrc\n"),
            "--privileged\n--env TOKEN=$ACT_TEST_VALUE\n",
        );
        let env: HashMap<String, String> =
            [("ACT_TEST_VALUE".to_owned(), "expanded".to_owned())].into();
        let lookup = |k: &str| env.get(k).cloned();
        let table = flag_table();
        let cli = vec!["--trust-project-actrc=false".to_owned()];
        let merged = merge_with(&table, &fx.fs, &fx.locations, &cli, &lookup);
        assert_eq!(
            merged.args,
            vec![
                "--trust-project-actrc".to_owned(),
                "--env".to_owned(),
                "TOKEN=$ACT_TEST_VALUE".to_owned(),
                "--trust-project-actrc=false".to_owned()
            ]
        );
        let cmd = build_command(&defaults());
        let matches = cmd
            .try_get_matches_from(
                std::iter::once("act".to_owned()).chain(merged.args.iter().cloned()),
            )
            .expect("parse merged args");
        assert!(!get_bool(&matches, "trust-project-actrc"));
        assert!(!get_bool(&matches, "privileged"));
        let parsed = act_core::config::values::parse_envs(&get_string_array(&matches, "env"));
        assert_eq!(
            parsed.get("TOKEN").map(String::as_str),
            Some("$ACT_TEST_VALUE")
        );
    }

    #[test]
    fn trust_project_actrc_on_cli_expands_project_variables() {
        let fx = fixture(None, "--privileged\n--env TOKEN=$ACT_TEST_VALUE\n");
        let env: HashMap<String, String> =
            [("ACT_TEST_VALUE".to_owned(), "expanded".to_owned())].into();
        let lookup = |k: &str| env.get(k).cloned();
        let table = flag_table();
        let cli = vec!["--trust-project-actrc".to_owned()];
        let merged = merge_with(&table, &fx.fs, &fx.locations, &cli, &lookup);
        assert_eq!(
            merged.args,
            vec![
                "--privileged".to_owned(),
                "--env".to_owned(),
                "TOKEN=expanded".to_owned(),
                "--trust-project-actrc".to_owned()
            ]
        );
        let cmd = build_command(&defaults());
        let matches = cmd
            .try_get_matches_from(
                std::iter::once("act".to_owned()).chain(merged.args.iter().cloned()),
            )
            .expect("parse merged args");
        assert!(get_bool(&matches, "trust-project-actrc"));
        assert!(get_bool(&matches, "privileged"));
    }

    #[test]
    fn rejected_project_lines_produce_warnings() {
        let fx = fixture(None, "--privileged\n--reuse --verbose\n--env SAFE=1\n");
        let env: HashMap<String, String> = HashMap::new();
        let lookup = |k: &str| env.get(k).cloned();
        let table = flag_table();
        let merged = merge_with(&table, &fx.fs, &fx.locations, &[], &lookup);
        assert_eq!(merged.args, vec!["--env".to_owned(), "SAFE=1".to_owned()]);
        assert_eq!(merged.warnings.len(), 3);
        assert!(matches!(
            merged.warnings[0],
            ActrcWarning::IgnoredProjectLine { .. }
        ));
        assert!(matches!(
            merged.warnings[2],
            ActrcWarning::ProjectFileRestricted { .. }
        ));
        let rendered = format_warning(&merged.warnings[0]);
        assert!(rendered.contains("this flag is not allowed in a project .actrc"));
        assert!(rendered.contains("pass --trust-project-actrc"));
        let rendered_extra = format_warning(&merged.warnings[1]);
        assert!(rendered_extra.contains("unexpected extra token \"--verbose\""));
    }
}
