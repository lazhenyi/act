# AGENTS.md

Instructions for every agent working in this repository. Read this file before
changing code, scripts, fixtures, or documentation.

## Project overview

- This repository is a Rust rewrite of [nektos/act](https://github.com/nektos/act),
  a CLI that runs GitHub Actions workflows locally.
- The Go reference repository lives at `C:\Users\ZhenYi\Documents\Code\act` at
  commit `9ae6f10` (full hash `9ae6f10002ba61c3af7112d2a2df1458e22d872a`).
  It is a **read-only behavior specification and oracle**: never edit it, never
  commit to it, never change its working tree.
- The version we are reproducing is `0.2.91` (the Go repository's `VERSION`
  file at that commit). The workspace package version and the `act` binary's
  `--version` output must agree with it.
- Behavior questions are answered by reading the Go source, by running the
  built Go oracle (`.oracle/act-go-windows-amd64.exe` on Windows,
  `.oracle/act-go-linux-amd64` under WSL), and by the captured fixtures under
  `tests/fixtures/go/`. When Go and a guess disagree, Go wins.

## Architecture

### Crates and dependency direction

Dependencies flow in a single direction only, `act-core` ←
`act-expr`/`act-workflow`/`act-container`/`act-actions`/`act-artifacts` ←
`act-runner` ← `act-cli`, and must never form a cycle:

```
act-cli  ──>  act-runner
                 │
     ┌───────────┼───────────┬────────────┬─────────────┐
     v           v           v            v             v
 act-expr  act-workflow  act-container  act-actions  act-artifacts
     │           │           │            │             │
     └───────────┴───────────┴────────────┴─────────────┘
                             v
                         act-core
```

| Crate | Kind | Responsibility | Allowed internal dependencies |
| --- | --- | --- | --- |
| `act-core` | lib | Error types, configuration model, structured log events and `EventSink`, path helpers, masking, tool discovery | none |
| `act-expr` | lib | Pure `${{ }}` expression engine (no I/O) | `act-core` |
| `act-workflow` | lib | Workflow/action models, schema validation, planner, `workflowpattern` | `act-core` |
| `act-container` | lib | `ContainerRuntime` port, `bollard` adapter, host execution environment | `act-core` |
| `act-actions` | lib | Local/remote action resolution, `gix` fetching, action cache | `act-core` |
| `act-runner` | lib | Execution engine: contexts, jobs, steps, workflow commands, post steps | `act-core`, `act-expr`, `act-workflow`, `act-container`, `act-actions`, `act-artifacts` |
| `act-artifacts` | lib | Artifact/cache service protocol, `axum` server, persistence | `act-core` |
| `act-cli` | bin | Composition root (`clap`, `.actrc`/env, prompts, log formatting) | any library crate |

Rules:

- Pure logic (expression evaluation, workflow parsing and planning) is separate
  from I/O. `act-expr` and `act-workflow` perform no filesystem, network,
  process, or clock access; inputs are passed in explicitly.
- Do not port the Go `Executor` chain. Concurrency in `act-runner` is expressed
  with async/await, `tokio::task::JoinSet`, and `CancellationToken`.
- Use a trait only at a real seam where implementations are swapped (for
  example `ContainerRuntime`, `EventSink`, `Clock`). Closed sets of
  alternatives are enums, not traits.
- Express invariants with newtypes rather than comments or runtime
  re-validation (`Expression`, `Platform`, `Shell`, `MaskedString`, `ActionRef`,
  and similar).
- Library crates define their own error enums with `thiserror` and implement
  `std::error::Error`. `anyhow` is allowed only in `act-cli` and in tests.
- The runner emits structured `LogEvent`s through an `EventSink`; it never
  formats user-facing text. `act-cli` is the only place that renders text or
  `--json` output.
- Configuration is immutable once assembled (`Arc<Config>`). No global mutable
  state, no `lazy_static`/`OnceLock` singletons.
- Keep public APIs minimal: expose only what another crate actually needs;
  default to private and `pub(crate)`.
- The workspace forbids undocumented `unsafe` (`clippy::undocumented_unsafe_blocks
  = "deny"`). Prefer safe code; any `unsafe` block needs a `// SAFETY:` comment
  proving its preconditions.

## Quality gates

Run all three gates from the repository root before every commit; all must
pass with zero warnings:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

Additional checks used by verification:

```powershell
cargo build -p act-cli
.\target\debug\act.exe --version
powershell -File .\scripts\sync-fixtures.ps1        # pwsh -File ... where PowerShell 7 is installed
powershell -File .\scripts\build-oracle.ps1
```

- `rust-toolchain.toml` pins Rust `1.100.1` with `rustfmt` and `clippy`.
- Commit `Cargo.lock`; this workspace contains a binary.
- Workspace lints (root `Cargo.toml`): `rust.missing_docs = "warn"`,
  `rustdoc.broken_intra_doc_links = "deny"`, `clippy.missing_errors_doc =
  "warn"`, `clippy.missing_panics_doc = "warn"`,
  `clippy.undocumented_unsafe_blocks = "deny"`.

## Commenting standards

These rules apply to every Rust file in the workspace and are checked during
review.

### Language and purpose

- Comments are written in English.
- Code says **How**; comments say **Why**. A comment states something the code
  cannot: intent, contract, invariant, hazard, or provenance.
- A comment is a contract, not narration. If a comment only restates what the
  next line does, delete it and improve the code instead.
- A stale comment is worse than no comment. When a change alters behavior,
  signatures, or error conditions, update every affected comment in the same
  commit.

### Public API documentation

- Every `pub` item has rustdoc (`///`), enforced by `missing_docs`.
- The first sentence is a standalone summary sentence ending with a period.
- Include `# Errors` when the function returns `Result`; include `# Panics`
  when it can panic (and on trait methods that may panic); include `# Safety`
  on every `unsafe fn`, stating exactly what the caller must uphold.
- `# Examples` only for error-prone or non-obvious APIs, and always as a
  minimal compilable example.
- Do not repeat information the type system already expresses (constraints
  already encoded in types or lifetimes).
- Module and crate headers use `//!` to state responsibility boundaries, usage
  constraints, and architectural position in the workspace. No author, date,
  or change history.

### Five high-value comment categories

Use comments for these, and expect them in review:

1. **Intent** — non-obvious trade-offs and rejected alternatives; why this
   design and not the obvious one.
2. **Contract** — what callers may rely on, preconditions, postconditions,
   ordering, and side effects that types do not capture.
3. **Constraints and invariants** — what must stay true across the module or
   data structure, and what breaks if it does not.
4. **Hazards** — `// SAFETY:` is used only on `unsafe` blocks and states why
   every safety precondition holds. External hazards and environment
   assumptions use `WARNING:` or `NOTE:`.
5. **Provenance** — magic numbers, regexes, and GitHub Actions rules cite
   their source (a specification link or a Go reference location).

### Porting provenance

- At every key semantic port, annotate the upstream source with the format:

  ```rust
  // Mirrors pkg/runner/run_context.go:123 @9ae6f10: <reason or key point>
  ```

  `Ported from ...` is acceptable when a single line does not fit.
- The Go-to-Rust mapping table lives at `docs/porting/mapping.md` (created in a
  later step). Code comments use short references to that table and to the Go
  source; do not duplicate the table in comments.
- Do not translate Go comments mechanically. Write a fresh comment that states
  the why for the Rust code, and cite the Go line for behavior.

### Prefer code over comments

Before writing a comment, try code: rename a confusing identifier, extract a
well-named function, introduce a newtype or enum to make illegal states
unrepresentable, use `debug_assert!` for internal invariants, or add a test to
pin behavior. If the structure can express it, do not write a comment.

### Marker comments

- `TODO(owner, #issue): what to do + why it is not done now` — owner and issue
  are mandatory. Ownerless `TODO`s are forbidden.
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
3. Does every public API item have documentation, with `# Errors` /
   `# Panics` / `# Safety` where applicable?
4. Are non-obvious trade-offs, magic numbers, regexes, and algorithms
   explained with intent or provenance?
5. Are invariants and hazards explicit (`// SAFETY:` only on `unsafe` blocks)?
6. Could this comment be replaced by better code or a test?
7. Is there commented-out code, a stale banner, or a stale journal comment to
   remove?
8. Does every `TODO` have an owner and an issue?
9. Are language, tone, and punctuation consistent (English, declarative,
   complete sentences)?

## Testing and fixtures

- Go testdata snapshots live under `tests/fixtures/go/<path>` and mirror the
  Go repository's relative paths (for example
  `tests/fixtures/go/pkg/runner/testdata`). They are read-only snapshots:
  refresh them with `scripts/sync-fixtures.ps1`, never edit them by hand.
- `tests/fixtures/README.md` records the source repository, commit, version,
  sync script, and exclusion rules.
- The oracle is built by `scripts/build-oracle.ps1` into `.oracle/` (ignored by
  git). `.oracle/baseline/` holds captured `--version` and `--help` output
  from the Go binaries and is the reference for CLI compatibility.
- WSL container verification uses the existing Linux user `act-verify`
  (uid 1001, home `/home/act-verify`) through
  `wsl -u root -- runuser -l act-verify -c "..."`. Do not modify WSL users,
  system configuration, or passwords. The workspace is visible in WSL at
  `/mnt/c/Users/ZhenYi/Documents/Code/prepare/Action`.
- Never write secrets, tokens, passwords, or credentials into the repository,
  fixtures, scripts, or oracle files. Test fixtures must stay synthetic.
- Unit tests belong beside the code (`#[cfg(test)]`); integration tests live in
  `crates/<crate>/tests/`. Golden tests compare against fixtures or oracle
  baselines rather than hard-coded guesses.
