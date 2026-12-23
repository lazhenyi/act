# Go testdata fixtures

These directories are read-only snapshots of the `testdata` directories from
the Go reference implementation of act.

| | |
| --- | --- |
| Upstream project | nektos/act (Go) |
| Source checkout (this machine) | `C:\Users\ZhenYi\Documents\Code\act` |
| Commit | `9ae6f10002ba61c3af7112d2a2df1458e22d872a` (short `9ae6f10`) |
| Version | `0.2.91` (from `VERSION` at that commit) |
| Sync script | `scripts/sync-fixtures.ps1` |
| Snapshot root | `tests/fixtures/go/` |

## Layout

Paths under `tests/fixtures/go/` mirror paths relative to the Go repository
root. The snapshot contains every directory named `testdata` below `pkg/` and
`cmd/`:

- `cmd/testdata`
- `pkg/artifactcache/testdata`
- `pkg/artifacts/testdata`
- `pkg/container/testdata`
- `pkg/exprparser/testdata`
- `pkg/model/testdata`
- `pkg/runner/testdata`

## Sync

From the repository root, on Windows:

```powershell
powershell -File .\scripts\sync-fixtures.ps1
```

`-GoRepo <path>` overrides the default source checkout, which is resolved as
`..\..\..\act` relative to the script (the `act` checkout next to `prepare`).
Use `pwsh -File` instead of `powershell -File` where PowerShell 7 is installed.

On every run the script deletes `tests/fixtures/go/` and copies the upstream
`testdata` trees again, so the snapshot is idempotent and deleted upstream
files do not linger. It only reads the Go repository.

## Exclusion rules

- Any file whose path relative to the Go repository contains a `node_modules`
  directory segment is skipped (case-insensitive).
- `testdata` directories nested inside another `testdata` directory are copied
  as part of the outer snapshot rather than listed twice.
- No other content is filtered, renamed, or rewritten.

Do not edit these files by hand. Refresh them with the sync script when the Go
reference changes, and record the new commit here.
