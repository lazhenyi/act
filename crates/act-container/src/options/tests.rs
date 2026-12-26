//! Unit tests for container option parsing and policy checks.

use crate::types::{RestartPolicyName, RestartPolicySpec};

use super::*;

fn merge(
    options: &str,
    restrict: bool,
    cap_drop: &[String],
) -> Result<HostConfigPatch, ContainerError> {
    let base_binds = vec!["/var/run/docker.sock:/var/run/docker.sock".to_owned()];
    merge_container_options(&ContainerOptionMerge {
        options,
        restrict,
        base_network_mode: "act-network",
        base_binds: &base_binds,
        operator_cap_drop: cap_drop,
        server_os: "linux",
    })
}

#[test]
fn shell_split_handles_quotes_and_escapes() {
    assert_eq!(
        shell_split("--health-cmd 'pg_isready' --device-cgroup-rule 'b 8:* rwm'").unwrap(),
        vec![
            "--health-cmd",
            "pg_isready",
            "--device-cgroup-rule",
            "b 8:* rwm"
        ]
    );
    assert_eq!(
        shell_split(r#"--entrypoint="sh -c" -e A="x y" --flag"#).unwrap(),
        vec!["--entrypoint=sh -c", "-e", "A=x y", "--flag"]
    );
    assert!(shell_split("--flag 'unterminated").is_err());
    assert!(shell_split("--flag \\").is_err());
}

#[test]
fn restricted_container_options_rejected_matches_go() {
    let temp = tempfile::tempdir().unwrap();
    let env_file = temp.path().join("host.env");
    std::fs::write(&env_file, "SECRET=1\n").unwrap();
    let env_file = env_file.to_string_lossy().into_owned();
    let options = [
            "--privileged".to_owned(),
            "--cap-add SYS_ADMIN".to_owned(),
            "--pid host".to_owned(),
            "--pid container:other".to_owned(),
            "--ipc host".to_owned(),
            "--uts host".to_owned(),
            "--userns host".to_owned(),
            "--cgroupns host".to_owned(),
            "--cgroup-parent /".to_owned(),
            "--device /dev/sda".to_owned(),
            "--device-cgroup-rule 'b 8:* rwm'".to_owned(),
            "--gpus all".to_owned(),
            "-v /:/host".to_owned(),
            "--volume /etc:/etc:ro".to_owned(),
            "-v ./relative:/x".to_owned(),
            "--mount type=bind,source=/,target=/host".to_owned(),
            "--mount type=volume,source=v,target=/v,volume-driver=local,volume-opt=type=none,volume-opt=o=bind,volume-opt=device=/".to_owned(),
            "--volumes-from other".to_owned(),
            "--network host".to_owned(),
            format!("--env-file {env_file}"),
            format!("--label-file {env_file}"),
            "--security-opt seccomp=unconfined".to_owned(),
            format!("--security-opt seccomp={env_file}"),
            "--security-opt apparmor=unconfined".to_owned(),
            "--security-opt systempaths=unconfined".to_owned(),
            "--security-opt label=disable".to_owned(),
        ];
    for option in options {
        let err = merge(&option, true, &[]).unwrap_err();
        assert!(
            err.to_string().contains("--container-options-policy=allow"),
            "{option}: {err}"
        );
    }
}

#[test]
fn restricted_container_options_allowed_matches_go() {
    let options = [
        "--cpus 2",
        "--memory 1g",
        "--user 1000",
        "--hostname svc",
        "--health-cmd 'pg_isready' --health-interval 10s",
        "-v data:/data",
        "-v /anonymous",
        "--mount type=volume,source=v,target=/v",
        "--tmpfs /run",
        "--security-opt no-new-privileges",
        "--cap-drop ALL",
        "--ipc shareable",
        "--network act-network",
        "-e FOO=bar",
    ];
    for option in options {
        merge(option, true, &[]).unwrap_or_else(|err| panic!("{option}: {err}"));
    }
}

#[test]
fn unrestricted_container_options_keep_working_matches_go() {
    let host = merge("--privileged -v /tmp:/tmp", false, &[]).unwrap();
    assert!(host.privileged);
    assert!(host.binds.contains(&"/tmp:/tmp".to_owned()));
    assert!(
        host.binds
            .contains(&"/var/run/docker.sock:/var/run/docker.sock".to_owned())
    );
}

#[test]
fn operator_cap_drop_survives_options_matches_go() {
    let operator = vec!["NET_RAW".to_owned(), "MKNOD".to_owned()];
    let host = merge(
        "--cap-drop CHOWN --cap-add NET_RAW --cap-add SYS_TIME",
        false,
        &operator,
    )
    .unwrap();
    let mut drops = host.cap_drop.clone();
    drops.sort();
    assert_eq!(drops, vec!["CHOWN", "MKNOD", "NET_RAW"]);
    assert_eq!(host.cap_add, vec!["SYS_TIME"]);

    let all = vec!["ALL".to_owned()];
    let host = merge("--cap-add CAP_NET_RAW", false, &all).unwrap();
    assert!(host.cap_add.is_empty());
    assert_eq!(host.cap_drop, vec!["ALL"]);
}

#[test]
fn logging_opts_match_go_cases() {
    let err = parse_logging_opts("none", &["anything".to_owned()]).unwrap_err();
    assert_eq!(
        err.to_string(),
        "container options error: invalid logging opts for driver none"
    );
    let map = parse_logging_opts("syslog", &["something".to_owned()]).unwrap();
    assert_eq!(map.len(), 1);
    assert_eq!(map.get("something").map(String::as_str), Some(""));
    let map = parse_logging_opts("json-file", &["max-size=10m".to_owned()]).unwrap();
    assert_eq!(map.get("max-size").map(String::as_str), Some("10m"));
}

#[test]
fn validate_device_matches_go_cases() {
    let valid = [
        "/home",
        "/home:/home",
        "/home:/something/else",
        "/with space",
        "/home:/with space",
        "relative:/absolute-path",
        "hostPath:/containerPath:r",
        "/hostPath:/containerPath:rw",
        "/hostPath:/containerPath:mrw",
    ];
    for path in valid {
        validate_device(path, "linux").unwrap_or_else(|err| panic!("{path}: {err}"));
    }
    let invalid = [
        ("", "bad format for path: "),
        ("./", "./ is not an absolute path"),
        ("../", "../ is not an absolute path"),
        ("/:../", "../ is not an absolute path"),
        ("/:path", "path is not an absolute path"),
        (":", "bad format for path: :"),
        ("/tmp:", " is not an absolute path"),
        (":test", "bad format for path: :test"),
        (":/test", "bad format for path: :/test"),
        ("tmp:", " is not an absolute path"),
        (":test:", "bad format for path: :test:"),
        ("::", "bad format for path: ::"),
        (":::", "bad format for path: :::"),
        ("/tmp:::", "bad format for path: /tmp:::"),
        (":/tmp::", "bad format for path: :/tmp::"),
        ("path:ro", "ro is not an absolute path"),
        ("path:rr", "rr is not an absolute path"),
        ("a:/b:ro", "bad mode specified: ro"),
        ("a:/b:rr", "bad mode specified: rr"),
    ];
    for (path, expected) in invalid {
        let err = validate_device(path, "linux").unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("container options error: {expected}"),
            "input: {path}"
        );
    }
}

#[test]
fn parse_device_matches_go_cases() {
    let cases = [
        (
            "/dev/snd",
            ParsedDevice::Mapping(DeviceMapping {
                path_on_host: "/dev/snd".into(),
                path_in_container: "/dev/snd".into(),
                cgroup_permissions: "rwm".into(),
            }),
        ),
        (
            "/dev/snd:rw",
            ParsedDevice::Mapping(DeviceMapping {
                path_on_host: "/dev/snd".into(),
                path_in_container: "/dev/snd".into(),
                cgroup_permissions: "rw".into(),
            }),
        ),
        (
            "/dev/snd:/something",
            ParsedDevice::Mapping(DeviceMapping {
                path_on_host: "/dev/snd".into(),
                path_in_container: "/something".into(),
                cgroup_permissions: "rwm".into(),
            }),
        ),
        (
            "/dev/snd:/something:rw",
            ParsedDevice::Mapping(DeviceMapping {
                path_on_host: "/dev/snd".into(),
                path_in_container: "/something".into(),
                cgroup_permissions: "rw".into(),
            }),
        ),
        (
            "vendor.com/class=name",
            ParsedDevice::Cdi(DeviceRequest {
                driver: "cdi".into(),
                device_ids: vec!["vendor.com/class=name".into()],
            }),
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(parse_device(input, "linux").unwrap(), expected, "{input}");
    }
    let host = merge(
        "--device vendor.com/class=name --device /dev/snd:/something:rw",
        false,
        &[],
    )
    .unwrap();
    assert_eq!(host.devices.len(), 1);
    assert_eq!(host.device_requests.len(), 1);
}

#[test]
fn parse_system_paths_matches_go_cases() {
    type SystemPathsCase = (
        Vec<String>,
        Vec<String>,
        Option<Vec<String>>,
        Option<Vec<String>>,
    );
    let cases: Vec<SystemPathsCase> = vec![
        (vec![], vec![], None, None),
        (
            vec![
                "seccomp=unconfined".into(),
                "apparmor=unconfined".into(),
                "label=user:USER".into(),
                "foo=bar".into(),
            ],
            vec![
                "seccomp=unconfined".into(),
                "apparmor=unconfined".into(),
                "label=user:USER".into(),
                "foo=bar".into(),
            ],
            None,
            None,
        ),
        (
            vec!["systempaths=unconfined".into()],
            vec![],
            Some(vec![]),
            Some(vec![]),
        ),
        (
            vec![
                "foo=bar".into(),
                "bar=baz".into(),
                "systempaths=unconfined".into(),
            ],
            vec!["foo=bar".into(), "bar=baz".into()],
            Some(vec![]),
            Some(vec![]),
        ),
        (
            vec![
                "foo=bar".into(),
                "systempaths=unknown".into(),
                "bar=baz".into(),
            ],
            vec![
                "foo=bar".into(),
                "systempaths=unknown".into(),
                "bar=baz".into(),
            ],
            None,
            None,
        ),
    ];
    for (input, out, masked, readonly) in cases {
        let (filtered, got_masked, got_readonly) = parse_system_paths(input);
        assert_eq!(filtered, out);
        assert_eq!(got_masked, masked);
        assert_eq!(got_readonly, readonly);
    }
}

#[test]
fn convert_to_standard_notation_matches_go_cases() {
    let valid: [(&str, &[&str]); 5] = [
        ("20:10/tcp", &["target=10,published=20"]),
        ("40:30", &["40:30"]),
        ("20:20 80:4444", &["20:20", "80:4444"]),
        (
            "1500:2500/tcp 1400:1300",
            &["target=2500,published=1500", "1400:1300"],
        ),
        (
            "1500:200/tcp 90:80/tcp",
            &["published=1500,target=200", "target=80,published=90"],
        ),
    ];
    for (expected, input) in valid {
        let input: Vec<String> = input.iter().map(|s| (*s).to_owned()).collect();
        let converted = convert_to_standard_notation(&input).unwrap();
        assert_eq!(converted.join(" "), expected, "input: {input:?}");
    }
    let invalid: [&[&str]; 3] = [
        &["published=1500,target:444"],
        &["published=1500,444"],
        &["published=1500,target,444"],
    ];
    for ports in invalid {
        let ports: Vec<String> = ports.iter().map(|s| (*s).to_owned()).collect();
        assert!(convert_to_standard_notation(&ports).is_err());
    }
}

#[test]
fn security_opts_and_storage_opts() {
    let parsed = parse_security_opts_with_reader(
        &["no-new-privileges".into(), "seccomp=/profile.json".into()],
        |_| Ok(b"{ \"defaultAction\": \"SCMP_ACT_ERRNO\" }".to_vec()),
    )
    .unwrap();
    assert_eq!(parsed[0], "no-new-privileges");
    assert_eq!(parsed[1], "seccomp={\"defaultAction\":\"SCMP_ACT_ERRNO\"}");
    let err = parse_security_opts_with_reader(&["seccomp".into()], |_| Ok(Vec::new())).unwrap_err();
    assert!(err.to_string().contains("invalid --security-opt"));
    let opened = parse_security_opts_with_reader(&["seccomp=/missing".into()], |_| {
        Err(io::Error::new(io::ErrorKind::NotFound, "missing"))
    })
    .unwrap_err();
    assert!(opened.to_string().contains("opening seccomp profile"));

    let map = parse_storage_opts(&["size=1G".into()]).unwrap();
    assert_eq!(map.get("size").map(String::as_str), Some("1G"));
    assert_eq!(
        parse_storage_opts(&["bad".into()]).unwrap_err().to_string(),
        "container options error: invalid storage option"
    );
}

#[test]
fn memory_and_cpus_parsing() {
    assert_eq!(parse_memory_bytes("1g").unwrap(), 1024 * 1024 * 1024);
    assert_eq!(parse_memory_bytes("512m").unwrap(), 512 * 1024 * 1024);
    assert_eq!(parse_memory_bytes("1024").unwrap(), 1024);
    assert!(parse_memory_bytes("abc").is_err());
    let host = merge("--cpus 2", false, &[]).unwrap();
    assert_eq!(host.nano_cpus, Some(2_000_000_000));
}

#[test]
fn host_bind_classification_matches_compose_parser() {
    assert!(!is_host_bind("/anonymous"));
    assert!(!is_host_bind("data:/data"));
    assert!(is_host_bind("/:/host"));
    assert!(is_host_bind("/etc:/etc:ro"));
    assert!(is_host_bind("./relative:/x"));
    assert!(is_host_bind(""));
}

#[test]
fn device_cgroup_rule_validation() {
    assert!(validate_device_cgroup_rule("b 8:* rwm").is_ok());
    assert!(validate_device_cgroup_rule("a *:* rwm").is_ok());
    assert!(validate_device_cgroup_rule("x 8:1 rwm").is_err());
    assert!(validate_device_cgroup_rule("b 8 rwm").is_err());
}

#[test]
fn namespace_and_cgroup_options_materialize() {
    let host = merge(
        "--pid host --ipc shareable --uts host --cgroupns private --cgroup-parent /act",
        false,
        &[],
    )
    .unwrap();
    assert_eq!(host.pid_mode.as_deref(), Some("host"));
    assert_eq!(host.ipc_mode.as_deref(), Some("shareable"));
    assert_eq!(host.uts_mode.as_deref(), Some("host"));
    assert_eq!(host.cgroupns_mode.as_deref(), Some("private"));
    assert_eq!(host.cgroup_parent.as_deref(), Some("/act"));
    assert!(merge("--cgroupns bogus", false, &[]).is_err());
}

#[test]
fn device_and_gpu_options_materialize() {
    let host = merge(
        "--device /dev/null:/dev/null:r --device vendor.com/class=name \
         --device-cgroup-rule 'c 1:3 rwm' --gpus all",
        false,
        &[],
    )
    .unwrap();
    assert_eq!(host.devices.len(), 1);
    assert_eq!(host.devices[0].path_on_host, "/dev/null");
    assert_eq!(host.devices[0].path_in_container, "/dev/null");
    assert_eq!(host.devices[0].cgroup_permissions, "r");
    assert_eq!(host.device_cgroup_rules, vec!["c 1:3 rwm"]);
    assert_eq!(host.device_requests.len(), 2);
    assert_eq!(host.device_requests[0].driver, "cdi");
    assert_eq!(
        host.device_requests[0].device_ids,
        vec!["vendor.com/class=name"]
    );
    assert_eq!(host.device_requests[1].driver, "");
    assert_eq!(host.device_requests[1].device_ids, vec!["all"]);
}

#[test]
fn volume_and_security_options_materialize() {
    let host = merge(
        "--volumes-from data --security-opt no-new-privileges \
         --security-opt systempaths=unconfined",
        false,
        &[],
    )
    .unwrap();
    assert_eq!(host.volumes_from, vec!["data"]);
    assert_eq!(host.security_opt, vec!["no-new-privileges"]);
    assert_eq!(host.masked_paths, Some(Vec::new()));
    assert_eq!(host.readonly_paths, Some(Vec::new()));
}

#[test]
fn storage_logging_and_limit_options_materialize() {
    let host = merge(
        "--storage-opt size=1G --log-driver json-file --log-opt max-size=10m \
         --memory 512m --cpus 1.5 --domainname example.com --read-only --init",
        false,
        &[],
    )
    .unwrap();
    assert_eq!(host.storage_opt.get("size").map(String::as_str), Some("1G"));
    assert_eq!(host.log_driver.as_deref(), Some("json-file"));
    assert_eq!(
        host.log_opts.get("max-size").map(String::as_str),
        Some("10m")
    );
    assert_eq!(host.memory_bytes, Some(512 * 1024 * 1024));
    assert_eq!(host.nano_cpus, Some(1_500_000_000));
    assert_eq!(host.domainname.as_deref(), Some("example.com"));
    assert!(host.readonly_rootfs);
    assert!(host.init);
}

#[test]
fn stop_and_restart_options_materialize() {
    let host = merge(
        "--stop-signal SIGKILL --stop-timeout 15 --restart on-failure:3",
        false,
        &[],
    )
    .unwrap();
    assert_eq!(host.stop_signal.as_deref(), Some("SIGKILL"));
    assert_eq!(host.stop_timeout, Some(15));
    assert_eq!(
        host.restart_policy,
        Some(RestartPolicySpec {
            name: RestartPolicyName::OnFailure,
            maximum_retry_count: Some(3),
        })
    );

    let cases = [
        ("no", RestartPolicyName::No, None),
        ("always", RestartPolicyName::Always, None),
        ("unless-stopped", RestartPolicyName::UnlessStopped, None),
        ("on-failure", RestartPolicyName::OnFailure, None),
        ("on-failure:0", RestartPolicyName::OnFailure, Some(0)),
    ];
    for (value, name, retries) in cases {
        let host = merge(&format!("--restart {value}"), false, &[]).unwrap();
        assert_eq!(
            host.restart_policy,
            Some(RestartPolicySpec {
                name,
                maximum_retry_count: retries,
            }),
            "{value}"
        );
    }

    for invalid in [
        "--restart bogus",
        "--restart on-failure:-1",
        "--restart on-failure:abc",
        "--restart always:2",
        "--stop-timeout -1",
        "--stop-timeout nope",
        "--stop-signal 'SIG TERM'",
    ] {
        assert!(merge(invalid, false, &[]).is_err(), "{invalid}");
    }
}

#[test]
fn restricted_policy_allows_stop_and_restart_options() {
    for option in [
        "--stop-signal SIGTERM",
        "--stop-timeout 10",
        "--restart on-failure:2",
        "--read-only --init",
        "--cgroupns private",
        "--storage-opt size=1G",
        "--log-driver json-file --log-opt max-size=10m",
        "--domainname example.com",
    ] {
        merge(option, true, &[]).unwrap_or_else(|err| panic!("{option}: {err}"));
    }
}
