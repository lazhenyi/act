# CLI reference

`act` is a single root command with no subcommands:

```text
act [event] [flags]
```

The binary prints `act version 0.3.0` for `--version`. The canonical flag table
contains 85 options, including operations (`--list`, `--graph`, `--validate`, and
others) and `--help`/`--version`. `--help` shows usage; `--list-options` prints the
same table as a JSON array of `{name, default, type, description}` objects in
lexicographic order.

## Operations and modes

| Operation | Behavior |
| --- | --- |
| `act [event]` (default) | Plan and run jobs for the positional event (or the only workflow event, `--detect-event`, or `push` by default). `-j/--job` selects one job ID; `--matrix key:value` adds matrix inclusion values. |
| `-l`, `--list` | Print a table of workflows, jobs, events, and descriptions for the selected event/job filter. Duplicate-job warnings are reported; a planner message still returns exit 1 after the table is printed. |
| `-g`, `--graph` | Draw the planned stages as a single-line box/arrow graph. `CLICOLOR=0` disables ANSI colors. |
| `--validate` | Load and validate workflows and actions, then exit before event filtering and planning. YAML/schema and missing-path errors return exit 1. |
| `--bug-report` | Print host, Docker, configuration, and build information for a bug report. The report is printed before a Docker connection error; returns exit 1 if Docker host information cannot be read. |
| `--man-page` | Generate a roff manual page on stdout. `SOURCE_DATE_EPOCH` fixes the date for deterministic output. |
| `-w`, `--watch` | Run once, then watch the current working directory (not `--directory`) for file changes, polling every 2 seconds and respecting `.gitignore`. The first `SIGINT`/`SIGTERM` cancels the run and exits 0. |
| `--version` | Print `act version 0.3.0`. |
| `-h`, `--help` | Print usage and the flag list. |
| `--list-options` | Print the option table as JSON. |

Workflow paths come from `-W/--workflows` (default `./.github/workflows/`);
subdirectories are scanned recursively unless `--no-recurse` is set.

## Configuration

### `.actrc` files

Argument files are loaded before CLI parsing, in this order (later sources override
earlier ones, and CLI arguments override all files):

1. Platform configuration file (`$XDG_CONFIG_HOME/act/actrc`, or the platform config
   directory when `XDG_CONFIG_HOME` is unset or relative).
2. `~/.actrc`.
3. `./.actrc` in the invocation directory.

User files and a trusted project `.actrc` split each line at the first whitespace
and expand `$VAR` environment references. A project `.actrc` is restricted unless
`--trust-project-actrc` is passed in the user config or on the command line, or the
project file is the same file as a user config file: only allowlisted flags that do
not reach host resources (self-hosted platforms, host environment values, or paths
outside the project are rejected) are accepted. Rejected lines are skipped with a
warning.

### Project files and inputs

Project files are resolved relative to `--directory` / `-C` (default current
directory):

| Flag | Default | Content |
| --- | --- | --- |
| `--env-file` | `.env` | Environment variables |
| `--input-file` | `.input` | Action inputs |
| `--secret-file` | `.secrets` | Secrets |
| `--var-file` | `.vars` | Configuration variables |

`.yml`/`.yaml` project files decode as string maps; other extensions use dotenv
syntax (comments, `export`, quotes, escapes, variable expansion, CRLF). Files that
resolve through a symlink outside the workdir are ignored with a warning; explicit
paths outside the workdir are trusted.

Precedence: explicit CLI values (`--env`, `--input`, `--secret`, `--var`) always
win; project files fill only missing keys. Secret and variable keys are
case-insensitive and uppercased. Duplicate secret declarations log an error.
A declaration without `=KEY` reads a non-empty host environment variable; if the
host value is missing, the CLI prompts on a terminal without echo (`Provide value
for 'KEY': `), or fails with exit 1 when stdin is not a terminal. `GITHUB_TOKEN`
falls back to `gh auth token` when available.

### Environment variables

| Variable | Effect |
| --- | --- |
| `HOME`, `USERPROFILE`, `HOMEDRIVE`/`HOMEPATH` | User home resolution |
| `XDG_CONFIG_HOME` | Config directory base for the platform config file |
| `XDG_CACHE_HOME` | Cache base (defaults to `~/.cache`) |
| `DOCKER_HOST` | Docker-compatible daemon endpoint; otherwise sockets are probed |
| `CLICOLOR`, `CLICOLOR_FORCE` | ANSI color enable/disable for text output |
| `ACT_DISABLE_VERSION_CHECK=1` | Disable update notice lookup |
| `SOURCE_DATE_EPOCH` | Fixed date for generated man pages |

Docker connection resolution runs before input loading: `--container-daemon-socket`
overrides discovery; `-` disables socket bind-mounting. The resolved host/socket is
reported and controls container jobs; host jobs continue even when no Docker daemon
is available.

## Flag groups

| Group | Flags |
| --- | --- |
| Run selection | event positional arg, `-j/--job`, `-W/--workflows`, `-C/--directory`, `-w/--watch`, `-n/--dryrun`, `-q/--quiet`, `-v/--verbose`, `--json`, `--log-prefix-job-id`, `--concurrent-jobs`, `--matrix`, `--detect-event`, `--no-recurse`, `--strict` |
| Context and inputs | `-a/--actor`, `-e/--eventpath`, `--defaultbranch`, `--env`, `--env-file`, `--input`, `--input-file`, `--secret`, `--secret-file`, `--var`, `--var-file`, `--insecure-secrets`, `--github-instance`, `--forge`, `--remote-name` |
| Platforms and containers | `-P/--platform`, `-b/--bind`, `-p/--pull`, `--rebuild`, `--rm`, `-r/--reuse`, `--network`, `--container-architecture`, `--container-daemon-socket`, `--container-options`, `--container-options-policy`, `--use-gitignore`, `--no-skip-checkout`, `--privileged`, `--userns`, `--container-cap-add`, `--container-cap-drop` |
| Actions | `--action-cache-path`, `--action-offline-mode`, `--use-new-action-cache`, `--local-repository`, `--replace-ghe-action-with-github-com`, `--replace-ghe-action-token-with-github-com` |
| Artifact and cache servers | `--artifact-server-path`, `--artifact-server-addr`, `--artifact-server-port`, `--artifact-server-external-url`, `--artifact-server-storage`, `--artifact-server-storage-config`, `--artifact-server-storage-mode`, `--artifact-server-storage-prefix`, `--cache-server-path`, `--cache-server-addr`, `--cache-server-port`, `--cache-server-external-url`, `--no-cache-server`, `--cache-server-storage`, `--cache-server-storage-config`, `--cache-server-storage-mode`, `--cache-server-storage-prefix`, `--cache-server-max-size`, `--cache-server-max-entries`, `--cache-server-keep-used`, `--cache-server-keep-unused`, `--cache-server-keep-temp`, `--cache-server-keep-old`, `--cache-server-gc-interval` |
| Operations and help | `-l/--list`, `-g/--graph`, `--validate`, `--bug-report`, `--man-page`, `--list-options`, `-h/--help`, `--version`, `--trust-project-actrc` |

Notes:

- `--privileged`, `--userns`, `--container-cap-add`, and `--container-cap-drop` are
  accepted for compatibility and emit deprecation warnings pointing to
  `--container-options`.
- `--container-options-policy` accepts `auto` (default), `restrict`, or `allow`,
  controlling whether workflow-supplied container options and host path volumes are
  restricted.
- `--container-options` supports namespace and cgroup modes (`--pid`, `--ipc`,
  `--uts`, `--userns`, `--cgroupns`, `--cgroup-parent`), devices and GPUs
  (`--device`, `--device-cgroup-rule`, `--gpus`), `--volumes-from`,
  `--security-opt`, `--storage-opt`, `--log-driver`/`--log-opt`, resource limits
  (`--memory`/`-m`, `--cpus`), `--domainname`, `--read-only`, `--init`,
  `--stop-signal`, `--stop-timeout`, and `--restart`
  (`no`, `always`, `unless-stopped`, `on-failure[:max-retries]`). These options
  also apply to Docker action and `docker://` step containers, merged with
  required action binds, mounts, environment, and network mode and checked by
  `--container-options-policy`.
- `--env-file` and `--label-file` are accepted by `--container-options` (and
  rejected by the restricted policy), but their host files are not read or
  materialized into container environment variables or labels.
- `--use-new-action-cache` selects the versioned `v2` action cache layout under
  the configured action cache root (`<root>/v2`). The default `false` keeps the
  legacy top-level bare-repository and extracted-action layout; the two layouts
  are isolated from each other.
- `--local-repository` maps `owner/repo@ref` (or full URL plus `@ref`) to a local
  folder for remote actions and reusable workflows.
- When no `-P`/platform configuration exists, `act` surveys the local configuration
  and prompts for platform images on a TTY; non-TTY invocations fail with a clear
  error.

### Remote storage and cache lifecycle

- `--artifact-server-storage` / `--cache-server-storage` select `local` (default),
  `s3`, `oss`, `azblob`, `gcs`, or `webdav`. NFS/SMB mounts use `local`.
- `--*-storage-config <path>` points to a YAML or JSON string map with backend
  options (`bucket`, `region`, `endpoint`, `container`, `root`, credentials). Keep
  secrets in backend environment variables or instance credentials rather than
  committing them to the map.
- `--*-storage-mode` chooses `auto` (default: presigned URL when both the backend
  and the GitHub client protocol support it, otherwise the act gateway), `direct`
  (fail startup with a route-specific error when an enabled route cannot be
  direct), or `gateway` (always relay). Cache downloads require presigned GET;
  cache uploads use the v1 `PATCH` chunk protocol, which cannot target a
  presigned `PUT`, so strict direct cache uploads require a remote backend that
  stages and composes chunks server-side (`read`/`write`/`list`/`delete`) while
  the act gateway handles only metadata and chunk control requests.
- `--*-storage-prefix` isolates objects under a key prefix.
- Cache lifecycle defaults follow GitHub-style retention: `--cache-server-max-size`
  defaults to `10GiB` (LRU eviction; `0` disables the quota),
  `--cache-server-max-entries` to `0`, `--cache-server-keep-used` to `720h`,
  `--cache-server-keep-unused` to `168h`, `--cache-server-keep-temp`,
  `--cache-server-keep-old` and `--cache-server-gc-interval` (default `5m`, `5m`,
  `1h`). The cache server also removes orphan blobs and recovers from corrupt
  metadata by quarantining it.

## Logging and output

- **Root logs** go to stderr. Text mode uses `time="<RFC3339 local>" level=... msg=...`
  fields; `--json` emits sorted JSON line objects. `--verbose` enables debug
  diagnostics (configuration loading, planning, socket/input/matrix details).
- **Job logs** are text lines with job prefixes. Raw step output uses the raw-output
  gutter; dry-run lines are marked `*DRYRUN*`; debug lines are marked `[DEBUG] `.
  `--log-prefix-job-id` prints the job ID instead of the full job name.
- **Colors** are enabled when stdout is a TTY or `CLICOLOR_FORCE` is set, and
  disabled by `CLICOLOR=0`. Jobs cycle through a fixed color palette.
- **Sanitization** strips terminal control sequences on the non-colored text path;
  JSON output is masked but not sanitized.
- **JSON events** include masked fields, local-time RFC3339 `time`, `dryrun`,
  optional `matrix`, `job`/`jobID`, `step`, `stepID` (and lowercase `stepid` on
  setup/complete pseudo steps), `stepResult`, `raw_output`, and integer-nanosecond
  `executionTime`.
- **Masking** replaces secret values with `***` in output and structured fields,
  deduplicated and longest first. `--insecure-secrets` disables secret masking and
  prompts are shown; it is explicitly not recommended.
- **Update notices** are fetched in the background and printed through the root
  logger; set `ACT_DISABLE_VERSION_CHECK=1` to disable the lookup.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success, including `--help`, `--version`, `--list-options`, and a cancelled `--watch` run |
| `1` | Configuration, validation, planner, Docker/host, workflow, or job failure; `Error: <message>` is printed on stderr when applicable |
| `2` | Invalid command-line usage reported by the argument parser |

`--list` and `--graph` print their output and return `1` if the planner produced a
diagnostic message; `--validate` returns `1` on any YAML, schema, or missing-path
error.
