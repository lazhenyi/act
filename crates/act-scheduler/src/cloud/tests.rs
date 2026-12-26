//! Unit tests for the cloud instance ledger and cleanup helpers.

use super::*;

fn record(instance_id: &str) -> PersistedCloudInstance {
    PersistedCloudInstance {
        instance_id: instance_id.to_owned(),
        profile_kind: "aws".to_owned(),
        profile_name: "default".to_owned(),
        region: "us-east-1".to_owned(),
        zone: None,
        context: "pool".to_owned(),
    }
}

#[test]
fn instance_ledger_round_trips_and_removes_records() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = record("i-123/abc");
    let second = record("i-456");
    write_cloud_record(dir.path(), &first).expect("write first");
    write_cloud_record(dir.path(), &second).expect("write second");
    let mut loaded = load_cloud_instances(dir.path());
    loaded.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].instance_id, "i-123/abc");
    assert_eq!(loaded[1].instance_id, "i-456");
    remove_cloud_instance(dir.path(), &first.instance_id);
    let loaded = load_cloud_instances(dir.path());
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].instance_id, "i-456");
    assert!(!cloud_instance_file(dir.path(), "i-123/abc").exists());
}

#[test]
fn empty_ledger_returns_no_records() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(load_cloud_instances(dir.path()).is_empty());
}
