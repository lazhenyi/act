//! Unit tests for action step execution.

use super::*;

#[test]
fn read_action_yml_and_yaml_and_dockerfile_and_trampoline() {
    let yaml = "name: 'name'\nruns:\n  using: 'node16'\n  main: 'main.js'\n";
    let cases = [
        ("action.yml", yaml, "node16", "main.js", "name"),
        ("action.yaml", yaml, "node16", "main.js", "name"),
        (
            "Dockerfile",
            "FROM ubuntu:20.04",
            "docker",
            "Dockerfile",
            "(Synthetic)",
        ),
    ];
    for (filename, content, using, main_or_image, expected_name) in cases {
        let step = Step::default();
        let expected_filename = filename.to_owned();
        let filename = filename.to_owned();
        let content = content.to_owned();
        let read = move |requested: &str| -> Result<Vec<u8>, std::io::Error> {
            if requested == filename {
                Ok(content.clone().into_bytes())
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "not found",
                ))
            }
        };
        let written = std::cell::RefCell::new(Vec::<(String, u32)>::new());
        let written_ref = &written;
        let write = |name: &str, _data: &[u8], mode: u32| -> Result<(), RunnerError> {
            written_ref.borrow_mut().push((name.to_owned(), mode));
            Ok(())
        };
        let action = read_action_impl(&step, "actionDir", "actionPath", read, write)
            .expect(&expected_filename);
        assert_eq!(action.name, expected_name);
        assert_eq!(action.runs.using.as_str(), using);
        if using == "docker" {
            assert_eq!(action.runs.image, main_or_image);
        } else {
            assert_eq!(action.runs.main, main_or_image);
        }
        assert_eq!(action.runs.pre_if, "always()");
        assert_eq!(action.runs.post_if, "always()");
    }

    let step = Step {
        with: BTreeMap::from([("args".to_owned(), "cmd".to_owned())]),
        ..Step::default()
    };
    let read = |_: &str| -> Result<Vec<u8>, std::io::Error> {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "not found",
        ))
    };
    let written = std::cell::RefCell::new(Vec::<(String, u32, Vec<u8>)>::new());
    let written_ref = &written;
    let write = |name: &str, data: &[u8], mode: u32| -> Result<(), RunnerError> {
        written_ref
            .borrow_mut()
            .push((name.to_owned(), mode, data.to_vec()));
        Ok(())
    };
    let action = read_action_impl(&step, "actionDir", "actionPath", read, write)
        .expect("trampoline synthetic action");
    assert_eq!(action.name, "(Synthetic)");
    assert_eq!(action.runs.using.as_str(), "node12");
    assert_eq!(action.runs.main, "trampoline.js");
    assert!(action.inputs["cwd"].default.ends_with("actionPath"));
    assert_eq!(action.inputs["command"].default, "cmd");
    let written = written.into_inner();
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].1, 0o400);
    assert!(written[0].0.ends_with("trampoline.js"));
    assert!(String::from_utf8_lossy(&written[0].2).contains("spawnSync"));

    let error = read_action_impl(
        &Step::default(),
        "actionDir",
        "",
        |_: &str| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "not found",
            ))
        },
        |_name: &str, _data: &[u8], _mode: u32| Ok(()),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("failed to read 'action.yml'"));
    assert!(error.contains("failed to read 'Dockerfile'"));
}

#[test]
fn config_defaults_use_new_action_cache_false() {
    assert!(!crate::context::Config::default().use_new_action_cache);
}

#[test]
fn action_cache_root_default_layout_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let configured = dir.path().join("cache");
    let rc = RunContext {
        config: crate::context::Config {
            action_cache_dir: configured.to_string_lossy().into_owned(),
            ..crate::context::Config::default()
        },
        ..RunContext::default()
    };
    assert_eq!(action_cache_root(&rc), configured.to_string_lossy());
}

#[test]
fn action_cache_root_new_layout_is_versioned_and_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let configured = dir.path().join("cache");
    let rc = RunContext {
        config: crate::context::Config {
            action_cache_dir: configured.to_string_lossy().into_owned(),
            use_new_action_cache: true,
            ..crate::context::Config::default()
        },
        ..RunContext::default()
    };
    let root = action_cache_root(&rc);
    assert_eq!(root, configured.join("v2").to_string_lossy());

    let cache_uses = "org/repo@main";
    let legacy_action_dir = configured.join(safe_filename(cache_uses));
    let new_action_dir = Path::new(&root).join(safe_filename(cache_uses));
    assert_ne!(new_action_dir, legacy_action_dir);
    assert!(new_action_dir.starts_with(&configured));

    // Bare repository cache handles for the same cache key must not collide.
    let legacy_cache = GoGitActionCache::new(configured.to_string_lossy().into_owned());
    let new_cache = GoGitActionCache::new(root);
    assert_ne!(legacy_cache.path, new_cache.path);
    assert!(new_cache.path.ends_with("v2"));
}

#[test]
fn input_env_keys_match_go_normalization() {
    assert_eq!(input_env_key("foo_bar"), "INPUT_FOO_BAR");
    assert_eq!(input_env_key("foo-bar"), "INPUT_FOO-BAR");
    assert_eq!(input_env_key("Foo.Bar"), "INPUT_FOO_BAR");
}

#[test]
fn composite_context_sets_inputs_repository_and_chain() {
    let dir = tempfile::tempdir().unwrap();
    let host = crate::host::HostEnvironment::create(
        &dir.path().to_string_lossy(),
        &dir.path().to_string_lossy(),
    )
    .unwrap();
    let mut rc = RunContext {
        config: crate::context::Config {
            workdir: dir.path().to_string_lossy().into_owned(),
            ..crate::context::Config::default()
        },
        host_env: Some(host),
        ..RunContext::default()
    };
    rc.init_expression_evaluator();
    rc.current_step = "c".to_owned();

    let mut composite = ActionStep {
        step: Step {
            id: "c".to_owned(),
            uses: "./action".to_owned(),
            with: BTreeMap::from([("key".to_owned(), "provided".to_owned())]),
            ..Step::default()
        },
        kind: ActionKind::Local,
        env: BTreeMap::new(),
        action: Some(
            parse_action(
                "name: c\ninputs:\n  key:\n    default: default value\nruns:\n  using: composite\n  steps:\n    - run: echo hi\n      shell: bash\n",
            )
            .unwrap(),
        ),
        remote: None,
        cache_dir: String::new(),
        resolved_sha: None,
        action_dir: "actionDir".to_owned(),
        composite: None,
        action_repository: String::new(),
        action_ref: String::new(),
        action_path_env: "/var/run/act/actions/./action".to_owned(),
    };
    composite
        .env
        .insert("INPUT_KEY".to_owned(), "provided".to_owned());
    let action = composite.action.clone().unwrap();
    composite.build_composite_context(&mut rc, &action).unwrap();
    let state = composite.composite.as_ref().unwrap();
    assert_eq!(state.rc.env.as_ref().unwrap()["INPUT_KEY"], "provided");
    assert_eq!(state.rc.composite_ancestors, vec!["c".to_owned()]);
    assert_eq!(state.rc.action_path, "/var/run/act/actions/./action");
    assert_eq!(state.rc.composite_script_name("0"), "c-composite-0");
    assert!(state.rc.config.secrets.is_empty());
}
