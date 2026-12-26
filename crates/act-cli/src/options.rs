//! Command-line option metadata, clap command construction, and
//! `--list-options` rendering.
//!
//! The [`OPTIONS`] table is the single source of truth
//! for flags; clap, `.actrc` parsing, and `--list-options` all read it so the
//! surface cannot drift between them.

use act_core::config::args_file::{FlagSpec, FlagTable};
use act_core::config::paths::{PlatformOs, cache_home_dir, user_home_dir};
use act_core::net::outbound_ip;
use clap::builder::BoolishValueParser;
use clap::{Arg, ArgAction, Command};
use serde::Serialize;

use crate::options_table::OPTIONS;

/// Value type of one CLI option, using the type names reported by `--list-options`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlagKind {
    /// Boolean switch (`bool`).
    Bool,
    /// Single string value (`string`).
    String,
    /// Signed integer (`int`).
    Int,
    /// Unsigned 16-bit integer (`uint16`).
    Uint16,
    /// Repeatable string value (`stringArray`).
    StringArray,
}

impl FlagKind {
    /// Returns the type name reported by `--list-options`.
    pub(crate) const fn go_type(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::String => "string",
            Self::Int => "int",
            Self::Uint16 => "uint16",
            Self::StringArray => "stringArray",
        }
    }

    /// Whether the option consumes a value.
    pub(crate) const fn takes_value(self) -> bool {
        !matches!(self, Self::Bool)
    }
}

/// Static or runtime-resolved default value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DefaultValue {
    /// Fixed default string.
    Static(&'static str),
    /// `CacheHomeDir/act`.
    ActionCachePath,
    /// `CacheHomeDir/actcache`.
    CacheServerPath,
    /// Outbound IP address of the host.
    CacheServerAddr,
}

/// Description of one command-line option.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OptionSpec {
    /// Long flag name without leading dashes.
    pub(crate) name: &'static str,
    /// Single-letter shorthand, if any.
    pub(crate) short: Option<char>,
    /// Value type.
    pub(crate) kind: FlagKind,
    /// Default value source.
    pub(crate) default: DefaultValue,
    /// Usage text shown by `--help` and `--list-options`.
    pub(crate) description: &'static str,
}

/// Runtime defaults that depend on the host environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RuntimeDefaults {
    /// `--action-cache-path` default.
    pub(crate) action_cache_path: String,
    /// `--cache-server-path` default.
    pub(crate) cache_server_path: String,
    /// `--cache-server-addr` default.
    pub(crate) cache_server_addr: String,
}

impl RuntimeDefaults {
    /// Computes defaults from an explicit environment lookup.
    pub(crate) fn from_lookup<F>(os: PlatformOs, lookup: &F) -> Self
    where
        F: Fn(&str) -> Option<String> + ?Sized,
    {
        let home = user_home_dir(os, lookup).unwrap_or_default();
        let cache_home = cache_home_dir(&home, lookup);
        let action_cache_path = cache_home.join("act");
        let cache_server_path = cache_home.join("actcache");
        let cache_server_addr = outbound_ip()
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "<nil>".to_owned());
        Self {
            action_cache_path: action_cache_path.display().to_string(),
            cache_server_path: cache_server_path.display().to_string(),
            cache_server_addr,
        }
    }

    /// Computes defaults from the process environment.
    pub(crate) fn from_env() -> Self {
        Self::from_lookup(PlatformOs::CURRENT, &|key| std::env::var(key).ok())
    }

    /// Resolves the default string for one option spec.
    pub(crate) fn resolve(&self, default: DefaultValue) -> String {
        match default {
            DefaultValue::Static(value) => (*value).to_owned(),
            DefaultValue::ActionCachePath => self.action_cache_path.clone(),
            DefaultValue::CacheServerPath => self.cache_server_path.clone(),
            DefaultValue::CacheServerAddr => self.cache_server_addr.clone(),
        }
    }
}

/// Builds the `FlagTable` used for `.actrc` parsing.
pub(crate) fn flag_table() -> FlagTable<'static> {
    FlagTable::new(&FLAG_SPECS)
}

// Built at compile time from OPTIONS so `.actrc` parsing and clap cannot
// diverge; flag-table tests verify its count.
static FLAG_SPECS: [FlagSpec; 85] = build_flag_specs();

const fn build_flag_specs() -> [FlagSpec; 85] {
    let mut out = [FlagSpec {
        name: "",
        short: None,
        takes_value: false,
    }; 85];
    let mut index = 0;
    while index < OPTIONS.len() {
        let spec = OPTIONS[index];
        out[index] = FlagSpec {
            name: spec.name,
            short: spec.short,
            takes_value: spec.kind.takes_value(),
        };
        index += 1;
    }
    out
}

/// Builds the root clap command with all 85 options.
pub(crate) fn build_command(defaults: &RuntimeDefaults) -> Command {
    let mut command = Command::new("act")
        .about("Run GitHub actions locally by specifying the event name (e.g. `push`) or an action name directly.")
        .override_usage("act [event name to run] [flags]")
        .disable_help_flag(true)
        .disable_version_flag(true)
        .args_override_self(true)
        .after_help(
            "If no event name passed, will default to \"on: push\"\nIf actions handles only one event it will be used as default instead of \"on: push\"",
        )
        .arg(
            Arg::new("event")
                .value_name("event name to run")
                .num_args(0..=1)
                .help("event name to run (defaults to \"push\")"),
        );
    for spec in OPTIONS {
        command = command.arg(build_arg(spec, defaults));
    }
    command
}

fn build_arg(spec: &OptionSpec, defaults: &RuntimeDefaults) -> Arg {
    let mut arg = Arg::new(spec.name).long(spec.name).help(spec.description);
    if let Some(short) = spec.short {
        arg = arg.short(short);
    }
    match spec.kind {
        FlagKind::Bool => {
            if spec.name == "help" {
                return arg.action(ArgAction::Help);
            }
            let default = defaults.resolve(spec.default);
            arg.action(ArgAction::Set)
                .value_parser(BoolishValueParser::new())
                .num_args(0..=1)
                .require_equals(true)
                .default_missing_value("true")
                .default_value(default)
                .hide_default_value(true)
        }
        FlagKind::String => {
            let default = defaults.resolve(spec.default);
            arg.action(ArgAction::Set)
                .value_name("string")
                .allow_hyphen_values(true)
                .default_value(default)
        }
        FlagKind::Int => arg
            .action(ArgAction::Set)
            .value_name("int")
            .value_parser(clap::value_parser!(i64))
            .allow_hyphen_values(true)
            .default_value("0"),
        FlagKind::Uint16 => arg
            .action(ArgAction::Set)
            .value_name("uint16")
            .value_parser(clap::value_parser!(u16))
            .allow_hyphen_values(true)
            .default_value("0"),
        FlagKind::StringArray => arg
            .action(ArgAction::Append)
            .value_name("stringArray")
            .allow_hyphen_values(true),
    }
}

/// JSON entry emitted by `--list-options`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ListOption {
    pub(crate) name: String,
    pub(crate) default: String,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) description: String,
}

/// Renders the `--list-options` JSON array sorted lexicographically by name.
pub(crate) fn list_options_json(defaults: &RuntimeDefaults) -> String {
    let mut options: Vec<ListOption> = OPTIONS
        .iter()
        .map(|spec| ListOption {
            name: spec.name.to_owned(),
            default: defaults.resolve(spec.default),
            kind: spec.kind.go_type().to_owned(),
            description: spec.description.to_owned(),
        })
        .collect();
    options.sort_by(|a, b| a.name.cmp(&b.name));
    serde_json::to_string(&options).unwrap_or_else(|_| "[]".to_owned())
}

/// Returns the value of an option as a single string, when present.
pub(crate) fn get_string(matches: &clap::ArgMatches, name: &str) -> Option<String> {
    matches.get_one::<String>(name).cloned()
}

/// Returns the value of a boolean option (defaults excluded).
pub(crate) fn get_bool(matches: &clap::ArgMatches, name: &str) -> bool {
    matches.get_one::<bool>(name).copied().unwrap_or(false)
}

/// Returns all occurrences of a repeatable string option.
pub(crate) fn get_string_array(matches: &clap::ArgMatches, name: &str) -> Vec<String> {
    matches
        .get_many::<String>(name)
        .map(|values| values.cloned().collect())
        .unwrap_or_default()
}

/// Returns the value of an integer option, defaulting to `0`.
pub(crate) fn get_int(matches: &clap::ArgMatches, name: &str) -> i64 {
    matches.get_one::<i64>(name).copied().unwrap_or(0)
}

/// Returns the optional event positional argument.
pub(crate) fn get_event(matches: &clap::ArgMatches) -> Option<String> {
    matches.get_one::<String>("event").cloned()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use clap::error::ErrorKind;

    use super::{
        FlagKind, OPTIONS, RuntimeDefaults, build_command, flag_table, get_bool, get_event,
        get_string, get_string_array, list_options_json,
    };

    fn defaults() -> RuntimeDefaults {
        RuntimeDefaults {
            action_cache_path: r"C:\Users\tester\.cache\act".to_owned(),
            cache_server_path: r"C:\Users\tester\.cache\actcache".to_owned(),
            cache_server_addr: "127.0.0.1".to_owned(),
        }
    }

    #[test]
    fn table_covers_every_go_option_and_is_sorted() {
        assert_eq!(OPTIONS.len(), 85);
        let names: Vec<&str> = OPTIONS.iter().map(|spec| spec.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        assert!(names.contains(&"help"));
        assert!(names.contains(&"version"));
        assert!(names.contains(&"list-options"));
        assert!(names.contains(&"trust-project-actrc"));
        let table = flag_table();
        assert_eq!(
            table.lookup_long("verbose").map(|s| s.short),
            Some(Some('v'))
        );
        assert_eq!(table.lookup_short('W').map(|s| s.name), Some("workflows"));
        assert_eq!(table.lookup_short('P').map(|s| s.takes_value), Some(true));
        assert_eq!(
            table.lookup_long("json").map(|s| s.takes_value),
            Some(false)
        );
    }

    #[test]
    fn short_v_is_verbose_and_no_short_version_exists() {
        let cmd = build_command(&defaults());
        let matches = cmd
            .clone()
            .try_get_matches_from(["act", "-v"])
            .expect("parse -v");
        assert!(get_bool(&matches, "verbose"));
        assert!(!get_bool(&matches, "version"));
        let err = cmd
            .try_get_matches_from(["act", "-V"])
            .expect_err("-V must be rejected");
        assert_eq!(err.kind(), ErrorKind::UnknownArgument);
    }

    #[test]
    fn bool_flags_accept_bare_and_equals_forms() {
        let cmd = build_command(&defaults());
        let matches = cmd
            .clone()
            .try_get_matches_from([
                "act",
                "--reuse",
                "--pull=false",
                "--use-gitignore=false",
                "--rebuild",
                "--trust-project-actrc",
            ])
            .expect("parse bools");
        assert!(get_bool(&matches, "reuse"));
        assert!(!get_bool(&matches, "pull"));
        assert!(!get_bool(&matches, "use-gitignore"));
        assert!(get_bool(&matches, "rebuild"));
        assert!(get_bool(&matches, "trust-project-actrc"));

        let matches = cmd
            .clone()
            .try_get_matches_from([
                "act",
                "--trust-project-actrc",
                "--trust-project-actrc=false",
            ])
            .expect("last bool wins");
        assert!(!get_bool(&matches, "trust-project-actrc"));

        let matches = cmd
            .try_get_matches_from(["act", "--reuse=false", "--reuse"])
            .expect("last bool wins true");
        assert!(get_bool(&matches, "reuse"));
    }

    #[test]
    fn defaults_match_go_values() {
        let cmd = build_command(&defaults());
        let matches = cmd.try_get_matches_from(["act"]).expect("parse defaults");
        assert_eq!(get_string(&matches, "actor").as_deref(), Some("nektos/act"));
        assert_eq!(
            get_string(&matches, "workflows").as_deref(),
            Some("./.github/workflows/")
        );
        assert_eq!(get_string(&matches, "directory").as_deref(), Some("."));
        assert_eq!(
            get_string(&matches, "artifact-server-addr").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            get_string(&matches, "artifact-server-port").as_deref(),
            Some("34567")
        );
        assert_eq!(
            get_string(&matches, "cache-server-addr").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            get_string(&matches, "container-options-policy").as_deref(),
            Some("auto")
        );
        assert_eq!(
            get_string(&matches, "action-cache-path").as_deref(),
            Some(r"C:\Users\tester\.cache\act")
        );
        assert!(get_bool(&matches, "pull"));
        assert!(get_bool(&matches, "rebuild"));
        assert!(get_bool(&matches, "use-gitignore"));
        assert!(!get_bool(&matches, "reuse"));
        assert!(!get_bool(&matches, "use-new-action-cache"));
        assert!(get_string(&matches, "job").as_deref() == Some(""));
        assert!(get_string_array(&matches, "platform").is_empty());
        assert!(get_string_array(&matches, "env").is_empty());
    }

    #[test]
    fn use_new_action_cache_flag_parses_bare_and_false_forms() {
        let cmd = build_command(&defaults());
        let matches = cmd
            .clone()
            .try_get_matches_from(["act", "--use-new-action-cache"])
            .expect("parse use-new-action-cache");
        assert!(get_bool(&matches, "use-new-action-cache"));
        let matches = cmd
            .try_get_matches_from(["act", "--use-new-action-cache=false"])
            .expect("parse use-new-action-cache=false");
        assert!(!get_bool(&matches, "use-new-action-cache"));
    }

    #[test]
    fn repeated_string_arrays_preserve_order_and_values() {
        let cmd = build_command(&defaults());
        let matches = cmd
            .try_get_matches_from([
                "act",
                "-P",
                "ubuntu-latest=user/image",
                "--platform=ubuntu-22.04=other",
                "--env",
                "FOO=bar",
                "--env",
                "BAZ=hello world",
                "--secret",
                "TOKEN=a=b",
                "-s",
                "OTHER",
                "--local-repository",
                "org/repo@v1=/tmp/a",
                "--local-repository",
                "test/test@v0=rel",
                "push",
            ])
            .expect("parse arrays");
        assert_eq!(
            get_string_array(&matches, "platform"),
            vec![
                "ubuntu-latest=user/image".to_owned(),
                "ubuntu-22.04=other".to_owned()
            ]
        );
        assert_eq!(
            get_string_array(&matches, "env"),
            vec!["FOO=bar".to_owned(), "BAZ=hello world".to_owned()]
        );
        assert_eq!(
            get_string_array(&matches, "secret"),
            vec!["TOKEN=a=b".to_owned(), "OTHER".to_owned()]
        );
        assert_eq!(
            get_string_array(&matches, "local-repository"),
            vec![
                "org/repo@v1=/tmp/a".to_owned(),
                "test/test@v0=rel".to_owned()
            ]
        );
        assert_eq!(get_event(&matches).as_deref(), Some("push"));
    }

    #[test]
    fn short_equals_and_attached_values_parse_like_pflag() {
        let cmd = build_command(&defaults());
        let matches = cmd
            .clone()
            .try_get_matches_from([
                "act",
                "-P=ubuntu-18.04=node:16",
                "-Pubuntu-20.04=node:16",
                "-W.github/workflows/push.yml",
                "-e",
                "event.json",
            ])
            .expect("parse shorthand values");
        assert_eq!(
            get_string_array(&matches, "platform"),
            vec![
                "ubuntu-18.04=node:16".to_owned(),
                "ubuntu-20.04=node:16".to_owned()
            ]
        );
        assert_eq!(
            get_string(&matches, "workflows").as_deref(),
            Some(".github/workflows/push.yml")
        );
        assert_eq!(
            get_string(&matches, "eventpath").as_deref(),
            Some("event.json")
        );
    }

    #[test]
    fn bool_clusters_and_dash_values_parse() {
        let cmd = build_command(&defaults());
        let matches = cmd
            .try_get_matches_from([
                "act",
                "-rq",
                "--container-options",
                "--privileged",
                "--container-daemon-socket",
                "-",
            ])
            .expect("parse cluster and dash values");
        assert!(get_bool(&matches, "reuse"));
        assert!(get_bool(&matches, "quiet"));
        assert_eq!(
            get_string(&matches, "container-options").as_deref(),
            Some("--privileged")
        );
        assert_eq!(
            get_string(&matches, "container-daemon-socket").as_deref(),
            Some("-")
        );
    }

    #[test]
    fn numeric_options_parse_and_validate_ranges() {
        let cmd = build_command(&defaults());
        let matches = cmd
            .clone()
            .try_get_matches_from([
                "act",
                "--concurrent-jobs",
                "4",
                "--cache-server-port",
                "65535",
            ])
            .expect("parse numeric");
        assert_eq!(matches.get_one::<i64>("concurrent-jobs"), Some(&4));
        assert_eq!(matches.get_one::<u16>("cache-server-port"), Some(&65535));

        assert!(
            cmd.clone()
                .try_get_matches_from(["act", "--cache-server-port", "70000"])
                .is_err()
        );
        assert!(
            cmd.try_get_matches_from(["act", "--concurrent-jobs", "nope"])
                .is_err()
        );
    }

    #[test]
    fn positional_allows_at_most_one_event() {
        let cmd = build_command(&defaults());
        assert!(cmd.clone().try_get_matches_from(["act"]).is_ok());
        assert!(cmd.clone().try_get_matches_from(["act", "push"]).is_ok());
        let err = cmd
            .try_get_matches_from(["act", "push", "pull"])
            .expect_err("two events rejected");
        assert_ne!(err.exit_code(), 0);
    }

    #[test]
    fn help_and_invalid_flags_exit_codes() {
        let cmd = build_command(&defaults());
        let help = cmd
            .clone()
            .try_get_matches_from(["act", "--help"])
            .expect_err("--help returns DisplayHelp");
        assert_eq!(help.kind(), ErrorKind::DisplayHelp);
        assert_eq!(help.exit_code(), 0);
        let short_help = cmd
            .clone()
            .try_get_matches_from(["act", "-h"])
            .expect_err("-h returns DisplayHelp");
        assert_eq!(short_help.kind(), ErrorKind::DisplayHelp);

        let invalid = cmd
            .try_get_matches_from(["act", "--definitely-not-a-flag"])
            .expect_err("invalid flag rejected");
        assert_ne!(invalid.exit_code(), 0);
    }

    #[test]
    fn help_lists_every_flag() {
        let mut cmd = build_command(&defaults());
        let help = cmd.render_help().to_string();
        for spec in OPTIONS {
            assert!(
                help.contains(&format!("--{}", spec.name)),
                "help misses --{}",
                spec.name
            );
        }
    }

    #[test]
    fn list_options_json_matches_oracle_shape() {
        let json = list_options_json(&defaults());
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid json");
        let array = parsed.as_array().expect("json array");
        assert_eq!(array.len(), 85);
        let first = &array[0];
        assert_eq!(first["name"], "action-cache-path");
        assert_eq!(first["default"], r"C:\Users\tester\.cache\act");
        assert_eq!(first["type"], "string");
        assert!(first["description"].as_str().is_some_and(|d| !d.is_empty()));
        let keys: BTreeSet<&str> = first
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            BTreeSet::from(["name", "default", "type", "description"])
        );

        let by_name: std::collections::BTreeMap<&str, &serde_json::Value> = array
            .iter()
            .map(|item| (item["name"].as_str().expect("name"), item))
            .collect();
        assert_eq!(by_name["help"]["description"], "help for act");
        assert_eq!(by_name["help"]["type"], "bool");
        assert_eq!(by_name["version"]["description"], "version for act");
        assert_eq!(by_name["version"]["default"], "false");
        assert_eq!(by_name["secret"]["type"], "stringArray");
        assert_eq!(by_name["secret"]["default"], "[]");
        assert_eq!(by_name["cache-server-port"]["type"], "uint16");
        assert_eq!(by_name["concurrent-jobs"]["type"], "int");
        assert_eq!(by_name["pull"]["default"], "true");
    }

    #[test]
    fn runtime_defaults_use_injected_environment() {
        let base = std::env::current_dir().expect("cwd");
        let home = base.join("home-fixture");
        let cache = base.join("cache-fixture");
        let home_text = home.to_string_lossy().into_owned();
        let cache_text = cache.to_string_lossy().into_owned();
        let env = |key: &str| match key {
            "HOME" => Some(home_text.clone()),
            "XDG_CACHE_HOME" => Some(cache_text.clone()),
            _ => None,
        };
        let unix = RuntimeDefaults::from_lookup(act_core::config::paths::PlatformOs::Unix, &env);
        assert_eq!(
            unix.action_cache_path,
            cache.join("act").display().to_string()
        );
        assert_eq!(
            unix.cache_server_path,
            cache.join("actcache").display().to_string()
        );
    }

    #[test]
    fn flag_kind_names_match_pflag() {
        assert_eq!(FlagKind::Bool.go_type(), "bool");
        assert_eq!(FlagKind::String.go_type(), "string");
        assert_eq!(FlagKind::Int.go_type(), "int");
        assert_eq!(FlagKind::Uint16.go_type(), "uint16");
        assert_eq!(FlagKind::StringArray.go_type(), "stringArray");
    }
}
