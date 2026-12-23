//! `--list` table output mirroring `cmd/list.go:printList`.
//!
//! Mirrors `cmd/list.go:11-107` @9ae6f10: columns are left-aligned with
//! two-space separators on all widths except `Events`, widths are computed
//! from byte lengths exactly like Go's `len`, and duplicate job IDs print the
//! Go warning line after the table.

use std::io::Write;

use act_workflow::planner::Plan;

use crate::error::CliError;

struct Row {
    job_id: String,
    job_name: String,
    stage: String,
    wf_name: String,
    wf_file: String,
    events: String,
}

fn width(text: &str, minimum: usize) -> usize {
    text.len().max(minimum)
}

fn left(text: &str, width: usize) -> String {
    let padding = width.saturating_sub(text.chars().count());
    format!("{text}{}", " ".repeat(padding))
}

/// Renders the lib/plan table exactly as Go's `printList` does.
pub(crate) fn render_list(plan: &Plan) -> String {
    let mut job_id_width = "Job ID".len();
    let mut job_name_width = "Job name".len();
    let mut stage_width = "Stage".len();
    let mut wf_name_width = "Workflow name".len();
    let mut wf_file_width = "Workflow file".len();
    let mut events_width = "Events".len();

    let mut rows = Vec::new();
    let mut seen_jobs = std::collections::BTreeSet::new();
    let mut duplicate_job_ids = false;
    for (index, stage) in plan.stages.iter().enumerate() {
        for run in &stage.runs {
            let job_id = run.job_id.clone();
            let job_name = run.name();
            let event_list = run.workflow.on().join(",");
            let row = Row {
                job_id: job_id.clone(),
                job_name: job_name.clone(),
                stage: index.to_string(),
                wf_name: run.workflow.name.clone(),
                wf_file: run.workflow.file.clone(),
                events: event_list,
            };
            if !seen_jobs.insert(job_id) {
                duplicate_job_ids = true;
            }
            job_id_width = width(&row.job_id, job_id_width);
            job_name_width = width(&row.job_name, job_name_width);
            stage_width = width(&row.stage, stage_width);
            wf_name_width = width(&row.wf_name, wf_name_width);
            wf_file_width = width(&row.wf_file, wf_file_width);
            events_width = width(&row.events, events_width);
            rows.push(row);
        }
    }

    job_id_width += 2;
    job_name_width += 2;
    stage_width += 2;
    wf_name_width += 2;
    wf_file_width += 2;

    let format_row = |row: &Row| {
        format!(
            "{}{}{}{}{}{}\n",
            left(&row.stage, stage_width),
            left(&row.job_id, job_id_width),
            left(&row.job_name, job_name_width),
            left(&row.wf_name, wf_name_width),
            left(&row.wf_file, wf_file_width),
            left(&row.events, events_width),
        )
    };

    let header = Row {
        job_id: "Job ID".to_owned(),
        job_name: "Job name".to_owned(),
        stage: "Stage".to_owned(),
        wf_name: "Workflow name".to_owned(),
        wf_file: "Workflow file".to_owned(),
        events: "Events".to_owned(),
    };
    let mut out = format_row(&header);
    for row in &rows {
        out.push_str(&format_row(row));
    }
    if duplicate_job_ids {
        out.push_str(
            "\nDetected multiple jobs with the same job name, use `-W` to specify the path to the specific workflow.\n",
        );
    }
    out
}

/// Prints the `--list` table to stdout.
///
/// # Errors
///
/// Returns [`CliError::Message`] when writing to stdout fails.
pub(crate) fn print_list(plan: &Plan) -> Result<(), CliError> {
    let rendered = render_list(plan);
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(rendered.as_bytes())
        .map_err(|error| CliError::message(error.to_string()))
}

#[cfg(test)]
mod tests {
    use act_workflow::{WorkflowPlanner, parse_workflow};

    use super::render_list;

    fn planner_from(yaml: &str, file: &str, name: &str) -> WorkflowPlanner {
        let mut workflow = parse_workflow(yaml, false).expect("workflow");
        workflow.file = file.to_owned();
        workflow.name = name.to_owned();
        WorkflowPlanner::new(vec![workflow])
    }

    #[test]
    fn renders_go_table_columns_widths_and_duplicate_warning() {
        let wf1 = "name: CI\non: [push, pull_request]\njobs:\n  build:\n    name: Build\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n  test:\n    runs-on: ubuntu-latest\n    needs: build\n    steps:\n      - run: echo test\n";
        let wf2 = "on: schedule\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo dup\n";
        let workspace = planner_from(wf1, "wf1.yml", "CI");
        let _ = wf2;
        let (plan, error) = workspace.plan_all();
        assert!(error.is_none());
        let rendered = render_list(&plan);
        assert_eq!(
            rendered,
            "Stage  Job ID  Job name  Workflow name  Workflow file  Events           \n0      build   Build     CI             wf1.yml        push,pull_request\n1      test    test      CI             wf1.yml        push,pull_request\n"
        );

        // Duplicate across workflows.
        let wf_a = {
            let mut w = parse_workflow(wf1, false).expect("wf1");
            w.file = "wf1.yml".to_owned();
            w.name = "CI".to_owned();
            w
        };
        let wf_b = {
            let mut w = parse_workflow(
                "on: schedule\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n",
                false,
            )
            .expect("wf2");
            w.file = "wf2.yaml".to_owned();
            w.name = "wf2.yaml".to_owned();
            w
        };
        let planner = WorkflowPlanner::new(vec![wf_a, wf_b]);
        let (plan, _) = planner.plan_all();
        let rendered = render_list(&plan);
        assert!(rendered.ends_with(
            "\nDetected multiple jobs with the same job name, use `-W` to specify the path to the specific workflow.\n"
        ));
        assert!(rendered.contains("schedule         \n"));
    }
}
