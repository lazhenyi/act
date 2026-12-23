//! Workflow command parsing and runner file-command processing.
//!
//! Mirrors `pkg/runner/command.go`, the file-command helpers in
//! `pkg/runner/step.go:57-114 @9ae6f10`, and `pkg/container/parse_env_file.go
//! @9ae6f10`. Commands and environment-file entries mutate [`RunContext`]
//! state and report what happened as structured log events; formatting and
//! masking remain in `act-cli`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use act_core::logging::LogLevel;
use regex::Regex;
use serde_json::{Value as JsonValue, json};

use crate::context::RunContext;
use crate::log::RunLogger;

/// Parsed `::command` or `##[command]` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    /// Command name (for example `set-env` or `add-mask`).
    pub command: String,
    /// Key/value properties parsed from the parameter section.
    pub kv_pairs: BTreeMap<String, String>,
    /// Command argument after the final `::` (or `]` for ADO syntax).
    pub arg: String,
}

fn compile_patterns() -> Option<(Regex, Regex)> {
    let ga = Regex::new(r"^::([^ ]+)( (.+))?::([^\r\n]*)[\r\n]+$").ok()?;
    let ado = Regex::new(r"^##\[([^ ]+)( (.+))?]([^\r\n]*)[\r\n]+$").ok()?;
    Some((ga, ado))
}

fn parse_with_patterns(ga: &Regex, ado: &Regex, line: &str) -> Option<ParsedCommand> {
    if let Some(caps) = ga.captures(line) {
        let params = caps.get(3).map_or("", |m| m.as_str());
        return Some(ParsedCommand {
            command: caps[1].to_owned(),
            kv_pairs: parse_key_value_pairs(params, ','),
            arg: caps[4].to_owned(),
        });
    }
    if let Some(caps) = ado.captures(line) {
        let params = caps.get(3).map_or("", |m| m.as_str());
        return Some(ParsedCommand {
            command: caps[1].to_owned(),
            kv_pairs: parse_key_value_pairs(params, ';'),
            arg: caps[4].to_owned(),
        });
    }
    None
}

/// Parses one raw `::command` or `##[command]` action command line.
///
/// Mirrors `tryParseRawActionCommand` (`pkg/runner/command.go:21-34
/// @9ae6f10`): GitHub syntax uses `,` property separators and ADO syntax
/// uses `;`. Lines must end with at least one `\r` or `\n`, matching the Go
/// regular expressions.
#[must_use]
pub fn try_parse_raw_action_command(line: &str) -> Option<ParsedCommand> {
    let (ga, ado) = compile_patterns()?;
    parse_with_patterns(&ga, &ado, line)
}

/// Parses comma- or semicolon-separated `key=value` pairs.
///
/// Mirrors `parseKeyValuePairs` (`pkg/runner/command.go:147-157 @9ae6f10`):
/// entries without exactly one `=` are ignored.
#[must_use]
pub fn parse_key_value_pairs(kv_pairs: &str, separator: char) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for pair in kv_pairs.split(separator) {
        let parts: Vec<&str> = pair.split('=').collect();
        if parts.len() == 2 {
            result.insert(parts[0].to_owned(), parts[1].to_owned());
        }
    }
    result
}

/// Unescapes `%25`, `%0D`, and `%0A` in a command argument.
///
/// Mirrors `unescapeCommandData` (`pkg/runner/command.go:158-168 @9ae6f10`).
#[must_use]
pub fn unescape_command_data(arg: &str) -> String {
    arg.replace("%25", "%")
        .replace("%0D", "\r")
        .replace("%0A", "\n")
}

/// Unescapes `%25`, `%0D`, `%0A`, `%3A`, and `%2C` in a property value.
///
/// Mirrors `unescapeCommandProperty` (`pkg/runner/command.go:169-181
/// @9ae6f10`).
#[must_use]
pub fn unescape_command_property(arg: &str) -> String {
    arg.replace("%25", "%")
        .replace("%0D", "\r")
        .replace("%0A", "\n")
        .replace("%3A", ":")
        .replace("%2C", ",")
}

/// Returns whether `name` may not be stored for later steps.
///
/// Mirrors `isBlockedEnvName` (`pkg/runner/step.go:109-114 @9ae6f10`):
/// GitHub's runner refuses `NODE_OPTIONS` case-insensitively because it
/// changes how later JavaScript actions start.
#[must_use]
pub fn is_blocked_env_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("NODE_OPTIONS")
}

fn command_extra(
    command: &str,
    kv_pairs: &BTreeMap<String, String>,
    arg: &str,
    raw: &str,
) -> BTreeMap<String, JsonValue> {
    let pairs: serde_json::Map<String, JsonValue> = kv_pairs
        .iter()
        .map(|(key, value)| (key.clone(), JsonValue::String(value.clone())))
        .collect();
    BTreeMap::from([
        ("command".to_owned(), json!(command)),
        ("kvPairs".to_owned(), JsonValue::Object(pairs)),
        ("arg".to_owned(), json!(arg)),
        ("raw".to_owned(), json!(raw)),
    ])
}

impl RunContext {
    /// Returns whether environment variable names are case-insensitive.
    ///
    /// Mirrors `HostEnvironment.IsEnvironmentCaseInsensitive`
    /// (`pkg/container/host_environment.go:489-491 @9ae6f10`): host jobs use
    /// case-insensitive matching on Windows only.
    #[must_use]
    pub fn is_environment_case_insensitive(&self) -> bool {
        self.host_env.is_some() && cfg!(windows)
    }
}

fn apply_set_env(rc: &mut RunContext, logger: &RunLogger, name: &str, arg: &str) {
    let extra = BTreeMap::from([
        ("command".to_owned(), json!("set-env")),
        ("name".to_owned(), json!(name)),
        ("arg".to_owned(), json!(arg)),
    ]);
    logger.emit_with_extra(
        LogLevel::Info,
        format!("  \u{2699}  ::set-env:: {name}={arg}"),
        extra,
    );
    if rc.env.is_none() {
        rc.env = Some(BTreeMap::new());
    }
    let new_env = BTreeMap::from([(name.to_owned(), arg.to_owned())]);
    if rc.is_environment_case_insensitive() {
        if let Some(env) = rc.env.as_mut() {
            crate::step::merge_into_map_case_insensitive(env, &[&new_env]);
        }
        crate::step::merge_into_map_case_insensitive(&mut rc.global_env, &[&new_env]);
    } else {
        if let Some(env) = rc.env.as_mut() {
            crate::step::merge_into_map_case_sensitive(env, &[&new_env]);
        }
        crate::step::merge_into_map_case_sensitive(&mut rc.global_env, &[&new_env]);
    }
}

fn apply_set_output(rc: &mut RunContext, logger: &RunLogger, name: &str, arg: &str) {
    let mut step_id = rc.current_step.clone();
    let mut output_name = name.to_owned();
    if let Some((mapped_step, mapped_output)) = rc
        .output_mappings
        .get(&(step_id.clone(), output_name.clone()))
    {
        step_id = mapped_step.clone();
        output_name = mapped_output.clone();
    }
    if !rc.step_results.contains_key(&step_id) {
        logger.emit(
            LogLevel::Info,
            format!("  \u{2757}  no outputs used step '{step_id}'"),
        );
        return;
    }
    let extra = BTreeMap::from([
        ("command".to_owned(), json!("set-output")),
        ("name".to_owned(), json!(output_name)),
        ("arg".to_owned(), json!(arg)),
    ]);
    logger.emit_with_extra(
        LogLevel::Info,
        format!("  \u{2699}  ::set-output:: {output_name}={arg}"),
        extra,
    );
    if let Some(result) = rc.step_results.get_mut(&step_id) {
        result.outputs.insert(output_name, arg.to_owned());
    }
}

fn apply_add_path(rc: &mut RunContext, logger: &RunLogger, arg: &str) {
    let extra = BTreeMap::from([
        ("command".to_owned(), json!("add-path")),
        ("arg".to_owned(), json!(arg)),
    ]);
    logger.emit_with_extra(
        LogLevel::Info,
        format!("  \u{2699}  ::add-path:: {arg}"),
        extra,
    );
    let mut extra_path = vec![arg.to_owned()];
    for value in &rc.extra_path {
        if value != arg {
            extra_path.push(value.clone());
        }
    }
    rc.extra_path = extra_path;
}

fn apply_save_state(rc: &mut RunContext, name: &str, arg: &str) {
    let step_id = rc.current_step.clone();
    if !step_id.is_empty() {
        let state = rc.intra_action_state.entry(step_id).or_default();
        state.insert(name.to_owned(), arg.to_owned());
    }
}

/// Stateful workflow command handler for one step output stream.
///
/// Mirrors the closure returned by `RunContext.commandHandler`
/// (`pkg/runner/command.go:36-97 @9ae6f10`), including the `stop-commands`
/// resume token state.
pub struct CommandHandler {
    resume_command: String,
    patterns: Option<(Regex, Regex)>,
}

impl Default for CommandHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandHandler {
    /// Creates a handler with no active resume token.
    #[must_use]
    pub fn new() -> Self {
        Self {
            resume_command: String::new(),
            patterns: compile_patterns(),
        }
    }

    /// Handles one output line.
    ///
    /// Returns `true` when `line` is not a recognized command and should be
    /// emitted as raw output, `false` when the command was consumed. Mirrors
    /// the Go `LineHandler` return convention in
    /// `pkg/common/line_writer.go @9ae6f10`.
    pub fn handle_line(&mut self, rc: &mut RunContext, logger: &RunLogger, line: &str) -> bool {
        let Some((ga, ado)) = &self.patterns else {
            return true;
        };
        let Some(parsed) = parse_with_patterns(ga, ado, line) else {
            return true;
        };
        if !self.resume_command.is_empty() && parsed.command != self.resume_command {
            let extra = BTreeMap::from([
                ("command".to_owned(), json!("ignored")),
                ("raw".to_owned(), json!(line)),
            ]);
            logger.emit_with_extra(LogLevel::Info, format!("  \u{2699}  {line}"), extra);
            return false;
        }
        let command = parsed.command;
        let arg = unescape_command_data(&parsed.arg);
        let kv_pairs: BTreeMap<String, String> = parsed
            .kv_pairs
            .iter()
            .map(|(key, value)| (key.clone(), unescape_command_property(value)))
            .collect();
        let extra = command_extra(&command, &kv_pairs, &arg, line);
        match command.as_str() {
            "set-env" => {
                if rc
                    .env
                    .as_ref()
                    .and_then(|env| env.get("ACTIONS_ALLOW_UNSECURE_COMMANDS"))
                    .map(String::as_str)
                    != Some("true")
                {
                    logger.emit_with_extra(
                        LogLevel::Error,
                        "The `set-env` command is disabled. Please upgrade to using Environment Files or opt into unsafe commands by setting the `ACTIONS_ALLOW_UNSECURE_COMMANDS` environment variable to `true`.",
                        extra,
                    );
                } else {
                    let name = kv_pairs.get("name").map(String::as_str).unwrap_or("");
                    if is_blocked_env_name(name) {
                        logger.emit_with_extra(
                            LogLevel::Error,
                            format!(
                                "Can't store {name} output parameter using the `set-env` command."
                            ),
                            extra,
                        );
                    } else {
                        apply_set_env(rc, logger, name, &arg);
                    }
                }
            }
            "set-output" => {
                let name = kv_pairs.get("name").map(String::as_str).unwrap_or("");
                apply_set_output(rc, logger, name, &arg);
            }
            "add-path" => {
                if rc
                    .env
                    .as_ref()
                    .and_then(|env| env.get("ACTIONS_ALLOW_UNSECURE_COMMANDS"))
                    .map(String::as_str)
                    != Some("true")
                {
                    logger.emit_with_extra(
                        LogLevel::Error,
                        "The `add-path` command is disabled. Please upgrade to using Environment Files or opt into unsafe commands by setting the `ACTIONS_ALLOW_UNSECURE_COMMANDS` environment variable to `true`.",
                        extra,
                    );
                } else {
                    apply_add_path(rc, logger, &arg);
                }
            }
            "debug" => {
                logger.emit_with_extra(LogLevel::Debug, format!("  \u{1f4ac}  {line}"), extra)
            }
            "warning" => {
                logger.emit_with_extra(LogLevel::Warn, format!("  \u{1f6a7}  {line}"), extra)
            }
            "error" => {
                logger.emit_with_extra(LogLevel::Error, format!("  \u{2757}  {line}"), extra)
            }
            "add-mask" => {
                rc.masks.add(arg);
                logger.emit_with_extra(LogLevel::Info, format!("  \u{2699}  {}", "***"), extra);
            }
            "stop-commands" => {
                self.resume_command = arg;
                logger.emit_with_extra(LogLevel::Info, format!("  \u{2699}  {line}"), extra);
            }
            other if other == self.resume_command => {
                self.resume_command.clear();
                logger.emit_with_extra(LogLevel::Info, format!("  \u{2699}  {line}"), extra);
            }
            "save-state" => {
                logger.emit_with_extra(LogLevel::Info, format!("  \u{1f4be}  {line}"), extra);
                let name = kv_pairs.get("name").map(String::as_str).unwrap_or("");
                apply_save_state(rc, name, &arg);
            }
            "add-matcher" => logger.emit_with_extra(
                LogLevel::Info,
                format!("  \u{2753} add-matcher {arg}"),
                extra,
            ),
            _ => logger.emit_with_extra(LogLevel::Info, format!("  \u{2753}  {line}"), extra),
        }
        false
    }
}

/// Error raised while parsing or applying a runner file command.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct CommandFileError {
    /// Joined diagnostic text.
    pub message: String,
}

/// Error raised while parsing a runner environment file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnvFileError {
    /// A heredoc delimiter was not found before the end of the file.
    #[error("invalid format delimiter '{delimiter}' not found before end of file")]
    MissingDelimiter {
        /// Expected delimiter text.
        delimiter: String,
    },
    /// A line contained neither `=` nor `<<`.
    #[error("invalid format '{line}', expected a line with '=' or '<<'")]
    InvalidLine {
        /// Offending line.
        line: String,
    },
}

/// Splits text into lines using Go `bufio.Scanner` `ScanLines` rules.
fn scan_lines(contents: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    while start < contents.len() {
        if let Some(offset) = contents[start..].find('\n') {
            let mut line = &contents[start..start + offset];
            if let Some(stripped) = line.strip_suffix('\r') {
                line = stripped;
            }
            lines.push(line);
            start += offset + 1;
        } else {
            let mut line = &contents[start..];
            if let Some(stripped) = line.strip_suffix('\r') {
                line = stripped;
            }
            lines.push(line);
            break;
        }
    }
    lines
}

fn strip_bom(line: &str) -> &str {
    line.strip_prefix('\u{feff}').unwrap_or(line)
}

/// Parses the contents of a `GITHUB_ENV`-style file command file.
///
/// Mirrors `parseEnvFile` (`pkg/container/parse_env_file.go @9ae6f10`):
/// supports `key=value` and `key<<DELIMITER` heredocs (joined with `\n`),
/// strips a UTF-8 BOM from the first line, and reports the same errors for
/// invalid lines and missing heredoc delimiters.
///
/// # Errors
///
/// Returns [`EnvFileError::MissingDelimiter`] when a heredoc delimiter is
/// missing or [`EnvFileError::InvalidLine`] for a malformed line.
pub fn parse_env_file(contents: &str) -> Result<BTreeMap<String, String>, EnvFileError> {
    let lines = scan_lines(contents);
    let mut env = BTreeMap::new();
    let mut index = 0;
    while index < lines.len() {
        let mut line = lines[index];
        if index == 0 {
            line = strip_bom(line);
        }
        index += 1;
        let single_line = line.find('=');
        let multi_line = line.find("<<");
        if let Some(eq) = single_line
            && multi_line.is_none_or(|heredoc| eq < heredoc)
        {
            env.insert(line[..eq].to_owned(), line[eq + 1..].to_owned());
            continue;
        }
        if let Some(heredoc) = multi_line {
            let delimiter = &line[heredoc + 2..];
            let mut content = String::new();
            let mut found = false;
            while index < lines.len() {
                let next = lines[index];
                index += 1;
                if next == delimiter {
                    found = true;
                    break;
                }
                if !content.is_empty() {
                    content.push('\n');
                }
                content.push_str(next);
            }
            if !found {
                return Err(EnvFileError::MissingDelimiter {
                    delimiter: delimiter.to_owned(),
                });
            }
            env.insert(line[..heredoc].to_owned(), content);
            continue;
        }
        return Err(EnvFileError::InvalidLine {
            line: line.to_owned(),
        });
    }
    Ok(env)
}

/// Reads and parses a runner environment file.
///
/// Mirrors `HostEnvironment.UpdateFromEnv` via `parseEnvFile`: a missing or
/// unreadable file yields an empty map because Go's `GetContainerArchive`
/// failure returns `nil` from `parseEnvFile`.
///
/// # Errors
///
/// Returns [`EnvFileError`] when the file contents are malformed.
pub fn read_env_file(path: &Path) -> Result<BTreeMap<String, String>, EnvFileError> {
    let Ok(bytes) = fs::read(path) else {
        return Ok(BTreeMap::new());
    };
    parse_env_file(&String::from_utf8_lossy(&bytes))
}

/// Parses the contents of a `GITHUB_PATH` file.
///
/// Mirrors `RunContext.UpdateExtraPath` (`pkg/runner/run_context.go:527-563
/// @9ae6f10`): the first line's UTF-8 BOM is stripped and non-empty lines are
/// returned in order.
#[must_use]
pub fn parse_path_file(contents: &str) -> Vec<String> {
    let lines = scan_lines(contents);
    let mut entries = Vec::new();
    for (index, line) in lines.into_iter().enumerate() {
        let line = if index == 0 { strip_bom(line) } else { line };
        if !line.is_empty() {
            entries.push(line.to_owned());
        }
    }
    entries
}

/// Target for a generic `GITHUB_*` file command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvFileTarget {
    /// Route entries to `::save-state`.
    State,
    /// Route entries to `::set-output`.
    Output,
}

/// Applies a `GITHUB_STATE` or `GITHUB_OUTPUT` file to the run context.
///
/// Mirrors `processRunnerEnvFileCommand` (`pkg/runner/step.go:83-93
/// @9ae6f10`).
///
/// # Errors
///
/// Returns [`CommandFileError`] when the file is malformed.
pub fn process_env_file_command(
    rc: &mut RunContext,
    logger: &RunLogger,
    path: &Path,
    target: EnvFileTarget,
) -> Result<(), CommandFileError> {
    let entries = read_env_file(path).map_err(|error| CommandFileError {
        message: error.to_string(),
    })?;
    apply_env_entries(rc, logger, entries, target);
    Ok(())
}

/// Applies parsed `GITHUB_STATE` or `GITHUB_OUTPUT` entries to the run context.
///
/// Mirrors the entry-application loop of `processRunnerEnvFileCommand`
/// (`pkg/runner/step.go:83-93 @9ae6f10`) without requiring a host path, so
/// container file downloads and host files share the same semantics.
pub fn apply_env_entries(
    rc: &mut RunContext,
    logger: &RunLogger,
    entries: impl IntoIterator<Item = (String, String)>,
    target: EnvFileTarget,
) {
    for (name, value) in entries {
        match target {
            EnvFileTarget::State => apply_save_state(rc, &name, &value),
            EnvFileTarget::Output => apply_set_output(rc, logger, &name, &value),
        }
    }
}

/// Applies parsed `GITHUB_ENV` entries, rejecting blocked variable names.
///
/// Mirrors `processRunnerGithubEnvFileCommand`
/// (`pkg/runner/step.go:95-107 @9ae6f10`), collecting every blocked-name
/// diagnostic while still applying valid entries.
///
/// # Errors
///
/// Returns [`CommandFileError`] joining every blocked-name diagnostic with
/// newlines.
pub fn apply_github_env_entries(
    rc: &mut RunContext,
    logger: &RunLogger,
    entries: impl IntoIterator<Item = (String, String)>,
) -> Result<(), CommandFileError> {
    let mut errors = Vec::new();
    for (name, value) in entries {
        if is_blocked_env_name(&name) {
            errors.push(format!(
                "Can't store {name} output parameter using '$GITHUB_ENV' command"
            ));
            continue;
        }
        apply_set_env(rc, logger, &name, &value);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(CommandFileError {
            message: errors.join("\n"),
        })
    }
}

/// Applies a `GITHUB_ENV` file to the run context, rejecting blocked names.
///
/// Mirrors `processRunnerGithubEnvFileCommand`
/// (`pkg/runner/step.go:95-107 @9ae6f10`): blocked names are collected as
/// errors while valid entries are still applied.
///
/// # Errors
///
/// Returns [`CommandFileError`] joining every blocked-name diagnostic and
/// any parse error with newlines.
pub fn process_github_env_file_command(
    rc: &mut RunContext,
    logger: &RunLogger,
    path: &Path,
) -> Result<(), CommandFileError> {
    match read_env_file(path) {
        Ok(entries) => apply_github_env_entries(rc, logger, entries),
        Err(error) => Err(CommandFileError {
            message: error.to_string(),
        }),
    }
}

/// Applies a `GITHUB_PATH` file by prepending each line to `ExtraPath`.
///
/// Mirrors `RunContext.UpdateExtraPath` (`pkg/runner/run_context.go:527-563
/// @9ae6f10`); skipped under dryrun.
///
/// # Errors
///
/// Returns [`CommandFileError`] when the file cannot be read.
pub fn update_extra_path_from_file(
    rc: &mut RunContext,
    logger: &RunLogger,
    path: &Path,
    dryrun: bool,
) -> Result<(), CommandFileError> {
    if dryrun {
        return Ok(());
    }
    let bytes = fs::read(path).map_err(|error| CommandFileError {
        message: error.to_string(),
    })?;
    apply_path_content(rc, logger, &String::from_utf8_lossy(&bytes));
    Ok(())
}

/// Applies the contents of a `GITHUB_PATH` file by prepending each entry.
///
/// Mirrors `RunContext.UpdateExtraPath` (`pkg/runner/run_context.go:527-563
/// @9ae6f10`) without requiring a host path.
pub fn apply_path_content(rc: &mut RunContext, logger: &RunLogger, contents: &str) {
    for line in parse_path_file(contents) {
        apply_add_path(rc, logger, &line);
    }
}

/// Reports a non-empty `GITHUB_STEP_SUMMARY` file.
///
/// Mirrors `processRunnerSummaryCommand` (`pkg/runner/step.go:57-81
/// @9ae6f10`); skipped under dryrun.
///
/// # Errors
///
/// Returns [`CommandFileError`] when the file cannot be read.
pub fn process_summary_file_command(
    logger: &RunLogger,
    path: &Path,
    dryrun: bool,
) -> Result<(), CommandFileError> {
    if dryrun {
        return Ok(());
    }
    let bytes = fs::read(path).map_err(|error| CommandFileError {
        message: error.to_string(),
    })?;
    emit_summary_content(logger, &String::from_utf8_lossy(&bytes));
    Ok(())
}

/// Reports a non-empty `GITHUB_STEP_SUMMARY` content string.
///
/// Mirrors `processRunnerSummaryCommand` (`pkg/runner/step.go:57-81
/// @9ae6f10`) without requiring a host path.
pub fn emit_summary_content(logger: &RunLogger, summary: &str) {
    if summary.is_empty() {
        return;
    }
    let extra = BTreeMap::from([
        ("command".to_owned(), json!("summary")),
        ("content".to_owned(), json!(summary)),
    ]);
    logger.emit_with_extra(
        LogLevel::Info,
        format!("  \u{2699}  Summary - {summary}"),
        extra,
    );
}
