# Go-to-Rust porting map

Reference: `nektos/act` at commit `9ae6f10002ba61c3af7112d2a2df1458e22d872a`
(version `0.2.91`). Paths on the left are relative to the Go repository;
paths on the right are relative to this workspace.

## Step S02: CLI surface, `.actrc`, logging skeleton, masking

| Go source | Rust target | Notes |
| --- | --- | --- |
| `cmd/root.go:37-137` (`Flag`, `createRootCommand`, flag definitions) | `crates/act-cli/src/options.rs`, `crates/act-cli/src/options_table.rs` | 68 pflag options (including `help` and `version`) generated from the Go oracle `--list-options` output; clap builder consumes the same table. Single root command, no subcommands. |
| `cmd/root.go:140-161,274-298` (`configLocations`, `args`, `readArgsFile`) | `crates/act-core/src/config/paths.rs`, `crates/act-core/src/config/args_file.rs`, `crates/act-cli/src/actrc.rs` | Config locations `[xdg, ~/.actrc, ./.actrc]`; line trim, environment expansion, first-whitespace split. CLI wrapper computes platform paths from the process environment. |
| `cmd/root.go:264-272` (`listOptions`) | `crates/act-cli/src/options.rs` (`list_options_json`) | JSON array with `{name, default, type, description}` in pflag lexicographic order. Runtime defaults for cache paths and outbound IP are resolved from the host. |
| `cmd/root.go:316-327` (`parseEnvs`) | `crates/act-core/src/config/values.rs` (`Assignment`, `parse_assignments`, `parse_envs`) | Bare keys keep their missing-value state as `Assignment::MissingValue`; `parse_envs` maps them to `""` like Go. Used for `--env` and `--input`. |
| `cmd/root.go:369-384` (`parseMatrix`) | `crates/act-core/src/config/values.rs` (`parse_matrix`) | Splits on the first `:`; invalid entries return `MatrixParseError` instead of exiting the process. |
| `cmd/actrc.go:18-100` (project allowlist and checkers) | `crates/act-core/src/config/args_file.rs` (`PROJECT_ACTRC_FLAGS`, checkers), `crates/act-core/src/config/host_platform.rs` | Untrusted project `.actrc` allowlist, platform host check, assignment check, local-path check. |
| `cmd/actrc.go:102-148` (`actrcArgs`, `isUserConfigFile`, `trustProjectActrc`) | `crates/act-core/src/config/args_file.rs` (`actrc_args`, `trust_project_actrc`) | Same-file check via `ConfigFs::same_file`; trust scan runs over user args and CLI args only; Go `strconv.ParseBool` literals supported. |
| `cmd/actrc.go:150-418` (project line parser and shorthand clusters) | `crates/act-core/src/config/args_file.rs` (`read_project_args_file`, `parse_project_line` and helpers) | Structured `ActrcWarning` values are rendered by `crates/act-cli/src/actrc.rs`. |
| `cmd/project_files.go:12-37` (`escapesWorkdir`) | `crates/act-core/src/config/args_file.rs` (`escapes_workdir`, `is_local_path`) | Injected `ConfigFs` replaces process cwd; `StdFs` wraps `std::fs`. `readProjectEnvs` file loading is not part of S02. |
| `cmd/input.go` (`Input` struct, field names) | `crates/act-cli/src/options.rs` | Option metadata mirrors the flag-bound fields; the full configuration assembly is a later step. |
| `cmd/platforms.go` (`newPlatforms`) | `crates/act-core/src/config/values.rs` (`default_platforms`, `parse_platforms`, `platforms_with_defaults`) | Default images and lowercase-key overrides. |
| `cmd/secrets.go` (`newSecrets`) | `crates/act-core/src/config/values.rs` (`resolve_secrets`, `SecretResolution`) | Uppercased keys, host environment fallback for bare keys, Go duplicate-check formula; missing values are recorded in `missing` instead of prompting (interactive terminal reading is deferred). |
| `cmd/dir.go` (`UserHomeDir`, `CacheHomeDir`) | `crates/act-core/src/config/paths.rs` (`user_home_dir`, `cache_home_dir`) | `XDG_CACHE_HOME` or `~/.cache` even on Windows, matching Go. |
| `cmd/root_test.go:158-197` (`TestReadArgsFile`) | `crates/act-core/tests/actrc.rs` (`read_args_file_simple`, `read_args_file_env_expansion`, `read_args_file_split_keeps_remainder`, `read_args_file_without_split_keeps_every_expanded_line`) | Fixture contents inlined; injected environment map. |
| `cmd/actrc_test.go` (all tests) | `crates/act-core/tests/actrc.rs`, `crates/act-cli/src/actrc.rs` (clap end-to-end assertions) | See mapping table in the S02 delivery report. |
| `pkg/common/host_platform.go` and test | `crates/act-core/src/config/host_platform.rs` | Unicode trim plus simple case folding including U+017F long s. |
| `pkg/common/outbound_ip.go` | `crates/act-core/src/net.rs` | UDP route lookup ported; interface-enumeration fallback is not ported yet. |
| `pkg/runner/logger.go:1-143` (levels, job fields) | `crates/act-core/src/logging.rs` | `LogLevel`, `Timestamp`, `LogEvent`, `EventSink`. Levels serialize to logrus names; `LogLevel::Warn` serializes as `"warning"`. |
| `pkg/runner/logger.go:147-294` (masking) | `crates/act-core/src/mask.rs` (`mask_values`), `crates/act-cli/src/format.rs` (field masking) | Dedup, empty skip, length-descending + lexicographic tie-break, single-pass `***` replacement; strings inside structured/matrix values are masked. |
| `pkg/runner/logger.go:305-398` (`jobLogFormatter` non-colored path, `isColored`) | `crates/act-cli/src/format.rs` (`TextFormatter`), `crates/act-cli/src/format.rs` (`JsonFormatter`) | Plain text format, `--log-prefix-job-id`, `[DEBUG] `, `*DRYRUN*`, raw-output gutter; ANSI colors and `sanitizeTerminal` are deferred to the log-parity step. |

## Deferred to later steps

- `readEnvsEx` / `readProjectEnvs` and `.env` / YAML secrets/vars/inputs file loading (`cmd/root.go:329-367`, `cmd/project_files.go:39-45`).
- Interactive secret prompting (`cmd/secrets.go:27-35`).
- `GetOutboundIP` interface-enumeration fallback (`pkg/common/outbound_ip.go:21-72`).
- ANSI coloring, `CLICOLOR` handling, and `sanitizeTerminal` in text logs (`pkg/runner/logger.go:323-398`).
- Run behavior behind `--list`, `--graph`, `--validate`, `--bug-report`, `--man-page`, `--watch`, and normal workflow execution.
