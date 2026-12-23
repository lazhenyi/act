//! Root logger output matching logrus `TextFormatter` and `JSONFormatter`.
//!
//! The runner emits structured [`LogEvent`]s; job-scoped events render through
//! the job formatter in [`crate::format`], while events without job context
//! and CLI diagnostics use logrus's default formatter. This module mirrors the
//! non-JSON text layout (`time=... level=... msg=...`) and logrus's colored
//! terminal layout from `text_formatter.go` v1.9.4, plus the JSON layout used
//! by `--json` (`cmd/root.go:389-391` @9ae6f10).

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::time::Instant;

use act_core::logging::{LogEvent, LogLevel, Timestamp};
use serde_json::Value;

/// Formatting options for logrus's `TextFormatter`.
#[derive(Debug, Clone, Default)]
pub(crate) struct TextLogOptions {
    /// `DisableTimestamp` omits the time key (notice logger).
    pub(crate) disable_timestamp: bool,
    /// `DisableQuote` writes values without quoting (notice logger).
    pub(crate) disable_quote: bool,
    /// `PadLevelText` pads the level name to the longest level width.
    pub(crate) pad_level_text: bool,
    /// Whether ANSI colors are enabled.
    pub(crate) colored: bool,
}

/// Shared logger state for CLI diagnostics and root-scoped runner events.
#[derive(Debug, Clone)]
pub(crate) struct RootLogger {
    json: bool,
    verbose: bool,
    colored: bool,
    base: Arc<Instant>,
}

impl RootLogger {
    /// Creates a logger configured from `--json` and `--verbose`.
    ///
    /// Mirrors logrus's standard logger: output goes to stderr, debug is
    /// enabled only by `--verbose`, and default text colors require a TTY on
    /// a non-Windows host (`TextFormatter.isColored`,
    /// `text_formatter.go:117-130` v1.9.4).
    pub(crate) fn new(json: bool, verbose: bool) -> Self {
        let colored = std::io::stderr().is_terminal() && !cfg!(windows);
        Self::with_colored(json, verbose, colored)
    }

    /// Creates a logger with an explicit color choice for tests.
    pub(crate) fn with_colored(json: bool, verbose: bool, colored: bool) -> Self {
        Self {
            json,
            verbose,
            colored,
            base: Arc::new(Instant::now()),
        }
    }

    fn elapsed_secs(&self) -> i64 {
        self.base.elapsed().as_secs() as i64
    }

    /// Returns the logrus timestamp string for the current local time.
    fn now_local() -> String {
        Timestamp::now().to_local_rfc3339()
    }

    /// Writes one diagnostic line to stderr when the level is enabled.
    pub(crate) fn log_with_fields(
        &self,
        level: LogLevel,
        message: &str,
        fields: &BTreeMap<String, Value>,
    ) {
        if matches!(level, LogLevel::Debug | LogLevel::Trace) && !self.verbose {
            return;
        }
        if level == LogLevel::Trace {
            return;
        }
        let line = render_root_line(
            self.json,
            self.colored,
            self.elapsed_secs(),
            &Self::now_local(),
            level,
            message,
            fields,
            &TextLogOptions::default(),
        );
        write_stderr(&line);
    }

    /// Writes a debug diagnostic when `--verbose` is active.
    pub(crate) fn debug(&self, message: impl AsRef<str>) {
        self.log_with_fields(LogLevel::Debug, message.as_ref(), &BTreeMap::new());
    }

    /// Writes an info diagnostic.
    pub(crate) fn info(&self, message: impl AsRef<str>) {
        self.log_with_fields(LogLevel::Info, message.as_ref(), &BTreeMap::new());
    }

    /// Writes a warning diagnostic.
    pub(crate) fn warn(&self, message: impl AsRef<str>) {
        self.log_with_fields(LogLevel::Warn, message.as_ref(), &BTreeMap::new());
    }

    /// Writes an error diagnostic.
    pub(crate) fn error(&self, message: impl AsRef<str>) {
        self.log_with_fields(LogLevel::Error, message.as_ref(), &BTreeMap::new());
    }

    /// Writes a fatal diagnostic; callers terminate with exit status 1.
    pub(crate) fn fatal(&self, message: impl AsRef<str>) {
        self.log_with_fields(LogLevel::Fatal, message.as_ref(), &BTreeMap::new());
    }

    /// Writes a root-scoped runner event (one without job fields).
    pub(crate) fn emit_event(&self, event: &LogEvent) {
        if matches!(event.level, LogLevel::Debug | LogLevel::Trace) && !self.verbose {
            return;
        }
        if event.level == LogLevel::Trace {
            return;
        }
        let line = render_root_line(
            self.json,
            self.colored,
            self.elapsed_secs(),
            &event.timestamp.to_local_rfc3339(),
            event.level,
            &event.message,
            &event.extra,
            &TextLogOptions::default(),
        );
        write_stderr(&line);
    }
}

fn write_stderr(line: &str) {
    let mut stderr = std::io::stderr().lock();
    let _ = stderr.write_all(line.as_bytes());
    let _ = stderr.flush();
}

/// Renders one logrus root line (text or JSON).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_root_line(
    json: bool,
    colored: bool,
    elapsed_secs: i64,
    timestamp: &str,
    level: LogLevel,
    message: &str,
    fields: &BTreeMap<String, Value>,
    options: &TextLogOptions,
) -> String {
    if json {
        render_json_line(timestamp, level, message, fields)
    } else {
        let mut text_options = options.clone();
        text_options.colored = colored;
        render_text_line(
            level,
            message,
            fields,
            timestamp,
            elapsed_secs,
            &text_options,
        )
    }
}

/// Renders one logrus `JSONFormatter` line including trailing newline.
pub(crate) fn render_json_line(
    timestamp: &str,
    level: LogLevel,
    message: &str,
    fields: &BTreeMap<String, Value>,
) -> String {
    let mut map = serde_json::Map::new();
    for (key, value) in fields {
        map.insert(key.clone(), json_field_value(value));
    }
    map.insert("level".to_owned(), Value::String(level.as_str().to_owned()));
    map.insert("msg".to_owned(), Value::String(message.to_owned()));
    map.insert("time".to_owned(), Value::String(timestamp.to_owned()));
    let line = serde_json::to_string(&Value::Object(map)).unwrap_or_else(|_| "{}".to_owned());
    format!("{line}\n")
}

fn json_field_value(value: &Value) -> Value {
    match value {
        Value::Array(_)
        | Value::Object(_)
        | Value::String(_)
        | Value::Bool(_)
        | Value::Number(_)
        | Value::Null => value.clone(),
    }
}

/// Renders one logrus `TextFormatter` line including trailing newline.
pub(crate) fn render_text_line(
    level: LogLevel,
    message: &str,
    fields: &BTreeMap<String, Value>,
    timestamp: &str,
    elapsed_secs: i64,
    options: &TextLogOptions,
) -> String {
    if options.colored {
        render_text_colored(level, message, fields, timestamp, elapsed_secs, options)
    } else {
        render_text_plain(level, message, fields, timestamp, options)
    }
}

fn level_color(level: LogLevel) -> u8 {
    match level {
        LogLevel::Debug | LogLevel::Trace => 37,
        LogLevel::Warn => 33,
        LogLevel::Error | LogLevel::Fatal | LogLevel::Panic => 31,
        LogLevel::Info => 36,
    }
}

fn level_text(level: LogLevel, pad: bool) -> String {
    let mut text = level.as_str().to_uppercase();
    if pad {
        text = format!("{text:<7}");
    } else {
        text.truncate(4);
    }
    text
}

fn render_text_colored(
    level: LogLevel,
    message: &str,
    fields: &BTreeMap<String, Value>,
    timestamp: &str,
    elapsed_secs: i64,
    options: &TextLogOptions,
) -> String {
    let color = level_color(level);
    let text = level_text(level, options.pad_level_text);
    let message = message.strip_suffix('\n').unwrap_or(message);
    let mut out = String::new();
    if options.disable_timestamp {
        out.push_str(&format!("\x1b[{color}m{text}\x1b[0m {message:<44} "));
    } else {
        out.push_str(&format!(
            "\x1b[{color}m{text}\x1b[0m[{elapsed_secs:04}] {message:<44} "
        ));
    }
    for (key, value) in fields {
        out.push_str(&format!(
            " \x1b[{color}m{key}\x1b[0m={}",
            format_logfmt_value(&field_text(value), options.disable_quote)
        ));
    }
    let _ = timestamp;
    out.push('\n');
    out
}

fn render_text_plain(
    level: LogLevel,
    message: &str,
    fields: &BTreeMap<String, Value>,
    timestamp: &str,
    options: &TextLogOptions,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut push_key_value = |key: &str, value: &str| {
        parts.push(format!(
            "{key}={}",
            format_logfmt_value(value, options.disable_quote)
        ));
    };
    if !options.disable_timestamp {
        push_key_value("time", timestamp);
    }
    push_key_value("level", level.as_str());
    if !message.is_empty() {
        push_key_value("msg", message);
    }
    for (key, value) in fields {
        push_key_value(key, &field_text(value));
    }
    let mut out = parts.join(" ");
    out.push('\n');
    out
}

fn field_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Null => "<nil>".to_owned(),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(go_value_text).collect();
            format!("[{}]", inner.join(" "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(key, item)| format!("{key}:{}", go_value_text(item)))
                .collect();
            format!("map[{}]", inner.join(" "))
        }
    }
}

fn go_value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => field_text(other),
    }
}

fn format_logfmt_value(value: &str, disable_quote: bool) -> String {
    if disable_quote || !needs_quoting(value) {
        value.to_owned()
    } else {
        go_quote(value)
    }
}

// Mirrors logrus TextFormatter.needsQuoting (text_formatter.go:298-318).
fn needs_quoting(text: &str) -> bool {
    text.chars().any(|ch| {
        !((ch.is_ascii_lowercase())
            || (ch.is_ascii_uppercase())
            || (ch.is_ascii_digit())
            || ch == '-'
            || ch == '.'
            || ch == '_'
            || ch == '/'
            || ch == '@'
            || ch == '^'
            || ch == '+')
    })
}

// Mirrors Go's fmt %q for a string: printable characters stay literal, control
// characters and the quote/backslash are escaped.
pub(crate) fn go_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => {
                let code = ch as u32;
                if code <= 0xFF {
                    out.push_str(&format!("\\x{code:02x}"));
                } else if code <= 0xFFFF {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    out.push_str(&format!("\\U{code:08x}"));
                }
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Formats the notice banner lines using Go's notice logger settings.
///
/// Mirrors `displayNotices` (`cmd/notices.go:22-53` @9ae6f10): a JSON notice
/// logger when `--json` is active, otherwise a text logger with timestamps
/// and quoting disabled and level text padded.
pub(crate) fn render_notice(
    json: bool,
    colored: bool,
    timestamp: &str,
    level: LogLevel,
    message: &str,
) -> String {
    if json {
        return render_json_line(timestamp, level, message, &BTreeMap::new());
    }
    let options = TextLogOptions {
        disable_timestamp: true,
        disable_quote: true,
        pad_level_text: true,
        colored,
    };
    render_text_line(level, message, &BTreeMap::new(), timestamp, 0, &options)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use act_core::logging::LogLevel;
    use serde_json::json;

    use super::{TextLogOptions, render_text_line};

    #[test]
    fn plain_text_matches_logrus_key_order_and_quoting() {
        let line = render_text_line(
            LogLevel::Warn,
            "Couldn't get a valid docker connection: no DOCKER_HOST",
            &BTreeMap::new(),
            "2026-12-23T18:57:17+08:00",
            0,
            &TextLogOptions::default(),
        );
        assert_eq!(
            line,
            "time=\"2026-12-23T18:57:17+08:00\" level=warning msg=\"Couldn't get a valid docker connection: no DOCKER_HOST\"\n"
        );
    }

    #[test]
    fn plain_text_sorts_fields_and_plain_values() {
        let fields = BTreeMap::from([
            ("error".to_owned(), json!("repository does not exist")),
            ("count".to_owned(), json!(3)),
            ("flag".to_owned(), json!(true)),
            ("clean".to_owned(), json!("a/b_c-1")),
        ]);
        let line = render_text_line(
            LogLevel::Error,
            "path missing",
            &fields,
            "2026-12-23T18:57:17+08:00",
            0,
            &TextLogOptions::default(),
        );
        assert_eq!(
            line,
            "time=\"2026-12-23T18:57:17+08:00\" level=error msg=\"path missing\" clean=a/b_c-1 count=3 error=\"repository does not exist\" flag=true\n"
        );
    }

    #[test]
    fn colored_text_matches_logrus_layout() {
        let fields = BTreeMap::from([("error".to_owned(), json!("boom"))]);
        let options = TextLogOptions {
            colored: true,
            ..TextLogOptions::default()
        };
        let line = render_text_line(LogLevel::Warn, "hi", &fields, "ignored", 3, &options);
        assert!(line.starts_with("\x1b[33mWARN\x1b[0m[0003] hi"));
        assert!(line.contains(" \x1b[33merror\x1b[0m=boom\n"));
    }

    #[test]
    fn json_root_line_sorted_and_lowercase_level() {
        let fields = BTreeMap::from([("error".to_owned(), json!("bad"))]);
        let line = super::render_root_line(
            true,
            false,
            0,
            "2026-12-23T18:57:17+08:00",
            LogLevel::Warn,
            "warn message",
            &fields,
            &TextLogOptions::default(),
        );
        assert_eq!(
            line,
            "{\"error\":\"bad\",\"level\":\"warning\",\"msg\":\"warn message\",\"time\":\"2026-12-23T18:57:17+08:00\"}\n"
        );
    }

    #[test]
    fn notice_text_disables_timestamp_and_quoting() {
        let line = super::render_notice(
            false,
            false,
            "ignored",
            LogLevel::Info,
            "a new version is available",
        );
        assert_eq!(line, "level=info msg=a new version is available\n");
    }
}
