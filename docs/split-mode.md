# Scheduler and worker mode

`act` keeps its single-process local mode, and adds a two-binary split mode for
multi-machine LAN self-hosting:

- `act-scheduler` plans workflows, owns run and job state, matches job
  `runs-on` labels to registered workers, issues fenced leases with renewal and
  expiry, aggregates masked logs, and can host the centralized artifact and
  cache services.
- `act-worker` registers its OS, architecture, labels, platforms, and capacity,
  long-polls for leases, materializes a per-attempt workspace, executes exactly
  one job through `act-runner` without local artifact/cache services, streams
  structured log records, and reports job completion, outputs, and failures.

## Build

```bash
cargo build --release -p act-scheduler -p act-worker
```

## Start the scheduler

Plaintext HTTP is only accepted on loopback addresses by default. A
non-loopback bind such as `0.0.0.0:8080` requires `--tls-cert` and `--tls-key`,
or an explicit `--insecure-http` opt-in for a trusted lab network:

```bash
act-scheduler serve \
  --bind 0.0.0.0:8443 \
  --tls-cert ./certs/scheduler.crt \
  --tls-key ./certs/scheduler.key \
  --state-dir ./.act-scheduler-data \
  --enrollment-token-file ./.act-scheduler-data/enrollment-token \
  --artifact-server-path ./artifact-store \
  --artifact-server-addr 0.0.0.0 \
  --artifact-server-external-url https://192.168.1.10:34567 \
  --cache-server-path ./cache-store \
  --cache-server-addr 0.0.0.0 \
  --cache-server-external-url https://192.168.1.10:34568 \
  --runtime-auth-key-file ./.act-scheduler-data/runtime-auth.key
```

Provide `--runtime-auth-key-file` on real deployments: the key signs per-run
`ACTIONS_RUNTIME_TOKEN` values and must stay stable across scheduler restarts.
When omitted, a key is generated in memory and printed nowhere, so tokens
issued before a restart become invalid.

The built-in TLS listener covers the scheduler API; the artifact and cache
servers are separate listeners. If their signed URLs or cache traffic must use
HTTPS, front those ports with a TLS-terminating proxy and pass the public
`https://` URLs as the external URLs.

The scheduler persists only sanitized run metadata in `state.json` and masked
log files under `logs/`. Secrets and workflow source are never written to disk;
unfinished jobs become failed after a restart instead of resuming without those
values. Persistence builds an immutable sanitized snapshot while the scheduler
state lock is held, then serializes and writes `state.json` after releasing it;
a transactional store such as SQLite WAL is deliberately not adopted yet.

## Start workers

Worker labels are matched against workflow `runs-on` values. A label advertised
by a worker runs on the host by default (`-self-hosted` semantics) unless the
worker maps it to a platform image with `--platform`.

```bash
act-worker \
  --server https://192.168.1.10:8443 \
  --token-file ./worker-enrollment-token \
  --ca-cert ./certs/scheduler-ca.crt \
  --worker-id linux-1 \
  --label linux \
  --label ubuntu-latest \
  --capacity 2 \
  --workspace-root /var/lib/act-worker \
  --action-cache-dir /var/cache/act
```

Workers verify the scheduler certificate with the platform trust store by
default. Use `--ca-cert FILE` for a private CA bundle, or
`--tls-fingerprint <sha256-hex>` to pin the leaf certificate fingerprint.
`--insecure-tls` accepts any certificate and is intended only for tests or
trusted labs. The same trust options are available on `act-scheduler submit`,
`status`, `logs`, and `cancel`.

Container jobs require `--docker-host` (for example
`tcp://192.168.1.10:2375` or `unix:///var/run/docker.sock`), platform image
mappings such as `--platform ubuntu-latest=catthehacker/ubuntu:act-latest`,
and an image already reachable by the daemon. Worker containers do not mount a
host daemon socket by default; pass `--container-daemon-socket` to opt in.

## Submit a run

```bash
act-scheduler submit \
  --server http://192.168.1.10:8080 \
  --token-file ./enrollment-token \
  --workflow .github/workflows/ci.yml \
  --event push \
  --workspace-path /srv/repos/my-project \
  --wait

act-scheduler status --server http://192.168.1.10:8080 --token-file ./enrollment-token --run-id 1
act-scheduler logs   --server http://192.168.1.10:8080 --token-file ./enrollment-token --run-id 1
act-scheduler cancel --server http://192.168.1.10:8080 --token-file ./enrollment-token --run-id 1
```

`--token-file` keeps tokens out of process listings; environment variables
`ACT_ENROLLMENT_TOKEN` (scheduler serve and workers) and `ACT_SCHEDULER_TOKEN`
(client commands) are also accepted. The `--token TOKEN` form remains available
for compatibility.

For private git repositories reachable by workers, use `--repo-url`,
`--git-sha` or `--git-ref`, and optionally `--git-token` instead of
`--workspace-path`.

## Protocol and behaviour

- All endpoints speak versioned JSON (`PROTOCOL_VERSION`) over HTTP. Workers
  only make outbound connections to the scheduler and long-poll for leases.
- `POST /api/v1/workers/register` requires the shared enrollment token and
  returns a per-worker bearer token. Log, renew, heartbeat, and completion
  calls authenticate with that worker token; run submission, status, logs, and
  cancellation authenticate with the enrollment token.
- Leases carry a fencing `lease_id`. Completion or log uploads from a stale or
  wrong worker are rejected. Expired leases requeue the job up to
  `--max-attempts`; cancellation is delivered through renewal and heartbeat
  responses.
- Dependency-ready dynamic scheduling: a job is dispatched once every job it
  declares in `needs` is terminal. Jobs with no `needs` are ready immediately,
  so independent branches run concurrently instead of waiting on a global
  stage barrier; a depended-on job expanded by `strategy.matrix` must have all
  of its combinations terminal first. The local `act-runner` path retains
  stage ordering for compatibility. Static `strategy.matrix` jobs are expanded
  by the scheduler into per-combination jobs, so dynamic
  `runs-on: ${{ matrix.os }}` values route each member to a matching worker;
  completed dependency results and outputs are aggregated, passed in the job
  spec, and injected into `needs` on the worker.
- Git workspaces are fetched and checked out with `gix` into the per-attempt
  directory; private HTTPS URLs receive the optional short-lived token.
- Logs are masked on the worker with secret values and registered `::add-mask::`
  values, and masked again on the scheduler before being appended to disk.
- Artifact and cache URLs are injected into every job with a per-run signed
  runtime token. Bind the services to a LAN-reachable address and configure
  external URLs reachable by all workers and job containers.

## Current limitations

- The scheduler is a single process with local-file persistence; there is no
  multi-scheduler high availability yet.
- Dynamic `runs-on` expressions are evaluated for static matrix combinations
  and event/input contexts. A `strategy.matrix` whose own definition uses
  expressions from inputs is not expanded by the scheduler yet; keep matrices
  static when relying on per-member routing.
- The built-in TLS listener covers the control-plane API. Artifact and cache
  services remain separate HTTP listeners; front them with a TLS proxy when
  HTTPS is required for those URLs.
- Remote reusable workflows and container jobs require the worker to reach the
  relevant git/network/image sources and to have `--docker-host` configured.
- The enrollment token doubles as the admin token; there is no per-worker
  revocation or token rotation yet. Worker tokens are in memory only, so a
  scheduler restart requires workers to re-register.
- Provisioned cloud instances are tracked in
  `<state-dir>/cloud-instances/*.json` and destroyed on startup if a previous
  scheduler process crashed while they were live, as long as the matching
  provider profile is still configured. Pool membership is not persisted and is
  rebuilt after a restart. Graceful shutdown waits up to 30 seconds for in-flight
  tasks and up to 5 seconds per pool host for destruction.
- Cloud provisioning providers are exercised by offline config/request-shape
  tests; live provider end-to-end tests require real credentials and are not
  part of CI.

## Cloud targets and SSH execution

`act-scheduler serve --runners-config runners.yaml` enables scheduler-managed
cloud jobs alongside HTTP workers. Cloud jobs are still claimed with fenced
leases, but the scheduler provisions a pay-as-you-go instance or borrows one
from a host pool, connects over SSH, and runs `act-worker --stdio` with
newline-delimited `act_stdio` frames on stdin/stdout. Log records enter the same
masked run log files as HTTP worker logs.

Supported built-in `runs-on` forms:

- `aliyun.ecs.<region>.<instance-type>` (for example
  `aliyun.ecs.cn-hangzhou.ecs.g6.large`)
- `aws.ec2.<region>.<instance-type>`
- `google.compute.<zone>.<machine-type>`
- `tencent.cvm.<region>.<instance-type>`

Operator configuration declares named provider profiles, optional host pools,
and exact or `prefix*` mappings. Mappings inherit from a provider profile or
another mapping and can override fields; any option unsupported by the final
provider `kind` fails configuration loading immediately. Example:

```yaml
version: 1
providers:
  aliyun-cn:
    kind: aliyun
    region: cn-hangzhou
    image: ubuntu_22_04_x64_20G_alibase
    vswitch_id: vsw-xxx
    security_group_id: sg-xxx
    credentials:
      source: auto
      profile: default
    ssh:
      user: root
      key_file: ~/.ssh/id_ed25519
      public_key: "ssh-ed25519 AAAA..."
      host_key_checking: accept-new
pools:
  linux-pool:
    provider: aliyun-cn
    instance_type: ecs.g6.large
    min_size: 1
    max_size: 4
    idle_timeout: 10m
    health_check_interval: 15s
runs-on:
  build-linux:
    extends: aliyun-cn
    instance_type: ecs.g6.xlarge
  pooled-linux:
    provider: aliyun-cn
    pool: linux-pool
```

Credential resolution uses standard provider environment variables
(`ALIBABA_CLOUD_ACCESS_KEY_ID`/`ALIBABA_CLOUD_ACCESS_KEY_SECRET`,
`AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`,
`TENCENTCLOUD_SECRET_ID`/`TENCENTCLOUD_SECRET_KEY`), shared files
(`~/.aliyun/config.json`, `~/.aws/credentials`, `~/.tccli/<profile>.credential`),
and instance-role metadata as the last fallback. Google uses
`GOOGLE_OAUTH_ACCESS_TOKEN`, an ADC `authorized_user` file, or GCE metadata.
Secrets are redacted from debug output and never persisted by the scheduler.

On-demand jobs create a `POSTPAID`/`POSTPAID_BY_HOUR` instance with a public
address (default `network.public_ip: true`), inject the configured SSH public
key or provider key pair through cloud-init/provider metadata, wait for cloud
state + SSH readiness, execute the job, and always destroy the instance on
completion, failure, cancellation, or timeout. Pool hosts are checked for
liveness through provider state plus `act-worker --version` over SSH and are
replaced after failed checks, idle timeout, or `max_lifetime`. Set
`network.reverse_tunnel: true` to rewrite artifact/cache URLs to loopback ports
forwarded with OpenSSH `-R` when execution nodes cannot reach scheduler URLs
directly. The system `ssh` client must be installed on the scheduler host and
execution images must provide a protocol-compatible `act-worker` binary.

## Verification helpers

`crates/act-scheduler/tests/split.rs` includes a real-daemon container job test
gated by `ACT_CONTAINER_INTEGRATION=1`, matching the existing
`crates/act-runner/tests/container_podman.rs` convention. Configure
`ACT_CONTAINER_HOST` and `ACT_CONTAINER_IMAGE` to point at a Docker-compatible
daemon and a locally cached Linux image.
