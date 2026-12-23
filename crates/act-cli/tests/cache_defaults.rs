//! Regression tests for empty cache-server CLI flags: Go `StartHandler`
//! resolves an empty path to `<home>/.cache/actcache` and an empty bind
//! address to the outbound IP, and `cmd/root.go:686-692` starts the server and
//! injects `ACTIONS_CACHE_URL` unless `--no-cache-server` or the variable is
//! already set.

use std::path::Path;
use std::process::Command;

fn write_workflow(work: &Path) {
    let workflows = work.join(".github").join("workflows");
    std::fs::create_dir_all(&workflows).expect("workflows dir");
    let step = if cfg!(windows) {
        "      - name: show\n        shell: powershell\n        run: |\n          Write-Output \"CACHE_URL=$env:ACTIONS_CACHE_URL\"\n"
    } else {
        "      - name: show\n        shell: bash\n        run: |\n          echo \"CACHE_URL=$ACTIONS_CACHE_URL\"\n"
    };
    let yaml = format!(
        "name: cache-defaults\non: push\njobs:\n  probe:\n    runs-on: ubuntu-latest\n    steps:\n{step}"
    );
    std::fs::write(workflows.join("main.yml"), yaml).expect("workflow");
}

fn cache_url_line(stdout: &str) -> Option<String> {
    let index = stdout.find("CACHE_URL=")?;
    let rest = &stdout[index + "CACHE_URL=".len()..];
    let end = rest
        .find(|ch: char| ch.is_whitespace() || ch == '\u{1b}')
        .unwrap_or(rest.len());
    Some(rest[..end].to_owned())
}

fn run_act(work: &Path, home: &Path, extra_args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_act"))
        .current_dir(work)
        .args([
            "push",
            "-P",
            "ubuntu-latest=-self-hosted",
            "--cache-server-path",
            "",
            "--cache-server-addr",
            "",
            "--cache-server-port",
            "0",
        ])
        .args(extra_args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CACHE_HOME", home.join("xdg"))
        .env_remove("ACTIONS_CACHE_URL")
        .output()
        .expect("run act")
}

#[test]
fn empty_cache_flags_start_server_with_go_defaults_and_inject_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().join("work");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::create_dir_all(&home).expect("home");
    write_workflow(&work);

    let output = run_act(&work, &home, &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if act_core::net::outbound_ip().is_none() {
        assert!(!output.status.success());
        assert!(
            stderr.contains("unable to determine outbound IP address"),
            "stdout={stdout}\nstderr={stderr}"
        );
        return;
    }
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    let url = cache_url_line(&stdout)
        .unwrap_or_else(|| panic!("missing CACHE_URL in stdout={stdout}\nstderr={stderr}"));
    let outbound = act_core::net::outbound_ip().expect("outbound").to_string();
    assert!(url.starts_with(&format!("http://{outbound}:")), "url={url}");
    assert!(url.ends_with('/'), "url={url}");
    let rest = url
        .strip_prefix(&format!("http://{outbound}:"))
        .expect("prefix");
    let (port, token) = rest.split_once('/').expect("port/token");
    assert!(port.parse::<u16>().is_ok_and(|port| port != 0), "url={url}");
    let token = token.trim_end_matches('/');
    assert_eq!(token.len(), 32, "url={url}");
    assert!(token.chars().all(|ch| ch.is_ascii_hexdigit()), "url={url}");

    // Empty --cache-server-path uses Go's <home>/.cache/actcache default.
    assert!(
        home.join(".cache").join("actcache").join("cache").is_dir(),
        "default cache directory missing under {home:?}"
    );
}

#[test]
fn no_cache_server_skips_empty_flag_defaults() {
    let dir = tempfile::tempdir().expect("tempdir");
    let work = dir.path().join("work");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::create_dir_all(&home).expect("home");
    write_workflow(&work);

    let output = run_act(&work, &home, &["--no-cache-server"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stdout={stdout}\nstderr={stderr}");
    let url = cache_url_line(&stdout)
        .unwrap_or_else(|| panic!("missing CACHE_URL in stdout={stdout}\nstderr={stderr}"));
    assert_eq!(url, "", "no cache URL should be injected");
    assert!(
        !home.join(".cache").join("actcache").exists(),
        "cache directory should not be created"
    );
}
