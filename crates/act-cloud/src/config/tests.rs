//! Unit tests for runner configuration parsing and resolution.

use super::*;

const BASE: &str = r#"
version: 1
providers:
  aliyun-cn:
    kind: aliyun
    region: cn-hangzhou
    image: ubuntu_22_04
    instance_type: ecs.g6.large
    vswitch_id: vsw-1
    security_group_id: sg-1
    ssh:
      user: root
      public_key: "ssh-ed25519 AAAA test"
pools:
  linux-pool:
    provider: aliyun-cn
    instance_type: ecs.g6.2xlarge
    min_size: 1
    max_size: 3
    idle_timeout: 10m
    health_check_interval: 15s
runs-on:
  build-linux:
    extends: aliyun-cn
    instance_type: ecs.g6.xlarge
  pooled:
    provider: aliyun-cn
    pool: linux-pool
"#;

#[test]
fn resolves_mapping_overrides_and_pools() {
    let config = RunnerConfig::parse(BASE).expect("parse config");
    assert_eq!(config.providers["aliyun-cn"].instance_type, "ecs.g6.large");
    assert_eq!(config.pools["linux-pool"].max_size, 3);
    assert_eq!(
        config.pools["linux-pool"].profile.instance_type,
        "ecs.g6.2xlarge"
    );
    let target = config
        .resolve_labels(&["build-linux".to_owned()])
        .expect("resolve")
        .expect("cloud target");
    assert_eq!(target.profile.instance_type, "ecs.g6.xlarge");
    assert!(target.instance_type_overridden);
    assert_eq!(target.mode, TargetMode::OnDemand);
    let pooled = config
        .resolve_labels(&["pooled".to_owned()])
        .expect("resolve")
        .expect("pool target");
    assert_eq!(pooled.mode, TargetMode::Pool);
    assert_eq!(pooled.pool.as_deref(), Some("linux-pool"));
}

#[test]
fn exact_and_wildcard_runs_on_mappings_override_grammar() {
    let config = RunnerConfig::parse(
        r#"
providers:
  aliyun-cn:
    kind: aliyun
    region: cn-hangzhou
    image: ubuntu
    vswitch_id: vsw-1
    security_group_id: sg-1
runs-on:
  "aliyun.ecs.cn-hangzhou.ecs.g6.large":
    provider: aliyun-cn
    instance_type: ecs.g6.2xlarge
  "aliyun.ecs.cn-hangzhou.*":
    provider: aliyun-cn
"#,
    )
    .expect("parse config");
    let exact = config
        .resolve_labels(&["aliyun.ecs.cn-hangzhou.ecs.g6.large".to_owned()])
        .expect("resolve")
        .expect("target");
    assert_eq!(exact.profile.instance_type, "ecs.g6.2xlarge");
    let wildcard = config
        .resolve_labels(&["aliyun.ecs.cn-hangzhou.ecs.c7.large".to_owned()])
        .expect("resolve")
        .expect("target");
    assert_eq!(wildcard.profile.instance_type, "ecs.c7.large");
    let regular = config
        .resolve_labels(&["ubuntu-latest".to_owned()])
        .expect("resolve");
    assert!(regular.is_none());
}

#[test]
fn builtin_grammar_uses_profile_and_label_instance_type() {
    let config = RunnerConfig::parse(BASE).expect("parse config");
    let target = config
        .resolve_labels(&["aliyun.ecs.cn-hangzhou.ecs.c7.large".to_owned()])
        .expect("resolve")
        .expect("target");
    assert_eq!(target.profile.instance_type, "ecs.c7.large");
    assert_eq!(target.profile.region, "cn-hangzhou");
}

#[test]
fn unsupported_provider_fields_and_targets_fail_fast() {
    let error = RunnerConfig::parse(
        r#"
providers:
  aws:
    kind: aws
    region: us-east-1
    image: ami-1
    vswitch_id: wrong-provider-field
"#,
    )
    .expect_err("aws must reject aliyun field");
    assert!(error.message().contains("unsupported option"));

    let config = RunnerConfig::parse(BASE).expect("parse config");
    let error = config
        .resolve_labels(&["aliyun.oss.cn-hangzhou.standard".to_owned()])
        .expect_err("unsupported service");
    assert!(error.to_string().contains("expected \"ecs\""));
    let error = config
        .resolve_labels(&["aws.ec2.eu-west-1.m5.large".to_owned()])
        .expect_err("no matching provider");
    assert!(error.to_string().contains("no provider profile"));

    let error = RunnerConfig::parse(
        r#"
providers:
  aws-main:
    kind: aws
    region: us-east-1
    image: ami-1
runs-on:
  bad:
    provider: aws-main
    vswitch_id: vsw-1
"#,
    )
    .expect_err("mapping must reject unsupported provider override");
    assert!(error.message().contains("unsupported option"));
}
