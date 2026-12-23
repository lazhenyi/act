//! Trigger path and branch pattern matching mirroring
//! `pkg/workflowpattern @9ae6f10`.
//!
//! Compiles GitHub Actions glob-like patterns into anchored regular
//! expressions and answers `Skip`/`Filter` decisions for `paths`,
//! `paths-ignore`, `branches`, and `branches-ignore`. It performs no I/O and
//! never writes to stdout: diagnostics and trace lines go through
//! [`TraceWriter`], and Go's `StdOutTraceWriter` is left to the composition
//! root.

use regex::Regex;
use std::collections::BTreeMap;

/// A compiled workflow trigger pattern.
#[derive(Debug, Clone)]
pub struct WorkflowPattern {
    /// Pattern text with any leading `!` removed.
    pub pattern: String,
    /// True when the raw pattern began with `!`.
    pub negative: bool,
    /// Anchored regex equivalent of [`WorkflowPattern::pattern`].
    pub regex: Regex,
}

/// Errors raised while compiling a workflow trigger pattern.
#[derive(Debug, thiserror::Error)]
pub enum PatternError {
    /// The glob-like pattern is malformed.
    #[error("invalid Pattern '{pattern}': {details}")]
    InvalidPattern {
        /// Pattern text (without a leading `!`).
        pattern: String,
        /// Comma-separated `Position: N Error: ...` entries.
        details: String,
    },
    /// The translated pattern is not a valid regular expression.
    #[error(transparent)]
    Regex(#[from] regex::Error),
}

/// Compiles one raw pattern, handling the leading `!` negation prefix.
///
/// # Errors
///
/// Returns [`PatternError::InvalidPattern`] when [`pattern_to_regex`] rejects
/// the pattern, or [`PatternError::Regex`] when the regex engine rejects the
/// translated expression.
// Mirrors pkg/workflowpattern/workflow_pattern.go:15 @9ae6f10:
// CompilePattern.
pub fn compile_pattern(raw_pattern: &str) -> Result<WorkflowPattern, PatternError> {
    let (pattern, negative) = match raw_pattern.strip_prefix('!') {
        Some(rest) => (rest, true),
        None => (raw_pattern, false),
    };
    let regex_text = pattern_to_regex(pattern)?;
    let regex = Regex::new(&regex_text)?;
    Ok(WorkflowPattern {
        pattern: pattern.to_owned(),
        negative,
        regex,
    })
}

/// Compiles several raw patterns in order.
///
/// # Errors
///
/// Stops at the first pattern that fails to compile and returns its error.
// Mirrors pkg/workflowpattern/workflow_pattern.go:138 @9ae6f10:
// CompilePatterns.
pub fn compile_patterns<I, S>(patterns: I) -> Result<Vec<WorkflowPattern>, PatternError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut compiled = Vec::new();
    for pattern in patterns {
        compiled.push(compile_pattern(pattern.as_ref())?);
    }
    Ok(compiled)
}

/// Translates a workflow glob pattern into an anchored regular expression.
///
/// Supported constructs: `*` (`[^/]*`), `**/` (`(.+/)?`), `**` (`.*`), `+`
/// and `?` kept as quantifiers after the first character, `[...]` character
/// classes and ranges, `\` escapes, and Go-compatible `QuoteMeta` for
/// literal characters.
///
/// # Errors
///
/// Returns [`PatternError::InvalidPattern`] with every recorded error sorted
/// by byte position when the pattern has bracket, range, or escape syntax
/// errors.
// Mirrors pkg/workflowpattern/workflow_pattern.go:38 @9ae6f10:
// PatternToRegex, including Go's error positions and messages.
pub fn pattern_to_regex(pattern: &str) -> Result<String, PatternError> {
    let bytes = pattern.as_bytes();
    let mut rpattern: Vec<u8> = Vec::with_capacity(bytes.len() + 2);
    rpattern.push(b'^');
    let mut pos = 0usize;
    // Go stores errors in a map keyed by byte position and joins them in map
    // order; sorting by position makes the message deterministic.
    let mut errors: BTreeMap<usize, &'static str> = BTreeMap::new();

    while pos < bytes.len() {
        match bytes[pos] {
            b'*' => {
                if pos + 1 < bytes.len() && bytes[pos + 1] == b'*' {
                    if pos + 2 < bytes.len() && bytes[pos + 2] == b'/' {
                        rpattern.extend_from_slice(b"(.+/)?");
                        pos += 3;
                    } else {
                        rpattern.extend_from_slice(b".*");
                        pos += 2;
                    }
                } else {
                    rpattern.extend_from_slice(b"[^/]*");
                    pos += 1;
                }
            }
            b'+' | b'?' => {
                if pos > 0 {
                    rpattern.push(bytes[pos]);
                } else {
                    push_quoted(&mut rpattern, bytes[pos]);
                }
                pos += 1;
            }
            b'[' => {
                rpattern.push(b'[');
                pos += 1;
                if pos < bytes.len() && bytes[pos] == b']' {
                    errors.insert(pos, "Unexpected empty brackets '[]'");
                    pos += 1;
                } else {
                    let start_pos = pos;
                    while pos < bytes.len() && bytes[pos] != b']' {
                        match bytes[pos] {
                            b'-' => {
                                if pos <= start_pos || pos + 1 >= bytes.len() {
                                    errors.insert(pos, "Invalid range");
                                    pos += 1;
                                } else {
                                    let previous = bytes[pos - 1];
                                    let next = bytes[pos + 1];
                                    let valid_range = |low: u8, high: u8| {
                                        valid_char(low, high, previous)
                                            && valid_char(low, high, next)
                                            && previous <= next
                                    };
                                    if !valid_range(b'A', b'z') && !valid_range(b'0', b'9') {
                                        errors.insert(
                                            pos,
                                            "Ranges can only include a-z, A-Z, A-z, and 0-9",
                                        );
                                        pos += 1;
                                    } else {
                                        rpattern.push(bytes[pos]);
                                        rpattern.push(bytes[pos + 1]);
                                        pos += 2;
                                    }
                                }
                            }
                            ch => {
                                if !valid_char(b'A', b'z', ch) && !valid_char(b'0', b'9', ch) {
                                    errors.insert(pos, "Ranges can only include a-z, A-Z and 0-9");
                                    pos += 1;
                                } else {
                                    push_quoted(&mut rpattern, ch);
                                    pos += 1;
                                }
                            }
                        }
                    }
                    if pos >= bytes.len() || bytes[pos] != b']' {
                        errors.insert(pos, "Missing closing bracket ']' after '['");
                        pos += 1;
                    }
                    rpattern.push(b']');
                    pos += 1;
                }
            }
            b'\\' => {
                if pos + 1 >= bytes.len() {
                    errors.insert(pos, "Missing symbol after \\");
                    pos += 1;
                } else {
                    push_quoted(&mut rpattern, bytes[pos + 1]);
                    pos += 2;
                }
            }
            ch => {
                push_quoted(&mut rpattern, ch);
                pos += 1;
            }
        }
    }

    if !errors.is_empty() {
        let details = errors
            .iter()
            .map(|(position, message)| format!("Position: {position} Error: {message}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(PatternError::InvalidPattern {
            pattern: pattern.to_owned(),
            details,
        });
    }

    rpattern.push(b'$');
    // Byte-wise processing preserves UTF-8 sequences from the input; the
    // lossy fallback only guards against an internal invariant break.
    Ok(String::from_utf8(rpattern)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
}

/// Returns true when the workflow should be skipped for `paths`/`branches`.
///
/// An empty pattern list never skips. For each input path, matching patterns
/// are applied in order; a positive match includes the path and a negative
/// match excludes it again. The workflow is skipped only when no input path
/// ends up included.
// Mirrors pkg/workflowpattern/workflow_pattern.go:151 @9ae6f10: Skip.
pub fn skip(sequence: &[WorkflowPattern], input: &[String], trace: &dyn TraceWriter) -> bool {
    if sequence.is_empty() {
        return false;
    }
    for file in input {
        let mut matched = false;
        for item in sequence {
            if item.regex.is_match(file) {
                if item.negative {
                    matched = false;
                    trace.info(&format!("{file} excluded by pattern {}", item.pattern));
                } else {
                    matched = true;
                    trace.info(&format!("{file} included by pattern {}", item.pattern));
                }
            }
        }
        if matched {
            return false;
        }
    }
    true
}

/// Returns true when the workflow should be skipped for
/// `paths-ignore`/`branches-ignore`.
///
/// An empty pattern list never skips. Every input path must be ignored by
/// some pattern: a positive pattern must match, while a negative pattern
/// matches when it does not match the path; the first ignoring pattern breaks
/// out of the scan.
// Mirrors pkg/workflowpattern/workflow_pattern.go:177 @9ae6f10: Filter.
pub fn filter(sequence: &[WorkflowPattern], input: &[String], trace: &dyn TraceWriter) -> bool {
    if sequence.is_empty() {
        return false;
    }
    for file in input {
        let mut matched = false;
        for item in sequence {
            if item.regex.is_match(file) == !item.negative {
                trace.info(&format!("{file} ignored by pattern {}", item.pattern));
                matched = true;
                break;
            }
        }
        if !matched {
            return false;
        }
    }
    true
}

/// Sink for pattern matching trace lines.
///
/// Go's `TraceWriter.Info` takes a printf format and arguments; this port
/// accepts the already formatted line so writers never parse format strings.
pub trait TraceWriter {
    /// Records one trace line.
    fn info(&self, message: &str);
}

/// Trace writer that discards every line.
#[derive(Debug, Clone, Copy, Default)]
pub struct EmptyTraceWriter;

impl TraceWriter for EmptyTraceWriter {
    fn info(&self, _message: &str) {}
}

fn valid_char(low: u8, high: u8, test: u8) -> bool {
    test >= low && test <= high
}

// Go `regexp.QuoteMeta` escapes exactly these ASCII characters; Rust's
// `regex::escape` also escapes characters such as `-`, `#`, and `~`, which
// would change the generated regex text asserted by parity tests.
fn push_quoted(output: &mut Vec<u8>, byte: u8) {
    if is_regex_meta(byte) {
        output.push(b'\\');
    }
    output.push(byte);
}

fn is_regex_meta(byte: u8) -> bool {
    matches!(
        byte,
        b'\\'
            | b'.'
            | b'+'
            | b'*'
            | b'?'
            | b'('
            | b')'
            | b'|'
            | b'['
            | b']'
            | b'{'
            | b'}'
            | b'^'
            | b'$'
    )
}
