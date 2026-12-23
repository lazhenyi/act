//! CLI behavior tests for command invocations and output formats.
//!
//! Every invocation uses a temporary HOME/XDG root, disables version notices,
//! clears DOCKER_HOST, and closes stdin so tests never depend on the real user
//! profile, network, Docker daemon, or terminal.

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent");
    }
    std::fs::write(path, content).expect("write file");
}

fn run_with(work: &Path, home: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_act"));
    command
        .current_dir(work)
        .args(args)
        .env("ACT_DISABLE_VERSION_CHECK", "1")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("CLICOLOR", "0")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("DOCKER_HOST")
        .env_remove("SOURCE_DATE_EPOCH")
        .stdin(Stdio::null());
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("run act")
}

fn run_act(work: &Path, home: &Path, args: &[&str]) -> Output {
    run_with(work, home, args, &[])
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

const WF1: &str = "name: CI\non: push\njobs:\n  build:\n    name: Build\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n  test:\n    runs-on: ubuntu-latest\n    needs: build\n    steps:\n      - run: echo test\n";

fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().join("work");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::create_dir_all(&home).expect("home");
    write(&work.join("wf1.yml"), WF1);
    write(&work.join("bad.yml"), "on: push\njobs:\n  a: 123\n");
    (dir, work, home)
}

#[test]
fn list_graph_and_validate_match_go_behavior() {
    let (_dir, work, home) = setup();

    let list = run_act(&work, &home, &["--list", "-W", "wf1.yml"]);
    assert!(list.status.success(), "stderr={}", stderr(&list));
    assert_eq!(
        stdout(&list),
        "Stage  Job ID  Job name  Workflow name  Workflow file  Events\n0      build   Build     CI             wf1.yml        push  \n1      test    test      CI             wf1.yml        push  \n"
    );

    let graph = run_act(&work, &home, &["--graph", "-W", "wf1.yml"]);
    assert!(graph.status.success(), "stderr={}", stderr(&graph));
    assert_eq!(
        stdout(&graph),
        " \x1b[0;0m╭───────╮\x1b[0m\n \x1b[0;0m│ Build │\x1b[0m\n \x1b[0;0m╰───────╯\x1b[0m\n    \x1b[0m⬇\x1b[0m\n \x1b[0;0m╭──────╮\x1b[0m\n \x1b[0;0m│ test │\x1b[0m\n \x1b[0;0m╰──────╯\x1b[0m\n"
    );

    let valid = run_act(&work, &home, &["--validate", "-W", "wf1.yml"]);
    assert!(valid.status.success(), "stderr={}", stderr(&valid));
    assert_eq!(stdout(&valid), "");

    let invalid = run_act(&work, &home, &["--validate", "-W", "bad.yml"]);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(stderr(&invalid).contains("Error: workflow is not valid. 'bad.yml': "));
    assert!(stderr(&invalid).contains("Failed to match job-factory"));

    let missing = run_act(&work, &home, &["--validate", "-W", "nope.yml"]);
    assert_eq!(missing.status.code(), Some(1));
    let missing_err = stderr(&missing);
    assert!(missing_err.contains("nope.yml"));
    if cfg!(windows) {
        assert!(missing_err.contains("Error: GetFileAttributesEx "));
        assert!(missing_err.contains("The system cannot find the file specified."));
    } else {
        assert!(missing_err.contains("Error: stat "));
        assert!(missing_err.contains("no such file or directory"));
    }

    let default_list = run_act(&work, &home, &["--list"]);
    assert_eq!(default_list.status.code(), Some(1));
    assert!(stderr(&default_list).contains(".github"));

    let no_args = run_act(&work, &home, &[]);
    assert_eq!(no_args.status.code(), Some(1));
}

#[test]
fn man_page_is_deterministic_with_source_date_epoch() {
    let (_dir, work, home) = setup();
    let output = run_with(&work, &home, &["--man-page"], &[("SOURCE_DATE_EPOCH", "0")]);
    assert!(output.status.success(), "stderr={}", stderr(&output));
    let page = stdout(&output);
    assert!(page.starts_with(
        ".nh\n.TH \"act\" \"1\" \"Jan 1970\" \"act 0.2.91\" \"\"\n\n.SH NAME\nact - Run GitHub actions locally by specifying the event name (e.g. \\fBpush\\fR) or an action name directly.\n"
    ));
    assert!(page.contains("\n.PP\n\\fB-v\\fP, \\fB--verbose\\fP[=false]\n\tverbose output\n"));
    assert!(page.contains("\n.PP\n\\fB--version\\fP[=false]\n\tversion for act\n"));
    assert!(page.ends_with(
        "\tpath to workflow file(s)\n\n\n.SH HISTORY\n1-Jan-1970 Auto generated by spf13/cobra\n"
    ));
}

#[test]
fn bug_report_prints_header_and_docker_error() {
    let (_dir, work, home) = setup();
    let docker_host = if cfg!(windows) {
        "npipe:////./pipe/act-s14-missing"
    } else {
        "unix:///nonexistent/act-s14.sock"
    };
    let output = run_with(
        &work,
        &home,
        &["--bug-report"],
        &[("DOCKER_HOST", docker_host)],
    );
    assert_eq!(output.status.code(), Some(1), "stderr={}", stderr(&output));
    let text = stdout(&output);
    assert!(text.starts_with("act version:            0.2.91\n"));
    assert!(text.contains(&format!("Docker host:            {docker_host}\n")));
    assert!(text.contains("Sockets found:\n"));
    assert!(text.contains("Config files:"));
    assert!(text.contains("Build info:\n"));
    assert!(text.contains("Rust package:"));
    assert!(stderr(&output).contains("Error: failed to connect to the docker API at "));
}

fn host_workflow() -> &'static str {
    if cfg!(windows) {
        "name: Probe\non: push\njobs:\n  probe:\n    runs-on: ubuntu-latest\n    steps:\n      - name: show\n        shell: powershell\n        run: |\n          Write-Output \"FOO=$env:FOO BAR=$env:BAR TOKEN=$env:TOKEN VAR=$env:VAR LOWER=$env:LOWER INPUT=$env:INPUT SEF=$env:FROM_ENV_FILE\"\n          Write-Output \"SECRET=[${{ secrets.TOKEN }}] VARCTX=[${{ vars.VAR }}]\"\n"
    } else {
        "name: Probe\non: push\njobs:\n  probe:\n    runs-on: ubuntu-latest\n    steps:\n      - name: show\n        shell: bash\n        run: |\n          echo \"FOO=$FOO BAR=$BAR TOKEN=$TOKEN VAR=$VAR LOWER=$LOWER INPUT=$INPUT SEF=$FROM_ENV_FILE\"\n          echo \"SECRET=[${{ secrets.TOKEN }}] VARCTX=[${{ vars.VAR }}]\"\n"
    }
}

#[test]
fn project_files_flags_masking_json_and_secret_prompt() {
    let (_dir, work, home) = setup();
    write(
        &work.join(".env"),
        "FOO=file\nBAR=file\nFROM_ENV_FILE=envfile\n",
    );
    write(
        &work.join(".secrets"),
        "token=supersecret\nFROM_ENV_FILE=secretfile\n",
    );
    write(&work.join(".vars"), "VAR=varvalue\nlower=lowerval\n");
    write(&work.join(".input"), "INPUT=invalue\n");
    write(&work.join("run.yml"), host_workflow());

    let run = run_act(
        &work,
        &home,
        &[
            "push",
            "-P",
            "ubuntu-latest=-self-hosted",
            "--no-cache-server",
            "-W",
            "run.yml",
            "--env",
            "FOO=cli",
            "--input",
            "INPUT=cliinput",
        ],
    );
    assert!(run.status.success(), "stderr={}", stderr(&run));
    let text = stdout(&run);
    assert!(text.contains("FOO=cli"), "stdout={text}");
    assert!(text.contains("BAR=file"), "stdout={text}");
    assert!(text.contains("SEF=envfile"), "stdout={text}");
    assert!(text.contains("SECRET=[***]"), "stdout={text}");
    assert!(text.contains("VARCTX=[varvalue]"), "stdout={text}");
    assert!(!text.contains("supersecret"), "stdout={text}");

    let insecure = run_act(
        &work,
        &home,
        &[
            "push",
            "-P",
            "ubuntu-latest=-self-hosted",
            "--no-cache-server",
            "-W",
            "run.yml",
            "--insecure-secrets",
        ],
    );
    assert!(insecure.status.success(), "stderr={}", stderr(&insecure));
    assert!(stdout(&insecure).contains("SECRET=[supersecret]"));

    let json = run_act(
        &work,
        &home,
        &[
            "push",
            "-P",
            "ubuntu-latest=-self-hosted",
            "--no-cache-server",
            "-W",
            "run.yml",
            "--json",
        ],
    );
    assert!(json.status.success(), "stderr={}", stderr(&json));
    let json_stdout = stdout(&json);
    assert!(!json_stdout.contains("supersecret"));
    let mut saw_event = false;
    for line in json_stdout.lines().filter(|line| !line.trim().is_empty()) {
        let value: serde_json::Value = serde_json::from_str(line).expect("json log line");
        assert!(value.get("level").is_some(), "line={line}");
        assert!(value.get("msg").is_some(), "line={line}");
        assert!(value.get("time").is_some(), "line={line}");
        saw_event = true;
    }
    assert!(saw_event, "expected JSON events");

    let prompt = run_act(
        &work,
        &home,
        &["--validate", "-W", "wf1.yml", "--secret", "MISSING_SECRET"],
    );
    assert_eq!(prompt.status.code(), Some(1));
    assert_eq!(stdout(&prompt), "Provide value for 'MISSING_SECRET': \n");
    let prompt_err = stderr(&prompt);
    assert!(
        prompt_err.contains("failed to read input: "),
        "{prompt_err}"
    );
    let expected = if cfg!(windows) {
        "The handle is invalid."
    } else {
        "inappropriate ioctl for device"
    };
    assert!(prompt_err.contains(expected), "{prompt_err}");

    // Duplicate secret names log the expected error without stopping.
    let duplicate = run_act(
        &work,
        &home,
        &[
            "--validate",
            "-W",
            "wf1.yml",
            "--secret",
            "TOKEN=TOKEN",
            "--secret",
            "token=two",
        ],
    );
    assert!(duplicate.status.success());
    assert!(
        stderr(&duplicate)
            .contains("Secret TOKEN is already defined (secrets are case insensitive)")
    );
}

#[test]
fn seven_chained_jobs_cycle_go_job_colors_with_clicolor_force() {
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().join("work");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::create_dir_all(&home).expect("home");
    let shell = if cfg!(windows) { "powershell" } else { "bash" };
    let mut yaml = String::from("name: Chain\non: push\njobs:\n");
    for index in 1..=7 {
        yaml.push_str(&format!("  a{index}:\n    runs-on: ubuntu-latest\n"));
        if index > 1 {
            yaml.push_str(&format!("    needs: a{}\n", index - 1));
        }
        yaml.push_str(&format!(
            "    steps:\n      - name: say\n        shell: {shell}\n        run: echo a{index}\n"
        ));
    }
    write(&work.join("chain.yml"), &yaml);

    let output = run_with(
        &work,
        &home,
        &[
            "push",
            "-P",
            "ubuntu-latest=-self-hosted",
            "--no-cache-server",
            "-W",
            "chain.yml",
        ],
        &[("CLICOLOR_FORCE", "1")],
    );
    assert!(output.status.success(), "stderr={}", stderr(&output));
    let text = stdout(&output);
    let expected = [33u8, 32, 35, 31, 37, 36, 34];
    for (index, color) in expected.iter().enumerate() {
        let prefix = format!("\x1b[{color}m[Chain/a{}] ", index + 1);
        assert!(
            text.contains(&prefix),
            "missing {prefix:?} in stdout:\n{text}"
        );
    }
    assert!(
        text.contains("\x1b[34m[Chain/a7] "),
        "seventh job must use Go's blue color:\n{text}"
    );
    assert!(!text.contains("\x1b[31m[Chain/a7] "));
}

#[test]
fn actrc_project_warning_matches_go_logrus_format() {
    let (_dir, work, home) = setup();
    write(&work.join(".actrc"), "--privileged\n");
    let output = run_act(&work, &home, &["--list", "-W", "wf1.yml"]);
    assert!(output.status.success(), "stderr={}", stderr(&output));
    let err = stderr(&output);
    assert!(err.contains("level=warning msg=\"Ignoring \\\"--privileged\\\" from "));
    assert!(err.contains("this flag is not allowed in a project .actrc"));
    assert!(
        err.contains("is a project file. It may only set flags that do not reach host resources.")
    );
}
