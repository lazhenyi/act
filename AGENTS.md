# AGENTS.md

Instructions for every agent working in this repository. Read this file before
changing code, scripts, fixtures, or documentation.

## Project overview

- This repository is a Rust implementation of a local GitHub Actions runner, exposing
  the `act` binary. Release version `0.3.0` implements the `act` 0.2.91 CLI
  surface plus additive remote-storage, forge, and cache-lifecycle flags (85 flags total), the
  `--list`/`--graph`/`--validate`/`--bug-report`/`--man-page`/`--watch` operations,
  project-file configuration, host and container execution, actions, reusable
  workflows, and artifact/cache services.
- The workspace package version and `act --version` must both report `0.3.0`.
  - The single source of truth is `[workspace.package] version` in the root
    `Cargo.toml`; every crate uses `version.workspace = true`.
  - `crates/act-cli/src/main.rs` defines `const VERSION: &str = env!("CARGO_PKG_VERSION")`
    and prints `act version <VERSION>`.
  - Update the version in the manifest (and any fixtures/assertions that pin the
    printed version) together; never hard-code a second independent version string.

## Architecture

### Crates and dependency direction

Dependencies flow in a single direction and must never form a cycle:

```
act-cli  ──>  act-runner
                 │
     ┌───────────┼───────────┬────────────┬─────────────┐
     v           v           v            v             v
 act-expr  act-workflow  act-container  act-actions  act-artifacts
     ^           │                                        │
     └───────────┘                                        v
                                                       act-core

act-cloud     ──> act-workflow
act-scheduler ──> act-cloud, act-runner, act-workflow, act-artifacts, act-core, act-protocol
act-worker    ──> act-runner, act-container, act-core, act-workflow, act-protocol
```

| Crate | Kind | Responsibility | Internal dependencies |
| --- | --- | --- | --- |
| `act-core` | lib | Error types, configuration model, structured log events and `EventSink`, path helpers, masking, terminal sanitization, tool discovery | none |
| `act-expr` | lib | Pure `${{ }}` expression engine (no I/O) | none |
| `act-workflow` | lib | Workflow/action models, YAML parsing, schema validation, planner, `workflow_pattern` | `act-expr` |
| `act-container` | lib | `ContainerRuntime` port, `bollard` adapter, socket discovery, options parsing/policy, image/auth helpers, archive utilities, domain types | none |
| `act-actions` | lib | Local/remote action resolution, git fetching, action cache, local repository overrides | none |
| `act-artifacts` | lib | Artifact (v3/v4) and cache service protocol, `axum` server, persistence, token signing | `act-core` |
| `act-cloud` | lib | Cloud `runs-on` grammar/config resolution, AK/SK credential adapters, Aliyun/AWS/GCP/Tencent provisioning | `act-workflow` |
| `act-protocol` | lib | Versioned scheduler/worker wire types (`JobSpec`, leases, log batches, run status); pure serde data | none |
| `act-runner` | lib | Execution engine: contexts, expressions, jobs, steps, workflow commands, post steps, host/container environments, services, reusable workflows | `act-core`, `act-expr`, `act-workflow`, `act-container`, `act-actions`, `act-artifacts` |
| `act-scheduler` | lib + bin | Split-mode control plane: planning, run/job state, worker registry, leases, masked logs, artifact/cache hosting, cloud instance lifecycle | `act-protocol`, `act-cloud`, `act-workflow`, `act-runner`, `act-artifacts`, `act-core` |
| `act-worker` | lib + bin | Split-mode worker: registration, lease loop, workspace setup, single-job execution, log streaming | `act-protocol`, `act-runner`, `act-container`, `act-core`, `act-workflow` |
| `act-cli` | bin | Composition root (`clap`, `.actrc`/env, project files, prompts, operations, log formatting) | `act-core`, `act-workflow`, `act-container`, `act-artifacts`, `act-runner` |

Rules:

- Pure logic (expression evaluation, workflow parsing and planning) is separate from
  I/O. `act-expr` and `act-workflow` perform no filesystem, network, process, or clock
  access and must not depend on `tokio`; inputs are passed in explicitly.
- Do not build a chain of nested executor objects. Concurrency in `act-runner` is
  expressed with async/await, `tokio::task::JoinSet`, `Semaphore`, and
  `CancellationToken`.
- Use a trait only at a real seam where implementations are swapped (for example
  `ContainerRuntime`, `EventSink`, `ConfigFs`, `HashFilesSource`). Closed sets of
  alternatives are enums, not traits.
- Express invariants with newtypes rather than comments or runtime re-validation
  (`Expression`, `Platform`, `Shell`, `MaskedString`, `ActionRef`, and similar).
- Library crates define their own error enums with `thiserror` and implement
  `std::error::Error`. `anyhow` is allowed only in `act-cli` and in tests.
- The runner emits structured `LogEvent`s through an `EventSink`; it never formats
  user-facing text. `act-cli` is the only place that renders text or JSON output.
- Configuration is immutable once assembled (`Arc<Config>`). No global mutable state,
  no `lazy_static`/`OnceLock` singletons.
- Keep public APIs minimal: expose only what another crate actually needs; default to
  private and `pub(crate)`.
- The workspace forbids undocumented `unsafe` (`clippy::undocumented_unsafe_blocks =
  "deny"`). Prefer safe code; any `unsafe` block needs a `// SAFETY:` comment proving
  its preconditions.

## Quality gates

Run all gates from the repository root before every commit; all must pass with zero
warnings:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\compare-cli-surface.ps1
```

- Use `pwsh -File` instead of `powershell.exe -File` where PowerShell 7 is installed.
- `rust-toolchain.toml` pins Rust `1.100.1` with `rustfmt` and `clippy`.
- Commit `Cargo.lock`; this workspace contains a binary.
- Workspace lints (root `Cargo.toml`): `rust.missing_docs = "warn"`,
  `rustdoc.broken_intra_doc_links = "deny"`, `clippy.missing_errors_doc = "warn"`,
  `clippy.missing_panics_doc = "warn"`,
  `clippy.undocumented_unsafe_blocks = "deny"`.

Additional verification helpers under `scripts/`:

- `scripts/compare-cli-surface.ps1` checks `--version`, the shared
  `--list-options` schema entries, `--help`, and invalid-flag exit codes against a
  locally prepared compatibility baseline binary and captured version baseline
  (local baseline files are ignored by git). Additive storage/lifecycle flags are
  validated for help coverage but are not compared against the 0.2.91 oracle.
- `scripts/sync-fixtures.ps1` refreshes the read-only compatibility fixtures under
  `tests/fixtures/`.
- `scripts/fixture-differential.sh` / `scripts/fixture_differential.py` and
  `scripts/fixture-differential-windows.ps1` run the fixture differential harness.
- `scripts/package-release.ps1` / `scripts/package-release.sh` build release archives
  and verify the packaged binary's CLI surface.

## Commenting standards

These rules apply to every Rust file in the workspace and are checked during review.

### Language and purpose

- Comments are written in English.
- Code says **How**; comments say **Why**. A comment states something the code
  cannot: intent, contract, invariant, hazard, or provenance.
- A comment is a contract, not narration. If a comment only restates what the next
  line does, delete it and improve the code instead.
- A stale comment is worse than no comment. When a change alters behavior,
  signatures, or error conditions, update every affected comment in the same
  commit.

### Public API documentation

- Every `pub` item has rustdoc (`///`), enforced by `missing_docs`.
- The first sentence is a standalone summary sentence ending with a period.
- Include `# Errors` when the function returns `Result`; include `# Panics` when it
  can panic (and on trait methods that may panic); include `# Safety` on every
  `unsafe fn`, stating exactly what the caller must uphold.
- `# Examples` only for error-prone or non-obvious APIs, and always as a minimal
  compilable example.
- Do not repeat information the type system already expresses (constraints already
  encoded in types or lifetimes).
- Module and crate headers use `//!` to state responsibility boundaries, usage
  constraints, and architectural position in the workspace. No author, date, or
  change history.

### Five high-value comment categories

Use comments for these, and expect them in review:

1. **Intent** — non-obvious trade-offs and rejected alternatives; why this design and
   not the obvious one.
2. **Contract** — what callers may rely on, preconditions, postconditions, ordering,
   and side effects that types do not capture.
3. **Constraints and invariants** — what must stay true across the module or data
   structure, and what breaks if it does not.
4. **Hazards** — `// SAFETY:` is used only on `unsafe` blocks and states why every
   safety precondition holds. External hazards and environment assumptions use
   `WARNING:` or `NOTE:`.
5. **Provenance** — magic numbers, regexes, and GitHub Actions rules cite their
   source (a specification link or the relevant GitHub Actions documentation).

### Prefer code over comments

Before writing a comment, try code: rename a confusing identifier, extract a
well-named function, introduce a newtype or enum to make illegal states
unrepresentable, use `debug_assert!` for internal invariants, or add a test to pin
behavior. If the structure can express it, do not write a comment.

### Marker comments

- `TODO(owner, #issue): what to do + why it is not done now` — owner and issue are
  mandatory. Ownerless `TODO`s are forbidden.
- `FIXME: ...` marks a known defect; link the issue when one exists.
- `HACK: ...` marks a temporary workaround and states when to remove it.
- Never leave commented-out code, disabled tests, or dead branches behind.

### Forbidden

- Narration that restates the code.
- Commented-out code.
- Decorative banners (`// =====`, box frames, ASCII art).
- Journal-style comments (author, date, change history).
- Emotional or exclamatory wording.
- Over-commenting obvious code.
- Using comments to excuse a bad name or a confusing structure.

### Section dividers

Separate large sections inside a module with a blank line and a short heading:

```rust
// --- Parsing ---
```

### Self-check before committing

For every comment you add or touch, confirm:

1. Does it say something the code does not already say?
2. Is it still true of the current code?
3. Does every public API item have documentation, with `# Errors` / `# Panics` /
   `# Safety` where applicable?
4. Are non-obvious trade-offs, magic numbers, regexes, and algorithms explained with
   intent or provenance?
5. Are invariants and hazards explicit (`// SAFETY:` only on `unsafe` blocks)?
6. Could this comment be replaced by better code or a test?
7. Is there commented-out code, a stale banner, or a stale journal comment to
   remove?
8. Does every `TODO` have an owner and an issue?
9. Are language, tone, and punctuation consistent (English, declarative, complete
   sentences)?

## Testing and fixtures

- Unit tests belong beside the code (`#[cfg(test)]`); integration tests live in
  `crates/<crate>/tests/`.
- `tests/fixtures/` contains read-only compatibility snapshots. Refresh them with
  `scripts/sync-fixtures.ps1`; never edit them by hand.
- `tests/fixtures/README.md` records the snapshot layout, sync script, and exclusion
  rules.
- Test fixtures must stay synthetic. Never write secrets, tokens, passwords, or
  credentials into the repository, fixtures, scripts, or logs.
- Tests must not depend on a real user home, the network, fixed ports, or the host
  timezone; use temporary directories, ephemeral ports, and injected clocks or
  environments.
- Do not add `#[ignore]` to hide failing or environment-dependent tests. Make tests
  deterministic or document the prerequisite explicitly.
- Golden tests compare against checked-in fixtures or locally produced compatibility
  baselines rather than hard-coded guesses.
- End-to-end scripts under `crates/act-runner/tests/fixtures/` and
  `docs/fixtures/s13/` require a Linux/WSL environment with a Podman socket and
  cached images; they clean temporary homes and test resources on exit.
- Release packaging verification uses `scripts/package-release.ps1` (Windows) and
  `scripts/package-release.sh` (Linux/macOS); both verify `--version`, `--help`, and
  `--list-options` before creating archives and checksums.
