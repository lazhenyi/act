//! Container configuration and runner-path tests for S10.
//!
//! Pure helpers cover bind and volume mount resolution, network naming, and
//! port/credential behavior. Runner tests use a hand-written fake
//! `ContainerRuntime` through the public `Runner::with_container_runtime` seam
//! so no daemon is required.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use act_container::archive::tar_archive_from_entries;
use act_container::{
    CancellationToken, ContainerError, ContainerId, ContainerInfo, ContainerPath, ContainerRuntime,
    ContainerSpec, ContainerSummary, DaemonInfo, ExecRequest, ExitCode, FileEntry, Health,
    ImageInfo, ImageRef, LogSinkRef, LogsRequest, NetworkName, Platform, PullImageRequest,
    RemoveContainerRequest, VolumeName,
};
use act_core::logging::{EventSink, LogEvent};
use act_runner::{
    Config, Runner, create_container_name, get_binds_and_mounts,
    get_docker_daemon_socket_mount_path, get_service_binds_and_mounts, job_container_network_mode,
    parse_container_platform, parse_port_specs, resolve_network_name, to_container_path,
};
use act_workflow::RawValue;
use act_workflow::parse_workflow;
use act_workflow::planner::WorkflowPlanner;
use async_trait::async_trait;

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<LogEvent>>,
}

impl RecordingSink {
    fn messages(&self) -> Vec<String> {
        self.events
            .lock()
            .expect("lock")
            .iter()
            .map(|event| event.message.clone())
            .collect()
    }
}

impl EventSink for RecordingSink {
    fn emit(&self, event: &LogEvent) {
        self.events.lock().expect("lock").push(event.clone());
    }
}

fn base_config(workdir: &str) -> Config {
    Config {
        workdir: workdir.to_owned(),
        event_name: "push".to_owned(),
        container_daemon_socket: "unix:///tmp/act-test-docker.sock".to_owned(),
        container_network_mode: "host".to_owned(),
        no_cache_server: true,
        ..Config::default()
    }
}

fn job_with_container(volumes: &[&str]) -> act_workflow::workflow::Job {
    let mut entries = vec![("image".to_owned(), RawValue::String("alpine".to_owned()))];
    if !volumes.is_empty() {
        entries.push((
            "volumes".to_owned(),
            RawValue::Sequence(
                volumes
                    .iter()
                    .map(|volume| RawValue::String((*volume).to_owned()))
                    .collect(),
            ),
        ));
    }
    act_workflow::workflow::Job {
        raw_container: RawValue::Mapping(entries),
        ..act_workflow::workflow::Job::default()
    }
}

// Bind and mount resolution, including the Linux bind/mount split.
#[test]
fn go_test_get_binds_and_mounts() {
    let config = Config {
        workdir: "/mnt/linux".to_owned(),
        bind_workdir: true,
        ..Config::default()
    };
    let (binds, _) = get_binds_and_mounts(&config, None, "act-job", "/mnt/linux").unwrap();
    assert!(
        binds
            .iter()
            .any(|bind| bind.starts_with("/mnt/linux:/mnt/linux"))
    );
    assert!(
        binds
            .iter()
            .any(|bind| bind == "/var/run/docker.sock:/var/run/docker.sock")
    );

    let config = Config {
        workdir: "/mnt/path with spaces/linux".to_owned(),
        bind_workdir: false,
        container_daemon_socket: "-".to_owned(),
        ..Config::default()
    };
    let (binds, mounts) =
        get_binds_and_mounts(&config, None, "act-job", "/mnt/path with spaces/linux").unwrap();
    assert!(binds.is_empty());
    assert!(mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == "act-job" && target == "/mnt/path with spaces/linux"
    )));
    assert!(mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == "act-job-env" && target == "/var/run/act"
    )));
    assert!(mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == "act-toolcache" && target == "/opt/hostedtoolcache"
    )));
}

#[test]
fn to_container_path_matches_platform_rules() {
    if cfg!(windows) {
        assert_eq!(
            to_container_path(r"C:\Users\TestPath\MyTestPath").unwrap(),
            "/mnt/c/Users/TestPath/MyTestPath"
        );
        assert_eq!(
            to_container_path(r"C:\Users\Test Path with Spaces\MyTestPath").unwrap(),
            "/mnt/c/Users/Test Path with Spaces/MyTestPath"
        );
        assert!(to_container_path("/LinuxPathOnWindowsShouldFail").is_err());
    } else {
        assert_eq!(
            to_container_path("/mnt/path with spaces/linux").unwrap(),
            "/mnt/path with spaces/linux"
        );
    }
}

// Container volume mount cases.
#[test]
fn go_test_container_volume_mounts() {
    let config = Config {
        workdir: "/workspace".to_owned(),
        container_daemon_socket: "-".to_owned(),
        ..Config::default()
    };
    let job = job_with_container(&["/volume"]);
    let (binds, mounts) =
        get_binds_and_mounts(&config, Some(&job), "act-job", "/workspace").unwrap();
    assert!(binds.contains(&"/volume".to_owned()));
    assert!(!mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), .. } if source == "/volume"
    )));

    let job = job_with_container(&["/path/to/file/on/host:/volume"]);
    let (binds, mounts) =
        get_binds_and_mounts(&config, Some(&job), "act-job", "/workspace").unwrap();
    assert!(binds.contains(&"/path/to/file/on/host:/volume".to_owned()));
    assert!(!mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { target, .. } if target == "/volume"
    )));

    let job = job_with_container(&["volume-id:/volume"]);
    let (_, mounts) = get_binds_and_mounts(&config, Some(&job), "act-job", "/workspace").unwrap();
    assert!(mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == "volume-id" && target == "/volume"
    )));
}

#[test]
fn go_test_service_binds_and_mounts_and_socket_paths() {
    let config = Config {
        container_daemon_socket: "-".to_owned(),
        ..Config::default()
    };
    let (binds, mounts) = get_service_binds_and_mounts(
        &config,
        &[
            "/host-file:/mnt".to_owned(),
            "data:/var/lib/data".to_owned(),
        ],
    );
    assert_eq!(binds, vec!["/host-file:/mnt".to_owned()]);
    assert!(mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == "data" && target == "/var/lib/data"
    )));

    assert_eq!(
        get_docker_daemon_socket_mount_path("unix:///run/user/1001/podman/podman.sock"),
        "/run/user/1001/podman/podman.sock"
    );
    assert_eq!(
        get_docker_daemon_socket_mount_path("npipe:////./pipe/docker_engine"),
        "/var/run/docker.sock"
    );
    assert_eq!(
        get_docker_daemon_socket_mount_path("tcp://127.0.0.1:2375"),
        "/var/run/docker.sock"
    );
    assert_eq!(
        get_docker_daemon_socket_mount_path("/var/run/docker.sock"),
        "/var/run/docker.sock"
    );
}

// Network name selection and job container network mode.
#[test]
fn go_test_network_name_and_job_container_network_mode() {
    assert_eq!(
        resolve_network_name("job", "act-x", true, "host"),
        ("act-x-job-network".to_owned(), true)
    );
    assert_eq!(
        resolve_network_name("job", "act-x", false, ""),
        ("host".to_owned(), false)
    );
    assert_eq!(
        resolve_network_name("job", "act-x", false, "bridge"),
        ("bridge".to_owned(), false)
    );
    assert_eq!(
        resolve_network_name("job", "act-x", true, "bridge"),
        ("act-x-job-network".to_owned(), true)
    );

    let config = Config {
        container_network_mode: String::new(),
        ..Config::default()
    };
    assert_eq!(
        job_container_network_mode(&config, false, "host"),
        "host".to_owned()
    );
    assert_eq!(
        job_container_network_mode(&config, true, "act-x-job-network"),
        "act-x-job-network".to_owned()
    );
    let config = base_config("/w");
    assert_eq!(
        job_container_network_mode(&config, true, "act-x-job-network"),
        "act-x-job-network".to_owned()
    );
    assert_eq!(
        job_container_network_mode(&config, false, "act-x-job-network"),
        "host".to_owned()
    );
    let config = Config {
        container_network_mode: "bridge".to_owned(),
        ..Config::default()
    };
    assert_eq!(
        job_container_network_mode(&config, true, "act-x-job-network"),
        "act-x-job-network".to_owned()
    );
    assert_eq!(
        job_container_network_mode(&config, false, "act-x-job-network"),
        "bridge".to_owned()
    );
}

#[test]
fn host_and_bridge_artifact_address_selection() {
    let outbound = act_core::net::outbound_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    assert_eq!(
        act_artifacts::listen_address("linux", "host", false, "", false),
        "127.0.0.1"
    );
    assert_eq!(
        act_artifacts::listen_address("linux", "", false, "", false),
        "127.0.0.1"
    );
    assert_eq!(
        act_artifacts::listen_address("linux", "bridge", false, "", false),
        outbound
    );
    assert_eq!(
        act_artifacts::listen_address("linux", "host", true, "", false),
        outbound
    );
    assert_eq!(
        act_artifacts::listen_address("linux", "bridge", false, "127.0.0.1", true),
        "127.0.0.1"
    );
}

#[test]
fn platform_mapping_and_parsing() {
    assert_eq!(parse_container_platform("").unwrap(), None);
    let platform = parse_container_platform("linux/amd64").unwrap().unwrap();
    assert_eq!(platform.os, "linux");
    assert_eq!(platform.arch, "amd64");
    let platform = parse_container_platform("linux/arm64/v8").unwrap().unwrap();
    assert_eq!(platform.arch, "arm64/v8");
    let error = parse_container_platform("linux").unwrap_err();
    assert_eq!(
        error.to_string(),
        "incorrect container platform option 'linux'"
    );
}

#[test]
fn go_test_parse_port_specs() {
    let (exposed, bindings) = parse_port_specs(&[
        "8080:80".to_owned(),
        "127.0.0.1:9090:90/udp".to_owned(),
        "[::1]:1000:100/tcp".to_owned(),
        "2000-2001:200-201".to_owned(),
        "80".to_owned(),
    ])
    .unwrap();
    assert!(exposed.contains(&"80/tcp".to_owned()));
    assert!(exposed.contains(&"90/udp".to_owned()));
    assert!(exposed.contains(&"100/tcp".to_owned()));
    assert!(exposed.contains(&"200/tcp".to_owned()));
    assert!(exposed.contains(&"201/tcp".to_owned()));
    let binding = |container: &str, host: &str| {
        bindings
            .iter()
            .find(|binding| binding.container_port == container && binding.host_port == host)
            .cloned()
    };
    assert_eq!(
        binding("80/tcp", "8080").and_then(|binding| binding.host_ip),
        None
    );
    assert_eq!(
        binding("90/udp", "9090").and_then(|binding| binding.host_ip),
        Some("127.0.0.1".to_owned())
    );
    assert_eq!(
        binding("100/tcp", "1000").and_then(|binding| binding.host_ip),
        Some("::1".to_owned())
    );
    assert!(binding("200/tcp", "2000").is_some());
    assert!(binding("201/tcp", "2001").is_some());
    assert!(binding("80/tcp", "").is_some());

    assert!(
        parse_port_specs(&["80/bad".to_owned()])
            .unwrap_err()
            .to_string()
            .contains("invalid proto: bad")
    );
    assert!(
        parse_port_specs(&["notaport:80".to_owned()])
            .unwrap_err()
            .to_string()
            .contains("invalid hostPort: notaport")
    );
    assert!(
        parse_port_specs(&["999.1.1.1:80:80".to_owned()])
            .unwrap_err()
            .to_string()
            .contains("invalid IP address: 999.1.1.1")
    );
    assert!(
        parse_port_specs(&["8080-8082:80-81".to_owned()])
            .unwrap_err()
            .to_string()
            .contains("invalid ranges specified for container and host Ports")
    );
}

// --- fake runtime ---

struct FakeState {
    containers: BTreeMap<String, FakeContainer>,
    next_id: usize,
    created_specs: Vec<ContainerSpec>,
    removed_containers: Vec<ContainerId>,
    execs: Vec<ExecRequest>,
    networks_created: Vec<String>,
    networks_removed: Vec<String>,
    volumes_removed: Vec<String>,
    files: BTreeMap<String, Vec<u8>>,
    fail_start: bool,
    image_env: Vec<String>,
}

impl Default for FakeState {
    fn default() -> Self {
        Self {
            containers: BTreeMap::new(),
            next_id: 1,
            created_specs: Vec::new(),
            removed_containers: Vec::new(),
            execs: Vec::new(),
            networks_created: Vec::new(),
            networks_removed: Vec::new(),
            volumes_removed: Vec::new(),
            files: BTreeMap::new(),
            fail_start: false,
            image_env: vec!["PATH=/custom/bin:/usr/bin".to_owned()],
        }
    }
}

struct FakeContainer {
    name: Option<String>,
    spec: ContainerSpec,
    running: bool,
}

#[derive(Clone, Default)]
struct FakeRuntime {
    state: Arc<Mutex<FakeState>>,
}

fn lock_state(state: &Arc<Mutex<FakeState>>) -> std::sync::MutexGuard<'_, FakeState> {
    state.lock().expect("fake runtime state poisoned")
}

fn store_path(destination: &str, entry: &str) -> String {
    format!(
        "{}/{}",
        destination.trim_end_matches('/'),
        entry.trim_start_matches('/')
    )
}

#[async_trait]
impl ContainerRuntime for FakeRuntime {
    async fn ping(&self) -> Result<DaemonInfo, ContainerError> {
        Ok(DaemonInfo {
            version: "5.7.0".to_owned(),
            api_version: "1.44".to_owned(),
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
        })
    }

    async fn inspect_image(
        &self,
        image: &ImageRef,
        _platform: Option<&Platform>,
    ) -> Result<Option<ImageInfo>, ContainerError> {
        Ok(Some(ImageInfo {
            id: "sha256:fake".to_owned(),
            os: "linux".to_owned(),
            arch: "amd64".to_owned(),
            env: lock_state(&self.state).image_env.clone(),
            repo_tags: vec![image.as_str().to_owned()],
        }))
    }

    async fn pull_image(&self, _request: &PullImageRequest) -> Result<(), ContainerError> {
        Ok(())
    }

    async fn remove_image(
        &self,
        _image: &ImageRef,
        _force: bool,
        _prune_children: bool,
    ) -> Result<bool, ContainerError> {
        Ok(false)
    }

    async fn create_container(&self, spec: &ContainerSpec) -> Result<ContainerId, ContainerError> {
        let mut state = lock_state(&self.state);
        let id = ContainerId::new(format!("fake-{}", state.next_id))?;
        state.next_id += 1;
        state.created_specs.push(spec.clone());
        state.containers.insert(
            id.as_str().to_owned(),
            FakeContainer {
                name: spec.name.as_ref().map(|name| name.as_str().to_owned()),
                spec: spec.clone(),
                running: false,
            },
        );
        Ok(id)
    }

    async fn start_container(&self, id: &ContainerId) -> Result<(), ContainerError> {
        let mut state = lock_state(&self.state);
        if state.fail_start {
            return Err(ContainerError::Daemon {
                operation: "start container",
                message: "fake start failure".to_owned(),
            });
        }
        let Some(container) = state.containers.get_mut(id.as_str()) else {
            return Err(ContainerError::NotFound {
                resource: "container",
                name: id.as_str().to_owned(),
            });
        };
        container.running = true;
        Ok(())
    }

    async fn inspect_container(&self, id: &ContainerId) -> Result<ContainerInfo, ContainerError> {
        let state = lock_state(&self.state);
        let Some(container) = state.containers.get(id.as_str()) else {
            return Err(ContainerError::NotFound {
                resource: "container",
                name: id.as_str().to_owned(),
            });
        };
        Ok(ContainerInfo {
            id: id.clone(),
            name: container.name.clone().unwrap_or_default(),
            image: container.spec.image.as_str().to_owned(),
            state: if container.running {
                "running"
            } else {
                "created"
            }
            .to_owned(),
            running: container.running,
            exit_code: None,
            health: Health::Healthy,
            env: container.spec.env.clone(),
            working_dir: container.spec.working_dir.clone(),
            labels: container.spec.labels.clone(),
        })
    }

    async fn wait_container(
        &self,
        _id: &ContainerId,
        _cancel: &CancellationToken,
    ) -> Result<ExitCode, ContainerError> {
        Ok(ExitCode(0))
    }

    async fn logs(
        &self,
        _id: &ContainerId,
        _options: &LogsRequest,
        _sink: &LogSinkRef,
        _cancel: &CancellationToken,
    ) -> Result<(), ContainerError> {
        Ok(())
    }

    async fn copy_to_container(
        &self,
        _id: &ContainerId,
        destination: &ContainerPath,
        archive: &[u8],
    ) -> Result<(), ContainerError> {
        let mut entries = Vec::new();
        let mut archive = tar::Archive::new(archive);
        for entry in archive
            .entries()
            .map_err(|error| ContainerError::invalid_argument(error.to_string()))?
        {
            let mut entry =
                entry.map_err(|error| ContainerError::invalid_argument(error.to_string()))?;
            let path = entry
                .path()
                .map_err(|error| ContainerError::invalid_argument(error.to_string()))?
                .to_string_lossy()
                .into_owned();
            let mut body = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut body)
                .map_err(|error| ContainerError::io("read fake tar", error))?;
            entries.push((path, body));
        }
        let mut state = lock_state(&self.state);
        for (path, body) in entries {
            state
                .files
                .insert(store_path(destination.as_str(), &path), body);
        }
        Ok(())
    }

    async fn copy_from_container(
        &self,
        _id: &ContainerId,
        source: &ContainerPath,
    ) -> Result<Vec<u8>, ContainerError> {
        let state = lock_state(&self.state);
        let Some(body) = state.files.get(source.as_str()) else {
            return Err(ContainerError::NotFound {
                resource: "file",
                name: source.as_str().to_owned(),
            });
        };
        let name = source
            .as_str()
            .rsplit('/')
            .next()
            .unwrap_or("file")
            .to_owned();
        tar_archive_from_entries(&[FileEntry::new(name, 0o644, body.clone())], 0, 0)
    }

    async fn exec(
        &self,
        _id: &ContainerId,
        request: &ExecRequest,
        sink: &LogSinkRef,
        cancel: &CancellationToken,
    ) -> Result<ExitCode, ContainerError> {
        lock_state(&self.state).execs.push(request.clone());
        let script = request
            .command
            .last()
            .map(String::as_str)
            .unwrap_or_default();
        let name = script.rsplit('/').next().unwrap_or(script);
        match name {
            "first.sh" => {
                sink.write(act_container::LogStream::Stdout, b"hello world\n");
                sink.write(act_container::LogStream::Stdout, b"::add-mask::sekret\n");
                sink.write(act_container::LogStream::Stdout, b"sekret value\n");
                sink.write(act_container::LogStream::Stderr, b"stderr-line\n");
                let mut state = lock_state(&self.state);
                state.files.insert(
                    "/var/run/act/workflow/envs.txt".to_owned(),
                    b"MYENV=abc\n".to_vec(),
                );
                state.files.insert(
                    "/var/run/act/workflow/outputcmd.txt".to_owned(),
                    b"out=val\n".to_vec(),
                );
                state.files.insert(
                    "/var/run/act/workflow/statecmd.txt".to_owned(),
                    b"statekey=stateval\n".to_vec(),
                );
                state.files.insert(
                    "/var/run/act/workflow/pathcmd.txt".to_owned(),
                    b"/custom/bin\n".to_vec(),
                );
                state.files.insert(
                    "/var/run/act/workflow/SUMMARY.md".to_owned(),
                    b"summary-text\n".to_vec(),
                );
                Ok(ExitCode(0))
            }
            "second.sh" => {
                sink.write(act_container::LogStream::Stdout, b"second-ran\n");
                Ok(ExitCode(0))
            }
            "failing.sh" => {
                sink.write(act_container::LogStream::Stderr, b"fail-boom\n");
                Ok(ExitCode(3))
            }
            "after.sh" => {
                sink.write(act_container::LogStream::Stdout, b"after-ran\n");
                Ok(ExitCode(0))
            }
            "slow.sh" => loop {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(ContainerError::Cancelled),
                    () = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
            },
            _ => Ok(ExitCode(0)),
        }
    }

    async fn remove_container(
        &self,
        id: &ContainerId,
        _request: &RemoveContainerRequest,
    ) -> Result<(), ContainerError> {
        let mut state = lock_state(&self.state);
        state.removed_containers.push(id.clone());
        state.containers.remove(id.as_str());
        Ok(())
    }

    async fn list_containers(&self, _all: bool) -> Result<Vec<ContainerSummary>, ContainerError> {
        let state = lock_state(&self.state);
        Ok(state
            .containers
            .iter()
            .map(|(id, container)| ContainerSummary {
                id: ContainerId::new(id.clone()).expect("id"),
                names: container
                    .name
                    .iter()
                    .map(|name| format!("/{name}"))
                    .collect(),
                image: container.spec.image.as_str().to_owned(),
                state: if container.running {
                    "running"
                } else {
                    "created"
                }
                .to_owned(),
            })
            .collect())
    }

    async fn create_network(&self, name: &NetworkName) -> Result<(), ContainerError> {
        lock_state(&self.state)
            .networks_created
            .push(name.as_str().to_owned());
        Ok(())
    }

    async fn remove_network(&self, name: &NetworkName) -> Result<(), ContainerError> {
        lock_state(&self.state)
            .networks_removed
            .push(name.as_str().to_owned());
        Ok(())
    }

    async fn remove_volume(&self, name: &VolumeName, _force: bool) -> Result<(), ContainerError> {
        lock_state(&self.state)
            .volumes_removed
            .push(name.as_str().to_owned());
        Ok(())
    }
}

fn fake_config(dir: &std::path::Path) -> Config {
    let mut config = base_config(&dir.to_string_lossy());
    config.platforms = BTreeMap::from([("ubuntu-latest".to_owned(), "alpine:3.20".to_owned())]);
    config.log_output = true;
    config
}

fn make_plan(yaml: &str) -> act_workflow::Plan {
    let workflow = parse_workflow(yaml, false).expect("valid workflow");
    let planner = WorkflowPlanner::new(vec![workflow]);
    let (plan, error) = planner.plan_event("push");
    assert!(error.is_none(), "planner error: {error:?}");
    assert!(!plan.stages.is_empty());
    plan
}

#[tokio::test]
async fn fake_runtime_runs_container_steps_and_file_commands() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  ctr:
    runs-on: ubuntu-latest
    container:
      image: alpine:3.20
      env:
        JOB_ENV: from-container
    steps:
      - id: first
        run: echo first
      - id: second
        if: ${{ env.MYENV == 'abc' && steps.first.outputs.out == 'val' }}
        run: echo second
"#;
    let mut plan = make_plan(yaml);
    let fake = FakeRuntime::default();
    let config = fake_config(dir.path());
    let runner = Runner::new(config.clone())
        .expect("runner")
        .with_container_runtime(Arc::new(fake.clone()));
    let sink = Arc::new(RecordingSink::default());
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan ok");
    let state = lock_state(&fake.state);
    assert_eq!(state.created_specs.len(), 1);
    let spec = &state.created_specs[0];
    let name = spec
        .name
        .as_ref()
        .expect("container name")
        .as_str()
        .to_owned();
    assert!(
        name.starts_with("act-") && name.contains("ctr"),
        "name={name}"
    );
    assert_eq!(spec.image.as_str(), "alpine:3.20");
    assert_eq!(spec.entrypoint, vec!["tail", "-f", "/dev/null"]);
    assert_eq!(spec.network_mode.as_deref(), Some("host"));
    assert!(spec.env.contains(&"RUNNER_OS=Linux".to_owned()));
    assert!(spec.env.contains(&"RUNNER_ARCH=X64".to_owned()));
    assert!(spec.env.contains(&"RUNNER_TEMP=/tmp".to_owned()));
    assert!(
        spec.env
            .contains(&"RUNNER_TOOL_CACHE=/opt/hostedtoolcache".to_owned())
    );
    assert!(spec.env.contains(&"LANG=C.UTF-8".to_owned()));
    let workspace = spec.working_dir.clone().expect("working dir");
    assert!(spec.mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == "act-toolcache" && target == "/opt/hostedtoolcache"
    )));
    assert!(spec.mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == &name && target == &workspace
    )));
    assert!(spec.mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == &format!("{name}-env") && target == "/var/run/act"
    )));
    assert!(
        spec.binds
            .contains(&"/tmp/act-test-docker.sock:/var/run/docker.sock".to_owned())
    );

    let shells: Vec<&ExecRequest> = state
        .execs
        .iter()
        .filter(|request| request.command.first().map(String::as_str) == Some("sh"))
        .collect();
    assert_eq!(shells.len(), 2, "execs={:?}", state.execs);
    assert_eq!(
        shells[0].command,
        vec!["sh", "-e", "/var/run/act/workflow/first.sh"]
    );
    assert_eq!(shells[0].working_dir.as_deref(), Some(workspace.as_str()));
    let env0: BTreeMap<&str, &str> = shells[0]
        .env
        .iter()
        .filter_map(|entry| entry.split_once('='))
        .collect();
    assert_eq!(
        env0.get("GITHUB_ENV"),
        Some(&"/var/run/act/workflow/envs.txt")
    );
    assert_eq!(
        env0.get("GITHUB_OUTPUT"),
        Some(&"/var/run/act/workflow/outputcmd.txt")
    );
    assert_eq!(
        env0.get("GITHUB_STATE"),
        Some(&"/var/run/act/workflow/statecmd.txt")
    );
    assert_eq!(
        env0.get("GITHUB_PATH"),
        Some(&"/var/run/act/workflow/pathcmd.txt")
    );
    assert_eq!(
        env0.get("GITHUB_STEP_SUMMARY"),
        Some(&"/var/run/act/workflow/SUMMARY.md")
    );
    assert_eq!(env0.get("GITHUB_WORKSPACE"), Some(&workspace.as_str()));
    assert_eq!(env0.get("ACT"), Some(&"true"));
    assert_eq!(env0.get("JOB_ENV"), Some(&"from-container"));
    assert_eq!(
        shells[1].command,
        vec!["sh", "-e", "/var/run/act/workflow/second.sh"]
    );
    let env1: BTreeMap<&str, &str> = shells[1]
        .env
        .iter()
        .filter_map(|entry| entry.split_once('='))
        .collect();
    assert_eq!(env1.get("MYENV"), Some(&"abc"));
    assert!(
        env1.get("PATH")
            .is_some_and(|path| path.contains("/custom/bin"))
    );

    let messages = sink.messages();
    assert!(messages.iter().any(|message| {
        message == "  \u{1f433}  docker pull image=alpine:3.20 platform= username= forcePull=false"
    }));
    assert!(messages.iter().any(|message| {
        message
            == "  \u{1f433}  docker create image=alpine:3.20 platform= entrypoint=[\"tail\" \"-f\" \"/dev/null\"] cmd=[] network=\"host\""
    }));
    assert!(messages.iter().any(|message| {
        message
            == "  \u{1f433}  docker run image=alpine:3.20 platform= entrypoint=[\"tail\" \"-f\" \"/dev/null\"] cmd=[] network=\"host\""
    }));
    assert!(messages.iter().any(|message| {
        message
            == "  \u{1f433}  docker exec cmd=[sh -e /var/run/act/workflow/first.sh] user= workdir="
    }));
    assert!(
        messages
            .iter()
            .any(|message| message == "  \u{2699}  ::set-env:: MYENV=abc")
    );
    assert!(
        messages
            .iter()
            .any(|message| { message == "  \u{2699}  ::set-output:: out=val" })
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("Summary - summary-text"))
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("second-ran"))
    );
    assert!(
        runner
            .config()
            .masks
            .snapshot()
            .contains(&"sekret".to_owned())
    );

    assert!(
        state
            .removed_containers
            .contains(&ContainerId::new("fake-1").unwrap())
    );
    assert!(state.volumes_removed.contains(&name));
    assert!(state.volumes_removed.contains(&format!("{name}-env")));
    assert!(
        messages
            .iter()
            .any(|message| message == "Cleaning up container for job ctr")
    );
}

#[tokio::test]
async fn fake_runtime_runs_service_containers_and_network() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  svc:
    runs-on: ubuntu-latest
    container:
      image: alpine:3.20
    services:
      db:
        image: redis:7
        env:
          DB_FLAG: "yes"
        ports:
          - "6379:6379"
        volumes:
          - "dbdata:/data"
    steps:
      - run: echo hi
"#;
    let mut plan = make_plan(yaml);
    let fake = FakeRuntime::default();
    let config = fake_config(dir.path());
    let runner = Runner::new(config)
        .expect("runner")
        .with_container_runtime(Arc::new(fake.clone()));
    let sink = Arc::new(RecordingSink::default());
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan ok");
    let state = lock_state(&fake.state);
    assert_eq!(state.created_specs.len(), 2);
    let service = &state.created_specs[0];
    let job = &state.created_specs[1];
    let job_name = job.name.as_ref().expect("job name").as_str().to_owned();
    let network = service.network_mode.clone().expect("service network");
    assert!(network.ends_with("-network"));
    assert!(
        network.starts_with(&format!("{job_name}-svc-")),
        "network={network}"
    );
    assert_eq!(
        service.name.as_ref().expect("service name").as_str(),
        create_container_name(&[&job_name, "db"])
    );
    assert_eq!(service.image.as_str(), "redis:7");
    assert_eq!(service.network_aliases, vec!["db"]);
    assert_eq!(service.env, vec!["DB_FLAG=yes"]);
    assert!(service.exposed_ports.contains(&"6379/tcp".to_owned()));
    assert_eq!(service.port_bindings.len(), 1);
    assert_eq!(service.port_bindings[0].container_port, "6379/tcp");
    assert_eq!(service.port_bindings[0].host_port, "6379");
    assert!(service.mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == "dbdata" && target == "/data"
    )));
    assert_eq!(job.network_mode.as_deref(), Some(network.as_str()));
    assert!(job.network_aliases.contains(&"svc".to_owned()));
    assert_eq!(state.networks_created, vec![network.clone()]);
    assert_eq!(
        state.networks_removed,
        vec![network.clone(), network.clone()]
    );
    assert!(state.removed_containers.len() >= 2);
    let messages = sink.messages();
    let service_cleanups = messages
        .iter()
        .filter(|message| *message == "Cleaning up services for job svc")
        .count();
    assert_eq!(service_cleanups, 2);
    let network_cleanup =
        format!("Cleaning up network for job svc, and network name is: {network}");
    assert_eq!(
        messages
            .iter()
            .filter(|message| **message == network_cleanup)
            .count(),
        2
    );
}

#[tokio::test]
async fn fake_runtime_bridge_network_service_alias_and_mounts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  bridge:
    runs-on: ubuntu-latest
    container:
      image: alpine:3.20
    services:
      web:
        image: localhost/act-s10-httpd:latest
        env:
          ROLE: web
        volumes:
          - "webdata:/srv"
    steps:
      - run: echo hi
"#;
    let mut plan = make_plan(yaml);
    let fake = FakeRuntime::default();
    let mut config = fake_config(dir.path());
    config.container_network_mode = "bridge".to_owned();
    let runner = Runner::new(config)
        .expect("runner")
        .with_container_runtime(Arc::new(fake.clone()));
    let sink = Arc::new(RecordingSink::default());
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan ok");

    let state = lock_state(&fake.state);
    assert_eq!(state.created_specs.len(), 2);
    let service = &state.created_specs[0];
    let job = &state.created_specs[1];
    let job_name = job.name.as_ref().expect("job name").as_str().to_owned();
    let network = service.network_mode.clone().expect("service network");
    assert!(network.ends_with("-network"));
    assert!(
        network.starts_with(&format!("{job_name}-bridge-")),
        "network={network}"
    );
    assert_ne!(network, "bridge");
    assert_eq!(service.network_aliases, vec!["web".to_owned()]);
    assert_eq!(service.image.as_str(), "localhost/act-s10-httpd:latest");
    assert_eq!(service.env, vec!["ROLE=web".to_owned()]);
    assert!(
        service
            .binds
            .contains(&"/tmp/act-test-docker.sock:/var/run/docker.sock".to_owned())
    );
    assert!(service.mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == "webdata" && target == "/srv"
    )));

    assert_eq!(job.network_mode.as_deref(), Some(network.as_str()));
    assert_eq!(job.network_aliases, vec!["bridge".to_owned()]);
    assert!(
        job.binds
            .contains(&"/tmp/act-test-docker.sock:/var/run/docker.sock".to_owned())
    );
    let workspace = job.working_dir.clone().expect("workspace");
    assert!(job.mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == &job_name && target == &workspace
    )));
    assert!(job.mounts.iter().any(|mount| matches!(
        mount,
        act_container::Mount::Volume { source: Some(source), target, .. }
            if source == "act-toolcache" && target == "/opt/hostedtoolcache"
    )));
    assert_eq!(state.networks_created, vec![network.clone()]);
    assert_eq!(
        state.networks_removed,
        vec![network.clone(), network.clone()]
    );
    assert!(state.removed_containers.len() >= 2);
}

#[tokio::test]
async fn fake_runtime_continue_on_error_timeout_and_setup_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  soft:
    runs-on: ubuntu-latest
    container:
      image: alpine:3.20
    steps:
      - id: failing
        continue-on-error: true
        run: echo fail
      - id: after
        run: echo after
"#;
    let mut plan = make_plan(yaml);
    let fake = FakeRuntime::default();
    let config = fake_config(dir.path());
    let runner = Runner::new(config)
        .expect("runner")
        .with_container_runtime(Arc::new(fake.clone()));
    let sink = Arc::new(RecordingSink::default());
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("plan ok");
    let messages = sink.messages();
    assert!(
        messages
            .iter()
            .any(|message| message.contains("Failed but continue next step"))
    );
    assert!(messages.iter().any(|message| message.contains("fail-boom")));
    assert!(messages.iter().any(|message| message.contains("after-ran")));
    assert!(lock_state(&fake.state).execs.iter().any(|request| {
        request
            .command
            .last()
            .is_some_and(|arg| arg.ends_with("after.sh"))
    }));

    // Timeout uses the container context deadline error text.
    let yaml = r#"
name: wf
on: push
jobs:
  slow:
    runs-on: ubuntu-latest
    container:
      image: alpine:3.20
    steps:
      - id: slow
        timeout-minutes: 0
        run: echo slow
"#;
    let mut plan = make_plan(yaml);
    let fake = FakeRuntime::default();
    let config = fake_config(dir.path());
    let runner = Runner::new(config)
        .expect("runner")
        .with_container_runtime(Arc::new(fake.clone()));
    let sink = Arc::new(RecordingSink::default());
    let error = runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect_err("timed out job fails");
    assert_eq!(error.to_string(), "Job 'slow' failed");
    let messages = sink.messages();
    assert!(
        messages
            .iter()
            .any(|message| message.contains("context deadline exceeded"))
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("Failure - Main"))
    );

    // Container start failure reports a failed Set up job without panicking.
    let yaml = r#"
name: wf
on: push
jobs:
  broken:
    runs-on: ubuntu-latest
    container:
      image: alpine:3.20
    steps:
      - run: echo new
"#;
    let mut plan = make_plan(yaml);
    let fake = FakeRuntime::default();
    lock_state(&fake.state).fail_start = true;
    let config = fake_config(dir.path());
    let runner = Runner::new(config)
        .expect("runner")
        .with_container_runtime(Arc::new(fake));
    let sink = Arc::new(RecordingSink::default());
    let error = runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect_err("setup failure fails job");
    assert_eq!(error.to_string(), "Job 'broken' failed");
    let messages = sink.messages();
    assert!(
        messages
            .iter()
            .any(|message| message.contains("failed to start container"))
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("Failure - Set up job"))
    );
}

#[tokio::test]
async fn dryrun_container_job_skips_daemon_calls() {
    let dir = tempfile::tempdir().expect("tempdir");
    let yaml = r#"
name: wf
on: push
jobs:
  dry:
    runs-on: ubuntu-latest
    container:
      image: alpine:3.20
    steps:
      - run: echo dry
"#;
    let mut plan = make_plan(yaml);
    let mut config = fake_config(dir.path());
    config.dryrun = true;
    let runner = Runner::new(config).expect("runner");
    let sink = Arc::new(RecordingSink::default());
    runner
        .run_plan(&mut plan, sink.clone())
        .await
        .expect("dry plan ok");
    let messages = sink.messages();
    assert!(
        messages
            .iter()
            .any(|message| message.contains("docker create"))
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("docker exec cmd=[sh -e /var/run/act/workflow/0.sh]"))
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("Job succeeded"))
    );
}
