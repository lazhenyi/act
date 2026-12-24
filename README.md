# act

[![CI](https://github.com/lazhenyi/act/actions/workflows/ci.yml/badge.svg)](https://github.com/lazhenyi/act/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/lazhenyi/act)](https://github.com/lazhenyi/act/releases/latest)
[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.100.1-orange.svg)](rust-toolchain.toml)

`act` is a Rust implementation of a local GitHub Actions runner. It reads workflow
definitions from a repository, plans the jobs selected by an event, and runs steps
either directly on the host or inside Docker-compatible containers.

The project tracks the `act` 0.2.91 command-line surface: 68 flags, the
`--list`/`--graph`/`--validate`/`--bug-report`/`--man-page`/`--watch` modes, and
text or JSON log output.

## Features

- Host and container job execution, including job containers and service containers.
- Workflow planning with events, `needs`, matrices, and include/exclude rules.
- Local, composite, JavaScript, Docker, and remote actions, with a local action cache
  and `--local-repository` overrides.
- Local and remote reusable workflows with cycle and depth protection.
- Built-in artifact (v3 and v4) and cache services for jobs.
- `.actrc`, `.env`, `.input`, `.secrets`, and `.vars` configuration loading,
  interactive secret prompts, terminal sanitization, and secret masking.
- Text, colored, and `--json` log formats, plus dry runs, reuse, and watch mode.

## Quick start

Requirements: the Rust toolchain pinned in `rust-toolchain.toml` (Rust 1.100.1 with
`rustfmt` and `clippy`). Container jobs require a Docker-compatible daemon; host jobs
do not.

```bash
# Build the CLI
cargo build -p act-cli

# Run a workflow on the host (no container engine required)
./target/debug/act push -P ubuntu-latest=-self-hosted

# Inspect and validate workflows
./target/debug/act --list
./target/debug/act --graph push
./target/debug/act --validate

# Print the option table as JSON
./target/debug/act --list-options
```

On Windows, use `.\target\debug\act.exe`. See [docs/cli.md](docs/cli.md) for the full
CLI reference.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps
```

Additional verification helpers live in `scripts/`: CLI surface comparison, fixture
differential runs, release packaging, and fixture snapshot refresh. See
[docs/testing.md](docs/testing.md) for prerequisites and conventions.

## Workspace layout

| Crate | Responsibility |
| --- | --- |
| `act-core` | Shared error/configuration/logging vocabulary, masking, sanitization, paths |
| `act-expr` | Pure `${{ }}` expression lexer, parser, and evaluator |
| `act-workflow` | Workflow/action YAML models, schema validation, planner, trigger patterns |
| `act-container` | `ContainerRuntime` port, Docker-compatible adapter, socket/image/option logic |
| `act-actions` | Action reference resolution, git fetching, and the action cache |
| `act-runner` | Job/step execution engine, contexts, host and container setups, services |
| `act-artifacts` | Artifact (v3/v4) and cache protocol servers with on-disk persistence |
| `act-cli` | Binary composition root: flags, configuration loading, operations, log rendering |

Dependencies flow inward without cycles: `act-cli` depends on `act-runner` and the
library crates it wires together; `act-runner` depends on the other library crates;
pure crates sit below. See [docs/architecture.md](docs/architecture.md) for the
dependency graph and data flow.

## Documentation

- [Documentation index](docs/README.md)
- [Architecture](docs/architecture.md)
- [CLI reference](docs/cli.md)
- [Testing and verification](docs/testing.md)
- [Known limitations](docs/limitations.md)
- [Compatibility fixture status](docs/fixture-status.md)

## License

MITNC-1.0 (MIT + NO CLAUDE License). See [LICENSE](LICENSE).
