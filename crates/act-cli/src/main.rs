//! Composition root for the `act` command-line binary.
//!
//! This crate is the only place where library crates are wired together:
//! loading `.actrc` and environment defaults, parsing arguments with `clap`,
//! implementing the `--list`/`--graph`/`--validate`/`--watch`/`--bug-report`/
//! `--man-page` operations, loading project files, and formatting log events
//! as text or `--json`. It presents results and owns no business logic;
//! anything worth asserting in a test belongs in a library crate.
//!
//! Dependencies point inward: `act-cli` may depend on any `act-*` library, and
//! nothing depends on `act-cli`.

mod actrc;
mod bug_report;
mod error;
mod forge;
mod format;
mod graph;
mod list;
mod logging;
mod man_page;
mod notices;
mod options;
mod options_table;
mod project_files;
mod run;
mod secrets;
mod storage_options;
mod trigger_context;
mod watch;
mod workflow_loader;

use std::io::Write;
use std::process::ExitCode;

use clap::error::ErrorKind;

use crate::actrc::load_args;
use crate::error::CliError;
use crate::logging::RootLogger;
use crate::notices::NoticeLoader;
use crate::options::{RuntimeDefaults, build_command, flag_table, get_bool, list_options_json};

/// Workspace version, kept in sync with `[workspace.package]` in the root
/// manifest.
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    let defaults = RuntimeDefaults::from_env();
    let command = build_command(&defaults);
    let table = flag_table();
    let merged = load_args(&cli_args, &table);
    let actrc_logger = RootLogger::new(false, false);
    for warning in &merged.loaded.warnings {
        actrc_logger.warn(actrc::format_warning(warning));
    }
    let argv = std::iter::once("act".to_owned()).chain(merged.loaded.args);
    match command.try_get_matches_from(argv) {
        Ok(matches) => run_command(&matches, &defaults),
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

fn run_command(matches: &clap::ArgMatches, defaults: &RuntimeDefaults) -> ExitCode {
    if get_bool(matches, "version") {
        println!("act version {VERSION}");
        return ExitCode::SUCCESS;
    }
    let json = get_bool(matches, "json");
    let verbose = get_bool(matches, "verbose");
    let logger = RootLogger::new(json, verbose);

    if get_bool(matches, "list-options") {
        println!("{}", list_options_json(defaults));
        return ExitCode::SUCCESS;
    }
    let notices = NoticeLoader::start();
    let result = if get_bool(matches, "bug-report") {
        bug_report::run_bug_report()
    } else if get_bool(matches, "man-page") {
        man_page::generate_man_page(defaults).and_then(|page| {
            std::io::stdout()
                .lock()
                .write_all(page.as_bytes())
                .map_err(|error| CliError::message(error.to_string()))
        })
    } else {
        run::execute(matches, defaults, &logger)
    };
    match result {
        Ok(()) => {
            notices.display(false, json, &logger);
            ExitCode::SUCCESS
        }
        Err(CliError::Message(message)) => {
            eprintln!("Error: {message}");
            ExitCode::from(1)
        }
        Err(CliError::Exit1) => ExitCode::from(1),
    }
}
