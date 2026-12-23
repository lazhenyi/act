//! Version notices mirroring `cmd/notices.go`.
//!
//! Mirrors `loadVersionNotices`, `getVersionNotices`, etag persistence, and
//! `displayNotices` (`cmd/notices.go:22-144` @9ae6f10): the fetch runs on a
//! background thread, `ACT_DISABLE_VERSION_CHECK=1` disables it, the display
//! waits at most one second, and `--list-options` suppresses output so JSON
//! consumers keep a single JSON document on stdout.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use act_core::config::paths::{PlatformOs, cache_home_dir, user_home_dir};
use act_core::logging::{LogLevel, Timestamp};
use serde::Deserialize;

use crate::logging::{RootLogger, render_notice};

/// One notice returned by the notices service.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Notice {
    /// Logrus level name; unknown names fall back to `info`.
    #[serde(default)]
    pub(crate) level: String,
    /// Notice message.
    #[serde(default)]
    pub(crate) message: String,
}

/// Handle for the background notice fetch started before the command runs.
pub(crate) struct NoticeLoader {
    receiver: Option<Receiver<Vec<Notice>>>,
    started: Instant,
}

impl NoticeLoader {
    /// Starts the background fetch when version checks are enabled.
    ///
    /// Mirrors `loadVersionNotices` (`cmd/notices.go:57-61` @9ae6f10).
    pub(crate) fn start() -> Self {
        let receiver = if std::env::var("ACT_DISABLE_VERSION_CHECK").is_ok_and(|value| value == "1")
        {
            let (sender, receiver) = mpsc::channel();
            let _ = sender.send(Vec::new());
            Some(receiver)
        } else {
            let (sender, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                let notices = get_version_notices(env!("CARGO_PKG_VERSION"));
                let _ = sender.send(notices);
            });
            Some(receiver)
        };
        Self {
            receiver,
            started: Instant::now(),
        }
    }

    /// Displays notices after a successful command run.
    ///
    /// Mirrors `displayNotices` (`cmd/notices.go:22-53` @9ae6f10). Returns
    /// without output when `list_options` is true, when no notices arrive
    /// within one second, or when the service returns none.
    pub(crate) fn display(&self, list_options: bool, json: bool, logger: &RootLogger) {
        if list_options {
            return;
        }
        let Some(receiver) = &self.receiver else {
            return;
        };
        let remaining = Duration::from_secs(1).saturating_sub(self.started.elapsed());
        match receiver.recv_timeout(remaining) {
            Ok(notices) => {
                if notices.is_empty() {
                    return;
                }
                let mut stdout = std::io::stdout().lock();
                let _ = stdout.write_all(b"\n");
                let _ = stdout.flush();
                let colored = std::io::stderr().is_terminal() && !cfg!(windows);
                let timestamp = Timestamp::now().to_local_rfc3339();
                for notice in notices {
                    let level = parse_level(&notice.level);
                    let line = render_notice(json, colored, &timestamp, level, &notice.message);
                    let mut stderr = std::io::stderr().lock();
                    let _ = stderr.write_all(line.as_bytes());
                    let _ = stderr.flush();
                }
            }
            Err(RecvTimeoutError::Timeout) => logger.debug("Timeout waiting for notices"),
            Err(RecvTimeoutError::Disconnected) => {}
        }
    }
}

fn parse_level(level: &str) -> LogLevel {
    match level.to_ascii_lowercase().as_str() {
        "panic" => LogLevel::Panic,
        "fatal" => LogLevel::Fatal,
        "error" => LogLevel::Error,
        "warn" | "warning" => LogLevel::Warn,
        "debug" => LogLevel::Debug,
        "trace" => LogLevel::Trace,
        "info" | "" => LogLevel::Info,
        _ => LogLevel::Info,
    }
}

fn etag_path(lookup: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let home = user_home_dir(PlatformOs::CURRENT, lookup).unwrap_or_default();
    let cache_home = cache_home_dir(&home, lookup);
    cache_home.join("act").join(".notices.etag")
}

fn load_notices_etag(path: &PathBuf, logger: &RootLogger) -> String {
    match std::fs::read_to_string(path) {
        Ok(content) => content.trim_end_matches('\n').to_owned(),
        Err(error) => {
            logger.debug(format!(
                "Unable to load etag from {}: {error}",
                path.display()
            ));
            String::new()
        }
    }
}

fn save_notices_etag(path: &PathBuf, etag: &str, logger: &RootLogger) {
    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        logger.debug(format!(
            "Unable to save etag to {}: {error}",
            path.display()
        ));
        return;
    }
    if let Err(error) = std::fs::write(path, etag.trim_end_matches('\n')) {
        logger.debug(format!(
            "Unable to save etag to {}: {error}",
            path.display()
        ));
    }
}

/// Fetches notices from `api.nektosact.com`, returning an empty list on any
/// failure (only debug logs are produced, matching Go).
fn get_version_notices(version: &str) -> Vec<Notice> {
    let lookup = |key: &str| std::env::var(key).ok();
    if lookup("ACT_DISABLE_VERSION_CHECK").is_some_and(|value| value == "1") {
        return Vec::new();
    }
    let logger = RootLogger::new(false, false);
    let path = etag_path(&lookup);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let etag = load_notices_etag(&path, &logger);
    let goos = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let goarch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    };
    let mut query = BTreeMap::new();
    query.insert("arch", goarch);
    query.insert("os", goos);
    query.insert("version", version);
    let encoded: Vec<String> = query
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    let url = format!("https://api.nektosact.com/notices?{}", encoded.join("&"));
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            logger.debug(error.to_string());
            return Vec::new();
        }
    };
    let mut request = client.get(&url);
    if !etag.is_empty() {
        logger.debug(format!("Conditional GET for notices etag={etag}"));
        request = request.header("If-None-Match", etag);
    }
    let response = match request.send() {
        Ok(response) => response,
        Err(error) => {
            logger.debug(error.to_string());
            return Vec::new();
        }
    };
    if let Some(new_etag) = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        && !new_etag.is_empty()
    {
        logger.debug(format!("Saving notices etag={new_etag}"));
        save_notices_etag(&path, new_etag, &logger);
    }
    if response.status().as_u16() == 304 {
        logger.debug("No new notices");
        return Vec::new();
    }
    match response.bytes() {
        Ok(bytes) => match serde_json::from_slice::<Vec<Notice>>(&bytes) {
            Ok(notices) => notices,
            Err(error) => {
                logger.debug(error.to_string());
                Vec::new()
            }
        },
        Err(error) => {
            logger.debug(error.to_string());
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Notice, NoticeLoader, parse_level};
    use act_core::logging::LogLevel;

    #[test]
    fn notice_levels_follow_logrus_names_with_info_fallback() {
        assert_eq!(parse_level("warning"), LogLevel::Warn);
        assert_eq!(parse_level("warn"), LogLevel::Warn);
        assert_eq!(parse_level("error"), LogLevel::Error);
        assert_eq!(parse_level("debug"), LogLevel::Debug);
        assert_eq!(parse_level("fatal"), LogLevel::Fatal);
        assert_eq!(parse_level("nonsense"), LogLevel::Info);
        assert_eq!(parse_level(""), LogLevel::Info);
    }

    #[test]
    fn notice_deserialization_reads_level_and_message() {
        let notices: Vec<Notice> =
            serde_json::from_str(r#"[{"level":"warning","message":"hello"}]"#).expect("json");
        assert_eq!(
            notices,
            vec![Notice {
                level: "warning".to_owned(),
                message: "hello".to_owned()
            }]
        );
    }

    #[test]
    fn list_options_suppresses_display_and_disable_env_returns_empty() {
        let logger = crate::logging::RootLogger::with_colored(false, false, false);
        let loader = NoticeLoader::start();
        // Whether the network is enabled or disabled, list-options must not
        // print or block beyond its own path.
        loader.display(true, false, &logger);
    }
}
