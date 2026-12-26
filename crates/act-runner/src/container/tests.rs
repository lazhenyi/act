//! Unit tests for container configuration and health-check parsing.

use super::options::parse_health_duration;

#[test]
fn parses_go_style_health_durations() {
    assert_eq!(
        parse_health_duration("5s", "--health-interval").unwrap(),
        5_000_000_000
    );
    assert_eq!(
        parse_health_duration("1m30s", "--health-interval").unwrap(),
        90_000_000_000
    );
    assert_eq!(
        parse_health_duration("500ms", "--health-timeout").unwrap(),
        500_000_000
    );
    assert_eq!(
        parse_health_duration("2", "--health-interval").unwrap(),
        2_000_000_000
    );
    assert!(parse_health_duration("bogus", "--health-interval").is_err());
}

use super::options::apply_container_options;
use super::*;

#[test]
fn apply_container_options_propagates_previously_unsupported_options() {
    let mut spec = ContainerSpec::new(ImageRef::new("alpine:3").unwrap());
    apply_container_options(
        &mut spec,
        "--pid host --ipc shareable --uts host --cgroupns private --cgroup-parent /act \
         --device /dev/null:/dev/null:r --device-cgroup-rule 'c 1:3 rwm' --gpus all \
         --volumes-from data --security-opt no-new-privileges \
         --security-opt systempaths=unconfined --storage-opt size=1G \
         --log-driver json-file --log-opt max-size=10m --memory 256m --cpus 0.5 \
         --domainname example.com --read-only --init --stop-signal SIGKILL \
         --stop-timeout 20 --restart on-failure:2",
        false,
        "bridge",
        &[],
    )
    .unwrap();

    assert_eq!(spec.pid_mode.as_deref(), Some("host"));
    assert_eq!(spec.ipc_mode.as_deref(), Some("shareable"));
    assert_eq!(spec.uts_mode.as_deref(), Some("host"));
    assert_eq!(spec.cgroupns_mode.as_deref(), Some("private"));
    assert_eq!(spec.cgroup_parent.as_deref(), Some("/act"));
    assert_eq!(spec.devices.len(), 1);
    assert_eq!(spec.devices[0].path_on_host, "/dev/null");
    assert_eq!(spec.device_cgroup_rules, vec!["c 1:3 rwm"]);
    assert_eq!(spec.device_requests.len(), 1);
    assert_eq!(spec.device_requests[0].device_ids, vec!["all"]);
    assert_eq!(spec.volumes_from, vec!["data"]);
    assert_eq!(spec.security_opt, vec!["no-new-privileges"]);
    assert_eq!(spec.masked_paths, Some(Vec::new()));
    assert_eq!(spec.readonly_paths, Some(Vec::new()));
    assert_eq!(spec.storage_opt.get("size").map(String::as_str), Some("1G"));
    assert_eq!(spec.log_driver.as_deref(), Some("json-file"));
    assert_eq!(
        spec.log_opts.get("max-size").map(String::as_str),
        Some("10m")
    );
    assert_eq!(spec.memory_bytes, Some(256 * 1024 * 1024));
    assert_eq!(spec.nano_cpus, Some(500_000_000));
    assert_eq!(spec.domainname.as_deref(), Some("example.com"));
    assert!(spec.readonly_rootfs);
    assert!(spec.init);
    assert_eq!(spec.stop_signal.as_deref(), Some("SIGKILL"));
    assert_eq!(spec.stop_timeout, Some(20));
    let policy = spec.restart_policy.as_ref().expect("restart policy");
    assert_eq!(
        policy.name,
        act_container::types::RestartPolicyName::OnFailure
    );
    assert_eq!(policy.maximum_retry_count, Some(2));
}

#[test]
fn apply_container_options_restricted_policy_still_rejects_dangerous_options() {
    let mut spec = ContainerSpec::new(ImageRef::new("alpine:3").unwrap());
    let err = apply_container_options(&mut spec, "--pid host", true, "bridge", &[]).unwrap_err();
    assert!(err.to_string().contains("--container-options-policy=allow"));
}
