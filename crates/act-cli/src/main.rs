//! Composition root for the `act` command-line binary.
//!
//! This crate is the only place where library crates are wired together:
//! parsing arguments with `clap`, loading `.actrc` and environment defaults,
//! prompting the user interactively, assembling the immutable configuration,
//! and formatting log events as text or `--json`. It presents results and owns
//! no business logic; anything worth asserting in a test belongs in a library
//! crate.
//!
//! Dependencies point inward: `act-cli` may depend on any `act-*` library, and
//! nothing depends on `act-cli`.

use std::process::ExitCode;

/// Workspace version, kept in sync with `[workspace.package]` in the root
/// manifest and the Go reference's `VERSION` file.
const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
Usage: act [OPTIONS] [EVENT] [WORKFLOW]

Run GitHub Actions workflows locally.

Options:
  --version    Print version information and exit
  --help       Print this help message and exit";

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("--version") => {
            println!("act version {VERSION}");
            ExitCode::SUCCESS
        }
        Some("--help" | "-h") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
