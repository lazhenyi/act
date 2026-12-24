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
- 🦊 **Gitea and Forgejo workflows** — run Actions-compatible workflows from
  `.gitea/workflows` and `.forgejo/workflows` with `--forge gitea|forgejo`
  (or `--forge auto` to probe `--github-instance`), including platform contexts
  (`gitea.*` / `forgejo.*`), `/api/v1` addresses, token environment variables,
  and `uses: https://host/owner/repo@ref` action references.
- 🔐 **Safe by default** — secret masking, terminal sanitization, and interactive
  secret prompts.
- 🎛️ **Full CLI surface** — 85 flags, `--list` / `--graph` / `--validate` /
  `--bug-report` / `--man-page` / `--watch`, and text, colored, or `--json` output.
- ☁️ **Cloud runners over SSH** — split scheduler/worker mode provisions
  on-demand or pooled instances on Alibaba Cloud ECS, AWS EC2, Google Compute
  Engine, and Tencent Cloud CVM, executes jobs through SSH, and supports
  config-driven `runs-on` mappings, AK/SK credential chains, and reverse tunnels
  for private artifact/cache access.
- 🔀 **Scheduler and worker split mode** — standalone `act-scheduler` and
  `act-worker` binaries coordinate fenced job leases for multi-machine and cloud
  execution over HTTP or SSH.

## 🚀 Quick start

### 1. Install

Download the package for your platform from the [latest release](https://github.com/lazhenyi/act/releases/latest):

| Platform | Package | Install |
| --- | --- | --- |
| Debian / Ubuntu x86_64 | `act_0.3.0_amd64.deb` | `sudo dpkg -i act_0.3.0_amd64.deb` |
| Debian / Ubuntu arm64 | `act_0.3.0_arm64.deb` | `sudo dpkg -i act_0.3.0_arm64.deb` |
| Fedora / RHEL x86_64 | `act-0.3.0-1.x86_64.rpm` | `sudo rpm -i act-0.3.0-1.x86_64.rpm` |
| Arch Linux x86_64 | `act-0.3.0-1-x86_64.pkg.tar.zst` | `sudo pacman -U act-0.3.0-1-x86_64.pkg.tar.zst` |
| Linux archive / Windows zip | `act-0.3.0-linux-*.tar.gz`, `act-0.3.0-windows-x86_64.zip` | Extract and run `act` |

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

`act --version` reports `act version 0.3.0`; the command-line surface tracks the
`act` 0.2.91 compatibility oracle plus additive flags.

## ☁️ Split mode and cloud runners

Build the control plane and execution agents:

```bash
cargo build --release -p act-scheduler -p act-worker
```

`act-scheduler` matches or provisions runners for evaluated `runs-on` labels.
With `--runners-config`, it resolves configuration mappings, provisions
pay-as-you-go cloud instances or manages host pools with liveness checks, and
talks to execution nodes over SSH running `act-worker --stdio`. Built-in cloud
targets are `aliyun.ecs.<region>.<instance-type>`,
`aws.ec2.<region>.<instance-type>`, `google.compute.<zone>.<machine-type>`, and
`tencent.cvm.<region>.<instance-type>`. Credentials resolve from standard
provider environment variables, shared credential files, or instance-role
metadata and never enter logs or persisted scheduler state.

Example `runners.yaml`:

```yaml
version: 1
providers:
  aliyun-cn:
    kind: aliyun
    region: cn-hangzhou
    image: ubuntu_22_04_x64_20G_alibase
    vswitch_id: vsw-xxx
    security_group_id: sg-xxx
    ssh:
      user: root
      public_key: "ssh-ed25519 AAAA..."
runs-on:
  build-linux:
    extends: aliyun-cn
    instance_type: ecs.g6.xlarge
```

```bash
act-scheduler serve \
  --bind 127.0.0.1:8080 \
  --enrollment-token "$ACT_ENROLLMENT_TOKEN" \
  --runners-config runners.yaml
```

See [Scheduler and worker mode](docs/split-mode.md) for HTTP worker setup, host
pools, SSH key and metadata details, reverse tunnels, and current limitations.

## 🏗️ Architecture

```mermaid
flowchart TB
  CLI[act-cli<br/>CLI & operations] --> RUN[act-runner<br/>execution engine]
  SCH[act-scheduler<br/>control plane] --> PROTO[act-protocol<br/>wire types]
  SCH --> CLOUD[act-cloud<br/>cloud targets & providers]
  SCH --> WF[act-workflow<br/>models & planner]
  SCH --> RUN
  SCH --> ART[act-artifacts<br/>artifact & cache servers]
  SCH --> CORE[act-core<br/>config & log events]
  WRK[act-worker<br/>execution agent] --> PROTO
  WRK --> RUN
  WRK --> CONT[act-container<br/>container runtime]
  WRK --> WF
  WRK --> CORE
  CLOUD --> WF
  RUN --> EXPR[act-expr<br/>expressions]
  RUN --> WF
  RUN --> CONT
  RUN --> ACT[act-actions<br/>action resolution]
  RUN --> ART
  RUN --> CORE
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
| `act-protocol` | Versioned JSON wire types shared by scheduler, worker, and stdio SSH transport |
| `act-cloud` | Cloud `runs-on` grammar/config resolution, AK/SK credential adapters, Aliyun/AWS/GCP/Tencent provisioning |
| `act-scheduler` | Split-mode control plane: planning, fenced leases, host pools, cloud orchestration, shared services |
| `act-worker` | Execution agent: HTTP lease loop or `--stdio` SSH transport, workspaces, and log streaming |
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
