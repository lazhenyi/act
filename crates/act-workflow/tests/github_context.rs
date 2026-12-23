//! Port of `pkg/model/github_context_test.go` at `9ae6f10`.
//!
//! Git lookups are injected through `GitInfo`, mirroring the package-level
//! `findGitRef`/`findGitRevision` stubs in the Go test.

use std::collections::BTreeMap;
use std::str::FromStr;

use act_workflow::model::{
    GitInfo, GitRevision, GithubContext, JobContainer, JobContext, JobService, StepResult,
    StepStatus, nested_map_lookup,
};
use serde_json::json;

struct StubGit {
    ref_result: Result<&'static str, &'static str>,
    revision_result: Result<&'static str, &'static str>,
}

impl StubGit {
    fn ok() -> Self {
        Self {
            ref_result: Ok("refs/heads/master"),
            revision_result: Ok("1234fakesha"),
        }
    }
}

impl GitInfo for StubGit {
    fn find_git_ref(&self, _repo_path: &str) -> Result<String, String> {
        self.ref_result.map(str::to_owned).map_err(str::to_owned)
    }

    fn find_git_revision(&self, _repo_path: &str) -> Result<GitRevision, String> {
        self.revision_result
            .map(|sha| GitRevision {
                short_sha: sha.chars().take(7).collect(),
                sha: sha.to_owned(),
            })
            .map_err(str::to_owned)
    }

    fn find_github_repo(
        &self,
        _repo_path: &str,
        _github_instance: &str,
        _remote_name: &str,
    ) -> Result<String, String> {
        Err("stub".to_owned())
    }
}

fn event(entries: &[(&str, serde_json::Value)]) -> BTreeMap<String, serde_json::Value> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

#[test]
fn go_test_set_ref_table_cases() {
    use serde_json::json;

    let git = StubGit::ok();
    let tables: Vec<(&str, BTreeMap<String, serde_json::Value>, &str, &str)> = vec![
        (
            "pull_request_target",
            event(&[]),
            "refs/heads/master",
            "master",
        ),
        (
            "pull_request",
            event(&[("number", json!(1234.0))]),
            "refs/pull/1234/merge",
            "1234/merge",
        ),
        (
            "deployment",
            event(&[("deployment", json!({"ref": "refs/heads/somebranch"}))]),
            "refs/heads/somebranch",
            "somebranch",
        ),
        (
            "release",
            event(&[("release", json!({"tag_name": "v1.0.0"}))]),
            "refs/tags/v1.0.0",
            "v1.0.0",
        ),
        (
            "push",
            event(&[("ref", json!("refs/heads/somebranch"))]),
            "refs/heads/somebranch",
            "somebranch",
        ),
        (
            "unknown",
            event(&[("repository", json!({"default_branch": "main"}))]),
            "refs/heads/main",
            "main",
        ),
        ("no-event", event(&[]), "refs/heads/master", "master"),
    ];

    for (event_name, event, expected_ref, expected_ref_name) in tables {
        let mut ghc = GithubContext {
            event_name: event_name.to_owned(),
            base_ref: "master".to_owned(),
            event,
            ..GithubContext::default()
        };
        ghc.set_ref("main", "/some/dir", &git);
        ghc.set_ref_type_and_name();
        assert_eq!(ghc.git_ref, expected_ref, "event {event_name}");
        assert_eq!(ghc.ref_name, expected_ref_name, "event {event_name}");
        assert_eq!(
            ghc.ref_type,
            match event_name {
                "release" => "tag",
                "pull_request" => "",
                _ => "branch",
            },
            "ref type for {event_name}"
        );
    }

    // Even when git provides the ref, Go still records the default branch in
    // the event payload (`withDefaultBranch` runs inside the empty-ref branch).
    let mut ghc = GithubContext {
        event_name: "no-event".to_owned(),
        base_ref: "master".to_owned(),
        ..GithubContext::default()
    };
    ghc.set_ref("main", "/some/dir", &git);
    assert_eq!(
        ghc.event
            .get("repository")
            .and_then(|r| r.get("default_branch")),
        Some(&json!("main"))
    );
}

#[test]
fn go_test_set_ref_no_default_branch() {
    let git = StubGit {
        ref_result: Err("no default branch"),
        revision_result: Ok("1234fakesha"),
    };
    let mut ghc = GithubContext {
        event_name: "no-default-branch".to_owned(),
        ..GithubContext::default()
    };
    ghc.set_ref("", "/some/dir", &git);
    assert_eq!(ghc.git_ref, "refs/heads/master");
    assert_eq!(
        ghc.event
            .get("repository")
            .and_then(|r| r.get("default_branch")),
        Some(&json!("master"))
    );
}

#[test]
fn go_test_set_ref_default_branch_from_config_set_on_event() {
    let git = StubGit {
        ref_result: Err("not a git repository"),
        revision_result: Err("not a git repository"),
    };
    let mut ghc = GithubContext {
        event_name: "no-event".to_owned(),
        ..GithubContext::default()
    };
    ghc.set_ref("main", "/some/dir", &git);
    assert_eq!(ghc.git_ref, "refs/heads/main");
    assert_eq!(
        ghc.event
            .get("repository")
            .and_then(|r| r.get("default_branch")),
        Some(&json!("main"))
    );
}

#[test]
fn go_test_set_sha_table_cases() {
    let git = StubGit::ok();
    let tables: Vec<(&str, BTreeMap<String, serde_json::Value>, &str)> = vec![
        (
            "pull_request_target",
            event(&[("pull_request", json!({"base": {"sha": "pr-base-sha"}}))]),
            "pr-base-sha",
        ),
        (
            "pull_request",
            event(&[("number", json!(1234.0))]),
            "1234fakesha",
        ),
        (
            "deployment",
            event(&[("deployment", json!({"sha": "deployment-sha"}))]),
            "deployment-sha",
        ),
        ("release", event(&[]), "1234fakesha"),
        (
            "push",
            event(&[("after", json!("push-sha")), ("deleted", json!(false))]),
            "push-sha",
        ),
        ("unknown", event(&[]), "1234fakesha"),
        ("no-event", event(&[]), "1234fakesha"),
    ];

    for (event_name, event, expected_sha) in tables {
        let mut ghc = GithubContext {
            event_name: event_name.to_owned(),
            base_ref: "master".to_owned(),
            event,
            ..GithubContext::default()
        };
        ghc.set_sha("/some/dir", &git);
        assert_eq!(ghc.sha, expected_sha, "event {event_name}");
    }
}

#[test]
fn set_ref_type_and_name_covers_tags_heads_and_pull() {
    let cases = [
        ("refs/tags/v1", "tag", "v1"),
        ("refs/heads/main", "branch", "main"),
        ("refs/pull/12/merge", "", "12/merge"),
        ("other", "", ""),
    ];
    for (reference, expected_type, expected_name) in cases {
        let mut ghc = GithubContext {
            git_ref: reference.to_owned(),
            ..GithubContext::default()
        };
        ghc.set_ref_type_and_name();
        assert_eq!(ghc.ref_type, expected_type);
        assert_eq!(ghc.ref_name, expected_name);
    }

    // Existing values are never overwritten.
    let mut ghc = GithubContext {
        git_ref: "refs/heads/main".to_owned(),
        ref_type: "custom".to_owned(),
        ref_name: "custom-name".to_owned(),
        ..GithubContext::default()
    };
    ghc.set_ref_type_and_name();
    assert_eq!(ghc.ref_type, "custom");
    assert_eq!(ghc.ref_name, "custom-name");
}

#[test]
fn set_base_and_head_ref_only_for_pull_events() {
    let mut ghc = GithubContext {
        event_name: "pull_request".to_owned(),
        event: event(&[(
            "pull_request",
            json!({"base": {"ref": "main"}, "head": {"ref": "feature"}}),
        )]),
        ..GithubContext::default()
    };
    ghc.set_base_and_head_ref();
    assert_eq!(ghc.base_ref, "main");
    assert_eq!(ghc.head_ref, "feature");

    let mut ghc = GithubContext {
        event_name: "push".to_owned(),
        event: event(&[("pull_request", json!({"base": {"ref": "main"}}))]),
        ..GithubContext::default()
    };
    ghc.set_base_and_head_ref();
    assert_eq!(ghc.base_ref, "");
    assert_eq!(ghc.head_ref, "");
}

#[test]
fn model_contexts_convert_to_expr_contexts_and_json() {
    let mut services = BTreeMap::new();
    services.insert(
        "db".to_owned(),
        JobService {
            id: "db-id".to_owned(),
        },
    );
    let job = JobContext {
        status: "success".to_owned(),
        container: JobContainer {
            id: "container-id".to_owned(),
            network: "net".to_owned(),
        },
        services,
    };
    let expr_job: act_expr::JobContext = (&job).into();
    assert_eq!(expr_job.status, "success");
    assert_eq!(expr_job.container.id, "container-id");
    assert_eq!(expr_job.services["db"].id, "db-id");

    let result = StepResult {
        outputs: BTreeMap::from([("foo".to_owned(), "bar".to_owned())]),
        conclusion: StepStatus::Success,
        outcome: StepStatus::Failure,
    };
    let expr_result: act_expr::StepResult = (&result).into();
    assert_eq!(expr_result.outputs["foo"], "bar");
    assert_eq!(expr_result.conclusion, act_expr::StepStatus::Success);
    assert_eq!(expr_result.outcome, act_expr::StepStatus::Failure);

    assert_eq!(
        StepStatus::from_str("success").unwrap(),
        StepStatus::Success
    );
    assert_eq!(
        StepStatus::from_str("failure").unwrap(),
        StepStatus::Failure
    );
    assert_eq!(
        StepStatus::from_str("skipped").unwrap(),
        StepStatus::Skipped
    );
    assert_eq!(
        StepStatus::from_str("bogus").unwrap_err().to_string(),
        "invalid step status \"bogus\""
    );
    assert_eq!(
        serde_json::to_string(&StepStatus::Skipped).unwrap(),
        "\"skipped\""
    );
    assert_eq!(
        serde_json::from_str::<StepStatus>("\"failure\"").unwrap(),
        StepStatus::Failure
    );
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        json!({"outputs": {"foo": "bar"}, "conclusion": "success", "outcome": "failure"})
    );

    let ghc = GithubContext {
        event_name: "push".to_owned(),
        event: event(&[("number", json!(1.5)), ("flag", json!(true))]),
        git_ref: "refs/heads/main".to_owned(),
        ..GithubContext::default()
    };
    let expr_ghc: act_expr::GithubContext = (&ghc).into();
    assert_eq!(
        expr_ghc.event["number"],
        act_expr::Value::Float(1.5),
        "JSON numbers decode like Go interface{{}} float64"
    );
    assert_eq!(expr_ghc.event["flag"], act_expr::Value::Bool(true));
    assert_eq!(expr_ghc.git_ref, "refs/heads/main");
    let serialized = serde_json::to_value(&ghc).unwrap();
    assert_eq!(serialized["ref"], "refs/heads/main");
    assert_eq!(serialized["event"]["number"], json!(1.5));

    assert_eq!(
        nested_map_lookup(&ghc.event, &["number"]),
        Some(&json!(1.5))
    );
    assert_eq!(nested_map_lookup(&ghc.event, &["missing"]), None);
    assert_eq!(nested_map_lookup(&ghc.event, &[]), None);
}
