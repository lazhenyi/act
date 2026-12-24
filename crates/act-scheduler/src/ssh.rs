//! OpenSSH transport helpers for scheduler-managed cloud execution.
//!
//! The scheduler invokes the system `ssh` client in batch mode; SSH is the
//! only network path to execution nodes and carries newline-delimited
//! `act_protocol::StdioMessage` frames over stdin/stdout.
use act_cloud::SshConfig;
use act_protocol::JobLease;
use std::time::Duration;
use tokio::process::Command;

/// Remote port-forwarding specification attached to one SSH invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tunnel {
    pub remote_port: u16,
    pub target_host: String,
    pub target_port: u16,
}

/// Returns the SSH client program (overridable for tests and custom images).
pub(crate) fn ssh_program() -> String {
    std::env::var("ACT_SSH_COMMAND")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "ssh".to_owned())
}

/// Quotes one argument for a POSIX remote shell.
pub(crate) fn shell_quote(input: &str) -> String {
    format!("'{}'", input.replace('\'', "'\\''"))
}

/// Builds the remote `act-worker --stdio` command line.
pub(crate) fn remote_worker_command(ssh: &SshConfig) -> String {
    let mut parts = vec![
        shell_quote(&ssh.worker_command),
        "--stdio".to_owned(),
        "--workspace-root".to_owned(),
        shell_quote(&ssh.workspace_root),
    ];
    if let Some(cache) = &ssh.action_cache_dir {
        parts.push("--action-cache-dir".to_owned());
        parts.push(shell_quote(cache));
    }
    if let Some(host) = &ssh.docker_host {
        parts.push("--docker-host".to_owned());
        parts.push(shell_quote(host));
    }
    parts.join(" ")
}

/// Builds OpenSSH arguments for one remote command with optional tunnels.
pub(crate) fn build_ssh_args(
    ssh: &SshConfig,
    host: &str,
    tunnels: &[Tunnel],
    remote_command: &str,
) -> Vec<String> {
    let mut args = vec![
        "-T".to_owned(),
        "-p".to_owned(),
        ssh.port.to_string(),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "ConnectTimeout=10".to_owned(),
        "-o".to_owned(),
        "ServerAliveInterval=15".to_owned(),
        "-o".to_owned(),
        "ServerAliveCountMax=4".to_owned(),
        "-o".to_owned(),
        format!(
            "StrictHostKeyChecking={}",
            ssh.host_key_checking.openssh_value()
        ),
    ];
    if let Some(key) = &ssh.key_file {
        args.push("-i".to_owned());
        args.push(key.clone());
    }
    if let Some(known_hosts) = &ssh.known_hosts_file {
        args.push("-o".to_owned());
        args.push(format!("UserKnownHostsFile={known_hosts}"));
    }
    for option in &ssh.extra_options {
        args.push("-o".to_owned());
        args.push(option.clone());
    }
    for tunnel in tunnels {
        args.push("-R".to_owned());
        args.push(format!(
            "127.0.0.1:{}:{}:{}",
            tunnel.remote_port, tunnel.target_host, tunnel.target_port
        ));
    }
    args.push(format!("{}@{}", ssh.user, host));
    args.push(remote_command.to_owned());
    args
}

/// Rewrites runtime artifact/cache URLs to loopback tunneled ports and
/// returns the required reverse tunnels when `enabled` is true.
pub(crate) fn prepare_runtime_tunnels(
    lease: &mut JobLease,
    ssh: &SshConfig,
    enabled: bool,
) -> Vec<Tunnel> {
    if !enabled {
        return Vec::new();
    }
    let _ = ssh;
    let mut tunnels = Vec::new();
    if let Some(runtime) = lease.job.runtime.as_mut() {
        let mut next_remote = 41_000_u16;
        let rewrite = |url: &mut String, tunnels: &mut Vec<Tunnel>, next_remote: &mut u16| {
            if url.is_empty() {
                return;
            }
            if let Some((scheme, host, port, path)) = split_http_url(url) {
                let remote_port = if port >= 1024 {
                    port
                } else {
                    let candidate = *next_remote;
                    *next_remote = next_remote.saturating_add(1);
                    candidate
                };
                if tunnels
                    .iter()
                    .any(|tunnel| tunnel.remote_port == remote_port)
                {
                    return;
                }
                tunnels.push(Tunnel {
                    remote_port,
                    target_host: host,
                    target_port: port,
                });
                *url = format!("{scheme}://127.0.0.1:{remote_port}{path}");
            }
        };
        rewrite(&mut runtime.artifact_url, &mut tunnels, &mut next_remote);
        rewrite(&mut runtime.cache_url, &mut tunnels, &mut next_remote);
    }
    tunnels
}

fn split_http_url(url: &str) -> Option<(String, String, u16, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped.find(']')?;
        let host = format!("[{}]", &stripped[..end]);
        let remainder = &stripped[end + 1..];
        let port = remainder
            .strip_prefix(':')
            .and_then(|raw| raw.parse::<u16>().ok())
            .unwrap_or(80);
        (host, port)
    } else if let Some((host, raw_port)) = authority.rsplit_once(':') {
        let port = raw_port.parse::<u16>().ok()?;
        (host.to_owned(), port)
    } else {
        let port = if scheme.eq_ignore_ascii_case("https") {
            443
        } else {
            80
        };
        (authority.to_owned(), port)
    };
    Some((scheme.to_owned(), host, port, path.to_owned()))
}

/// Runs a lightweight SSH liveness check against a host.
///
/// # Errors
///
/// Returns an error when the client cannot start, times out, or exits non-zero.
pub(crate) async fn check_host(ssh: &SshConfig, host: &str) -> Result<(), String> {
    let remote = format!("{} --version", shell_quote(&ssh.worker_command));
    let args = build_ssh_args(ssh, host, &[], &remote);
    let mut command = Command::new(ssh_program());
    command.args(&args);
    command.kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .map_err(|_| format!("ssh health check to {host} timed out"))?
        .map_err(|error| format!("ssh health check to {host} failed to start: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "ssh health check to {host} exited {}: {}",
            output.status,
            stderr.trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use act_cloud::config::HostKeyChecking;

    fn ssh_config() -> SshConfig {
        SshConfig {
            user: "act".to_owned(),
            port: 2222,
            key_file: Some("/keys/id_ed25519".to_owned()),
            known_hosts_file: Some("/keys/known_hosts".to_owned()),
            host_key_checking: HostKeyChecking::Strict,
            worker_command: "/usr/local/bin/act-worker".to_owned(),
            workspace_root: "/var/lib/act worker".to_owned(),
            ..SshConfig::default()
        }
    }

    #[test]
    fn builds_batch_command_with_strict_host_key_and_tunnel() {
        let ssh = ssh_config();
        let args = build_ssh_args(
            &ssh,
            "203.0.113.10",
            &[Tunnel {
                remote_port: 41000,
                target_host: "127.0.0.1".to_owned(),
                target_port: 34567,
            }],
            "true",
        );
        assert!(args.contains(&"-T".to_owned()));
        assert!(args.contains(&"StrictHostKeyChecking=yes".to_owned()));
        assert!(args.contains(&"-i".to_owned()));
        assert!(args.contains(&"-R".to_owned()));
        assert!(args.contains(&"127.0.0.1:41000:127.0.0.1:34567".to_owned()));
        assert_eq!(args.last().map(String::as_str), Some("true"));
        assert!(args.iter().any(|arg| arg == "act@203.0.113.10"));
    }

    #[test]
    fn quotes_remote_worker_arguments_for_remote_shell() {
        let ssh = ssh_config();
        let command = remote_worker_command(&ssh);
        assert!(command.contains("'/usr/local/bin/act-worker' --stdio"));
        assert!(command.contains("'/var/lib/act worker'"));
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn rewrites_runtime_urls_to_tunneled_loopback() {
        let ssh = ssh_config();
        let mut lease = sample_lease();
        let tunnels = prepare_runtime_tunnels(&mut lease, &ssh, true);
        assert_eq!(tunnels.len(), 2);
        let runtime = lease.job.runtime.expect("runtime");
        assert_eq!(runtime.artifact_url, "http://127.0.0.1:34567/");
        assert_eq!(runtime.cache_url, "http://127.0.0.1:34568/");
        assert_eq!(tunnels[0].remote_port, 34567);
        assert_eq!(tunnels[1].remote_port, 34568);
    }

    fn sample_lease() -> JobLease {
        use act_protocol::{JobSpec, PROTOCOL_VERSION, RunOptions, RuntimeAccess};
        JobLease {
            protocol_version: PROTOCOL_VERSION,
            lease_id: "lease-1".to_owned(),
            attempt: 1,
            lease_expires_unix_ms: 0,
            renew_after_ms: 1000,
            job: JobSpec {
                protocol_version: PROTOCOL_VERSION,
                run_id: "1".to_owned(),
                job_key: "job-1".to_owned(),
                job_id: "build".to_owned(),
                job_name: "build".to_owned(),
                workflow_file: ".github/workflows/ci.yml".to_owned(),
                workflow_source:
                    "on: push\njobs:\n  build:\n    runs-on: linux\n    steps:\n      - run: echo\n"
                        .to_owned(),
                event_name: "push".to_owned(),
                event_json: "{}".to_owned(),
                options: RunOptions::default(),
                runtime: Some(RuntimeAccess {
                    artifact_url: "http://127.0.0.1:34567/".to_owned(),
                    cache_url: "http://127.0.0.1:34568/".to_owned(),
                    runtime_token: "tok".to_owned(),
                }),
                completed_jobs: Default::default(),
                labels: vec!["linux".to_owned()],
                timeout_ms: None,
            },
        }
    }
}
