# Compatibility fixtures

`tests/fixtures/` holds read-only snapshot trees used by the integration and
differential test harnesses. They are inputs only: no production code reads them at
runtime, and they are never generated during a normal test run.

## Layout

Snapshot paths mirror the logical areas they exercise:

- Workflow fixtures for parsing, planning, expressions, actions, reusable workflows,
  containers, services, matrices, and command files.
- Support directories containing shared local actions and workflow files referenced by
  several scenarios.
- Planner-only fixtures with no runnable workflow body.

`scripts/fixtures-manifest.json` inventories the runnable fixture directories and
their event, mode, platform, secret, input, matrix, and local-repository settings.

## Source refresh

Refresh the snapshot from the repository root with:

```powershell
powershell -File .\scripts\sync-fixtures.ps1
```

Use `pwsh -File` where PowerShell 7 is installed. The script replaces the snapshot
tree on every run, so the result is idempotent and deleted source files do not
linger.

Exclusions:

- Files under a `node_modules` directory segment (case-insensitive) are skipped.
- A fixture directory nested inside another fixture directory is copied as part of
  the outer snapshot rather than listed twice.
- No other content is filtered, renamed, or rewritten.

## Rules

- Do not edit snapshot files by hand; changes are lost on the next refresh.
- Test data must stay synthetic; never add real secrets, tokens, or credentials.
- The differential harness treats fixture output differences as data to classify in
  [`docs/fixture-status.md`](../../docs/fixture-status.md), not as files to patch.
