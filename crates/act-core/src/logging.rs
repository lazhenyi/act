//! Structured log events and the sink seam used by the runner.
//!
//! The runner records what happened as [`LogEvent`] values and hands them to
//! an [`EventSink`]; it never formats user-facing text. Text and JSON
//! rendering live in `act-cli`.

use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

/// Severity of a log event.
///
/// Serializes to lowercase JSON log level names:
/// `trace`, `debug`, `info`, `warning`, `error`, `fatal`, `panic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// Fine-grained tracing output.
    Trace,
    /// Diagnostic output enabled by `--verbose`.
    Debug,
    /// Normal informational output.
    Info,
    /// Warning about a recoverable problem; serializes as `"warning"`.
    #[serde(rename = "warning")]
    Warn,
    /// A failed operation.
    Error,
    /// An unrecoverable error.
    Fatal,
    /// A panic report.
    Panic,
}

impl LogLevel {
    /// Returns the lowercase level name used in serialized output and
    /// [`Display`](fmt::Display).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warning",
            Self::Error => "error",
            Self::Fatal => "fatal",
            Self::Panic => "panic",
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// UTC instant attached to every log event.
///
/// Formatted as RFC 3339 with second precision (`2026-01-02T03:04:05Z`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(DateTime<Utc>);

impl Timestamp {
    /// Returns the current UTC time.
    pub fn now() -> Self {
        Self(Utc::now())
    }

    /// Parses an RFC 3339 timestamp, converting it to UTC.
    ///
    /// # Errors
    ///
    /// Returns a `chrono` parse error when `input` is not valid RFC 3339.
    pub fn parse_rfc3339(input: &str) -> Result<Self, chrono::ParseError> {
        DateTime::parse_from_rfc3339(input).map(|dt| Self(dt.with_timezone(&Utc)))
    }

    /// Formats the timestamp as RFC 3339 in UTC with second precision.
    pub fn to_rfc3339(&self) -> String {
        self.0.to_rfc3339_opts(SecondsFormat::Secs, true)
    }

    /// Formats the timestamp in the local timezone as RFC 3339 with second
    /// precision.
    pub fn to_local_rfc3339(&self) -> String {
        self.0
            .with_timezone(&chrono::Local)
            .to_rfc3339_opts(SecondsFormat::Secs, true)
    }
}

impl From<DateTime<Utc>> for Timestamp {
    fn from(value: DateTime<Utc>) -> Self {
        Self(value)
    }
}

/// Matrix combination attached to a job-scoped log event.
///
/// Keys are sorted so JSON output is deterministic; values use JSON so any
/// matrix shape from workflow YAML can be represented.
pub type MatrixFields = BTreeMap<String, serde_json::Value>;

/// One structured log record.
///
/// The named fields carry the structured log keys `job`, `jobID`, `dryrun`,
/// `matrix`, `step`, `stepID`, `stage`, and `raw_output`. `extra` carries any
/// additional structured fields a caller needs.
#[derive(Debug, Clone, PartialEq)]
pub struct LogEvent {
    /// Time the event was produced.
    pub timestamp: Timestamp,
    /// Event severity.
    pub level: LogLevel,
    /// Human-readable message before formatting or masking.
    pub message: String,
    /// Job display name (logged as `job`).
    pub job: Option<String>,
    /// Job identifier (logged as `jobID`).
    pub job_id: Option<String>,
    /// Step display name (`step`).
    pub step: Option<String>,
    /// Nested composite step identifiers (logged as `stepID`).
    pub step_id: Vec<String>,
    /// Stage display name (`stage`).
    pub stage: Option<String>,
    /// Job matrix (`matrix`); serialized as a JSON object when present.
    pub matrix: Option<MatrixFields>,
    /// Whether container creation is disabled (`dryrun`).
    pub dryrun: bool,
    /// Whether the message is raw step output (`raw_output`).
    pub raw_output: bool,
    /// Additional structured fields, flattened into JSON output.
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl LogEvent {
    /// Creates an event with only the required fields populated.
    pub fn new(timestamp: Timestamp, level: LogLevel, message: impl Into<String>) -> Self {
        Self {
            timestamp,
            level,
            message: message.into(),
            job: None,
            job_id: None,
            step: None,
            step_id: Vec::new(),
            stage: None,
            matrix: None,
            dryrun: false,
            raw_output: false,
            extra: BTreeMap::new(),
        }
    }

    /// Returns a copy with one additional flattened structured field.
    ///
    /// Structured event kinds (for example `event=service_start`) are carried
    /// as extra JSON fields so renderers can emit them without model changes.
    pub fn with_extra(
        mut self,
        key: impl Into<String>,
        value: impl Into<serde_json::Value>,
    ) -> Self {
        self.extra.insert(key.into(), value.into());
        self
    }
}

/// Consumer of structured log events.
///
/// Implementations forward or render events. The runner depends only on this
/// seam, which keeps presentation out of library crates.
pub trait EventSink: Send + Sync {
    /// Emits one event to the sink.
    fn emit(&self, event: &LogEvent);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::{EventSink, LogEvent, LogLevel, Timestamp};

    fn fixed_time() -> Timestamp {
        Timestamp::parse_rfc3339("2026-01-02T03:04:05Z").expect("valid timestamp")
    }

    #[test]
    fn levels_serialize_to_lowercase() {
        let cases = [
            (LogLevel::Trace, "trace"),
            (LogLevel::Debug, "debug"),
            (LogLevel::Info, "info"),
            (LogLevel::Warn, "warning"),
            (LogLevel::Error, "error"),
            (LogLevel::Fatal, "fatal"),
            (LogLevel::Panic, "panic"),
        ];
        for (level, name) in cases {
            assert_eq!(level.as_str(), name);
            assert_eq!(level.to_string(), name);
            assert_eq!(
                serde_json::to_string(&level).expect("serialize level"),
                format!("\"{name}\"")
            );
        }
    }

    #[test]
    fn timestamp_formats_with_second_precision() {
        let ts = Timestamp::parse_rfc3339("2026-01-02T03:04:05.987+08:00").expect("valid");
        assert_eq!(ts.to_rfc3339(), "2026-01-01T19:04:05Z");
        assert_eq!(fixed_time().to_rfc3339(), "2026-01-02T03:04:05Z");
    }

    #[test]
    fn timestamp_rejects_invalid_input() {
        assert!(Timestamp::parse_rfc3339("not-a-timestamp").is_err());
    }

    #[test]
    fn new_event_has_empty_optional_fields() {
        let event = LogEvent::new(fixed_time(), LogLevel::Info, "hello");
        assert_eq!(event.message, "hello");
        assert_eq!(event.level, LogLevel::Info);
        assert_eq!(event.timestamp, fixed_time());
        assert!(event.job.is_none());
        assert!(event.job_id.is_none());
        assert!(event.step.is_none());
        assert!(event.step_id.is_empty());
        assert!(event.stage.is_none());
        assert!(event.matrix.is_none());
        assert!(!event.dryrun);
        assert!(!event.raw_output);
        assert!(event.extra.is_empty());
    }

    #[test]
    fn extra_and_matrix_store_arbitrary_json() {
        let mut event = LogEvent::new(fixed_time(), LogLevel::Debug, "msg");
        event.extra = BTreeMap::from([("count".to_owned(), serde_json::json!(3))]);
        event.matrix = Some(BTreeMap::from([(
            "node".to_owned(),
            serde_json::json!([18, 20]),
        )]));
        assert_eq!(event.extra.get("count"), Some(&serde_json::json!(3)));
        assert!(
            event
                .matrix
                .as_ref()
                .is_some_and(|m| m.contains_key("node"))
        );
    }

    struct RecordingSink {
        events: Mutex<Vec<LogEvent>>,
    }

    impl EventSink for RecordingSink {
        fn emit(&self, event: &LogEvent) {
            self.events.lock().expect("lock").push(event.clone());
        }
    }

    #[test]
    fn with_extra_adds_structured_fields() {
        let event = LogEvent::new(fixed_time(), LogLevel::Info, "service started")
            .with_extra("event", "service_start")
            .with_extra("service", "cache");
        assert_eq!(
            event.extra.get("event"),
            Some(&serde_json::json!("service_start"))
        );
        assert_eq!(
            event.extra.get("service"),
            Some(&serde_json::json!("cache"))
        );
    }

    #[test]
    fn event_sink_receives_events() {
        let sink = RecordingSink {
            events: Mutex::new(Vec::new()),
        };
        let event = LogEvent::new(fixed_time(), LogLevel::Warn, "careful");
        sink.emit(&event);
        let recorded = sink.events.lock().expect("lock");
        assert_eq!(recorded.as_slice(), &[event]);
    }
}
