# act

[![CI](https://github.com/lazhenyi/act/actions/workflows/ci.yml/badge.svg)](https://github.com/lazhenyi/act/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/lazhenyi/act)](https://github.com/lazhenyi/act/releases/latest)
[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.100.1-orange.svg)](rust-toolchain.toml)

**Run GitHub Actions workflows locally, written in Rust.**

`act` is a fast, single-binary local runner for GitHub Actions. It reads workflow
definitions from a repository, plans the jobs selected by an event, and runs them
either directly on the host or inside Docker-compatible containers — so you can
debug CI without pushing a commit.

![act terminal demo](docs/assets/demo.svg)

## ✨ Highlights

- ⚡ **Fast and self-contained** — a single Rust binary with no runtime dependencies.
- 🖥️ **Host execution without Docker** — run workflows directly with
  `-P ubuntu-latest=-self-hosted`.
- 🐳 **Container jobs and services** — Docker-compatible runtime with job containers,
  service containers, bind mounts, and workspace handling.
- 🧩 **Actions included** — local, composite, JavaScript, Docker, and remote actions,
  with an action cache and `--local-repository` overrides.
- 🔁 **Reusable workflows** — local and remote `workflow_call` with cycle and depth
  protection.
- 📦 **Built-in artifact & cache services** — artifact (v3/v4) and cache protocol
  servers with local or OpenDAL remote storage (S3, OSS, Azure Blob, GCS,
  WebDAV), direct presigned transfers where supported, and cache lifecycle
  management (quota, retention, orphan cleanup).
- 🔐 **Safe by default** — secret masking, terminal sanitization, and interactive
  secret prompts.
- 🎛️ **Full CLI surface** — 84 flags, `--list` / `--graph` / `--validate` /
  `--bug-report` / `--man-page` / `--watch`, and text, colored, or `--json` output.

## 🚀 Quick start

### 1. Install

Download the package for your platform from the [latest release](https://github.com/lazhenyi/act/releases/latest):

| Platform | Package | Install |
| --- | --- | --- |
| Debian / Ubuntu x86_64 | `act_0.2.91_amd64.deb` | `sudo dpkg -i act_0.2.91_amd64.deb` |
| Debian / Ubuntu arm64 | `act_0.2.91_arm64.deb` | `sudo dpkg -i act_0.2.91_arm64.deb` |
| Fedora / RHEL x86_64 | `act-0.2.91-1.x86_64.rpm` | `sudo rpm -i act-0.2.91-1.x86_64.rpm` |
| Arch Linux x86_64 | `act-0.2.91-1-x86_64.pkg.tar.zst` | `sudo pacman -U act-0.2.91-1-x86_64.pkg.tar.zst` |
| Linux archive / Windows zip | `act-0.2.91-linux-*.tar.gz`, `act-0.2.91-windows-x86_64.zip` | Extract and run `act` |

Every release asset has a matching `.sha256` file, and all assets are listed in
`SHA256SUMS`. Linux packages are published for both `x86_64` and `aarch64`.
macOS builds are currently not part of the release; build from source instead.

Or build from source (Rust 1.100.1, pinned in `rust-toolchain.toml`):

```bash
cargo build --release -p act-cli
```

### 2. Run your first workflow

From the root of a repository that contains `.github/workflows`:

```bash
# Inspect and validate the workflows
act --list
act --graph push
act --validate

# Run a workflow on the host (no container engine required)
act push -P ubuntu-latest=-self-hosted

# Or run in Docker-compatible containers (Docker / Podman)
act push

# Print the option table as JSON
act --list-options
```

On Windows, use `.\target\release\act.exe`. See [docs/cli.md](docs/cli.md) for the
full CLI reference, configuration files, and log formats.

## 🏗️ Architecture

```mermaid
flowchart TB
  CLI[act-cli<br/>CLI & operations] --> RUN[act-runner<br/>execution engine]
  RUN --> EXPR[act-expr<br/>expressions]
  RUN --> WF[act-workflow<br/>models & planner]
  RUN --> CONT[act-container<br/>container runtime]
  RUN --> ACT[act-actions<br/>action resolution]
  RUN --> ART[act-artifacts<br/>artifact & cache servers]
  RUN --> CORE[act-core<br/>config & log events]
  WF --> EXPR
  ART --> CORE
```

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

## 🛠️ Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps
```

Additional verification helpers live in `scripts/`: CLI surface comparison, fixture
differential runs, release packaging, and fixture snapshot refresh. See
[docs/testing.md](docs/testing.md) for prerequisites and conventions, and
[CONTRIBUTING.md](CONTRIBUTING.md) for the contributor workflow.

## 📚 Documentation

- [Documentation index](docs/README.md)
- [Architecture](docs/architecture.md)
- [Scheduler and worker mode](docs/split-mode.md)
- [CLI reference](docs/cli.md)
- [Testing and verification](docs/testing.md)
- [Known limitations](docs/limitations.md)
- [Compatibility fixture status](docs/fixture-status.md)

## 🤝 Contributing

Contributions, bug reports, and feature requests are welcome:

- Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request.
- [Report a bug](https://github.com/lazhenyi/act/issues/new?template=bug_report.yml)
  or [request a feature](https://github.com/lazhenyi/act/issues/new?template=feature_request.yml).
- Report security issues privately as described in [SECURITY.md](SECURITY.md).
- Questions and ideas: open a [GitHub Issue](https://github.com/lazhenyi/act/issues).

If `act` helps your workflow, consider giving the project a ⭐.

## 📄 License

MITNC-1.0 (MIT + NO CLAUDE License). See [LICENSE](LICENSE).
