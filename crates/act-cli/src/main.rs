//! Composition root for the `act` command-line binary.
//!
//! This crate is the only place where library crates are wired together:
//! loading `.actrc` and environment defaults, parsing arguments with `clap`,
//! and formatting log events as text or `--json`. It presents results and owns
//! no business logic; anything worth asserting in a test belongs in a library
//! crate.
//!
//! Dependencies point inward: `act-cli` may depend on any `act-*` library, and
//! nothing depends on `act-cli`.

mod actrc;
// Formatters are exercised by unit tests now and wired into the run path in
// the logging step.
#[allow(dead_code)]
mod format;
mod options;
mod options_table;
// Workflow loading is exercised by unit tests now and wired into `--list`,
// `--graph`, and execution commands in later steps.
#[allow(dead_code)]
mod workflow_loader;

use std::process::ExitCode;

use clap::error::ErrorKind;

use crate::actrc::load_args;
use crate::options::{
    RuntimeDefaults, build_command, flag_table, get_bool, get_event, list_options_json,
};

/// Workspace version, kept in sync with `[workspace.package]` in the root
/// manifest and the Go reference's `VERSION` file.
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    let defaults = RuntimeDefaults::from_env();
    let command = build_command(&defaults);
    let table = flag_table();
    let merged = load_args(&cli_args, &table);
    for warning in &merged.loaded.warnings {
        eprintln!("{}", actrc::format_warning(warning));
    }
    let argv = std::iter::once("act".to_owned()).chain(merged.loaded.args);
    match command.try_get_matches_from(argv) {
        Ok(matches) => run(&matches, &defaults),
        Err(error) => report_clap_error(error),
    }
}

fn report_clap_error(error: clap::Error) -> ExitCode {
    match error.kind() {
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
            print!("{error}");
            ExitCode::SUCCESS
        }
        _ => {
            eprint!("{error}");
            let code = error.exit_code();
            ExitCode::from(u8::try_from(code).unwrap_or(2))
        }
    }
}

fn run(matches: &clap::ArgMatches, defaults: &RuntimeDefaults) -> ExitCode {
    if get_bool(matches, "version") {
        println!("act version {VERSION}");
        return ExitCode::SUCCESS;
    }
    if get_bool(matches, "list-options") {
        println!("{}", list_options_json(defaults));
        return ExitCode::SUCCESS;
    }
    let event = get_event(matches);
    let requested = requested_operation(matches);
    match requested {
        Some(operation) => eprintln!(
            "act: {operation} is not implemented yet in the Rust port (arguments parsed successfully)"
        ),
        None => match event {
            Some(event) => eprintln!(
                "act: running workflow for event {event:?} is not implemented yet in the Rust port (arguments parsed successfully)"
            ),
            None => eprintln!(
                "act: running workflows is not implemented yet in the Rust port (arguments parsed successfully)"
            ),
        },
    }
    ExitCode::from(1)
}

fn requested_operation(matches: &clap::ArgMatches) -> Option<&'static str> {
    let flags = [
        ("watch", "--watch"),
        ("validate", "--validate"),
        ("list", "--list"),
        ("graph", "--graph"),
        ("bug-report", "--bug-report"),
        ("man-page", "--man-page"),
    ];
    flags
        .iter()
        .find(|(name, _)| get_bool(matches, name))
        .map(|(_, label)| *label)
}
