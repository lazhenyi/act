//! Builds trigger-filter facts from the event payload and local git history.
//!
//! The workflow crate stays pure; all filesystem and process access for
//! branch, tag, activity-type, and changed-file filters lives here.
use act_workflow::{RefKind, TriggerContext};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

/// Resolves trigger facts without failing the run when some facts are absent.
///
/// Missing facts remain `None`, allowing the pure matcher to report exactly
/// which filter cannot be evaluated instead of treating it as no match.
#[must_use]
pub fn build_trigger_context(
    workdir: &Path,
    event_name: &str,
    event_path: &Path,
) -> TriggerContext {
    let mut context = TriggerContext {
        event_name: event_name.to_owned(),
        ..TriggerContext::default()
    };
    let Ok(text) = std::fs::read_to_string(event_path) else {
        fill_branch_from_git(&mut context, workdir);
        return context;
    };
    let Ok(payload) = serde_json::from_str::<Value>(&text) else {
        fill_branch_from_git(&mut context, workdir);
        return context;
    };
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
    let shas = if event_name == "pull_request" {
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
        && let Some(files) = git_diff(workdir, before, after)
    {
        context.changed_files = Some(files);
    }
    context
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

fn git_diff(workdir: &Path, before: &str, after: &str) -> Option<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(workdir)
        .arg("diff")
        .arg("--name-only")
        .arg(before)
        .arg(after)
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
