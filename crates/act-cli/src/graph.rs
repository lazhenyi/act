//! `--graph` ASCII boxes mirroring `cmd/graph.go` and `pkg/common/draw.go`.
//!
//! Mirrors `drawGraph` (`cmd/graph.go:10-38` @9ae6f10) and
//! `Pen.DrawBoxes`/`DrawArrow`/`Drawing.Draw` (`pkg/common/draw.go @9ae6f10`):
//! single-line boxes in SGR color 96, arrows in color 97, vertical bar
//! background 49, and `CLICOLOR=0` replacing both colors with 0. Arrows and
//! boxes are centered against the widest drawing across all stages.

use std::fmt::Write as _;
use std::io::Write;

use act_workflow::planner::Plan;

use crate::error::CliError;

struct Drawing {
    buffer: String,
    width: usize,
}

struct StyleDef {
    corner_tl: &'static str,
    corner_tr: &'static str,
    corner_bl: &'static str,
    corner_br: &'static str,
    line_h: &'static str,
    line_v: &'static str,
}

struct Pen {
    style: &'static StyleDef,
    color: u8,
    bgcolor: u8,
}

const SINGLE_LINE: StyleDef = StyleDef {
    corner_tl: "\u{256d}",
    corner_tr: "\u{256e}",
    corner_bl: "\u{2570}",
    corner_br: "\u{256f}",
    line_h: "\u{2500}",
    line_v: "\u{2502}",
};

const NO_LINE: StyleDef = StyleDef {
    corner_tl: " ",
    corner_tr: " ",
    corner_bl: " ",
    corner_br: " ",
    line_h: " ",
    line_v: " ",
};

impl Pen {
    fn new(style: &'static StyleDef, color: u8, clicolor_disabled: bool) -> Self {
        if clicolor_disabled {
            Self {
                style,
                color: 0,
                bgcolor: 0,
            }
        } else {
            Self {
                style,
                color,
                bgcolor: 49,
            }
        }
    }

    fn draw_top_bars(&self, out: &mut String, labels: &[String]) {
        for label in labels {
            let bar = self.style.line_h.repeat(label.len() + 2);
            let _ = write!(out, " ");
            let _ = write!(out, "\x1b[{};{}m", self.color, self.bgcolor);
            let _ = write!(
                out,
                "{}{}{}",
                self.style.corner_tl, bar, self.style.corner_tr
            );
            let _ = write!(out, "\x1b[0m");
        }
        out.push('\n');
    }

    fn draw_bottom_bars(&self, out: &mut String, labels: &[String]) {
        for label in labels {
            let bar = self.style.line_h.repeat(label.len() + 2);
            let _ = write!(out, " ");
            let _ = write!(out, "\x1b[{};{}m", self.color, self.bgcolor);
            let _ = write!(
                out,
                "{}{}{}",
                self.style.corner_bl, bar, self.style.corner_br
            );
            let _ = write!(out, "\x1b[0m");
        }
        out.push('\n');
    }

    fn draw_labels(&self, out: &mut String, labels: &[String]) {
        for label in labels {
            let _ = write!(out, " ");
            let _ = write!(out, "\x1b[{};{}m", self.color, self.bgcolor);
            let _ = write!(out, "{} {} {}", self.style.line_v, label, self.style.line_v);
            let _ = write!(out, "\x1b[0m");
        }
        out.push('\n');
    }

    fn draw_arrow(&self) -> Drawing {
        let mut buffer = String::new();
        let _ = write!(buffer, "\x1b[{}m", self.color);
        buffer.push('\u{2b07}');
        let _ = write!(buffer, "\x1b[0m");
        Drawing { buffer, width: 1 }
    }

    fn draw_boxes(&self, labels: &[String]) -> Drawing {
        let width = labels.iter().map(|label| label.len() + 5).sum();
        let mut buffer = String::new();
        self.draw_top_bars(&mut buffer, labels);
        self.draw_labels(&mut buffer, labels);
        self.draw_bottom_bars(&mut buffer, labels);
        Drawing { buffer, width }
    }
}

impl Drawing {
    fn draw(&self, out: &mut String, center_on_width: usize) {
        let padding = center_on_width.saturating_sub(self.width) / 2;
        let spaces = " ".repeat(padding);
        for line in self.buffer.split('\n') {
            if !line.is_empty() {
                out.push_str(&spaces);
                out.push_str(line);
                out.push('\n');
            }
        }
    }
}

/// Renders the dependency graph exactly as Go's `drawGraph` does.
///
/// `clicolor_disabled` corresponds to `os.Getenv("CLICOLOR") == "0"` at
/// `NewPen` time; colors become `0;0` and arrows become `\x1b[0m`.
pub(crate) fn render_graph(plan: &Plan, clicolor_disabled: bool) -> String {
    let job_pen = Pen::new(&SINGLE_LINE, 96, clicolor_disabled);
    let arrow_pen = Pen::new(&NO_LINE, 97, clicolor_disabled);
    let mut drawings = Vec::new();
    for (index, stage) in plan.stages.iter().enumerate() {
        if index > 0 {
            drawings.push(arrow_pen.draw_arrow());
        }
        let ids: Vec<String> = stage.runs.iter().map(|run| run.name()).collect();
        drawings.push(job_pen.draw_boxes(&ids));
    }
    let max_width = drawings
        .iter()
        .map(|drawing| drawing.width)
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for drawing in &drawings {
        drawing.draw(&mut out, max_width);
    }
    out
}

/// Prints the `--graph` drawing to stdout.
///
/// # Errors
///
/// Returns [`CliError::Message`] when writing to stdout fails.
pub(crate) fn draw_graph(plan: &Plan) -> Result<(), CliError> {
    let clicolor_disabled = std::env::var("CLICOLOR").is_ok_and(|value| value == "0");
    let rendered = render_graph(plan, clicolor_disabled);
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(rendered.as_bytes())
        .map_err(|error| CliError::message(error.to_string()))
}

#[cfg(test)]
mod tests {
    use act_workflow::{WorkflowPlanner, parse_workflow};

    use super::render_graph;

    fn plan() -> act_workflow::Plan {
        let mut workflow = parse_workflow(
            "name: CI\non: push\njobs:\n  build:\n    name: Build\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  test:\n    runs-on: ubuntu-latest\n    needs: build\n    steps:\n      - run: echo\n",
            false,
        )
        .expect("workflow");
        workflow.file = "wf1.yml".to_owned();
        workflow.name = "CI".to_owned();
        let planner = WorkflowPlanner::new(vec![workflow]);
        planner.plan_event("push").0
    }

    #[test]
    fn draws_go_boxes_and_centered_arrow_with_color() {
        let rendered = render_graph(&plan(), false);
        assert_eq!(
            rendered,
            " \x1b[96;49m╭───────╮\x1b[0m\n \x1b[96;49m│ Build │\x1b[0m\n \x1b[96;49m╰───────╯\x1b[0m\n    \x1b[97m⬇\x1b[0m\n \x1b[96;49m╭──────╮\x1b[0m\n \x1b[96;49m│ test │\x1b[0m\n \x1b[96;49m╰──────╯\x1b[0m\n"
        );
    }

    #[test]
    fn clicolor_zero_matches_go_zero_color_codes() {
        let rendered = render_graph(&plan(), true);
        assert!(rendered.starts_with(" \x1b[0;0m╭───────╮\x1b[0m\n"));
        assert!(rendered.contains("    \x1b[0m⬇\x1b[0m\n"));
    }
}
