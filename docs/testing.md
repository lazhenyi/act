# Testing and verification

## Test layout

- Unit tests live beside the code in `#[cfg(test)]` modules.
- Integration tests live in `crates/<crate>/tests/`.
- The workspace suite currently contains 474 tests with none ignored or failing.
- Tests are deterministic: temporary directories instead of real home directories,
  ephemeral ports, injected environments/clocks, and no network dependency for unit
  and integration tests.

## Quality gates

Run from the repository root:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo doc --workspace --no-deps
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\compare-cli-surface.ps1
```

Use `pwsh -File` where PowerShell 7 is installed.

`scripts/compare-cli-surface.ps1` compares the built `act` binary against a locally
prepared compatibility baseline binary and captured version baseline: `--version`,
the shared `--list-options` JSON schema entries and the full flag set, `--help`, and
invalid-flag/extra-positional exit codes. The local baseline binary and baseline
files are ignored by git and must be prepared before running the script.

## End-to-end scripts

| Script | Purpose | Prerequisites and cleanup |
| --- | --- | --- |
| `crates/act-runner/tests/fixtures/action/run-e2e.sh` | Action scenarios: local, composite, JavaScript, and Docker actions with pre/main/post steps | Linux/WSL with a Podman socket (`DOCKER_HOST`), temporary HOME/XDG directories, cached `alpine:3.20` and `node:20-alpine` images; removes temp dirs and non-shared action volumes on exit, preserves `act-toolcache` |
| `crates/act-runner/tests/fixtures/container/run-e2e.sh` | Container jobs: platform image mapping, container + service with network alias, default workspace vs `--bind`, and bridge-network job reaching a service container via its network alias on an internal port | Same Podman socket and cached `alpine:3.20` (synthetic service images are committed locally and removed by trap; no fixed host ports); temp dirs cleaned by trap |
| `crates/act-runner/tests/fixtures/reusable/run-e2e.sh` | Reusable workflows: local, remote, nested, failing, skipped, action override, bare cache, local-container | Same Podman socket and cached `alpine:3.20`; temp dirs and non-shared action volumes cleaned by trap |
| `docs/fixtures/s13/run.sh` | Artifact v3/v4 and cache service protocol E2E on host jobs | Linux/WSL, Python 3, temp directories, no container engine required; verifies persisted artifacts/cache files and released ports |
| `docs/fixtures/s13/run-container.sh` | Container reachability of artifact and cache services over host networking | Linux/WSL with Podman socket and cached `alpine:3.20`; temp workspace cleaned by trap |
| `docs/fixtures/s13/run-boundary.sh` | Empty cache-flag boundary behavior (temporary HOME, created cache directory, injected URL shape) | Linux/WSL, temp HOME/work directories cleaned by trap |

These scripts compare normalized runs of the Rust binary with a compatibility
baseline binary. The normalizer strips ANSI escapes, timestamps, duration fields,
per-run roots/scratch paths, cache URL tokens/ports, and signed-URL query material;
it keeps line order. Temporary homes, testdirs, and container/network/volume
resources are removed after each run, except shared cached images and toolcache
volume.

## Fixture differential harness

Files:

- `scripts/fixtures-manifest.json` — inventory of all 116 fixture directories with
  event, mode, platforms, secrets, inputs, matrix, local-repository, and event JSON
  settings.
- `scripts/fixture-differential.sh` — Linux/WSL entry point; forwards to
  `scripts/fixture_differential.py`.
- `scripts/fixture_differential.py` — runs each fixture against isolated copies of
  the snapshot tree with temporary HOME/XDG/TMP/action-cache directories, a
  deterministic git repository, and identical CLI flags for the Rust binary and the
  compatibility baseline binary; compares exit codes and normalized output; cleans
  fixture containers/networks/volumes/images after each run.
- `scripts/fixture-differential-windows.ps1` — runs the five `windows-*` fixtures on
  the Windows host.

Prerequisites: Linux/WSL, Python 3, Podman socket, cached fixture images (for
example `alpine:3.20`, `node:24-bookworm-slim`, `python:3.13-slim-bookworm`,
`postgres:12`, `mysql:8`, `nginx:latest`, and runner images). The normalizer is
deliberately narrow: ANSI escapes, timestamps, duration brackets, non-git workdir
warnings, per-run paths, cache tokens/URLs, and Node PIDs are normalized; only
dependency-free job groups are compared per job prefix, and an `act-toolcache` reset
avoids cross-run cache leakage. Full from-scratch runs are sequential for container
fixtures; `--threads`/`--jobs` support batch runs.

Latest classification: **92 PASS**, **12 DIFF**, **9 ENV_BLOCKED**, **3 SUPPORT**.
See [fixture-status.md](fixture-status.md) for the per-directory evidence and
[limitations.md](limitations.md) for the summarized causes.

## Release packaging verification

- `scripts/package-release.sh` builds Unix archives (`linux`/`macos`,
  `x86_64`/`aarch64`); for Linux it also builds `.deb`, `.rpm`, and
  `.pkg.tar.zst` packages. `scripts/package-release.ps1` builds Windows archives.
  Linux package builds require `dpkg-deb`, `rpmbuild`, `zstd`, and `bsdtar`
  (the release workflow installs `rpm`, `zstd`, and `libarchive-tools`).
- Both verify `--version` equals `act version 0.3.0`, `--help` exits 0, and
  `--list-options` returns a JSON structure containing `"name"` before packaging.
- CI builds linux x86_64/aarch64 (archives plus deb/rpm/pkg.tar.zst) and windows
  x86_64, uploads artifacts with per-file `.sha256` files, and publishes a
  combined `SHA256SUMS` plus release assets for `v*` tags. macOS targets are
  temporarily disabled in CI because of GitHub-hosted runner capacity
  constraints; `scripts/package-release.sh` still supports macOS archives.
- Local verification records package checksums and confirms `PASS package` output
  for Windows and Linux archives.
