# Contributing to act

Thanks for taking the time to improve `act`. Bug reports, documentation fixes, and
focused pull requests are all welcome.

## Getting started

1. Install the Rust toolchain pinned in `rust-toolchain.toml` (Rust 1.100.1 with
   `rustfmt` and `clippy`).
2. Fork and clone the repository, then create a topic branch.
3. Make your change with tests where applicable.
4. Run every quality gate below before opening a pull request.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps
```

On Windows, also run the CLI surface check:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\compare-cli-surface.ps1
```

All gates must pass with zero warnings. See
[docs/testing.md](docs/testing.md) for test layout, fixture conventions, and the
end-to-end scripts.

## Project guidelines

- Read [AGENTS.md](AGENTS.md) for the architecture and engineering conventions.
- Keep pure logic (`act-expr`, `act-workflow`) free of I/O and platform APIs.
- Express invariants with types and newtypes rather than comments or runtime checks.
- Add a focused unit test beside the code or an integration test under
  `crates/<crate>/tests/`.
- Tests must be deterministic: no network, real user home, fixed ports, or host
  timezone assumptions. Never add `#[ignore]` to hide environment-dependent tests.
- `tests/fixtures/` contains read-only compatibility snapshots; do not edit them by
  hand.
- Never commit secrets, tokens, passwords, or credentials in code, fixtures, scripts,
  or logs.
- Write comments and documentation in English, following the standards in
  [AGENTS.md](AGENTS.md).

## Reporting bugs and requesting features

Please use the GitHub issue templates:

- [Bug report](https://github.com/lazhenyi/act/issues/new?template=bug_report.yml) —
  include the workflow YAML, the output of `act --version` and `act --bug-report`,
  and a minimal reproduction. Remove secrets before posting logs.
- [Feature request](https://github.com/lazhenyi/act/issues/new?template=feature_request.yml)
  — describe the problem you want solved and the workflow you are trying to run.

For security issues, follow [SECURITY.md](SECURITY.md) instead of opening a public
issue.

## Pull requests

- Keep each pull request focused on one change and explain the motivation in the
  description.
- Update documentation when behavior, flags, or configuration change.
- Confirm the pull request template checklist is complete.
- Link the related issue when one exists.
