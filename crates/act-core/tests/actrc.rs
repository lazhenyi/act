//! Behavioural tests for `.actrc` loading ported from Go's
//! `cmd/actrc_test.go` and the `readArgsFile` cases in `cmd/root_test.go`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use act_core::config::args_file::{
    ActrcWarning, FlagSpec, FlagTable, ProjectLineRejection, StdFs, actrc_args, read_args_file,
    trust_project_actrc,
};
use act_core::config::values::platforms_with_defaults;

/// Flag metadata matching the Go root command surface for `.actrc` parsing.
const TEST_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        name: "action-cache-path",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "action-offline-mode",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "actor",
        short: Some('a'),
        takes_value: true,
    },
    FlagSpec {
        name: "artifact-server-addr",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "artifact-server-path",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "artifact-server-port",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "bind",
        short: Some('b'),
        takes_value: false,
    },
    FlagSpec {
        name: "bug-report",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "cache-server-addr",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "cache-server-external-url",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "cache-server-path",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "cache-server-port",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "concurrent-jobs",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "container-architecture",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "container-cap-add",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "container-cap-drop",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "container-daemon-socket",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "container-options",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "container-options-policy",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "defaultbranch",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "detect-event",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "directory",
        short: Some('C'),
        takes_value: true,
    },
    FlagSpec {
        name: "dryrun",
        short: Some('n'),
        takes_value: false,
    },
    FlagSpec {
        name: "env",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "env-file",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "eventpath",
        short: Some('e'),
        takes_value: true,
    },
    FlagSpec {
        name: "github-instance",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "graph",
        short: Some('g'),
        takes_value: false,
    },
    FlagSpec {
        name: "help",
        short: Some('h'),
        takes_value: false,
    },
    FlagSpec {
        name: "input",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "input-file",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "insecure-secrets",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "job",
        short: Some('j'),
        takes_value: true,
    },
    FlagSpec {
        name: "json",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "list",
        short: Some('l'),
        takes_value: false,
    },
    FlagSpec {
        name: "list-options",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "local-repository",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "log-prefix-job-id",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "man-page",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "matrix",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "network",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "no-cache-server",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "no-recurse",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "no-skip-checkout",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "platform",
        short: Some('P'),
        takes_value: true,
    },
    FlagSpec {
        name: "privileged",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "pull",
        short: Some('p'),
        takes_value: false,
    },
    FlagSpec {
        name: "quiet",
        short: Some('q'),
        takes_value: false,
    },
    FlagSpec {
        name: "rebuild",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "remote-name",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "replace-ghe-action-token-with-github-com",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "replace-ghe-action-with-github-com",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "reuse",
        short: Some('r'),
        takes_value: false,
    },
    FlagSpec {
        name: "rm",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "secret",
        short: Some('s'),
        takes_value: true,
    },
    FlagSpec {
        name: "secret-file",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "strict",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "trust-project-actrc",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "use-gitignore",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "use-new-action-cache",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "userns",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "validate",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "var",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "var-file",
        short: None,
        takes_value: true,
    },
    FlagSpec {
        name: "verbose",
        short: Some('v'),
        takes_value: false,
    },
    FlagSpec {
        name: "version",
        short: None,
        takes_value: false,
    },
    FlagSpec {
        name: "watch",
        short: Some('w'),
        takes_value: false,
    },
    FlagSpec {
        name: "workflows",
        short: Some('W'),
        takes_value: true,
    },
];

fn table() -> FlagTable<'static> {
    FlagTable::new(TEST_FLAGS)
}

fn write_file(dir: &Path, name: &str, content: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, content).expect("write fixture");
    path
}

fn lookup_from(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

struct Parsed {
    args: Vec<String>,
    warnings: Vec<ActrcWarning>,
    _fs: StdFs,
    project: PathBuf,
    _dir: tempfile::TempDir,
}

fn parse_project_actrc(
    user_content: &str,
    project_content: &str,
    cli: &[&str],
    env: &[(&str, &str)],
) -> Parsed {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let mut user_files = Vec::new();
    if !user_content.is_empty() {
        let user = write_file(root, "user-actrc", user_content);
        user_files.push(user);
    }
    let project = write_file(root, "project-actrc", project_content);
    let fs = StdFs::new(root);
    let env = lookup_from(env);
    let lookup = |key: &str| env.get(key).cloned();
    let cli_args: Vec<String> = cli.iter().map(|s| (*s).to_owned()).collect();
    let loaded = actrc_args(&table(), &fs, &user_files, &project, &cli_args, &lookup);
    Parsed {
        args: loaded.args,
        warnings: loaded.warnings,
        _fs: fs,
        project,
        _dir: dir,
    }
}

fn platform_values(args: &[String]) -> Vec<String> {
    let mut values = Vec::new();
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        if arg == "-P" || arg == "--platform" {
            if let Some(value) = iter.next() {
                values.push(value.clone());
            }
        } else if let Some(value) = arg.strip_prefix("--platform=") {
            values.push(value.to_owned());
        } else if let Some(value) = arg.strip_prefix("-P=") {
            values.push(value.to_owned());
        } else if let Some(value) = arg.strip_prefix("-P")
            && !value.is_empty()
        {
            values.push(value.to_owned());
        }
    }
    values
}

fn assert_no_self_hosted(args: &[String]) {
    for (name, image) in platforms_with_defaults(&platform_values(args)) {
        assert!(
            !act_core::config::host_platform::is_host_platform(&image),
            "{name}={image}"
        );
    }
}

#[test]
fn project_actrc_keeps_only_allowed_flags() {
    let res = parse_project_actrc(
        "--container-daemon-socket -\n-P ubuntu-latest=user/image\n",
        concat!(
            "-P ubuntu-latest=catthehacker/ubuntu:act-latest\n",
            "-P self=-self-hosted\n",
            "-Pother=-self-hosted\n",
            "--container-daemon-socket /var/run/docker.sock\n",
            "--privileged\n",
            "--container-options --privileged\n",
            "--container-options-policy allow\n",
            "--local-repository org/repo@v1=/\n",
            "--artifact-server-path /tmp/x\n",
            "--secret GITHUB_TOKEN\n",
            "-s AWS_SECRET_ACCESS_KEY\n",
            "--env HOME\n",
            "--env FOO=bar\n",
            "--var-file ../../.aws/credentials\n",
            "--secret-file .secrets\n",
            "--action-cache-path /\n",
            "--trust-project-actrc\n",
            "--network host\n",
            "--env=TOKEN=$GITHUB_TOKEN\n",
            "-W .github/workflows/ci.yml\n",
            "--reuse\n",
        ),
        &["-j", "build"],
        &[("GITHUB_TOKEN", "host-token")],
    );
    assert_eq!(
        res.args,
        vec![
            "--container-daemon-socket",
            "-",
            "-P",
            "ubuntu-latest=user/image",
            "-P",
            "ubuntu-latest=catthehacker/ubuntu:act-latest",
            "--env",
            "FOO=bar",
            "--secret-file",
            ".secrets",
            "--env=TOKEN=$GITHUB_TOKEN",
            "-W",
            ".github/workflows/ci.yml",
            "--reuse",
            "-j",
            "build",
        ]
    );
}

#[test]
fn project_actrc_trusted() {
    let user = "--trust-project-actrc\n";
    let project = "--privileged\n--env TOKEN=$ACT_TEST_VALUE\n";
    let env = [("ACT_TEST_VALUE", "expanded")];

    let res = parse_project_actrc(user, project, &[], &env);
    assert_eq!(
        res.args,
        vec![
            "--trust-project-actrc",
            "--privileged",
            "--env",
            "TOKEN=expanded"
        ]
    );

    let res = parse_project_actrc(user, project, &["--trust-project-actrc=false"], &env);
    assert_eq!(
        res.args,
        vec![
            "--trust-project-actrc",
            "--env",
            "TOKEN=$ACT_TEST_VALUE",
            "--trust-project-actrc=false",
        ]
    );

    let res = parse_project_actrc("", project, &["--trust-project-actrc"], &env);
    assert_eq!(
        res.args,
        vec![
            "--privileged",
            "--env",
            "TOKEN=expanded",
            "--trust-project-actrc"
        ]
    );
}

#[test]
fn project_actrc_in_home_directory_is_user_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = write_file(dir.path(), ".actrc", "--privileged\n");
    let fs = StdFs::new(dir.path());
    let env: HashMap<String, String> = HashMap::new();
    let lookup = |key: &str| env.get(key).cloned();
    let loaded = actrc_args(
        &table(),
        &fs,
        std::slice::from_ref(&home),
        Path::new(".actrc"),
        &[],
        &lookup,
    );
    assert_eq!(loaded.args, vec!["--privileged"]);
}

#[test]
fn project_actrc_rejects_unknown_shorthand() {
    let res = parse_project_actrc("", "-Z value\n-\n-C /\n", &[], &[]);
    assert!(res.args.is_empty());
}

#[test]
fn project_actrc_bypass_vectors() {
    let outside = tempfile::tempdir().expect("tempdir");
    let secret_path = write_file(
        outside.path(),
        "host.secrets",
        "LEAKED_TOKEN=repro-sentinel\n",
    );
    let secret_text = secret_path.to_string_lossy().into_owned();
    let vectors: Vec<(&str, String)> = vec![
        ("bool trailing long", "--reuse --privileged\n".to_owned()),
        ("bool trailing short", "-r --privileged\n".to_owned()),
        (
            "bool equals trailing",
            "--reuse=true --privileged\n".to_owned(),
        ),
        (
            "bool trailing secret",
            format!("--reuse --secret-file={secret_text}\n"),
        ),
        (
            "bool trailing options",
            "--reuse --container-options=--privileged\n".to_owned(),
        ),
        (
            "bool trailing platform",
            "--reuse -P=self=-self-hosted\n".to_owned(),
        ),
        (
            "bool trailing policy",
            "--reuse --container-options-policy=allow\n".to_owned(),
        ),
        (
            "equals trailing privileged",
            "--env=FOO=bar --privileged\n".to_owned(),
        ),
        (
            "spaced value then privileged",
            "--env FOO=bar --privileged\n".to_owned(),
        ),
        (
            "path value then privileged",
            "--secret-file .secrets --privileged\n".to_owned(),
        ),
        (
            "short equals trailing",
            "-P=ubuntu-latest=node:16 --privileged\n".to_owned(),
        ),
        (
            "equals trailing secret",
            format!("--env=FOO=bar --secret-file={secret_text}\n"),
        ),
        (
            "attached shorthand trailing",
            "-W.github/workflows/ci.yml --privileged\n".to_owned(),
        ),
        ("cluster platform", "-rP self=-self-hosted\n".to_owned()),
        (
            "cluster several then platform",
            "-qrP self=-self-hosted\n".to_owned(),
        ),
        ("cluster without value", "-rP\n".to_owned()),
        (
            "value flag swallows next line",
            "--platform\n--privileged\n".to_owned(),
        ),
        (
            "value flag swallows self-hosted",
            "--platform\nubuntu-latest=-self-hosted\n".to_owned(),
        ),
        (
            "job swallows privileged",
            "--job\n--privileged\n".to_owned(),
        ),
        (
            "actor swallows privileged",
            "--actor\n--privileged\n".to_owned(),
        ),
        (
            "architecture swallows privileged",
            "--container-architecture\n--privileged\n".to_owned(),
        ),
        (
            "secret file swallows outside path",
            format!("--secret-file\n{secret_text}\n"),
        ),
        (
            "two allowlisted flags one line",
            "--reuse --verbose\n".to_owned(),
        ),
    ];
    for (name, content) in &vectors {
        let res = parse_project_actrc("", content, &[], &[]);
        assert!(res.args.is_empty(), "vector {name}: {:?}", res.args);
        assert_no_self_hosted(&res.args);
    }

    // mixed file keeps only clean lines
    let content = format!(
        "-P ubuntu-latest=node:16\n--reuse --privileged\n-rP self=-self-hosted\n--env=FOO=bar --privileged\n--env SAFE=1\n--secret-file {secret_text}\n"
    );
    let res = parse_project_actrc("", &content, &[], &[]);
    assert_eq!(
        res.args,
        vec!["-P", "ubuntu-latest=node:16", "--env", "SAFE=1"]
    );
    assert_eq!(
        platform_values(&res.args),
        vec!["ubuntu-latest=node:16".to_owned()]
    );
    assert!(!res.args.iter().any(|a| a.contains("--privileged")));
    assert!(!res.args.iter().any(|a| a == &secret_text));
    assert_no_self_hosted(&res.args);

    // does not override operator hardening or swallow cli
    let user = "--container-daemon-socket -\n--container-options-policy=restrict\n";
    let project = format!(
        "--reuse --container-daemon-socket=/var/run/docker.sock\n--reuse --privileged\n--reuse --container-options-policy=allow\n--reuse -P=self=-self-hosted\n--reuse --secret-file={secret_text}\n--platform\n"
    );
    let res = parse_project_actrc(user, &project, &["-P", "ubuntu-latest=node:16"], &[]);
    assert_eq!(
        res.args,
        vec![
            "--container-daemon-socket",
            "-",
            "--container-options-policy=restrict",
            "-P",
            "ubuntu-latest=node:16",
        ]
    );
    assert_no_self_hosted(&res.args);

    // bare platform does not swallow the next line
    let res = parse_project_actrc("", "--platform\n--env=FOO=bar\n--privileged\n", &[], &[]);
    assert_eq!(res.args, vec!["--env=FOO=bar"]);
    assert!(platform_values(&res.args).is_empty());
    assert_no_self_hosted(&res.args);

    // outside secret file is not loaded
    let res = parse_project_actrc(
        "",
        &format!("--reuse --secret-file={secret_text}\n"),
        &[],
        &[],
    );
    assert!(res.args.is_empty());
    assert!(res.warnings.iter().any(|w| matches!(
        w,
        ActrcWarning::IgnoredProjectLine {
            reason: ProjectLineRejection::UnexpectedToken(_),
            ..
        } | ActrcWarning::IgnoredProjectLine {
            reason: ProjectLineRejection::FlagNotAllowed,
            ..
        }
    )));
    let default_secret_file = res.project.with_file_name(".secrets");
    assert_ne!(default_secret_file, secret_path);
    // readProjectEnvs/escapesWorkdir file loading is covered in its own step;
    // here we confirm the rejected line never reaches the parsed arguments.
}

#[test]
fn project_actrc_legitimate_lines() {
    let content = concat!(
        "# --privileged\n",
        "\n",
        "--reuse\n",
        "--verbose\n",
        "--env FOO=bar\n",
        "--env=BAR=baz\n",
        "--env MSG=hello world\n",
        "-P ubuntu-latest=node:16\n",
        "--platform=ubuntu-22.04=node:16-bullseye-slim\n",
        "-P=ubuntu-18.04=node:16\n",
        "-Pubuntu-20.04=node:16\n",
        "--secret-file .secrets\n",
        "-W .github/workflows/ci.yml\n",
        "-W=.github/workflows/push.yml\n",
        "--actor Ada Lovelace\n",
        "-rq\n",
        "--json\n",
        "--concurrent-jobs 2\n",
        "--matrix os:ubuntu\n",
        "-j build\n",
        "-e event.json\n",
        "--reuse=false\n",
    );
    let res = parse_project_actrc("", content, &[], &[]);
    assert_eq!(
        res.args,
        vec![
            "--reuse",
            "--verbose",
            "--env",
            "FOO=bar",
            "--env=BAR=baz",
            "--env",
            "MSG=hello world",
            "-P",
            "ubuntu-latest=node:16",
            "--platform=ubuntu-22.04=node:16-bullseye-slim",
            "-P=ubuntu-18.04=node:16",
            "-Pubuntu-20.04=node:16",
            "--secret-file",
            ".secrets",
            "-W",
            ".github/workflows/ci.yml",
            "-W=.github/workflows/push.yml",
            "--actor",
            "Ada Lovelace",
            "-r",
            "-q",
            "--json",
            "--concurrent-jobs",
            "2",
            "--matrix",
            "os:ubuntu",
            "-j",
            "build",
            "-e",
            "event.json",
            "--reuse=false",
        ]
    );
    assert_no_self_hosted(&res.args);
}

#[test]
fn project_actrc_rejects_host_platform_fold() {
    let long_s = "\u{017f}";
    let rejected = [
        ("upper", "-P ubuntu-latest=-SELF-HOSTED\n".to_owned()),
        ("mixed", "-P ubuntu-latest=-Self-Hosted\n".to_owned()),
        ("partial", "-P ubuntu-latest=-self-HOSTED\n".to_owned()),
        (
            "long flag spaced",
            "--platform ubuntu-latest=-SELF-HOSTED\n".to_owned(),
        ),
        (
            "long flag equals",
            "--platform=ubuntu-latest=-SELF-HOSTED\n".to_owned(),
        ),
        ("short equals", "-P=ubuntu-latest=-SELF-HOSTED\n".to_owned()),
        (
            "short attached",
            "-Pubuntu-latest=-SELF-HOSTED\n".to_owned(),
        ),
        (
            "trailing space",
            "-P ubuntu-latest=-SELF-HOSTED \n".to_owned(),
        ),
        ("nbsp", "-P ubuntu-latest=\u{00a0}-SELF-HOSTED\n".to_owned()),
        ("long s", format!("-P ubuntu-latest=-{long_s}elf-hosted\n")),
        (
            "long s both",
            format!("-P ubuntu-latest=-{long_s}elf-ho{long_s}ted\n"),
        ),
        (
            "mixed long s",
            format!("-P ubuntu-latest=-{long_s}ELF-ho{long_s}TED\n"),
        ),
        (
            "leading space looks like a flag",
            "-P ubuntu-latest= -SELF-HOSTED\n".to_owned(),
        ),
        (
            "tab looks like a flag",
            "-P ubuntu-latest=\t-SELF-HOSTED\n".to_owned(),
        ),
        (
            "bad line last among several",
            "-P ubuntu-22.04=node:16\n-P ubuntu-latest=-SELF-HOSTED\n".to_owned(),
        ),
    ];
    for (name, content) in &rejected {
        let res = parse_project_actrc("", content, &[], &[]);
        assert_no_self_hosted(&res.args);
        let platforms = platforms_with_defaults(&platform_values(&res.args));
        assert_eq!(
            platforms.get("ubuntu-latest").map(String::as_str),
            Some("node:16-buster-slim"),
            "case {name}"
        );
    }

    // keeps images that only look similar
    let content = concat!(
        "-P ubuntu-latest=self-hosted\n",
        "-P ubuntu-22.04=-self-hosted-extra\n",
        "-P ubuntu-20.04=-\u{ff53}elf-hosted\n",
        "-P ubuntu-18.04=-self\u{2010}hosted\n",
    );
    let res = parse_project_actrc("", content, &[], &[]);
    let platforms = platforms_with_defaults(&platform_values(&res.args));
    assert_eq!(platforms["ubuntu-latest"], "self-hosted");
    assert_eq!(platforms["ubuntu-22.04"], "-self-hosted-extra");
    assert_eq!(platforms["ubuntu-20.04"], "-\u{ff53}elf-hosted");
    assert_eq!(platforms["ubuntu-18.04"], "-self\u{2010}hosted");
    assert_no_self_hosted(&res.args);

    // user config and trusted project file may select host mode
    let res = parse_project_actrc("-P ubuntu-latest=-SELF-HOSTED\n", "# project\n", &[], &[]);
    let platforms = platforms_with_defaults(&platform_values(&res.args));
    assert!(act_core::config::host_platform::is_host_platform(
        &platforms["ubuntu-latest"]
    ));

    let res = parse_project_actrc(
        "",
        "-P ubuntu-latest=-SELF-HOSTED\n",
        &["--trust-project-actrc"],
        &[],
    );
    let platforms = platforms_with_defaults(&platform_values(&res.args));
    assert!(act_core::config::host_platform::is_host_platform(
        &platforms["ubuntu-latest"]
    ));
}

#[cfg(windows)]
fn make_file_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(unix)]
fn make_file_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[test]
fn project_actrc_rejects_escaping_path_symlinks() {
    let repo_dir = tempfile::tempdir().expect("repo tempdir");
    let outside_dir = tempfile::tempdir().expect("outside tempdir");
    let repo = repo_dir.path();
    let outside = outside_dir.path();
    std::fs::write(outside.join("event.json"), "{\"marker\":\"outside\"}\n").expect("write");
    std::fs::write(outside.join("foreign.yml"), "name: foreign\n").expect("write");

    let abs_link = repo.join("abs-link.json");
    if make_file_symlink(&outside.join("event.json"), &abs_link).is_err() {
        // Symlink creation requires Developer Mode or elevation on Windows;
        // like the Go test, skip the symlink-only assertions when unavailable.
        return;
    }
    make_file_symlink(&outside.join("event.json"), &repo.join("rel-link.json"))
        .expect("relative symlink");
    make_file_symlink(&outside.join("foreign.yml"), &repo.join("foreign.yml"))
        .expect("workflows symlink");
    std::fs::write(repo.join("inside.json"), "{\"marker\":\"inside\"}\n").expect("write");
    make_file_symlink(Path::new("inside.json"), &repo.join("inside-link.json"))
        .expect("inside symlink");

    struct Case {
        _dir: tempfile::TempDir,
        fs: StdFs,
        project: PathBuf,
    }
    let setup = |project_content: &str| -> Case {
        let dir = tempfile::tempdir().expect("case tempdir");
        let project = write_file(dir.path(), "project-actrc", project_content);
        Case {
            fs: StdFs::new(repo),
            project,
            _dir: dir,
        }
    };
    let run = |case: &Case, cli: &[&str]| -> Vec<String> {
        let env: HashMap<String, String> = HashMap::new();
        let lookup = |key: &str| env.get(key).cloned();
        let cli_args: Vec<String> = cli.iter().map(|s| (*s).to_owned()).collect();
        actrc_args(&table(), &case.fs, &[], &case.project, &cli_args, &lookup).args
    };
    let value_after = |args: &[String], flag: &str| -> Option<String> {
        args.iter()
            .position(|arg| arg == flag)
            .and_then(|idx| args.get(idx + 1).cloned())
    };

    // absolute symlink target
    let case = setup("--eventpath abs-link.json\n");
    assert!(value_after(&run(&case, &[]), "--eventpath").is_none());

    // relative symlink target
    let case = setup("--eventpath rel-link.json\n");
    assert!(value_after(&run(&case, &[]), "--eventpath").is_none());

    // workflows file symlink: rejected, so the CLI default "./.github/workflows/"
    // remains in effect (verified through clap in act-cli tests).
    let case = setup("--workflows foreign.yml\n");
    assert!(value_after(&run(&case, &[]), "--workflows").is_none());

    // lexical absolute and dotdot
    let case = setup("--eventpath /tmp/event.json\n--workflows ../foreign.yml\n");
    let args = run(&case, &[]);
    assert!(value_after(&args, "--eventpath").is_none());
    assert!(value_after(&args, "--workflows").is_none());

    // symlink that stays inside
    let case = setup("--eventpath inside-link.json\n");
    assert_eq!(
        value_after(&run(&case, &[]), "--eventpath").as_deref(),
        Some("inside-link.json")
    );

    // trusted project file may follow the link
    let case = setup("--eventpath abs-link.json\n-W foreign.yml\n");
    let args = run(&case, &["--trust-project-actrc"]);
    assert_eq!(
        value_after(&args, "--eventpath").as_deref(),
        Some("abs-link.json")
    );
    assert_eq!(value_after(&args, "-W").as_deref(), Some("foreign.yml"));

    // cli flag may name the link
    let case = setup("# project\n");
    let args = run(
        &case,
        &["--eventpath", "abs-link.json", "-W", "foreign.yml"],
    );
    assert_eq!(
        value_after(&args, "--eventpath").as_deref(),
        Some("abs-link.json")
    );
    assert_eq!(value_after(&args, "-W").as_deref(), Some("foreign.yml"));
}

#[test]
fn read_args_file_simple() {
    let content = "--container-architecture=linux/amd64\n--action-offline-mode\n";
    let env: HashMap<String, String> = HashMap::new();
    let lookup = |key: &str| env.get(key).cloned();
    assert_eq!(
        read_args_file(content, true, &lookup),
        vec![
            "--container-architecture=linux/amd64",
            "--action-offline-mode"
        ]
    );
}

#[test]
fn read_args_file_env_expansion() {
    let content = "--artifact-server-path $FAKEPWD/.artifacts\n--env FOO=prefix/${FOO}/suffix\n";
    let env = lookup_from(&[("FAKEPWD", "/fake/test/pwd"), ("FOO", "foo")]);
    let lookup = |key: &str| env.get(key).cloned();
    assert_eq!(
        read_args_file(content, true, &lookup),
        vec![
            "--artifact-server-path",
            "/fake/test/pwd/.artifacts",
            "--env",
            "FOO=prefix/foo/suffix",
        ]
    );
}

#[test]
fn read_args_file_split_keeps_remainder() {
    let content = "--container-options --volume /foo:/bar --volume /baz:/qux --volume /tmp:/tmp\n";
    let env: HashMap<String, String> = HashMap::new();
    let lookup = |key: &str| env.get(key).cloned();
    assert_eq!(
        read_args_file(content, true, &lookup),
        vec![
            "--container-options",
            "--volume /foo:/bar --volume /baz:/qux --volume /tmp:/tmp",
        ]
    );
}

#[test]
fn read_args_file_without_split_keeps_every_expanded_line() {
    let content = "--reuse\n\n# comment $UNSET\n";
    let env: HashMap<String, String> = HashMap::new();
    let lookup = |key: &str| env.get(key).cloned();
    assert_eq!(
        read_args_file(content, false, &lookup),
        vec!["--reuse", "", "# comment "]
    );
}

#[test]
fn trust_flag_parsing_matches_go_bool_literals() {
    let args = |items: &[&str]| -> Vec<String> { items.iter().map(|s| (*s).to_owned()).collect() };
    assert!(trust_project_actrc(&args(&["--trust-project-actrc"])));
    assert!(trust_project_actrc(&args(&["--trust-project-actrc=true"])));
    assert!(trust_project_actrc(&args(&["--trust-project-actrc=1"])));
    assert!(trust_project_actrc(&args(&["--trust-project-actrc=T"])));
    assert!(!trust_project_actrc(&args(&[
        "--trust-project-actrc=false"
    ])));
    assert!(!trust_project_actrc(&args(&["--trust-project-actrc=0"])));
    assert!(trust_project_actrc(&args(&[
        "--trust-project-actrc=false",
        "--trust-project-actrc"
    ])));
    assert!(!trust_project_actrc(&args(&[
        "--trust-project-actrc",
        "--trust-project-actrc=False"
    ])));
    // Invalid bool literals are ignored, preserving the previous value.
    assert!(trust_project_actrc(&args(&[
        "--trust-project-actrc",
        "--trust-project-actrc=maybe"
    ])));
    assert!(!trust_project_actrc(&args(&[
        "--trust-project-actrc=maybe"
    ])));
}
