//! Real-daemon integration test for [`BollardRuntime`].
//!
//! Runs only when `ACT_CONTAINER_INTEGRATION=1` so the default workspace test
//! suite stays hermetic on machines without a daemon. The default socket is
//! the rootless WSL Podman socket; override with `ACT_CONTAINER_HOST`
//! (`unix:///...`, `npipe://...`, or `tcp://...`) and `ACT_CONTAINER_IMAGE`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use act_container::archive::{read_first_file_from_tar, tar_archive_from_entries};
use act_container::{
    BollardRuntime, ContainerId, ContainerName, ContainerPath, ContainerRuntime, ContainerSpec,
    ExecRequest, ExitCode, FileEntry, Health, ImageRef, LogStream, LogsRequest, Mount, NetworkName,
    Platform, RemoveContainerRequest, VolumeName, log_sink,
};
use tokio_util::sync::CancellationToken;

const DEFAULT_HOST: &str = "unix:///run/user/1001/podman/podman.sock";
const DEFAULT_IMAGE: &str = "docker.io/library/alpine:3.20";

fn enabled() -> bool {
    std::env::var("ACT_CONTAINER_INTEGRATION").ok().as_deref() == Some("1")
}

fn unique_suffix() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock before epoch")
            .as_millis()
    )
}

struct Captured {
    events: Mutex<Vec<(LogStream, Vec<u8>)>>,
}

impl Captured {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
        })
    }

    fn text(&self, stream: LogStream) -> String {
        let events = self.events.lock().expect("captured sink poisoned");
        let mut bytes = Vec::new();
        for (kind, chunk) in events.iter() {
            if *kind == stream {
                bytes.extend_from_slice(chunk);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

struct Sink(Arc<Captured>);

impl act_container::LogSink for Sink {
    fn write(&self, stream: LogStream, bytes: &[u8]) {
        self.0
            .events
            .lock()
            .expect("captured sink poisoned")
            .push((stream, bytes.to_vec()));
    }
}

async fn cleanup(
    runtime: &BollardRuntime,
    container_names: &[String],
    network: Option<&str>,
    volume: Option<&str>,
) {
    for name in container_names {
        if let Ok(parsed) = ContainerName::new(name.clone())
            && let Ok(Some(id)) = runtime.find_container(&parsed).await
        {
            let _ = runtime
                .remove_container(&id, &RemoveContainerRequest::default())
                .await;
        }
    }
    if let Some(network) = network
        && let Ok(name) = NetworkName::new(network.to_owned())
    {
        let _ = runtime.remove_network(&name).await;
    }
    if let Some(volume) = volume
        && let Ok(name) = VolumeName::new(volume.to_owned())
    {
        let _ = runtime.remove_volume(&name, true).await;
    }
}

async fn lifecycle(
    runtime: &BollardRuntime,
    image: &ImageRef,
) -> Result<(), act_container::ContainerError> {
    // --- ping / version ---
    let info = runtime.ping().await?;
    assert!(!info.version.is_empty(), "daemon version must be reported");
    assert!(
        !info.api_version.is_empty(),
        "daemon API version must be reported"
    );
    eprintln!(
        "[podman-it] ping version={} api={} os={} arch={}",
        info.version, info.api_version, info.os, info.arch
    );

    // --- images: local existence and missing checks ---
    assert!(runtime.image_exists(image, None).await?);
    let linux_amd64 = Platform::new("linux", "amd64")?;
    assert!(runtime.image_exists(image, Some(&linux_amd64)).await?);
    let windows_amd64 = Platform::new("windows", "amd64")?;
    assert!(!runtime.image_exists(image, Some(&windows_amd64)).await?);
    let missing = ImageRef::new("library/alpine:this-random-tag-will-never-exist")?;
    assert!(!runtime.image_exists(&missing, None).await?);
    assert!(!runtime.remove_image(&missing, false, false).await?);
    // Cached image: ensure_image with force=false is a local no-op.
    runtime
        .ensure_image(&act_container::EnsureImageRequest {
            image: image.clone(),
            platform: Some(linux_amd64.clone()),
            force: false,
            auth: None,
        })
        .await?;
    eprintln!("[podman-it] image checks passed for {image}");

    let suffix = unique_suffix();
    let name_one = format!("act-s09-exit-{suffix}");
    let name_two = format!("act-s09-exec-{suffix}");
    let volume = format!("act-s09-vol-{suffix}");
    let network = NetworkName::new(format!("act-s09-net-{suffix}"))?;

    // --- container lifecycle: create/start/wait/logs/inspect ---
    let mut spec = ContainerSpec::new(image.clone());
    spec.name = Some(ContainerName::new(name_one.clone())?);
    spec.cmd = vec![
        "sh".into(),
        "-c".into(),
        "echo out-line; echo err-line >&2; exit 7".into(),
    ];
    spec.env = vec!["FOO=bar".into()];
    spec.working_dir = Some("/tmp".into());
    spec.labels.insert("act.test".into(), "s09".into());
    let id: ContainerId = runtime.create_container(&spec).await?;
    let created = runtime.inspect_container(&id).await?;
    assert_eq!(created.name, name_one);
    assert!(!created.running);
    assert_eq!(created.health, Health::Healthy);
    assert!(created.env.iter().any(|entry| entry == "FOO=bar"));
    assert_eq!(created.working_dir.as_deref(), Some("/tmp"));
    assert_eq!(
        created.labels.get("act.test").map(String::as_str),
        Some("s09")
    );

    runtime.start_container(&id).await?;
    let token = CancellationToken::new();
    let exit = runtime.wait_container(&id, &token).await?;
    assert_eq!(exit, ExitCode(7));

    let captured = Captured::new();
    let captured_arc = captured.clone();
    let sink: act_container::LogSinkRef = Arc::new(Sink(captured_arc));
    runtime
        .logs(
            &id,
            &LogsRequest::default(),
            &sink,
            &CancellationToken::new(),
        )
        .await?;
    assert!(captured.text(LogStream::Stdout).contains("out-line"));
    assert!(captured.text(LogStream::Stderr).contains("err-line"));
    let exited = runtime.inspect_container(&id).await?;
    assert_eq!(exited.state, "exited");
    assert_eq!(exited.exit_code, Some(7));
    runtime
        .remove_container(&id, &RemoveContainerRequest::default())
        .await?;
    // Removing again is idempotent.
    runtime
        .remove_container(&id, &RemoveContainerRequest::default())
        .await?;
    eprintln!("[podman-it] lifecycle create/start/wait(7)/logs/inspect/remove passed");

    // --- copy, exec, cancellation, volume ---
    let mut spec = ContainerSpec::new(image.clone());
    spec.name = Some(ContainerName::new(name_two.clone())?);
    spec.cmd = vec!["sh".into(), "-c".into(), "sleep 60".into()];
    spec.mounts.push(Mount::Volume {
        source: Some(volume.clone()),
        target: "/act-vol".into(),
        read_only: false,
    });
    let id = runtime.create_container(&spec).await?;
    runtime.start_container(&id).await?;

    let entries = vec![FileEntry::new(
        "data.txt",
        0o644,
        b"roundtrip-body".to_vec(),
    )];
    runtime
        .copy_files(&id, &ContainerPath::new("/tmp")?, &entries)
        .await?;
    let archive = runtime
        .copy_from_container(&id, &ContainerPath::new("/tmp/data.txt")?)
        .await?;
    assert_eq!(read_first_file_from_tar(&archive)?, "roundtrip-body");

    let nested = tar_archive_from_entries(
        &[FileEntry::new("nested.txt", 0o644, b"nested-body".to_vec())],
        0,
        0,
    )?;
    runtime
        .copy_archive_to_dir(&id, &ContainerPath::new("/tmp/act-s09-dir")?, &nested)
        .await?;

    let captured = Captured::new();
    let sink: act_container::LogSinkRef = log_sink({
        let captured = captured.clone();
        move |stream, bytes| {
            captured
                .events
                .lock()
                .expect("captured sink poisoned")
                .push((stream, bytes.to_vec()));
        }
    });
    let exit = runtime
        .exec(
            &id,
            &ExecRequest::new([
                "sh",
                "-c",
                "cat /tmp/data.txt; cat /tmp/act-s09-dir/nested.txt",
            ]),
            &sink,
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(exit, ExitCode(0));
    let stdout = captured.text(LogStream::Stdout);
    assert!(stdout.contains("roundtrip-body"), "stdout: {stdout}");
    assert!(stdout.contains("nested-body"), "stdout: {stdout}");

    let captured = Captured::new();
    let sink: act_container::LogSinkRef = log_sink({
        let captured = captured.clone();
        move |stream, bytes| {
            captured
                .events
                .lock()
                .expect("captured sink poisoned")
                .push((stream, bytes.to_vec()));
        }
    });
    let exit = runtime
        .exec(
            &id,
            &ExecRequest::new(["sh", "-c", "echo exec-stderr >&2; exit 3"]),
            &sink,
            &CancellationToken::new(),
        )
        .await?;
    assert_eq!(exit, ExitCode(3));
    assert!(captured.text(LogStream::Stderr).contains("exec-stderr"));

    // Cancellation of wait_container on a long-running container.
    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    let waiter = {
        let runtime = runtime.clone();
        let id = id.clone();
        tokio::spawn(async move { runtime.wait_container(&id, &cancel_clone).await })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    cancel.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(10), waiter)
        .await
        .expect("wait task did not finish after cancel")
        .expect("wait task panicked");
    assert!(matches!(
        outcome,
        Err(act_container::ContainerError::Cancelled)
    ));

    runtime
        .remove_container(&id, &RemoveContainerRequest::default())
        .await?;
    runtime
        .remove_volume(&VolumeName::new(volume.clone())?, true)
        .await?;
    runtime
        .remove_volume(&VolumeName::new(volume.clone())?, true)
        .await?;
    eprintln!("[podman-it] copy/exec/exit3/cancel/volume passed");

    // --- network lifecycle ---
    runtime.create_network(&network).await?;
    runtime.create_network(&network).await?;
    runtime.remove_network(&network).await?;
    runtime.remove_network(&network).await?;
    eprintln!("[podman-it] network create/idempotent/remove passed");

    // Cleanup by name in case anything above left artifacts.
    cleanup(
        runtime,
        &[name_one.clone(), name_two.clone()],
        Some(network.as_str()),
        Some(&volume),
    )
    .await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn podman_runtime_lifecycle() {
    if !enabled() {
        eprintln!("skipping podman integration test: set ACT_CONTAINER_INTEGRATION=1");
        return;
    }
    let host = std::env::var("ACT_CONTAINER_HOST").unwrap_or_else(|_| DEFAULT_HOST.to_owned());
    let image_name =
        std::env::var("ACT_CONTAINER_IMAGE").unwrap_or_else(|_| DEFAULT_IMAGE.to_owned());
    let runtime =
        BollardRuntime::connect(&host, Duration::from_secs(30)).expect("connect to daemon");
    let image = ImageRef::new(image_name.clone()).expect("valid image");
    eprintln!("[podman-it] host={host} image={image_name}");

    let result = lifecycle(&runtime, &image).await;
    // Best-effort cleanup by fixed prefixes derived from this process.
    cleanup(&runtime, &[], None, None).await;
    if let Err(err) = result {
        panic!("podman integration failed: {err}");
    }
    eprintln!("[podman-it] all checks passed");
}
