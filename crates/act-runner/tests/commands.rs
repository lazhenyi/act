//! Go `pkg/runner/command_test.go` and `env_file_command_test.go` port plus
//! runner file-command parsing tests.

#![allow(clippy::field_reassign_with_default)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use act_core::logging::{EventSink, LogEvent};
use act_core::mask::mask_values;
use act_runner::{
    CommandHandler, Config, EnvFileError, EnvFileTarget, RunContext, RunLogger,
    is_blocked_env_name, parse_env_file, parse_key_value_pairs, parse_path_file,
    process_env_file_command, process_github_env_file_command, read_env_file,
    try_parse_raw_action_command, unescape_command_data, unescape_command_property,
};
use act_workflow::model::{StepResult, StepStatus};

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<LogEvent>>,
}

impl RecordingSink {
    fn messages(&self) -> Vec<String> {
        self.events
            .lock()
            .expect("lock")
            .iter()
            .map(|event| event.message.clone())
            .collect()
    }
}

impl EventSink for RecordingSink {
    fn emit(&self, event: &LogEvent) {
        self.events.lock().expect("lock").push(event.clone());
    }
}

fn logger_with(sink: &Arc<RecordingSink>, job: &str) -> RunLogger {
    RunLogger::new(Some(sink.clone())).with_job(job.to_owned(), job.to_owned(), None, false)
}

// Mirrors TestSetEnv (pkg/runner/command_test.go:17-26 @9ae6f10).
#[test]
fn go_test_set_env() {
    let mut rc = RunContext::default();
    rc.env = Some(BTreeMap::from([(
        "ACTIONS_ALLOW_UNSECURE_COMMANDS".to_owned(),
        "true".to_owned(),
    )]));
    let logger = logger_with(&Arc::new(RecordingSink::default()), "job");
    let mut handler = CommandHandler::new();
    handler.handle_line(&mut rc, &logger, "::set-env name=x::valz\n");
    assert_eq!(
        rc.env.as_ref().unwrap().get("x").map(String::as_str),
        Some("valz")
    );
}

// Mirrors TestSetEnvBlocked (pkg/runner/command_test.go:28-36 @9ae6f10).
#[test]
fn go_test_set_env_blocked() {
    let mut rc = RunContext::default();
    let logger = logger_with(&Arc::new(RecordingSink::default()), "job");
    let mut handler = CommandHandler::new();
    handler.handle_line(&mut rc, &logger, "::set-env name=x::valz\n");
    let value = rc
        .env
        .as_ref()
        .and_then(|env| env.get("x"))
        .cloned()
        .unwrap_or_default();
    assert_eq!(value, "");
}

// Mirrors TestSetOutput (pkg/runner/command_test.go:38-66 @9ae6f10).
#[test]
fn go_test_set_output() {
    let mut rc = RunContext::default();
    rc.current_step = "my-step".to_owned();
    rc.step_results.insert(
        "my-step".to_owned(),
        StepResult {
            outputs: BTreeMap::new(),
            outcome: StepStatus::Success,
            conclusion: StepStatus::Success,
        },
    );
    let logger = logger_with(&Arc::new(RecordingSink::default()), "job");
    let mut handler = CommandHandler::new();
    let mut output = |rc: &mut RunContext, line: &str| {
        handler.handle_line(rc, &logger, line);
        rc.step_results["my-step"].outputs.clone()
    };
    assert_eq!(output(&mut rc, "::set-output name=x::valz\n")["x"], "valz");
    assert_eq!(
        output(&mut rc, "::set-output name=x::percent2%25\n")["x"],
        "percent2%"
    );
    assert_eq!(
        output(&mut rc, "::set-output name=x::percent2%25%0Atest\n")["x"],
        "percent2%\ntest"
    );
    assert_eq!(
        output(
            &mut rc,
            "::set-output name=x::percent2%25%0Atest another3%25test\n"
        )["x"],
        "percent2%\ntest another3%test"
    );
    assert_eq!(
        output(&mut rc, "::set-output name=x%3A::percent2%25%0Atest\n")["x:"],
        "percent2%\ntest"
    );
    assert_eq!(
        output(
            &mut rc,
            "::set-output name=x%3A%2C%0A%25%0D%3A::percent2%25%0Atest\n"
        )["x:,\n%\r:"],
        "percent2%\ntest"
    );
}

// Mirrors TestAddpath (pkg/runner/command_test.go:68-80 @9ae6f10).
#[test]
fn go_test_addpath() {
    let mut rc = RunContext::default();
    rc.env = Some(BTreeMap::from([(
        "ACTIONS_ALLOW_UNSECURE_COMMANDS".to_owned(),
        "true".to_owned(),
    )]));
    let logger = logger_with(&Arc::new(RecordingSink::default()), "job");
    let mut handler = CommandHandler::new();
    handler.handle_line(&mut rc, &logger, "::add-path::/zoo\n");
    assert_eq!(rc.extra_path[0], "/zoo");
    handler.handle_line(&mut rc, &logger, "::add-path::/boo\n");
    assert_eq!(rc.extra_path[0], "/boo");
}

// Mirrors TestAddPathBlocked (pkg/runner/command_test.go:82-90 @9ae6f10).
#[test]
fn go_test_add_path_blocked() {
    let mut rc = RunContext::default();
    let logger = logger_with(&Arc::new(RecordingSink::default()), "job");
    let mut handler = CommandHandler::new();
    handler.handle_line(&mut rc, &logger, "::add-path::/zoo\n");
    assert!(rc.extra_path.is_empty());
}

// Mirrors TestStopCommands (pkg/runner/command_test.go:92-116 @9ae6f10).
#[test]
fn go_test_stop_commands() {
    let sink = Arc::new(RecordingSink::default());
    let logger = logger_with(&sink, "job");
    let mut rc = RunContext::default();
    rc.env = Some(BTreeMap::from([(
        "ACTIONS_ALLOW_UNSECURE_COMMANDS".to_owned(),
        "true".to_owned(),
    )]));
    let mut handler = CommandHandler::new();
    handler.handle_line(&mut rc, &logger, "::set-env name=x::valz\n");
    assert_eq!(rc.env.as_ref().unwrap()["x"], "valz");
    handler.handle_line(&mut rc, &logger, "::stop-commands::my-end-token\n");
    handler.handle_line(&mut rc, &logger, "::set-env name=x::abcd\n");
    assert_eq!(rc.env.as_ref().unwrap()["x"], "valz");
    handler.handle_line(&mut rc, &logger, "::my-end-token::\n");
    handler.handle_line(&mut rc, &logger, "::set-env name=x::abcd\n");
    assert_eq!(rc.env.as_ref().unwrap()["x"], "abcd");
    assert!(
        sink.messages()
            .contains(&"  \u{2699}  ::set-env name=x::abcd\n".to_owned())
    );
}

// Mirrors TestAddpathADO (pkg/runner/command_test.go:118-130 @9ae6f10).
#[test]
fn go_test_addpath_ado() {
    let mut rc = RunContext::default();
    rc.env = Some(BTreeMap::from([(
        "ACTIONS_ALLOW_UNSECURE_COMMANDS".to_owned(),
        "true".to_owned(),
    )]));
    let logger = logger_with(&Arc::new(RecordingSink::default()), "job");
    let mut handler = CommandHandler::new();
    handler.handle_line(&mut rc, &logger, "##[add-path]/zoo\n");
    assert_eq!(rc.extra_path[0], "/zoo");
    handler.handle_line(&mut rc, &logger, "##[add-path]/boo\n");
    assert_eq!(rc.extra_path[0], "/boo");
}

// Mirrors TestAddmask (pkg/runner/command_test.go:132-145 @9ae6f10).
#[test]
fn go_test_addmask() {
    let sink = Arc::new(RecordingSink::default());
    let logger = logger_with(&sink, "job");
    let mut rc = RunContext::default();
    let mut handler = CommandHandler::new();
    handler.handle_line(&mut rc, &logger, "::add-mask::my-secret-value\n");
    let last = sink.messages().last().cloned().unwrap_or_default();
    assert_eq!(last, "  \u{2699}  ***");
    assert!(last != "  \u{2699}  *my-secret-value");
    assert_eq!(rc.masks.snapshot(), vec!["my-secret-value".to_owned()]);
}

// Mirrors TestAddmaskUsemask (pkg/runner/command_test.go:174-199 @9ae6f10).
#[test]
fn go_test_addmask_use_mask() {
    let sink = Arc::new(RecordingSink::default());
    let logger = logger_with(&sink, "testjob");
    let mut rc = RunContext::default();
    rc.current_step = "my-step".to_owned();
    rc.step_results.insert(
        "my-step".to_owned(),
        StepResult {
            outputs: BTreeMap::new(),
            outcome: StepStatus::Success,
            conclusion: StepStatus::Success,
        },
    );
    let mut handler = CommandHandler::new();
    handler.handle_line(&mut rc, &logger, "::add-mask::secret\n");
    handler.handle_line(&mut rc, &logger, "::set-output:: token=secret\n");
    let masks = rc.masks.snapshot();
    let rendered: Vec<String> = sink
        .messages()
        .iter()
        .map(|message| format!("[testjob] {}\n", mask_values(message, &[], &masks)))
        .collect();
    assert_eq!(
        rendered.concat(),
        "[testjob]   \u{2699}  ***\n[testjob]   \u{2699}  ::set-output:: = token=***\n"
    );
}

// Mirrors TestSaveState (pkg/runner/command_test.go:201-213 @9ae6f10).
#[test]
fn go_test_save_state() {
    let mut rc = RunContext::default();
    rc.current_step = "step".to_owned();
    let logger = logger_with(&Arc::new(RecordingSink::default()), "job");
    let mut handler = CommandHandler::new();
    handler.handle_line(
        &mut rc,
        &logger,
        "::save-state name=state-name::state-value\n",
    );
    assert_eq!(rc.intra_action_state["step"]["state-name"], "state-value");
}

// Mirrors TestGithubEnvFileRejectsNodeOptions
// (pkg/runner/env_file_command_test.go:14-32 @9ae6f10).
#[test]
fn go_test_github_env_file_rejects_node_options() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workflow = dir.path().join("workflow");
    std::fs::create_dir_all(&workflow).expect("mkdir");
    let path = workflow.join("envs.txt");
    std::fs::write(
        &path,
        "NODE_OPTIONS=--require /tmp/evil.js\nnode_options=--inspect\nFOO=bar\n",
    )
    .expect("write");
    let mut rc = RunContext {
        config: Config {
            action_cache_dir: dir.path().to_string_lossy().into_owned(),
            ..Config::default()
        },
        ..RunContext::default()
    };
    let logger = logger_with(&Arc::new(RecordingSink::default()), "job");
    let error = process_github_env_file_command(&mut rc, &logger, &path)
        .expect_err("blocked names rejected");
    assert!(error.message.contains("NODE_OPTIONS"));
    assert!(error.message.contains("node_options"));
    let env = rc.env.as_ref().expect("env created");
    assert_eq!(env.get("FOO").map(String::as_str), Some("bar"));
    assert!(!env.contains_key("NODE_OPTIONS"));
    assert!(!env.contains_key("node_options"));
}

// Mirrors TestSetEnvCommandRejectsNodeOptions
// (pkg/runner/env_file_command_test.go:34-42 @9ae6f10).
#[test]
fn go_test_set_env_command_rejects_node_options() {
    let mut rc = RunContext::default();
    rc.env = Some(BTreeMap::from([(
        "ACTIONS_ALLOW_UNSECURE_COMMANDS".to_owned(),
        "true".to_owned(),
    )]));
    let logger = logger_with(&Arc::new(RecordingSink::default()), "job");
    let mut handler = CommandHandler::new();
    handler.handle_line(
        &mut rc,
        &logger,
        "::set-env name=NODE_OPTIONS::--require /tmp/evil.js\n",
    );
    handler.handle_line(&mut rc, &logger, "::set-env name=FOO::bar\n");
    let env = rc.env.as_ref().expect("env");
    assert!(!env.contains_key("NODE_OPTIONS"));
    assert_eq!(env.get("FOO").map(String::as_str), Some("bar"));
}

#[test]
fn parser_handles_ga_and_ado_forms_and_escapes() {
    let parsed = try_parse_raw_action_command("::set-env name=x::val%0Aue\n").expect("GA");
    assert_eq!(parsed.command, "set-env");
    assert_eq!(parsed.kv_pairs["name"], "x");
    assert_eq!(unescape_command_data(&parsed.arg), "val\nue");
    let parsed = try_parse_raw_action_command("##[set-output name=k;x=1]v\n").expect("ADO");
    assert_eq!(parsed.command, "set-output");
    assert_eq!(parsed.kv_pairs["name"], "k");
    assert_eq!(parsed.kv_pairs["x"], "1");
    assert_eq!(parsed.arg, "v");
    assert!(try_parse_raw_action_command("plain line\n").is_none());
    assert!(try_parse_raw_action_command("::debug::no newline").is_none());
    assert_eq!(
        parse_key_value_pairs("a=1,b=2,bad", ','),
        BTreeMap::from([
            ("a".to_owned(), "1".to_owned()),
            ("b".to_owned(), "2".to_owned())
        ])
    );
    assert_eq!(unescape_command_property("x%3A%2C%0A%25%0D"), "x:,\n%\r");
    assert_eq!(unescape_command_data("%25%0D%0A"), "%\r\n");
}

#[test]
fn env_file_parses_values_heredocs_bom_and_errors() {
    let parsed = parse_env_file("\u{feff}A=1\r\nB=two=parts\nC<<EOF\nline1\nline2\nEOF\nD=\n")
        .expect("parse");
    assert_eq!(parsed["A"], "1");
    assert_eq!(parsed["B"], "two=parts");
    assert_eq!(parsed["C"], "line1\nline2");
    assert_eq!(parsed["D"], "");
    let error = parse_env_file("BAD LINE\n").expect_err("invalid line");
    assert_eq!(
        error,
        EnvFileError::InvalidLine {
            line: "BAD LINE".to_owned()
        }
    );
    assert_eq!(
        error.to_string(),
        "invalid format 'BAD LINE', expected a line with '=' or '<<'"
    );
    let error = parse_env_file("KEY<<END\nbody\n").expect_err("missing delimiter");
    assert_eq!(
        error,
        EnvFileError::MissingDelimiter {
            delimiter: "END".to_owned()
        }
    );
    assert_eq!(
        error.to_string(),
        "invalid format delimiter 'END' not found before end of file"
    );
    let path_file = parse_path_file("\u{feff}/first\n\n/second\r\n");
    assert_eq!(path_file, vec!["/first".to_owned(), "/second".to_owned()]);
    let missing = tempfile::tempdir()
        .expect("tempdir")
        .path()
        .join("missing.txt");
    assert!(
        read_env_file(&missing)
            .expect("missing is empty")
            .is_empty()
    );
}

#[test]
fn env_file_targets_apply_state_and_output() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("cmd.txt");
    std::fs::write(&file, "out=value\n").expect("write");
    let mut rc = RunContext::default();
    rc.current_step = "step".to_owned();
    rc.step_results.insert(
        "step".to_owned(),
        StepResult {
            outputs: BTreeMap::new(),
            outcome: StepStatus::Success,
            conclusion: StepStatus::Success,
        },
    );
    let logger = logger_with(&Arc::new(RecordingSink::default()), "job");
    process_env_file_command(&mut rc, &logger, &file, EnvFileTarget::Output).expect("output");
    assert_eq!(rc.step_results["step"].outputs["out"], "value");
    process_env_file_command(&mut rc, &logger, &file, EnvFileTarget::State).expect("state");
    assert_eq!(rc.intra_action_state["step"]["out"], "value");
    assert!(is_blocked_env_name("node_options"));
    assert!(!is_blocked_env_name("FOO"));
}
