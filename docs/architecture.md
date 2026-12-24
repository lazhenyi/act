# Architecture

## Goals and boundaries

`act` is a GitHub Actions runner with a local single-binary mode (`act`) and a
split scheduler/worker mode (`act-scheduler` and `act-worker`) across twelve
workspace crates. The design keeps pure workflow logic separate from I/O,
exposes external systems through narrow ports, and renders all user-facing
output for the local CLI in one place: `act-cli`.

## Workspace crates

| Crate | Kind | Responsibility | Internal dependencies |
| --- | --- | --- | --- |
| `act-core` | lib | Configuration model and path helpers, structured log events/`EventSink`, masking, terminal sanitization, outbound IP lookup | none |
| `act-expr` | lib | Lexer, parser, AST, evaluator, value/coercion rules, built-in functions, `hashFiles` receiver port | none |
| `act-workflow` | lib | YAML parser with anchors, workflow/action models, schema validation, planner, trigger path patterns, string-map YAML decoding | `act-expr` |
| `act-container` | lib | `ContainerRuntime` trait and Docker-compatible adapter (`bollard`), socket discovery, container option parsing/policy, image/auth helpers, archive and tar helpers, runtime domain types | none |
| `act-actions` | lib | Local/remote action references, git fetching and bare-repository cache, local repository overrides, path containment and safe resolution | none |
| `act-artifacts` | lib | Artifact v3 upload/download routes, artifact v4 JSON API with signed URLs, cache protocol (`_apis/artifactcache`), `axum` servers, persistence, token signing | `act-core` |
| `act-cloud` | lib | Cloud `runs-on` label grammar and config resolution, provider credentials, Aliyun/AWS/GCP/Tencent provisioning | `act-workflow` |
| `act-runner` | lib | Plan and job orchestration, contexts and expressions, host environments, job/service containers, steps, workflow commands, action execution, reusable workflows, artifact/cache service lifecycle, log event emission | `act-core`, `act-expr`, `act-workflow`, `act-container`, `act-actions`, `act-artifacts`, `act-cloud` |
| `act-protocol` | lib | Versioned scheduler/worker wire types (`JobSpec`, leases, heartbeat, log batches, run status); pure serde data with no I/O | none |
| `act-scheduler` | lib + bin | Control plane: workflow planning, run/job state, worker registry, evaluated label/matrix matching, leases and expiry, masked log persistence, centralized artifact/cache hosting, cloud instance lifecycle with restart reclamation, HTTP/TLS API, run client | `act-protocol`, `act-cloud`, `act-workflow`, `act-runner`, `act-artifacts`, `act-core` |
| `act-worker` | lib + bin | Execution node agent: registration, lease/heartbeat loop, workspace materialization, single-job `act-runner` execution without local services, masked log streaming, completion reporting | `act-protocol`, `act-runner`, `act-container`, `act-core`, `act-workflow` |
| `act-cli` | bin | Composition root: flags, `.actrc`, project files, prompts, `--list`/`--graph`/`--validate`/`--bug-report`/`--man-page`/`--watch`, runner wiring, text/JSON rendering, notices | `act-core`, `act-workflow`, `act-container`, `act-artifacts`, `act-runner` |

Dependency direction:

```
act-cli ──> act-runner
               │
   ┌───────────┼───────────┬────────────┬─────────────┐
   v           v           v            v             v
act-expr  act-workflow  act-container  act-actions  act-artifacts
   ^           │                                        │
   └───────────┘                                        v
                                                     act-core
```

Split-mode and cloud crates add more edges without cycles:

```text
act-cloud     ──> act-workflow
act-scheduler ──> act-cloud, act-runner, act-workflow, act-artifacts, act-core, act-protocol
act-worker    ──> act-runner, act-container, act-core, act-workflow, act-protocol
```

No crate depends on `act-cli`, and no cycle is permitted. `act-expr` and
`act-workflow` are pure: no filesystem, network, process, clock, or `tokio`
dependencies.

## Execution data flow

1. **Configuration load (`act-cli` + `act-core`)** — `.actrc` files are merged in
   order (platform config file, user home file, project file) before CLI arguments;
   project `.actrc` lines are restricted unless `--trust-project-actrc` is set.
   Flag values come from the canonical 84-entry option table in
   `crates/act-cli/src/options_table.rs`.
2. **Input and project files (`act-cli`)** — `.env`, `.input`, `.secrets`, and
   `.vars` files (or explicit `--env-file`, etc.) fill only missing keys; explicit
   CLI values win. Secrets resolve names from the host environment, may prompt on a
   TTY, and support a GitHub CLI token fallback.
3. **Workflow loading and validation (`act-workflow`)** — YAML files are parsed into
   workflow and action models, decoded into an anchor-aware value tree, and checked
   with the schema validator. Strict mode rejects unknown schema fields.
4. **Planning (`act-workflow`)** — the planner selects workflows and jobs for an
   event, applies `needs` ordering, expands matrices (including include/exclude and
   CLI inclusions), and produces stages of runs. `--list`, `--graph`, and
   `--validate` stop at this layer.
5. **Runner assembly (`act-cli` + `act-runner`)** — the CLI resolves the working
   directory, Docker socket/host, platforms, action cache location, network and
   container policy, mask registry, and service configuration into an immutable
   `Config`. It creates the `Runner`, attaches a `ContainerRuntime` when a daemon is
   available, and installs a structured event sink.
6. **Service lifecycle (`act-runner` + `act-artifacts`)** — for non-dry-run plans,
   the artifact server starts when a path is configured and the cache server starts
   unless disabled or already provided by the environment. Both stop when the plan
   ends.
7. **Job and step execution (`act-runner`)** — jobs run with bounded concurrency
   (`JoinSet`/`Semaphore`). Host jobs use scratch environments with runner file
   commands (`GITHUB_ENV`, `GITHUB_PATH`, `GITHUB_OUTPUT`, `GITHUB_STATE`,
   `GITHUB_STEP_SUMMARY`). Container jobs create/bind workspace volumes or mounts,
   parse container options under the active policy, start service containers, and
   stream logs. Steps evaluate expressions, run shell commands, process workflow
   commands, and execute actions.
8. **Actions and reusable workflows** — action resolution/fetching goes through
   `act-actions`; `act-runner` places files and executes local, composite,
   JavaScript, Docker, or remote actions with pre/main/post phases.
   Reusable workflow calls resolve local or remote workflow sources, plan
   `workflow_call`, track the call chain for cycle/depth protection, and propagate
   outputs/results.
9. **Rendering (`act-cli`)** — the runner emits `LogEvent`s with masked fields. The
   CLI event sink renders text, colored text, or JSON lines, applies terminal
   sanitization on the non-colored path, and maps failures to exit status 1.

## Split scheduler and worker mode

`act-scheduler` plans workflows with `act-workflow` and splits the plan into
staged jobs. `act-worker` registers capability labels and long-polls for one
job lease at a time; the job spec carries the workflow source snapshot,
run-scoped options and secrets, completed dependency results for `needs`, and
optional artifact/cache endpoints with a per-run signed runtime token. Workers
materialize an isolated workspace per attempt, reconstruct a single-job plan,
and call `Runner::run_plan_without_services` so no worker starts local artifact
or cache servers. Structured events stream back as masked log batches; the
scheduler persists sanitized state (never secrets) and requeues jobs when a
lease expires. See [split-mode.md](split-mode.md) for the operator workflow,
protocol endpoints, and current limitations.

## Subsystem summaries

### Expression engine (`act-expr`)

A self-contained lexer, parser, evaluator, and value model for `${{ }}` expressions
and `if:` conditions. Callers provide the entire evaluation environment (contexts,
status functions, environment, hash-file source), so evaluation is deterministic
and testable without I/O. Values implement GitHub Actions coercion and comparison
rules, JSON conversion, stringification, and truthiness. The `hashFiles` built-in
reads through the `HashFilesSource` port instead of touching the filesystem itself.

### YAML, schema, and planner (`act-workflow`)

The YAML module builds an anchor-aware value tree over `saphyr-parser`, preserving
scalar tags and node positions for schema diagnostics. Workflow/action models are
validated against a bundled GitHub Actions schema. The planner wraps workflows into
stages of `Run`s, expands strategies/matrices, handles job dependencies, and reports
duplicate or invalid job definitions. `workflow_pattern` compiles and matches `on:`
path filters with an injectable trace writer.

### Container runtime (`act-container`)

`ContainerRuntime` is an object-safe async port over domain types (images,
containers, exec, file copy, logs, networks, volumes, build, info). `BollardRuntime`
implements it for Docker-compatible daemons over Unix sockets, Windows named pipes,
and HTTP/TCP endpoints. Helper modules handle socket discovery, host info,
image reference/platform parsing, registry auth entries from Docker config,
container option parsing and policy enforcement, tar/archive creation, and path
types. Daemon API types stay inside this crate.

### Actions (`act-actions`)

Resolves local paths, `owner/repo@ref` references, and `docker://` references;
validates safe relative paths and containment; fetches git content into a cached
bare repository with per-repository locking; supports offline mode and
`--local-repository` overrides; and exposes path helpers for extracting action
files and Docker build contexts.

### Reusable workflows (`act-runner`)

Local and remote `uses: .../.github/workflows/...@ref` jobs load the callee
workflow, build a `workflow_call` plan, map `with` inputs and secrets, expose caller
prefixes, and remap caller outputs. The active source chain rejects cycles and
limits nesting depth to 10 with explicit errors.

### Artifact and cache services (`act-artifacts`)

`ArtifactServer` serves artifact v3 upload/download routes and the artifact v4 JSON
API with signed upload/download URLs and token authentication. `CacheServer`
implements cache reserve/upload/commit/get/clean routes with single-range download
support, JSON metadata with a cross-process lock file, and quota/age/orphan garbage
collection. Tokens are signed with a per-process key; runtime URLs and tokens are
exposed to jobs as environment variables.

Both servers share a storage abstraction backed by either the capability-rooted
local filesystem or Apache OpenDAL (`s3`, `oss`, `azblob`, `gcs`, `webdav`).
`--artifact-server-storage*` and `--cache-server-storage*` select the backend,
key prefix, YAML/JSON options map, and transfer policy (`auto`, `direct`, or
`gateway`). In `auto` mode any route the backend can presign is served as a direct
URL (artifact downloads and v4 uploads on Azblob, cache downloads); routes the
GitHub client protocols cannot express as presigned requests (v3 chunked uploads,
v4 block-blob uploads on S3/OSS/GCS, cache PATCH chunk uploads, and backends
without presign such as WebDAV or local files) are relayed through the act
gateway. `direct` mode fails startup when a required route would need the gateway.

### Logging, masking, and rendering (`act-core` + `act-cli`)

`act-core` defines log levels, events, `EventSink`, and a mask registry that
replaces secret values longest-first in both plain and structured fields. Terminal
sanitization strips control sequences from non-colored text output. `act-cli`
formats root diagnostics as key/value text or JSON lines, formats job output with
non-colored, colored, dry-run, debug, and raw-output prefixes, and exposes
`--log-prefix-job-id`, `--quiet`, `--verbose`, and `--json`.

## Core invariants and design decisions

- **Pure core, explicit inputs** — expression evaluation and workflow
  parsing/planning never read the filesystem, environment, clock, or network.
- **Immutable configuration** — configuration is assembled once into `Arc<Config>`
  and shared read-only across async tasks.
- **Structured events over formatted strings** — the runner emits `LogEvent`s;
  `act-cli` owns all rendering and JSON schemas.
- **Ports at real seams** — `ContainerRuntime`, `EventSink`, `ConfigFs`,
  `HashFilesSource`, and `TraceWriter` isolate external effects; closed alternative
  sets use enums.
- **Cancellation-safe async** — `CancellationToken` flows through exec streams,
  service lifetimes, and watch mode; `JoinSet` owns concurrent jobs.
- **Safety** — no undocumented `unsafe`; tests avoid real home directories, fixed
  ports, network dependencies, and host timezone assumptions.
