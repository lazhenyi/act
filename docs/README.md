# Documentation

- [Architecture](architecture.md) — crate responsibilities, dependency direction,
  execution data flow, and subsystem summaries.
- [Scheduler and worker mode](split-mode.md) — multi-machine LAN scheduling,
  protocol endpoints, worker options, and current limitations.
- [CLI reference](cli.md) — command modes, configuration loading, flag groups,
  logging formats, and exit codes.
- [Testing and verification](testing.md) — test layout, quality gates, end-to-end
  scripts, fixture differential harness, and release packaging checks.
- [Known limitations](limitations.md) — supported subsets, deliberate differences,
  and summarized fixture classifications.
- [Compatibility fixture status](fixture-status.md) — per-directory status for all
  116 compatibility fixture directories.

End-to-end scripts for the artifact/cache service scenarios live under
[`docs/fixtures/s13/`](fixtures/s13/).
