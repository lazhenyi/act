//! Text and JSON rendering for structured log events.
//!
//! Formatters live only in `act-cli`; library crates emit [`LogEvent`] values
//! and never format user-facing text. Behaviour mirrors the non-colored path
//! of `jobLogFormatter` and logrus's `JSONFormatter` in
//! `pkg/runner/logger.go` @9ae6f10, without ANSI colors. Text output masks
//! first and then applies [`sanitize_terminal`] to the message and job prefix
//! like `maskedFormatter` wrapping `jobLogFormatter`; JSON output is masked
//! but not terminal-sanitized.

use act_core::logging::{LogEvent, LogLevel};
use act_core::mask::mask_values;
use act_core::sanitize::sanitize_terminal;
use serde_json::{Map, Value};

fn mask_text(text: &str, secrets: &[String], masks: &[String]) -> String {
    if secrets.is_empty() && masks.is_empty() {
        text.to_owned()
    } else {
        mask_values(text, secrets, masks)
    }
}

fn mask_json(value: &Value, secrets: &[String], masks: &[String]) -> Value {
    match value {
        Value::String(text) => {
            if text.is_empty() {
                Value::String(text.clone())
            } else {
                Value::String(mask_text(text, secrets, masks))
            }
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| mask_json(item, secrets, masks))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), mask_json(item, secrets, masks)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Renders log events as single-line JSON compatible with logrus's
/// `JSONFormatter` (keys flattened alongside `level`, `msg`, and `time`).
#[derive(Debug, Clone, Default)]
pub struct JsonFormatter {
    secrets: Vec<String>,
    masks: Vec<String>,
    local_time: bool,
}

impl JsonFormatter {
    /// Creates a formatter without masking values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds secrets and `::add-mask::` values to redact from output.
    pub fn with_masks(mut self, secrets: Vec<String>, masks: Vec<String>) -> Self {
        self.secrets = secrets;
        self.masks = masks;
        self
    }

    /// Formats timestamps in the local timezone with its RFC 3339 offset,
    /// matching logrus's `time.RFC3339` formatting of a local `Entry.Time`.
    pub fn with_local_time(mut self, local_time: bool) -> Self {
        self.local_time = local_time;
        self
    }

    /// Formats one event as a single JSON line terminated by `\n`.
    pub fn format(&self, event: &LogEvent) -> String {
        let secrets = &self.secrets;
        let masks = &self.masks;
        let mut map = Map::new();

        for (key, value) in &event.extra {
            map.insert(key.clone(), mask_json(value, secrets, masks));
        }
        map.insert(
            "level".to_owned(),
            Value::String(event.level.as_str().to_owned()),
        );
        map.insert(
            "msg".to_owned(),
            Value::String(mask_text(&event.message, secrets, masks)),
        );
        let time = if self.local_time {
            event.timestamp.to_local_rfc3339()
        } else {
            event.timestamp.to_rfc3339()
        };
        map.insert("time".to_owned(), Value::String(time));
        map.insert("dryrun".to_owned(), Value::Bool(event.dryrun));
        if let Some(job) = &event.job {
            map.insert(
                "job".to_owned(),
                Value::String(mask_text(job, secrets, masks)),
            );
        }
        if let Some(job_id) = &event.job_id {
            map.insert(
                "jobID".to_owned(),
                Value::String(mask_text(job_id, secrets, masks)),
            );
        }
        if let Some(step) = &event.step {
            map.insert(
                "step".to_owned(),
                Value::String(mask_text(step, secrets, masks)),
            );
        }
        if !event.step_id.is_empty() {
            // Mirrors pkg/runner/job_executor.go:133,148 @9ae6f10: setup and
            // complete job pseudo steps carry the lowercase `stepid` key,
            // while regular steps use `stepID` (logger.go:132,139).
            let key = if event
                .step_id
                .iter()
                .any(|id| id == "--setup-job" || id == "--complete-job")
            {
                "stepid"
            } else {
                "stepID"
            };
            map.insert(
                key.to_owned(),
                Value::Array(
                    event
                        .step_id
                        .iter()
                        .map(|id| Value::String(mask_text(id, secrets, masks)))
                        .collect(),
                ),
            );
        }
        if let Some(stage) = &event.stage {
            map.insert(
                "stage".to_owned(),
                Value::String(mask_text(stage, secrets, masks)),
            );
        }
        if let Some(matrix) = &event.matrix {
            let mut object = Map::new();
            for (key, value) in matrix {
                object.insert(key.clone(), mask_json(value, secrets, masks));
            }
            map.insert("matrix".to_owned(), Value::Object(object));
        }
        if event.raw_output {
            map.insert("raw_output".to_owned(), Value::Bool(true));
        }

        let line = serde_json::to_string(&Value::Object(map)).unwrap_or_else(|_| "{}".to_owned());
        format!("{line}\n")
    }
}

/// Renders log events as job-prefixed plain text lines.
#[derive(Debug, Clone)]
pub struct TextFormatter {
    log_prefix_job_id: bool,
    secrets: Vec<String>,
    masks: Vec<String>,
    color: Option<u8>,
}

impl TextFormatter {
    /// Creates a formatter; when `log_prefix_job_id` is true the job ID is
    /// printed instead of the job name (`--log-prefix-job-id`).
    pub fn new(log_prefix_job_id: bool) -> Self {
        Self {
            log_prefix_job_id,
            secrets: Vec::new(),
            masks: Vec::new(),
            color: None,
        }
    }

    /// Adds secrets and `::add-mask::` values to redact from output.
    pub fn with_masks(mut self, secrets: Vec<String>, masks: Vec<String>) -> Self {
        self.secrets = secrets;
        self.masks = masks;
        self
    }

    /// Enables ANSI colored output with the given SGR foreground code.
    ///
    /// Mirrors `jobLogFormatter.printColored` in
    /// `pkg/runner/logger.go:323-348` @9ae6f10; without a color the
    /// non-colored `print` branch is used.
    pub fn with_color(mut self, color: u8) -> Self {
        self.color = Some(color);
        self
    }

    /// Formats one event as one text line terminated by `\n`.
    ///
    /// Mirrors the non-colored branch of `jobLogFormatter` in
    /// `pkg/runner/logger.go:350-375` @9ae6f10: masking runs first, trailing
    /// newlines in the message are stripped, control sequences are removed
    /// from the message and job prefix, debug events gain `[DEBUG] `, dryrun
    /// events gain `*DRYRUN* `, and raw output uses the `| ` gutter.
    pub fn format(&self, event: &LogEvent) -> String {
        let secrets = &self.secrets;
        let masks = &self.masks;
        let masked = mask_text(&event.message, secrets, masks);
        let stripped = masked.strip_suffix('\n').unwrap_or(&masked);
        let message = sanitize_terminal(stripped);
        let job_value = if self.log_prefix_job_id {
            event.job_id.as_deref()
        } else {
            event.job.as_deref()
        }
        .unwrap_or("");
        let job = sanitize_terminal(&mask_text(job_value, secrets, masks));
        let debug_flag = if event.level == LogLevel::Debug {
            "[DEBUG] "
        } else {
            ""
        };
        if let Some(color) = self.color {
            let line = if event.raw_output {
                format!("\x1b[{color}m|\x1b[0m {message}")
            } else if event.dryrun {
                format!(
                    "\x1b[1m\x1b[37m\x1b[7m*DRYRUN*\x1b[0m \x1b[{color}m[{job}] \x1b[0m{debug_flag}{message}"
                )
            } else {
                format!("\x1b[{color}m[{job}] \x1b[0m{debug_flag}{message}")
            };
            return format!("{line}\n");
        }
        let line = if event.raw_output {
            format!("[{job}]   | {message}")
        } else if event.dryrun {
            format!("*DRYRUN* [{job}] {debug_flag}{message}")
        } else {
            format!("[{job}] {debug_flag}{message}")
        };
        format!("{line}\n")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use act_core::logging::{LogEvent, LogLevel, Timestamp};
    use serde_json::Value;

    use super::{JsonFormatter, TextFormatter};

    fn timestamp() -> Timestamp {
        Timestamp::parse_rfc3339("2026-01-02T03:04:05Z").expect("fixed timestamp")
    }

    fn full_event() -> LogEvent {
        let mut event = LogEvent::new(timestamp(), LogLevel::Info, "hello world");
        event.job = Some("build".to_owned());
        event.job_id = Some("build-1".to_owned());
        event.step = Some("Checkout".to_owned());
        event.step_id = vec!["step-1".to_owned()];
        event.stage = Some("Main".to_owned());
        event.matrix = Some(BTreeMap::from([
            ("node".to_owned(), serde_json::json!(20)),
            ("os".to_owned(), Value::String("ubuntu-latest".to_owned())),
        ]));
        event.extra = BTreeMap::from([("custom".to_owned(), serde_json::json!("v"))]);
        event
    }

    #[test]
    fn json_formatter_emits_flat_logrus_compatible_line() {
        let mut event = full_event();
        event.raw_output = true;
        let line = JsonFormatter::new().format(&event);
        assert!(line.ends_with('\n'));
        assert_eq!(line.matches('\n').count(), 1);
        let parsed: Value = serde_json::from_str(&line).expect("valid json");
        let object = parsed.as_object().expect("object");
        assert_eq!(object["level"], "info");
        assert_eq!(object["msg"], "hello world");
        assert_eq!(object["time"], "2026-01-02T03:04:05Z");
        assert_eq!(object["job"], "build");
        assert_eq!(object["jobID"], "build-1");
        assert_eq!(object["step"], "Checkout");
        assert_eq!(object["stepID"], serde_json::json!(["step-1"]));
        assert_eq!(object["stage"], "Main");
        assert_eq!(object["dryrun"], false);
        assert_eq!(object["raw_output"], true);
        assert_eq!(object["custom"], "v");
        let matrix = object["matrix"].as_object().expect("matrix object");
        assert_eq!(matrix["node"], 20);
        assert_eq!(matrix["os"], "ubuntu-latest");
        let keys: std::collections::BTreeSet<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            std::collections::BTreeSet::from([
                "level",
                "msg",
                "time",
                "job",
                "jobID",
                "step",
                "stepID",
                "stage",
                "dryrun",
                "raw_output",
                "matrix",
                "custom",
            ])
        );
    }

    #[test]
    fn json_formatter_uses_lowercase_level_and_omits_unset_fields() {
        let mut event = LogEvent::new(timestamp(), LogLevel::Warn, "watch out");
        event.dryrun = true;
        let line = JsonFormatter::new().format(&event);
        let parsed: Value = serde_json::from_str(&line).expect("valid json");
        assert_eq!(parsed["level"], "warning");
        assert_eq!(parsed["dryrun"], true);
        assert!(parsed.get("job").is_none());
        assert!(parsed.get("jobID").is_none());
        assert!(parsed.get("step").is_none());
        assert!(parsed.get("stepID").is_none());
        assert!(parsed.get("stage").is_none());
        assert!(parsed.get("matrix").is_none());
        assert!(parsed.get("raw_output").is_none());
    }

    #[test]
    fn json_formatter_masks_message_and_structured_values() {
        let mut event = full_event();
        event.message = "token=super-secret".to_owned();
        event.job = Some("job-super-secret".to_owned());
        event.matrix = Some(BTreeMap::from([(
            "env".to_owned(),
            Value::String("super-secret".to_owned()),
        )]));
        let formatter =
            JsonFormatter::new().with_masks(vec!["super-secret".to_owned()], Vec::new());
        let line = formatter.format(&event);
        assert!(!line.contains("super-secret"));
        let parsed: Value = serde_json::from_str(&line).expect("valid json");
        assert_eq!(parsed["msg"], "token=***");
        assert_eq!(parsed["job"], "job-***");
        assert_eq!(parsed["matrix"]["env"], "***");
    }

    #[test]
    fn text_formatter_prefixes_job_and_message() {
        let event = full_event();
        assert_eq!(
            TextFormatter::new(false).format(&event),
            "[build] hello world\n"
        );
    }

    #[test]
    fn text_formatter_uses_job_id_when_configured() {
        let event = full_event();
        assert_eq!(
            TextFormatter::new(true).format(&event),
            "[build-1] hello world\n"
        );
    }

    #[test]
    fn text_formatter_marks_debug_and_strips_trailing_newline() {
        let mut event = LogEvent::new(timestamp(), LogLevel::Debug, "details\n");
        event.job = Some("build".to_owned());
        assert_eq!(
            TextFormatter::new(false).format(&event),
            "[build] [DEBUG] details\n"
        );
    }

    #[test]
    fn text_formatter_marks_dryrun() {
        let mut event = LogEvent::new(timestamp(), LogLevel::Info, "plan");
        event.job = Some("build".to_owned());
        event.dryrun = true;
        assert_eq!(
            TextFormatter::new(false).format(&event),
            "*DRYRUN* [build] plan\n"
        );
    }

    #[test]
    fn text_formatter_raw_output_uses_pipe_gutter() {
        let mut event = LogEvent::new(timestamp(), LogLevel::Info, "raw line");
        event.job = Some("build".to_owned());
        event.raw_output = true;
        let line = TextFormatter::new(false).format(&event);
        assert_eq!(line, "[build]   | raw line\n");
        assert!(line.contains("| raw line"));
    }

    #[test]
    fn text_formatter_masks_message_and_job() {
        let mut event = LogEvent::new(timestamp(), LogLevel::Info, "value topsecret done");
        event.job = Some("job-topsecret".to_owned());
        let formatter =
            TextFormatter::new(false).with_masks(Vec::new(), vec!["topsecret".to_owned()]);
        assert_eq!(formatter.format(&event), "[job-***] value *** done\n");
    }

    #[test]
    fn text_formatter_handles_missing_job() {
        let event = LogEvent::new(timestamp(), LogLevel::Info, "no job");
        assert_eq!(TextFormatter::new(false).format(&event), "[] no job\n");
    }

    // Mirrors TestJobLogFormatterStripsControlSequences
    // (pkg/runner/log_sanitize_test.go:40-49 @9ae6f10) for the non-colored
    // text formatter.
    #[test]
    fn text_formatter_strips_control_sequences_after_masking() {
        let mut event = LogEvent::new(
            timestamp(),
            LogLevel::Info,
            "topsecret \u{1b}]0;pwned\u{7}\u{1b}[32mgreen\u{1b}[0m\n",
        );
        event.job = Some("build\u{1b}]0;x\u{7}".to_owned());
        event.raw_output = true;
        let formatter =
            TextFormatter::new(false).with_masks(Vec::new(), vec!["topsecret".to_owned()]);
        let output = formatter.format(&event);
        assert_eq!(output, "[build]   | *** \u{1b}[32mgreen\u{1b}[0m\n");
        assert!(!output.contains("pwned"));
        assert!(!output.contains("topsecret"));
    }

    #[test]
    fn json_setup_and_complete_job_use_lowercase_stepid_like_go() {
        let mut event = LogEvent::new(timestamp(), LogLevel::Info, "Run Set up job");
        event.job = Some("Probe/probe".to_owned());
        event.job_id = Some("probe".to_owned());
        event.step = Some("Set up job".to_owned());
        event.step_id = vec!["--setup-job".to_owned()];
        let line = JsonFormatter::new().format(&event);
        let parsed: Value = serde_json::from_str(&line).expect("valid json");
        assert_eq!(parsed["stepid"], serde_json::json!(["--setup-job"]));
        assert!(parsed.get("stepID").is_none());
    }

    #[test]
    fn json_formatter_keeps_messages_verbatim_but_masks_secrets() {
        let mut event = LogEvent::new(
            timestamp(),
            LogLevel::Info,
            "token=topsecret \u{1b}]0;title\u{7}",
        );
        event.job = Some("job-topsecret".to_owned());
        let formatter = JsonFormatter::new().with_masks(Vec::new(), vec!["topsecret".to_owned()]);
        let line = formatter.format(&event);
        let parsed: Value = serde_json::from_str(&line).expect("valid json");
        assert_eq!(parsed["msg"], "token=*** \u{1b}]0;title\u{7}");
        assert_eq!(parsed["job"], "job-***");
    }
}
