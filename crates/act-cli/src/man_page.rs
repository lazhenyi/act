//! `--man-page` generator mirroring cobra's `doc.GenMan` output.
//!
//! Cobra builds a small Markdown document from the command metadata and flag
//! set and renders it with `go-md2man`. This module reproduces the rendered
//! roff bytes for the fixed `act` command (`cmd/root.go:252-262` @9ae6f10):
//! `.nh`/`.TH` header, NAME/SYNOPSIS/DESCRIPTION/OPTIONS/HISTORY sections,
//! bold flag names, Go `%q` defaults with roff escaping, and `SOURCE_DATE_EPOCH`
//! support from `cobra/doc/man_docs.go:fillHeader`.

use chrono::{Datelike, Local, TimeZone};

use crate::error::CliError;
use crate::logging::go_quote;
use crate::options::{FlagKind, RuntimeDefaults};
use crate::options_table::OPTIONS;

const SHORT_DESCRIPTION: &str = "Run GitHub actions locally by specifying the event name (e.g. `push`) or an action name directly.";
const USAGE: &str = "act [event name to run] [flags]";
const AFTER_HELP: &str = "If no event name passed, will default to \"on: push\"\nIf actions handles only one event it will be used as default instead of \"on: push\"";

struct ManDates {
    month_year: String,
    history: String,
}

fn man_dates(lookup: &dyn Fn(&str) -> Option<String>) -> Result<ManDates, CliError> {
    let date = match lookup("SOURCE_DATE_EPOCH") {
        Some(value) if !value.is_empty() => {
            let epoch: i64 = value.parse().map_err(|_| {
                CliError::message(format!(
                    "invalid SOURCE_DATE_EPOCH: strconv.ParseInt: parsing {value:?}: invalid syntax"
                ))
            })?;
            Local
                .timestamp_opt(epoch, 0)
                .single()
                .ok_or_else(|| CliError::message("invalid SOURCE_DATE_EPOCH: out of range"))?
        }
        _ => Local::now(),
    };
    Ok(ManDates {
        month_year: format!("{} {}", month_name(date.month()), date.year()),
        history: format!(
            "{}-{}-{}",
            date.day(),
            month_name(date.month()),
            date.year()
        ),
    })
}

fn month_name(month: u32) -> &'static str {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    MONTHS
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Jan")
}

// Mirrors go-md2man's inline code rendering: backtick spans become bold.
fn roff_inline(text: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    for ch in text.chars() {
        if ch == '`' {
            out.push_str(if in_code { "\\fR" } else { "\\fB" });
            in_code = !in_code;
        } else {
            out.push(ch);
        }
    }
    out
}

fn roff_description(text: &str) -> String {
    let text = roff_inline(text);
    text.replace('\\', "\\\\")
}

// Mirrors Go man output for string defaults: go-md2man escapes `\\.` by
// inserting `\&` before the dot so roff never sees an escaped-dot sequence.
fn roff_string_default(value: &str) -> String {
    let quoted = go_quote(value);
    quoted.replace("\\.", "\\\\&.")
}

fn format_flag(spec: &crate::options::OptionSpec, defaults: &RuntimeDefaults) -> String {
    let mut line = match spec.short {
        Some(short) => format!("\\fB-{short}\\fP, \\fB--{}\\fP", spec.name),
        None => format!("\\fB--{}\\fP", spec.name),
    };
    let default = defaults.resolve(spec.default);
    match spec.kind {
        FlagKind::Bool => {
            line.push_str(&format!("[={default}]"));
        }
        FlagKind::String => {
            line.push('=');
            line.push_str(&roff_string_default(&default));
        }
        FlagKind::Int | FlagKind::Uint16 | FlagKind::StringArray => {
            line.push('=');
            line.push_str(&default);
        }
    }
    line
}

/// Renders the complete man page for the `act` command.
///
/// # Errors
///
/// Returns [`CliError::Message`] when `SOURCE_DATE_EPOCH` is invalid.
pub(crate) fn generate_man_page(defaults: &RuntimeDefaults) -> Result<String, CliError> {
    let lookup = |key: &str| std::env::var(key).ok();
    let dates = man_dates(&lookup)?;
    render_man_page(defaults, &dates, env!("CARGO_PKG_VERSION")).map_err(Into::into)
}

fn render_man_page(
    defaults: &RuntimeDefaults,
    dates: &ManDates,
    version: &str,
) -> Result<String, String> {
    let short = roff_inline(SHORT_DESCRIPTION);
    let mut out = String::new();
    out.push_str(".nh\n");
    out.push_str(&format!(
        ".TH \"act\" \"1\" \"{}\" \"act {version}\" \"\"\n\n",
        dates.month_year
    ));
    out.push_str(".SH NAME\n");
    out.push_str(&format!("act - {short}\n\n\n"));
    out.push_str(".SH SYNOPSIS\n");
    out.push_str(&format!("**{USAGE}\n\n.PP\n"));
    let help_lines: Vec<&str> = AFTER_HELP.split('\n').collect();
    out.push_str(&help_lines.join("\n"));
    out.push_str("**\n\n\n");
    out.push_str(".SH DESCRIPTION\n");
    out.push_str(&format!("{short}\n\n\n"));
    out.push_str(".SH OPTIONS\n");
    for (index, spec) in OPTIONS.iter().enumerate() {
        if index > 0 {
            out.push_str("\n.PP\n");
        }
        out.push_str(&format_flag(spec, defaults));
        out.push('\n');
        out.push('\t');
        out.push_str(&roff_description(spec.description));
        out.push('\n');
    }
    out.push_str("\n\n.SH HISTORY\n");
    out.push_str(&format!(
        "{} Auto generated by spf13/cobra\n",
        dates.history
    ));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{ManDates, render_man_page};
    use crate::options::{RuntimeDefaults, build_command};

    fn defaults() -> RuntimeDefaults {
        RuntimeDefaults {
            action_cache_path: r"C:\Users\tester\.cache\act".to_owned(),
            cache_server_path: r"C:\Users\tester\.cache\actcache".to_owned(),
            cache_server_addr: "198.18.0.1".to_owned(),
        }
    }

    fn dates() -> ManDates {
        ManDates {
            month_year: "Dec 2026".to_owned(),
            history: "23-Dec-2026".to_owned(),
        }
    }

    #[test]
    fn man_page_matches_cobra_sections_and_escaping() {
        let page = render_man_page(&defaults(), &dates(), "0.2.91").expect("man page");
        assert!(page.starts_with(
            ".nh\n.TH \"act\" \"1\" \"Dec 2026\" \"act 0.2.91\" \"\"\n\n.SH NAME\nact - Run GitHub actions locally by specifying the event name (e.g. \\fBpush\\fR) or an action name directly.\n"
        ));
        assert!(page.contains(
            "\\fB--action-cache-path\\fP=\"C:\\\\Users\\\\tester\\\\\\&.cache\\\\act\"\n\tDefines the path where the actions get cached and host workspaces created.\n"
        ));
        assert!(page.contains(".SH OPTIONS\n\\fB--action-cache-path\\fP="));
        assert!(page.contains("\n.PP\n\\fB-a\\fP, \\fB--actor\\fP=\"nektos/act\"\n"));
        assert!(page.contains("\\fB-p\\fP, \\fB--pull\\fP[=true]\n"));
        assert!(page.contains("\\fB--container-cap-add\\fP=[]\n"));
        assert!(page.contains("\\fB--cache-server-port\\fP=0\n"));
        assert!(page.ends_with(
            "\tpath to workflow file(s)\n\n\n.SH HISTORY\n23-Dec-2026 Auto generated by spf13/cobra\n"
        ));
        assert_eq!(page.matches("\n.PP\n\\fB").count(), 67);
        let _ = build_command(&defaults());
    }
}
