//! Ports of Go runner action resolution/path/cache tests (`9ae6f10`).
//!
//! Mirrors `pkg/runner/step_action_remote_test.go` (`TestNewRemoteActionRejectsEscapingPaths`,
//! `Test_safeFilename`), `action_path_test.go`, and exercises the `gix` action
//! cache against a local bare repository without network access.

use std::fs;
use std::path::Path;
use std::process::Command;

use act_actions::cache::ActionCache;
#[cfg(unix)]
use act_actions::reject_host_context_escape;
use act_actions::{
    ActionPathError, GoGitActionCache, GoGitActionCacheOfflineMode, RemoteAction, clean_path,
    is_local_action_path, join_under, os_safe_relative_path, resolve_docker_context,
    resolve_local_action_dir, rooted_write, safe_filename, slash_within, symlink_join,
    validate_remote_action_paths,
};

#[test]
fn new_remote_action_rejects_escaping_paths() {
    for uses in [
        "org/repo/../../..@v1",
        "org/repo/sub/../../x@v1",
        "org/repo//etc@v1",
        "../repo@v1",
        "org/..@v1",
        "./repo@v1",
        "org/repo\\x@v1",
    ] {
        assert!(RemoteAction::parse(uses).is_none(), "{uses}");
    }

    for (uses, path) in [
        ("org/repo@v1", ""),
        ("org/repo/sub@v1", "sub"),
        ("org/repo/sub/dir@v1", "sub/dir"),
        ("org/repo/sub/../other@v1", "sub/../other"),
        ("actions/checkout@abc1234567", ""),
    ] {
        let parsed = RemoteAction::parse(uses).unwrap_or_else(|| panic!("{uses}"));
        assert_eq!(parsed.path, path, "{uses}");
    }
}

#[test]
fn safe_filename_matches_go() {
    assert_eq!(
        safe_filename("https://test.com/test/"),
        "https---test.com-test-"
    );
    assert_eq!(safe_filename("<>:\"/\\|?*"), "---------");
}

#[test]
fn validate_remote_action_paths_matches_go() {
    let cases = [
        ("main", "", "dist/index.js", "", "", "", false),
        (
            "main parent inside repo",
            "sub",
            "../dist/index.js",
            "",
            "",
            "",
            false,
        ),
        ("main escapes", "", "../../../tmp/x.js", "", "", "", true),
        (
            "main escapes from subpath",
            "sub",
            "../../x.js",
            "",
            "",
            "",
            true,
        ),
        ("main absolute", "", "/tmp/x.js", "", "", "", false),
        ("pre escapes", "", "a.js", "../pre.js", "", "", true),
        ("post escapes", "", "a.js", "", "../post.js", "", true),
        ("image dockerfile", "", "", "", "", "Dockerfile", false),
        ("image registry", "", "", "", "", "docker://alpine:3", false),
        (
            "image escapes",
            "",
            "",
            "",
            "",
            "../../../../home/user/Dockerfile",
            true,
        ),
    ];
    for (name, path, main, pre, post, image, want_err) in cases {
        let result = validate_remote_action_paths(main, pre, post, image, path);
        if want_err {
            assert!(result.is_err(), "{name}");
        } else {
            assert!(result.is_ok(), "{name}: {result:?}");
        }
    }
}

#[test]
fn symlink_join_stays_inside_repository() {
    assert_eq!(
        symlink_join("sub/action.yml", "other.yml", ".").unwrap(),
        "sub/other.yml"
    );
    assert_eq!(
        symlink_join("sub/action.yml", "../action.yml", ".").unwrap(),
        "action.yml"
    );
    assert!(symlink_join("sub/action.yml", "../../action.yml", ".").is_err());
    assert!(
        symlink_join(
            "/var/run/act/actions/x/action.yml",
            "../../../../etc/passwd",
            "/var/run/act/actions/x"
        )
        .is_err()
    );
}

#[test]
fn join_under_and_local_action_resolution_stay_in_root() {
    let dir = tempfile::tempdir().unwrap();
    let workdir = dir.path().to_string_lossy().into_owned();
    let joined = join_under(&workdir, "sub/action").unwrap();
    assert!(joined.ends_with("sub/action") || joined.ends_with("sub\\action"));
    assert!(join_under(&workdir, "../../..").is_err());
    assert!(resolve_local_action_dir(&workdir, "./../../..").is_err());
    let local = resolve_local_action_dir(&workdir, "./action").unwrap();
    assert!(local.ends_with("action"));
}

#[test]
fn rooted_write_refuses_outside_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir_all(&root).unwrap();
    let ok = root.join("action").join("trampoline.js");
    rooted_write(&root.to_string_lossy(), &ok.to_string_lossy(), b"ok", 0o400).unwrap();
    assert_eq!(fs::read(&ok).unwrap(), b"ok");
    let outside = dir.path().join("outside.js");
    let error = rooted_write(
        &root.to_string_lossy(),
        &outside.to_string_lossy(),
        b"no",
        0o400,
    )
    .unwrap_err();
    assert!(matches!(error, ActionPathError::RefuseWrite { .. }));
    assert!(!outside.exists());
}

#[test]
fn resolve_docker_context_contained() {
    assert!(resolve_docker_context("", "../../../../tmp/secret/Dockerfile", false).is_err());
    assert!(
        resolve_docker_context(
            "/work/action",
            "../../../../../../tmp/secret/Dockerfile",
            true
        )
        .is_err()
    );
    let (dir, file) = resolve_docker_context("", "/tmp/secret/Dockerfile", false).unwrap();
    assert_eq!(file, "Dockerfile");
    assert_eq!(dir, "tmp/secret/");
    let (dir, file) = resolve_docker_context("/work/action", "Dockerfile", true).unwrap();
    assert_eq!(file, "Dockerfile");
    assert_eq!(dir, "/work/action");
    assert!(slash_within("/work/action", "/work/action"));
    assert!(!slash_within("/work/action", "/work/action2"));
    assert_eq!(clean_path("a/./b/../c/"), "a/c");
    assert!(is_local_action_path("sub/action"));
    assert!(!is_local_action_path("../escape"));
    assert_eq!(
        os_safe_relative_path("/tmp/work/action", "/tmp/work"),
        "action"
    );
    assert!(os_safe_relative_path("C:\\work\\action", "C:\\work").ends_with("action"));
}

#[cfg(unix)]
#[test]
fn docker_context_symlink_stays_in_checkout() {
    use std::os::unix::fs::symlink;
    let checkout = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(outside.path().join("sub")).unwrap();
    fs::write(outside.path().join("sub/SECRET.txt"), "host-secret").unwrap();
    symlink(outside.path(), checkout.path().join("escape")).unwrap();
    assert!(validate_remote_action_paths("", "", "", "escape/sub/Dockerfile", "").is_ok());
    let (dir, file) = resolve_docker_context("", "escape/sub/Dockerfile", false).unwrap();
    assert_eq!(file, "Dockerfile");
    assert_eq!(dir, "escape/sub/");
    let host = join_under(&checkout.path().to_string_lossy(), "escape/sub").unwrap();
    assert!(
        reject_host_context_escape(&checkout.path().to_string_lossy(), &host.to_string_lossy())
            .is_err()
    );
    fs::create_dir_all(checkout.path().join("real")).unwrap();
    fs::write(checkout.path().join("real/Dockerfile"), "FROM scratch\n").unwrap();
    symlink("real", checkout.path().join("link")).unwrap();
    assert!(
        reject_host_context_escape(
            &checkout.path().to_string_lossy(),
            &checkout.path().join("link").to_string_lossy()
        )
        .is_ok()
    );
}

fn run_git(args: &[&str], cwd: &Path) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git must be available for cache tests");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn setup_local_repo() -> Option<(tempfile::TempDir, std::path::PathBuf, String)> {
    if Command::new("git").arg("--version").output().is_err() {
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    let bare = dir.path().join("remote.git");
    fs::create_dir_all(&work).unwrap();
    run_git(&["init", "--bare", bare.to_str().unwrap()], dir.path());
    run_git(&["init"], &work);
    run_git(&["config", "user.email", "test@example.com"], &work);
    run_git(&["config", "user.name", "Test"], &work);
    fs::create_dir_all(work.join("sub")).unwrap();
    fs::write(
        work.join("action.yml"),
        "name: demo\nruns:\n  using: node20\n  main: sub/main.js\n",
    )
    .unwrap();
    fs::write(work.join("sub/main.js"), "console.log('hi')\n").unwrap();
    run_git(&["add", "."], &work);
    run_git(&["commit", "-m", "init"], &work);
    run_git(&["branch", "-M", "main"], &work);
    run_git(&["remote", "add", "origin", bare.to_str().unwrap()], &work);
    run_git(&["push", "-u", "origin", "main"], &work);
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&work)
        .output()
        .unwrap();
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Some((dir, bare, sha))
}

#[test]
fn action_cache_fetch_tar_and_offline_fallback() {
    let Some((_dir, bare, sha)) = setup_local_repo() else {
        return;
    };
    let cache_dir = tempfile::tempdir().unwrap();
    let cache = GoGitActionCache::new(cache_dir.path());
    let bare_url = format!("file://{}", bare.to_string_lossy().replace('\\', "/"));
    let resolved = cache
        .fetch("org/repo", &bare_url, "main", "")
        .expect("fetch branch");
    assert_eq!(resolved, sha);
    assert_eq!(cache.fetch("org/repo", &bare_url, "HEAD", "").unwrap(), sha);
    assert_eq!(cache.fetch("org/repo", &bare_url, &sha, "").unwrap(), sha);

    let archive = cache.get_tar_archive("org/repo", &sha, "sub").unwrap();
    let mut tar = tar::Archive::new(archive.as_slice());
    let entries: Vec<_> = tar
        .entries()
        .unwrap()
        .map(|entry| {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().into_owned();
            let mut body = String::new();
            use std::io::Read;
            entry.read_to_string(&mut body).unwrap();
            (path, body)
        })
        .collect();
    assert_eq!(
        entries,
        vec![("main.js".to_owned(), "console.log('hi')\n".to_owned())]
    );

    let root_archive = cache.get_tar_archive("org/repo", &sha, "").unwrap();
    let mut root_tar = tar::Archive::new(root_archive.as_slice());
    let names: Vec<String> = root_tar
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(names.contains(&"action.yml".to_owned()));
    assert!(names.contains(&"sub/main.js".to_owned()));

    // Offline mode: cached SHA is returned when the remote disappears.
    let offline_cache_dir = tempfile::tempdir().unwrap();
    let offline = GoGitActionCacheOfflineMode::new(GoGitActionCache::new(offline_cache_dir.path()));
    assert_eq!(
        offline.fetch("org/repo", &bare_url, "main", "").unwrap(),
        sha
    );
    let missing_url = format!(
        "file://{}",
        bare.with_file_name("missing.git")
            .to_string_lossy()
            .replace('\\', "/")
    );
    assert_eq!(
        offline.fetch("org/repo", &missing_url, "main", "").unwrap(),
        sha
    );
    assert!(
        offline
            .fetch("org/repo", &missing_url, "other", "")
            .is_err()
    );
    assert_eq!(
        offline.get_tar_archive("org/repo", &sha, "sub").unwrap(),
        cache.get_tar_archive("org/repo", &sha, "sub").unwrap()
    );
}

#[test]
fn action_cache_concurrent_fetch_same_repository_succeeds() {
    let Some((_dir, bare, sha)) = setup_local_repo() else {
        return;
    };
    let cache_dir = tempfile::tempdir().unwrap();
    let bare_url = format!("file://{}", bare.to_string_lossy().replace('\\', "/"));
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let url = bare_url.clone();
        let path = cache_dir.path().to_path_buf();
        let barrier = std::sync::Arc::clone(&barrier);
        let expected = sha.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let cache = GoGitActionCache::new(path);
            assert_eq!(cache.fetch("org/repo", &url, "main", "").unwrap(), expected);
        }));
    }
    for handle in handles {
        handle.join().expect("fetch thread");
    }
}
