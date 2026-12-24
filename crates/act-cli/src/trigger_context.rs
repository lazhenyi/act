//! Builds trigger-filter facts from the event payload and local git history.
//!
//! The workflow crate stays pure; all filesystem and process access for
//! branch, tag, activity-type, and changed-file filters lives here.
use act_workflow::{RefKind, TriggerContext};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

/// Resolves trigger facts from the event file and git history.
///
/// Missing optional facts remain `None`, allowing the pure matcher to report
/// which filter cannot be evaluated. An explicitly supplied event file that
/// cannot be read or parsed is returned as an actionable error.
///
/// # Errors
///
/// Returns a message when the event file cannot be read or does not contain
/// valid JSON.
pub fn build_trigger_context(
    workdir: &Path,
    event_name: &str,
    event_path: &Path,
) -> Result<TriggerContext, String> {
    let mut context = TriggerContext {
        event_name: event_name.to_owned(),
        ..TriggerContext::default()
    };
    if event_path.as_os_str().is_empty() {
        fill_branch_from_git(&mut context, workdir);
        return Ok(context);
    }
    let text = std::fs::read_to_string(event_path).map_err(|error| {
        format!(
            "failed to read event file `{}` for trigger filters: {error}",
            event_path.display()
        )
    })?;
    let payload = serde_json::from_str::<Value>(&text).map_err(|error| {
        format!(
            "failed to parse event JSON `{}` for trigger filters: {error}",
            event_path.display()
        )
    })?;
    context.event_type = payload
        .get("action")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let raw_ref = if event_name == "pull_request" {
        payload
            .pointer("/pull_request/base/ref")
            .and_then(Value::as_str)
            .map(|name| format!("refs/heads/{name}"))
    } else {
        payload
            .get("ref")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    if let Some(raw_ref) = raw_ref {
        if let Some(name) = raw_ref.strip_prefix("refs/heads/") {
            context.ref_kind = Some(RefKind::Branch);
            context.ref_name = Some(name.to_owned());
        } else if let Some(name) = raw_ref.strip_prefix("refs/tags/") {
            context.ref_kind = Some(RefKind::Tag);
            context.ref_name = Some(name.to_owned());
        } else {
            context.ref_kind = Some(RefKind::Other);
            context.ref_name = Some(raw_ref);
        }
    } else {
        fill_branch_from_git(&mut context, workdir);
    }
    let is_pull_request = event_name == "pull_request";
    let shas = if is_pull_request {
        (
            payload
                .pointer("/pull_request/base/sha")
                .and_then(Value::as_str),
            payload
                .pointer("/pull_request/head/sha")
                .and_then(Value::as_str),
        )
    } else {
        (
            payload.get("before").and_then(Value::as_str),
            payload.get("after").and_then(Value::as_str),
        )
    };
    if let (Some(before), Some(after)) = shas
        && !before.is_empty()
        && !after.is_empty()
        && !before.bytes().all(|byte| byte == b'0')
        && !after.bytes().all(|byte| byte == b'0')
    {
        // Pull request filters compare merge-base-to-head (three-dot), while
        // push filters compare the event's exact before/after commits.
        let revisions = if is_pull_request {
            vec![format!("{before}...{after}")]
        } else {
            vec![before.to_owned(), after.to_owned()]
        };
        if let Some(files) = git_diff(workdir, &revisions) {
            context.changed_files = Some(files);
        }
    }
    Ok(context)
}

fn fill_branch_from_git(context: &mut TriggerContext, workdir: &Path) {
    let output = Command::new("git")
        .arg("-C")
        .arg(workdir)
        .arg("symbolic-ref")
        .arg("--short")
        .arg("HEAD")
        .output();
    if let Ok(output) = output
        && output.status.success()
    {
        let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !name.is_empty() {
            context.ref_kind = Some(RefKind::Branch);
            context.ref_name = Some(name);
        }
    }
}

fn git_diff(workdir: &Path, revisions: &[String]) -> Option<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(workdir)
        .arg("diff")
        .arg("--name-only")
        .args(revisions)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}
