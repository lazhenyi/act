//! End-to-end test of the split scheduler/worker flow over loopback HTTP.

use std::sync::Arc;
use std::time::Duration;

use act_container::{BollardRuntime, ContainerRuntime, DEFAULT_TIMEOUT};
use act_protocol::{
    PROTOCOL_VERSION, RunOptions, RunState, SubmitRunRequest, WorkflowFile, WorkspaceSpec,
};
use act_scheduler::{
    Scheduler, SchedulerClient, SchedulerClientTls, SchedulerConfig, SchedulerError, SchedulerTls,
};
use act_worker::{Worker, WorkerOptions};
use tokio_util::sync::CancellationToken;

fn workflow_source() -> String {
    let (shell, output_cmd) = if cfg!(windows) {
        ("cmd", "echo ::set-output name=version::1.2.3")
    } else {
        ("bash", "echo \"::set-output name=version::1.2.3\"")
    };
    format!(
        r#"name: CI
on: push
jobs:
  build:
    runs-on: linux
    outputs:
      version: ${{{{ steps.v.outputs.version }}}}
    steps:
      - id: v
        shell: {shell}
        run: {output_cmd}
      - shell: {shell}
        run: echo hello-from-build
  test:
    needs: build
    runs-on: linux
    steps:
      - shell: {shell}
        run: echo version=${{{{ needs.build.outputs.version }}}}
      - shell: {shell}
        run: echo secret=${{{{ secrets.TOP_SECRET }}}}
"#
    )
}

async fn wait_terminal(client: &SchedulerClient, run_id: &str) -> act_protocol::RunStatusResponse {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    loop {
        let status = client.status(run_id).await.expect("status");
        if status.state != RunState::InProgress {
            return status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for run {run_id}; last status: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worker_executes_staged_jobs_and_masks_secrets() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source_dir = dir.path().join("repo");
    std::fs::create_dir_all(&source_dir).expect("repo dir");
    std::fs::write(source_dir.join("data.txt"), "fixture").expect("write fixture");

    let mut config = SchedulerConfig::new("127.0.0.1:0", "enroll-secret");
    config.state_dir = Some(dir.path().join("scheduler-state"));
    config.lease_ttl_ms = 2_000;
    config.lease_renew_ms = 200;
    config.heartbeat_interval_ms = 100;
    config.poll_timeout_ms = 200;
    config.housekeeping_interval_ms = 100;
    let scheduler = Scheduler::start(config).await.expect("start scheduler");
    let base_url = scheduler.base_url().to_owned();

    let mut worker_options = WorkerOptions::new(&base_url, "enroll-secret", "worker-1");
    worker_options.labels = vec!["linux".to_owned()];
    worker_options.workspace_root = dir.path().join("worker-workspaces");
    worker_options.action_cache_dir = dir.path().join("worker-action-cache");
    let worker = Worker::new(worker_options);
    let worker_shutdown = CancellationToken::new();
    let worker_token = worker_shutdown.clone();
    let worker_task = tokio::spawn(async move { worker.run(worker_token).await });

    let client = SchedulerClient::new(&base_url, "enroll-secret").expect("client");
    let request = SubmitRunRequest {
        protocol_version: PROTOCOL_VERSION,
        event_name: "push".to_owned(),
        event_json: "{}".to_owned(),
        workflows: vec![WorkflowFile {
            path: "ci.yml".to_owned(),
            content: workflow_source(),
        }],
        options: RunOptions {
            actor: "tester".to_owned(),
            secrets: std::collections::BTreeMap::from([(
                "TOP_SECRET".to_owned(),
                "supersecret123".to_owned(),
            )]),
            workspace: Some(WorkspaceSpec::LocalPath {
                path: source_dir.to_string_lossy().into_owned(),
            }),
            ..RunOptions::default()
        },
    };
    let submitted = client.submit(&request).await.expect("submit");
    assert_eq!(submitted.job_count, 2);
    let status = wait_terminal(&client, &submitted.run_id).await;
    if status.state != RunState::Success {
        let logs = client.logs(&submitted.run_id).await.expect("logs");
        eprintln!("failure logs:\n{}", logs.logs);
    }
    assert_eq!(status.state, RunState::Success, "status: {status:?}");
    assert_eq!(status.jobs.len(), 2);
    assert!(
        status
            .jobs
            .iter()
            .all(|job| job.state == act_protocol::JobState::Success)
    );
    assert!(
        status
            .jobs
            .iter()
            .all(|job| job.worker_id.as_deref() == Some("worker-1"))
    );

    let logs = client.logs(&submitted.run_id).await.expect("logs");
    assert!(!logs.logs.is_empty(), "expected captured logs");
    assert!(
        logs.logs.contains("version=1.2.3"),
        "dependency outputs were not propagated: {}",
        logs.logs
    );
    assert!(
        !logs.logs.contains("supersecret123"),
        "secret leaked into logs: {}",
        logs.logs
    );

    worker_shutdown.cancel();
    worker_task.await.expect("worker join").expect("worker run");
    scheduler.shutdown().await;
}

fn write_self_signed_tls(
    dir: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned(), "127.0.0.1".to_owned()])
            .expect("generate self-signed certificate");
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    std::fs::write(&cert_path, certified.cert.pem()).expect("write cert");
    std::fs::write(&key_path, certified.signing_key.serialize_pem()).expect("write key");
    let digest = <sha2::Sha256 as sha2::Digest>::digest(certified.cert.der().as_ref());
    let fingerprint: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    (cert_path, key_path, fingerprint)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_scheduler_runs_worker_with_ca_and_fingerprint_and_rejects_untrusted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (cert_path, key_path, fingerprint) = write_self_signed_tls(dir.path());

    let mut config = SchedulerConfig::new("127.0.0.1:0", "enroll-secret");
    config.state_dir = Some(dir.path().join("scheduler-state"));
    config.tls = Some(SchedulerTls {
        cert_path: cert_path.clone(),
        key_path,
    });
    config.lease_ttl_ms = 2_000;
    config.lease_renew_ms = 200;
    config.heartbeat_interval_ms = 100;
    config.poll_timeout_ms = 200;
    config.housekeeping_interval_ms = 100;
    let scheduler = Scheduler::start(config).await.expect("start tls scheduler");
    let base_url = scheduler.base_url().to_owned();
    assert!(base_url.starts_with("https://"), "base_url={base_url}");

    // Default trust store must reject the self-signed certificate.
    let untrusted = SchedulerClient::new(&base_url, "enroll-secret").expect("client");
    let probe = SubmitRunRequest {
        protocol_version: PROTOCOL_VERSION,
        event_name: "push".to_owned(),
        event_json: "{}".to_owned(),
        workflows: vec![WorkflowFile {
            path: "ci.yml".to_owned(),
            content: workflow_source(),
        }],
        options: RunOptions::default(),
    };
    assert!(
        untrusted.submit(&probe).await.is_err(),
        "must reject untrusted TLS"
    );

    // Wrong fingerprint must reject as well.
    let wrong_fingerprint = SchedulerClient::with_tls(
        &base_url,
        "enroll-secret",
        &SchedulerClientTls {
            tls_fingerprint: Some("00".repeat(32)),
            ..SchedulerClientTls::default()
        },
    )
    .expect("client");
    assert!(wrong_fingerprint.submit(&probe).await.is_err());

    // CA file trust works for admin calls.
    let ca_client = SchedulerClient::with_tls(
        &base_url,
        "enroll-secret",
        &SchedulerClientTls {
            ca_cert_path: Some(cert_path.clone()),
            ..SchedulerClientTls::default()
        },
    )
    .expect("ca client");
    let wrong = SchedulerClient::with_tls(
        &base_url,
        "wrong-token",
        &SchedulerClientTls {
            ca_cert_path: Some(cert_path.clone()),
            ..SchedulerClientTls::default()
        },
    )
    .expect("client");
    assert!(wrong.submit(&probe).await.is_err());

    // Worker trusts the certificate by fingerprint and completes a job.
    let mut worker_options = WorkerOptions::new(&base_url, "enroll-secret", "tls-worker");
    worker_options.labels = vec!["linux".to_owned()];
    worker_options.workspace_root = dir.path().join("worker-workspaces");
    worker_options.action_cache_dir = dir.path().join("worker-action-cache");
    worker_options.tls_fingerprint = Some(fingerprint);
    let worker = Worker::new(worker_options);
    let worker_shutdown = CancellationToken::new();
    let worker_token = worker_shutdown.clone();
    let worker_task = tokio::spawn(async move { worker.run(worker_token).await });

    let submitted = ca_client.submit(&probe).await.expect("submit over TLS");
    let status = wait_terminal(&ca_client, &submitted.run_id).await;
    assert_eq!(status.state, RunState::Success, "status: {status:?}");

    worker_shutdown.cancel();
    worker_task.await.expect("worker join").expect("worker run");
    scheduler.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_workspace_is_checked_out_for_job_attempt() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "--quiet"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(repo.join("data.txt"), "git-fixture-content").expect("write file");
    git(&["add", "data.txt"]);
    git(&["commit", "--quiet", "-m", "fixture"]);
    let sha = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .expect("rev-parse")
            .stdout,
    )
    .expect("utf8");
    let sha = sha.trim().to_owned();

    let (shell, read_cmd) = if cfg!(windows) {
        ("cmd", "findstr git-fixture-content data.txt")
    } else {
        ("bash", "grep -q git-fixture-content data.txt")
    };
    let workflow = format!(
        r#"name: GitWorkspace
on: push
jobs:
  read:
    runs-on: linux
    steps:
      - uses: actions/checkout@v4
      - shell: {shell}
        run: {read_cmd}
"#
    );
    let mut config = SchedulerConfig::new("127.0.0.1:0", "enroll-secret");
    config.state_dir = Some(dir.path().join("state"));
    config.poll_timeout_ms = 200;
    config.lease_ttl_ms = 2_000;
    config.lease_renew_ms = 200;
    config.heartbeat_interval_ms = 100;
    config.housekeeping_interval_ms = 100;
    let scheduler = Scheduler::start(config).await.expect("start scheduler");
    let base_url = scheduler.base_url().to_owned();

    let mut options = WorkerOptions::new(&base_url, "enroll-secret", "git-worker");
    options.labels = vec!["linux".to_owned()];
    options.workspace_root = dir.path().join("worker");
    options.action_cache_dir = dir.path().join("worker-cache");
    let worker = Worker::new(options);
    let shutdown = CancellationToken::new();
    let worker_shutdown = shutdown.clone();
    let worker_task = tokio::spawn(async move { worker.run(worker_shutdown).await });

    let client = SchedulerClient::new(&base_url, "enroll-secret").expect("client");
    let request = SubmitRunRequest {
        protocol_version: PROTOCOL_VERSION,
        event_name: "push".to_owned(),
        event_json: "{}".to_owned(),
        workflows: vec![WorkflowFile {
            path: "git.yml".to_owned(),
            content: workflow,
        }],
        options: RunOptions {
            workspace: Some(WorkspaceSpec::Git {
                url: repo.to_string_lossy().into_owned(),
                sha,
                ref_name: String::new(),
                token: String::new(),
            }),
            ..RunOptions::default()
        },
    };
    let submitted = client.submit(&request).await.expect("submit");
    let status = wait_terminal(&client, &submitted.run_id).await;
    assert_eq!(status.state, RunState::Success, "status: {status:?}");
    let logs = client.logs(&submitted.run_id).await.expect("logs");
    assert!(logs.logs.contains("Job succeeded"), "logs: {}", logs.logs);

    shutdown.cancel();
    worker_task.await.expect("worker join").expect("worker run");
    scheduler.shutdown().await;
}

/// Real-daemon container job verification for split mode.
///
/// Runs only when `ACT_CONTAINER_INTEGRATION=1` so the default test suite
/// stays hermetic. Configure `ACT_CONTAINER_HOST` (default rootless WSL Podman
/// socket) and a locally cached Linux image with `ACT_CONTAINER_IMAGE`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn container_job_runs_through_worker_with_real_daemon() {
    if std::env::var("ACT_CONTAINER_INTEGRATION").ok().as_deref() != Some("1") {
        return;
    }
    let host = std::env::var("ACT_CONTAINER_HOST")
        .unwrap_or_else(|_| "unix:///run/user/1001/podman/podman.sock".to_owned());
    let image = std::env::var("ACT_CONTAINER_IMAGE")
        .unwrap_or_else(|_| "docker.io/library/alpine:3.20".to_owned());
    let runtime =
        Arc::new(BollardRuntime::connect(&host, DEFAULT_TIMEOUT).expect("connect daemon"));

    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = SchedulerConfig::new("127.0.0.1:0", "enroll-secret");
    config.state_dir = Some(dir.path().join("state"));
    config.poll_timeout_ms = 200;
    config.lease_ttl_ms = 30_000;
    config.lease_renew_ms = 500;
    config.heartbeat_interval_ms = 250;
    config.housekeeping_interval_ms = 250;
    let scheduler = Scheduler::start(config).await.expect("start scheduler");
    let base_url = scheduler.base_url().to_owned();

    let mut options = WorkerOptions::new(&base_url, "enroll-secret", "container-worker");
    options.workspace_root = dir.path().join("worker");
    options.action_cache_dir = dir.path().join("worker-cache");
    options.platforms.insert("ubuntu-latest".to_owned(), image);
    let worker = Worker::new(options).with_container_runtime(runtime as Arc<dyn ContainerRuntime>);
    let shutdown = CancellationToken::new();
    let worker_shutdown = shutdown.clone();
    let worker_task = tokio::spawn(async move { worker.run(worker_shutdown).await });

    let client = SchedulerClient::new(&base_url, "enroll-secret").expect("client");
    let request = SubmitRunRequest {
        protocol_version: PROTOCOL_VERSION,
        event_name: "push".to_owned(),
        event_json: "{}".to_owned(),
        workflows: vec![WorkflowFile {
            path: "container.yml".to_owned(),
            content: r#"name: Container
on: push
jobs:
  box:
    runs-on: ubuntu-latest
    steps:
      - shell: sh
        run: echo container-job-ok
"#
            .to_owned(),
        }],
        options: RunOptions::default(),
    };
    let submitted = client.submit(&request).await.expect("submit");
    let status = wait_terminal(&client, &submitted.run_id).await;
    if status.state != RunState::Success {
        let logs = client.logs(&submitted.run_id).await.expect("logs");
        eprintln!("container job failure logs:\n{}", logs.logs);
    }
    assert_eq!(status.state, RunState::Success, "status: {status:?}");
    let logs = client.logs(&submitted.run_id).await.expect("logs");
    assert!(
        logs.logs.contains("container-job-ok"),
        "container output missing from logs: {}",
        logs.logs
    );

    shutdown.cancel();
    worker_task.await.expect("worker join").expect("worker run");
    scheduler.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dynamic_matrix_runs_on_labels_route_to_matching_workers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (shell, _) = if cfg!(windows) {
        ("cmd", "")
    } else {
        ("bash", "")
    };
    let source = format!(
        r#"name: Matrix
on: push
jobs:
  build:
    runs-on: ${{{{ matrix.runner }}}}
    strategy:
      fail-fast: false
      matrix:
        runner: [linux-x64, windows-x64]
    steps:
      - shell: {shell}
        run: echo matrix-os=${{{{ matrix.runner }}}}
"#
    );
    let mut config = SchedulerConfig::new("127.0.0.1:0", "enroll-secret");
    config.state_dir = Some(dir.path().join("state"));
    config.poll_timeout_ms = 200;
    config.lease_ttl_ms = 2_000;
    config.lease_renew_ms = 200;
    config.heartbeat_interval_ms = 100;
    config.housekeeping_interval_ms = 100;
    let scheduler = Scheduler::start(config).await.expect("start scheduler");
    let base_url = scheduler.base_url().to_owned();

    let mut handles = Vec::new();
    let mut shutdowns = Vec::new();
    for (id, label) in [
        ("worker-linux", "linux-x64"),
        ("worker-windows", "windows-x64"),
    ] {
        let mut options = WorkerOptions::new(&base_url, "enroll-secret", id);
        options.labels = vec![label.to_owned()];
        options.workspace_root = dir.path().join(id);
        options.action_cache_dir = dir.path().join(format!("{id}-cache"));
        let worker = Worker::new(options);
        let shutdown = CancellationToken::new();
        shutdowns.push(shutdown.clone());
        handles.push(tokio::spawn(async move { worker.run(shutdown).await }));
    }

    let client = SchedulerClient::new(&base_url, "enroll-secret").expect("client");
    let request = SubmitRunRequest {
        protocol_version: PROTOCOL_VERSION,
        event_name: "push".to_owned(),
        event_json: "{}".to_owned(),
        workflows: vec![WorkflowFile {
            path: "matrix.yml".to_owned(),
            content: source,
        }],
        options: RunOptions::default(),
    };
    let submitted = client.submit(&request).await.expect("submit");
    assert_eq!(submitted.job_count, 2, "matrix must split into two jobs");
    let status = wait_terminal(&client, &submitted.run_id).await;
    assert_eq!(status.state, RunState::Success, "status: {status:?}");
    assert_eq!(status.jobs.len(), 2);
    let mut routed = std::collections::BTreeMap::new();
    for job in &status.jobs {
        assert_eq!(job.state, act_protocol::JobState::Success);
        routed.insert(
            job.labels.join(","),
            job.worker_id.clone().unwrap_or_default(),
        );
        assert!(
            job.job_name.contains("runner="),
            "matrix job name should include combination: {}",
            job.job_name
        );
    }
    assert_eq!(
        routed.get("linux-x64").map(String::as_str),
        Some("worker-linux")
    );
    assert_eq!(
        routed.get("windows-x64").map(String::as_str),
        Some("worker-windows")
    );
    let logs = client.logs(&submitted.run_id).await.expect("logs");
    assert!(
        logs.logs.contains("matrix-os=linux-x64"),
        "logs: {}",
        logs.logs
    );
    assert!(
        logs.logs.contains("matrix-os=windows-x64"),
        "logs: {}",
        logs.logs
    );

    for shutdown in shutdowns {
        shutdown.cancel();
    }
    for handle in handles {
        handle.await.expect("worker join").expect("worker run");
    }
    scheduler.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_loopback_plaintext_requires_explicit_override() {
    let mut config = SchedulerConfig::new("0.0.0.0:0", "enroll-secret");
    config.poll_timeout_ms = 50;
    let error = Scheduler::start(config)
        .await
        .err()
        .expect("plaintext on non-loopback must be rejected");
    assert!(
        matches!(error, SchedulerError::InsecureHttpNotAllowed { .. }),
        "unexpected error: {error}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_wrong_admin_token_and_cancels_pending_runs() {
    let mut config = SchedulerConfig::new("127.0.0.1:0", "enroll-secret");
    config.poll_timeout_ms = 50;
    let scheduler = Scheduler::start(config).await.expect("start scheduler");
    let base_url = scheduler.base_url().to_owned();

    let wrong = SchedulerClient::new(&base_url, "wrong-token").expect("client");
    let request = SubmitRunRequest {
        protocol_version: PROTOCOL_VERSION,
        event_name: "push".to_owned(),
        event_json: "{}".to_owned(),
        workflows: vec![WorkflowFile {
            path: "ci.yml".to_owned(),
            content: workflow_source(),
        }],
        options: RunOptions::default(),
    };
    let error = wrong.submit(&request).await.expect_err("must reject");
    assert!(error.to_string().contains("returned"));

    let client = SchedulerClient::new(&base_url, "enroll-secret").expect("client");
    let submitted = client.submit(&request).await.expect("submit");
    let cancelled = client.cancel(&submitted.run_id).await.expect("cancel");
    assert_eq!(cancelled.state, RunState::Cancelled);
    assert!(
        cancelled
            .jobs
            .iter()
            .all(|job| job.state == act_protocol::JobState::Cancelled)
    );
    scheduler.shutdown().await;
}
