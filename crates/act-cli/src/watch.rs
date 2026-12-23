//! `--watch` polling loop mirroring `cmd/root.go:watchAndRun` + go-fswatch.
//!
//! Mirrors `watchAndRun` (`cmd/root.go:796-843` @9ae6f10): the watched
//! directory is the process working directory (not `--directory`), a
//! `.gitignore` in that directory filters files, polling uses the same
//! two-second interval and change rules as `go-fswatch` v1.0.0, the command
//! runs once before watching, and the first interrupt (SIGINT/SIGTERM)
//! cancels the run and exits successfully.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::error::CliError;
use crate::logging::{RootLogger, go_quote};

const POLL_INTERVAL: Duration = Duration::from_secs(2);

struct IgnorePattern {
    pattern: String,
    negated: bool,
    dir_only: bool,
    anchored: bool,
    has_slash: bool,
}

/// Minimal gitignore matcher covering the patterns `go-fswatch` passes to
/// `sabhiram/go-gitignore` in act's watch loop.
struct IgnoreMatcher {
    patterns: Vec<IgnorePattern>,
}

impl IgnoreMatcher {
    fn empty() -> Self {
        Self {
            patterns: Vec::new(),
        }
    }

    fn compile(content: &str) -> Self {
        let mut patterns = Vec::new();
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (negated, line) = match line.strip_prefix('!') {
                Some(rest) => (true, rest),
                None => (false, line),
            };
            let (dir_only, line) = match line.strip_suffix('/') {
                Some(rest) => (true, rest),
                None => (false, line),
            };
            let (anchored, line) = match line.strip_prefix('/') {
                Some(rest) => (true, rest),
                None => (false, line),
            };
            if line.is_empty() {
                continue;
            }
            let has_slash = line.contains('/');
            patterns.push(IgnorePattern {
                pattern: line.to_owned(),
                negated,
                dir_only,
                anchored,
                has_slash,
            });
        }
        Self { patterns }
    }

    fn matches(&self, relative: &str) -> bool {
        let mut ignored = false;
        for pattern in &self.patterns {
            if pattern_matches(pattern, relative) {
                ignored = !pattern.negated;
            }
        }
        ignored
    }
}

fn pattern_matches(pattern: &IgnorePattern, relative: &str) -> bool {
    let relative = relative.trim_start_matches('/');
    if pattern.dir_only {
        let components: Vec<&str> = relative.split('/').collect();
        for length in 1..=components.len() {
            let candidate = components[..length].join("/");
            if pattern_matches_path(pattern, &candidate) {
                return true;
            }
        }
        return false;
    }
    pattern_matches_path(pattern, relative)
}

fn pattern_matches_path(pattern: &IgnorePattern, relative: &str) -> bool {
    if pattern.anchored || pattern.has_slash {
        return glob_match(&pattern.pattern, relative);
    }
    relative
        .split('/')
        .any(|component| glob_segment_match(&pattern.pattern, component))
}

fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern_segments: Vec<&str> = pattern.split('/').collect();
    let path_segments: Vec<&str> = path.split('/').collect();
    match_segments(&pattern_segments, &path_segments)
}

fn match_segments(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => {
            if match_segments(rest, path) {
                return true;
            }
            !path.is_empty() && match_segments(pattern, &path[1..])
        }
        Some((first, rest)) => match path.split_first() {
            Some((segment, path_rest)) => {
                glob_segment_match(first, segment) && match_segments(rest, path_rest)
            }
            None => false,
        },
    }
}

fn glob_segment_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut pi = 0;
    let mut ti = 0;
    let mut star = None;
    let mut star_ti = 0;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(star_index) = star {
            pi = star_index + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn collect_entries(dir: &Path, root: &Path, ignore: &IgnoreMatcher, out: &mut Vec<PathBuf>) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = read_dir.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if is_dir {
            collect_entries(&path, root, ignore, out);
        } else {
            let relative = path
                .strip_prefix(root)
                .map(|value| value.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"));
            if !ignore.matches(&relative) {
                out.push(path);
            }
        }
    }
}

fn snapshot(dir: &Path, ignore: &IgnoreMatcher) -> BTreeSet<String> {
    let mut entries = Vec::new();
    collect_entries(dir, dir, ignore, &mut entries);
    entries
        .into_iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

fn modified_within(path: &str, interval: Duration) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    let Ok(elapsed) = SystemTime::now().duration_since(modified) else {
        return true;
    };
    elapsed < interval
}

fn change_details(
    previous: &BTreeSet<String>,
    updated: &BTreeSet<String>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let new_items: Vec<String> = updated
        .iter()
        .filter(|entry| !previous.contains(*entry))
        .cloned()
        .collect();
    let modified_items: Vec<String> = updated
        .iter()
        .filter(|entry| previous.contains(*entry) && modified_within(entry, POLL_INTERVAL))
        .cloned()
        .collect();
    let moved_items: Vec<String> = previous
        .iter()
        .filter(|entry| !updated.contains(*entry))
        .cloned()
        .collect();
    (new_items, moved_items, modified_items)
}

fn format_changes(
    new_items: &[String],
    moved_items: &[String],
    modified_items: &[String],
) -> String {
    format!(
        "FolderChange{{new: {:?}, moved: {:?}, modified: {:?}}}",
        new_items, moved_items, modified_items
    )
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = match signal(SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn sleep_or_cancel(cancellation: &tokio_util::sync::CancellationToken) {
    tokio::select! {
        () = tokio::time::sleep(POLL_INTERVAL) => {}
        () = cancellation.cancelled() => {}
    }
}

/// Runs `run_once` once immediately, then watches the current directory and
/// reruns it on changes until cancelled by SIGINT/SIGTERM.
///
/// Mirrors `watchAndRun` (`cmd/root.go:796-843` @9ae6f10).
///
/// # Errors
///
/// Returns [`CliError::Message`] when the current directory or `.gitignore`
/// cannot be read (`compile "<path>": <error>` like Go), or when a run fails
/// after the initial run.
pub(crate) async fn watch_and_run<F, Fut>(
    logger: &RootLogger,
    cancellation: tokio_util::sync::CancellationToken,
    run_once: F,
) -> Result<(), CliError>
where
    F: FnMut(tokio_util::sync::CancellationToken) -> Fut,
    Fut: Future<Output = Result<(), CliError>>,
{
    let dir = std::env::current_dir().map_err(|error| CliError::message(error.to_string()))?;
    watch_and_run_in(dir, logger, cancellation, run_once).await
}

async fn watch_and_run_in<F, Fut>(
    dir: PathBuf,
    logger: &RootLogger,
    cancellation: tokio_util::sync::CancellationToken,
    mut run_once: F,
) -> Result<(), CliError>
where
    F: FnMut(tokio_util::sync::CancellationToken) -> Fut,
    Fut: Future<Output = Result<(), CliError>>,
{
    let ignore_file = dir.join(".gitignore");
    let ignore = match std::fs::metadata(&ignore_file) {
        Ok(metadata) if !metadata.is_dir() => {
            let content = std::fs::read_to_string(&ignore_file).map_err(|error| {
                CliError::message(format!(
                    "compile {}: {error}",
                    go_quote(&ignore_file.to_string_lossy())
                ))
            })?;
            IgnoreMatcher::compile(&content)
        }
        _ => IgnoreMatcher::empty(),
    };

    let signal_cancellation = cancellation.clone();
    let signal_task = tokio::spawn(async move {
        shutdown_signal().await;
        signal_cancellation.cancel();
    });

    let mut entries = snapshot(&dir, &ignore);
    if let Err(error) = run_once(cancellation.clone()).await {
        signal_task.abort();
        if cancellation.is_cancelled() {
            return Ok(());
        }
        return Err(error);
    }

    loop {
        logger.debug(format!("Watching {} for changes", dir.display()));
        if cancellation.is_cancelled() {
            break;
        }
        // Mirrors go-fswatch folder.go: the snapshot and change check happen
        // before the two-second sleep, and the change is dispatched after it.
        let updated = snapshot(&dir, &ignore);
        let (new_items, moved_items, modified_items) = change_details(&entries, &updated);
        entries = updated;
        sleep_or_cancel(&cancellation).await;
        if cancellation.is_cancelled() {
            break;
        }
        if !new_items.is_empty() || !moved_items.is_empty() || !modified_items.is_empty() {
            logger.debug(format_changes(&new_items, &moved_items, &modified_items));
            if let Err(error) = run_once(cancellation.clone()).await {
                signal_task.abort();
                if cancellation.is_cancelled() {
                    return Ok(());
                }
                return Err(error);
            }
        }
    }
    signal_task.abort();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{IgnoreMatcher, change_details, glob_match, watch_and_run_in};
    use crate::logging::RootLogger;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime};

    #[tokio::test]
    async fn watch_runs_initial_then_reruns_on_new_file_and_cancels() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workflow = dir.path().join("wf.yml");
        std::fs::write(&workflow, "on: push\n").expect("write workflow");
        let file = std::fs::File::options()
            .write(true)
            .open(&workflow)
            .expect("open workflow");
        let _ = file.set_modified(SystemTime::now() - Duration::from_secs(60));
        drop(file);

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_inner = Arc::clone(&calls);
        let cancellation = tokio_util::sync::CancellationToken::new();
        let logger = RootLogger::with_colored(false, false, false);
        let dir_path = dir.path().to_path_buf();
        let worker_cancel = cancellation.clone();
        let handle = tokio::spawn(async move {
            watch_and_run_in(dir_path, &logger, worker_cancel, move |_token| {
                let calls = Arc::clone(&calls_inner);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            })
            .await
        });

        tokio::time::timeout(Duration::from_secs(5), async {
            while calls.load(Ordering::SeqCst) < 1 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("initial run");
        std::fs::write(dir.path().join("new.txt"), "changed").expect("write new file");
        tokio::time::timeout(Duration::from_secs(8), async {
            while calls.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("rerun after file change");
        cancellation.cancel();
        let result = tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .expect("cancel exits")
            .expect("join");
        assert!(result.is_ok());
        assert!(calls.load(Ordering::SeqCst) >= 2);
    }

    #[test]
    fn gitignore_patterns_match_common_forms() {
        let matcher = IgnoreMatcher::compile(
            "# comment\n*.log\ntarget/\n/root-only.txt\n!keep.log\nsub/**/deep.txt\n",
        );
        assert!(matcher.matches("a.log"));
        assert!(matcher.matches("dir/b.log"));
        assert!(!matcher.matches("keep.log"));
        assert!(matcher.matches("target/out.bin"));
        assert!(matcher.matches("nested/target/x"));
        assert!(matcher.matches("root-only.txt"));
        assert!(!matcher.matches("nested/root-only.txt"));
        assert!(matcher.matches("sub/a/b/deep.txt"));
        assert!(!matcher.matches("other/deep.txt"));
    }

    #[test]
    fn glob_matching_handles_stars_and_question_marks() {
        assert!(glob_match("a/*/c", "a/b/c"));
        assert!(!glob_match("a/*/c", "a/b/d/c"));
        assert!(glob_match("a/**/c", "a/c"));
        assert!(glob_match("a/**/c", "a/b/d/c"));
        assert!(glob_match("file?.txt", "file1.txt"));
        assert!(!glob_match("file?.txt", "file12.txt"));
    }

    #[test]
    fn change_details_reports_new_moved_and_recent_modified() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wf.yml");
        std::fs::write(&path, "x").expect("write");
        let key = path.to_string_lossy().into_owned();
        let previous = std::collections::BTreeSet::from([key.clone(), "/missing".to_owned()]);
        let updated = std::collections::BTreeSet::from([key.clone(), "/added".to_owned()]);
        let (new_items, moved_items, modified_items) = change_details(&previous, &updated);
        assert_eq!(new_items, vec!["/added".to_owned()]);
        assert_eq!(moved_items, vec!["/missing".to_owned()]);
        assert_eq!(modified_items, vec![key]);
    }
}
