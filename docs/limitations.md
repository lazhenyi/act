# Known limitations

This page summarizes deliberate subsets, known differences, and deferred items.
Fixture-level evidence is in [fixture-status.md](fixture-status.md).

## Containers and workspaces

- **Container options**: supported options include `--privileged`,
  `--cap-add`/`--cap-drop`, `--pid`, `--ipc`, `--uts`, `--userns`, `--cgroupns`,
  `--cgroup-parent`, `--network`, `-v`/`--volume`, `--mount`, `--tmpfs`,
  `--device`, `--device-cgroup-rule`, `--gpus`, `--volumes-from`,
  `--security-opt`, `--storage-opt`, `--log-driver`/`--log-opt`,
  `--memory`/`-m`, `--cpus`, `--entrypoint`, `-w`/`--working-dir`, `-u`/`--user`,
  `-h`/`--hostname`, `--domainname`, `-e`/`--env`, `-l`/`--label`,
  `-p`/`--publish`, `--expose`, `--read-only`, `--init`, `--stop-signal`,
  `--stop-timeout`, `--restart`, health-check overrides (`--health-*`,
  `--no-healthcheck`), and the restricted-options policy. `--container-options`
  applies to job containers, service containers, and Docker action step
  containers, preserving required action binds, mounts, environment, and network
  mode while merging option overrides. Under the restricted policy
  (`--container-options-policy=restrict`) risky options such as `--privileged`,
  `--cap-add`, host namespaces, devices/GPUs, host binds, `--volumes-from`, and
  isolation-weakening `--security-opt` values are still rejected.
- **Container option file inputs**: `--env-file` and `--label-file` are parsed
  (and rejected by the restricted policy), but their host files are not read or
  materialized into container environment variables or labels.
- **Container workspace default**: job containers use a named-volume workspace with
  no copy of the host workdir at job start. Use `--bind` to mount the host workdir
  directly, or run a checkout step that copies files into the workspace. Host
  workspace scratch directories use 16-character lowercase hex names under the
  action cache.
- **Path mapping**: container paths use absolute path conversion plus the Windows
  `X:\...` to `/mnt/x/...` rule and the macOS `:delegated` mount modifier; SELinux
  `:z` handling uses a `/sys/fs/selinux/enforce` probe heuristic.
- **Service containers**: services are created and started sequentially in sorted
  service-id order. Health waits run sequentially with 31 exponential-backoff
  iterations (1s..10s, 5-minute cap).
- **Reuse and cleanup**: `--reuse` is minimal (skips cleanup and reuses an existing
  named container, starting it only if stopped); container removal treats a missing
  container as success.
- **Registry auth**: Docker config supports `auths` entries in `config.json` only;
  credential helpers, `DOCKER_AUTH_CONFIG`, and `ssh://` daemon endpoints are not
  resolved. Unix sockets, Windows named pipes, and TCP/HTTP endpoints are supported.
  Dockerfile builds do not load registry auth from Docker config beyond explicit
  secret-based username/password auth.
- **Networking**: host-network artifact/cache service reachability is verified, and
  bridge-network service alias reachability is verified end-to-end by the Podman
  scenario D differential run (`crates/act-runner/tests/fixtures/container/run-e2e.sh`)
  plus daemon-free fake-runtime coverage of dedicated network creation, service/job
  attachment, aliases, and bind/mount wiring. Containers reach host services through
  the configured bind address/outbound IP (the artifact server selects loopback for
  Linux host-network jobs without services and the outbound address for bridge or
  service-container jobs); no extra `host.containers.internal` injection is added.

## Actions and reusable workflows

- **Action cache layout**: the default layout stores bare repositories and
  extracted actions directly under the action cache root. Passing
  `--use-new-action-cache` stores them under the isolated versioned `v2`
  subdirectory (`<root>/v2`). `--local-repository` overrides work for remote
  actions and remote reusable workflows, including offline-matched bypass of the
  parent cache.
- **Action edge cases**: pre-stage action errors abort main and propagate the
  original error; composite outputs/envs are recorded even when a child step fails;
  composite post child errors are logged while the job still fails. Docker action
  step containers apply the configured `--container-options` under the
  restricted-options policy while preserving required action binds, mounts,
  environment, and network mode.
- **Reusable workflows**: cycle detection on the active call chain and a nesting
  depth limit of 10 are enforced with explicit errors. `on.workflow_call.secrets`
  declarations are parsed and required secrets must be supplied (explicitly or via
  `secrets: inherit`); declared inputs reject unknown keys, missing required
  values, and boolean/number/string type mismatches. Result and output
  propagation walks up every reusable-workflow call level, so intermediate
  reusable jobs remap and forward callee results/outputs to the outermost
  caller and its downstream jobs.
- **Job-level fields**: `timeout-minutes` cancels the job and records failure;
  `continue-on-error` keeps the job's outward result green after a failure;
  `permissions` is composed into the effective job policy and suppresses
  `GITHUB_TOKEN` exposure when no capability remains. A local runner cannot mint
  a narrower remote token, so per-scope reductions are not enforced against the
  token value itself; when a job declares narrowed scopes, `--verbose` emits a
  structured debug event with the effective scope summary and states that the
  opaque token cannot be narrowed per scope.

## Artifact and cache services

- Cache metadata is stored as JSON (`metadata.json`, atomic rename). Cache download
  responses support `ETag`/`Last-Modified` validators, `If-None-Match` and
  `If-Modified-Since` conditional requests (304), `If-Range`, single and multipart
  `Range` requests (`206` with `multipart/byteranges` or `416` for unsatisfiable
  ranges), `HEAD`, and magic-byte content sniffing (gzip, zip, JSON, text, and other
  common types, falling back to `application/octet-stream`). Artifact v4 JSON
  responses use compact JSON with identical parsed semantics.
- Signed URL `expires` fields use local-time formatting; the value is opaque and
  self-verifying, with the same expiry window.
- Artifact/cache server startup and shutdown emit structured log events carrying
  `event`, `action`, `service`, address/port/url, path/mode, and stop reason/error
  fields. The cache URL in events omits the per-run URL token. Dry runs start
  neither service and emit no lifecycle events.
- The cache server injects its URL into jobs as `ACTIONS_CACHE_URL`; the artifact
  server binds loopback for Linux host-network jobs and the outbound address for
  other container networks unless explicitly configured.
- Remote storage uses OpenDAL for S3-compatible stores, Aliyun OSS, Azure Blob,
  GCS, and WebDAV; NFS/SMB mounts use the `local` backend. Cache metadata stays
  local to the host (`metadata.json` plus a lock file) even when blobs live in a
  remote bucket. Cache downloads are direct via presigned GET when the backend
  supports presigning (S3/OSS/Azure Blob/GCS) and the mode is `auto` or `direct`;
  local and WebDAV relay downloads through act. The v1 cache upload protocol
  sends `PATCH` chunks with `Content-Range`, which cannot target a presigned
  `PUT` URL, so cache uploads still reach the act endpoint. In `direct` mode
  those chunks are backend-mediated: each `PATCH` chunk is staged directly in
  the remote backend (no local blob staging), composed server-side on commit
  (`read`/`write`/`list`/`delete` capabilities), and removed after commit. Strict
  `direct` mode fails startup with a route-specific error when presigned
  downloads or backend-mediated uploads are unavailable, and a failed presigned
  download lookup is an error rather than a silent gateway fallback; `auto`
  keeps the gateway fallback. Artifact v4 uploads are direct only on Azure Blob,
  whose block-blob protocol matches the client; S3/OSS/GCS downloads and
  artifact v4 downloads are direct via presigned GET. WebDAV and local backends
  always relay through act.

## CLI, configuration, and logging

- `--verbose` enables debug diagnostics for CLI, planner, socket, input, and matrix
  handling, plus structured runner debug events for job/step lifecycle, expression
  context setup, environment selection, action resolution and cache decisions,
  reusable-workflow resolution, and permission/token decisions. The runner still
  does not emit an exhaustive engine trace.
- `--bug-report` prints Rust package/version/target/profile metadata for build
  information. Docker connection errors are synthesized for missing Windows named
  pipes, nonexistent Unix sockets, and generic connect failures.
- When no platform configuration exists, the image-selection survey uses a
  simplified line-based TTY prompt; non-TTY invocations fail with a clear error.
- Notices are fetched in the background; tests set `ACT_DISABLE_VERSION_CHECK=1` to
  avoid network access. JSON output escapes strings with standard JSON escaping
  rather than HTML-escaping `<`, `>`, and `&`.
- `--list`/`--graph` job ordering within a stage is deterministic and sorted, while
  some baseline runs may exhibit unstable map iteration order for multi-workflow
  plans.
- Replace-GHE action URL/token switches are wired into remote action preparation
  and covered by a deterministic local mock HTTP test (rewritten fetch URL and
  replacement token, plus the unreplaced GHES instance path); they are not tested
  against a live GitHub or GHES server.
- `--watch` watches the current working directory (not `--directory`), polls every
  2 seconds, respects `.gitignore`, and exits 0 on the first cancellation signal.

## Split mode, cloud targets, and authentication

- **Token delivery**: bearer tokens can be passed with `--token`, `--token-file`,
  or environment variables (`ACT_ENROLLMENT_TOKEN` for the scheduler server and
  workers, `ACT_SCHEDULER_TOKEN` for client commands). Prefer the file or
  environment forms so tokens do not appear in process listings. The scheduler
  compares tokens in constant time, and worker tokens live in memory only, so
  workers must re-register after a scheduler restart.
- **Shared authorization**: the enrollment token also authorizes admin actions
  (submit, status, logs, cancel, register). There is no per-worker revocation or
  token rotation yet.
- **Cloud instance recovery**: provisioned cloud instances are recorded under
  `<state-dir>/cloud-instances/` until destroyed. On startup the scheduler
  reconciles that ledger and destroys instances left behind by a crash, provided
  the matching provider profile is still present in the runner configuration.
  Pool membership and on-demand counts are not persisted; pools are rebuilt after
  a restart. Graceful shutdown waits up to 30 seconds for in-flight tasks and up
  to 5 seconds per pool host for destruction.
- **Cloud providers**: Aliyun, AWS, GCP, and Tencent provisioning is covered by
  config and request-shape unit tests only; live provisioning, SSH bootstrap, and
  pool lifecycle tests require real provider credentials and are not part of CI.
- **Scheduler TLS**: the built-in TLS listener protects the scheduler API only.
  Artifact and cache servers are separate listeners that must sit behind a
  TLS-terminating proxy when HTTPS is required. Plaintext HTTP is rejected on
  non-loopback binds unless `--insecure-http` is explicitly set.

## YAML and schema edge cases

- Action metadata without `runs` or `runs.using` is rejected during action parsing,
  while schema validation accepts it as a valid-but-incomplete action.
- Explicit `!!binary` base64 validation errors and custom non-standard YAML tags are
  approximated.
- Document-marker-only YAML inputs (`---`) produce a schema mapping error; the
  implicit empty scalar is reported at the document line.
- `parse_action`/`parse_workflow` accept steps without `run` or `uses` as an
  invalid step type; steps with both fail schema validation.

## Compatibility fixture summary

Latest recorded differential snapshot (re-run the fixture harness to refresh;
subsequent fixes cover composite `GITHUB_PATH` propagation and `--health-*`
container options):

116 fixture directories: **92 PASS**, **12 DIFF**, **9 ENV_BLOCKED**, **3 SUPPORT**.

- **12 DIFF**: `GITHUB_STATE` (one extra empty raw-output logging line, same
  env/state values); `action-cache-v2-fetch-failure-is-job-error` (same failure
  behavior, different fetch error wording); `job-container-invalid-credentials`
  (generic job-failed message instead of including the credential error);
  `local-action-via-composite-dockerfile` (missing `runs-on` diagnostic wording);
  `matrix` (matrix job-name padding/order logging); `matrix-exitcode` (matrix job
  failure result propagation differs); `mysql-service-container-with-health-check`
  and `services` (`--health-*` container options unsupported); `node` (setup-node
  cache/toolcache log and warning lines); `path-handling` (`GITHUB_PATH` entry lost
  after a remote composite action); `uses-composite-with-pre-and-post-steps`
  (container-archive missing-local-action error text); `uses-nested-composite`
  (setup-node cache/toolcache timing).
- **9 ENV_BLOCKED**: `issue-141` (Kubernetes/kind/Docker-in-Docker unavailable);
  `networking` (rootless ping/hostname capability); `parallel` and
  `uses-github-short-sha` (external GitHub fetch failures); `python` (external
  setup-python download/tooling); `services-host-network` and
  `services-with-container` (verification host port 8080 conflict); `windows-add-env`
  and `windows-prepend-path` (host lacks `pwsh`).
- **3 SUPPORT**: `.github`, `actions`, `localdockerimagetest_` (shared fixture
  inputs, not standalone workflows).
