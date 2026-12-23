//! Docker/Podman socket discovery shared by the port and adapter.
//!
//! Pure translation of `pkg/container/docker_socket.go @9ae6f10`: environment access and
//! filesystem probing are injected so the decision table is deterministic in
//! tests and never touches the real host environment implicitly.

use crate::error::ContainerError;

/// Default socket locations probed in order when `DOCKER_HOST` is unset.
///
/// Mirrors `CommonSocketLocations` in `pkg/container/docker_socket.go @9ae6f10`.
pub const COMMON_SOCKET_LOCATIONS: &[&str] = &[
    "/var/run/docker.sock",
    "/run/podman/podman.sock",
    "$HOME/.colima/docker.sock",
    "$XDG_RUNTIME_DIR/docker.sock",
    "$XDG_RUNTIME_DIR/podman/podman.sock",
    r"\\.\pipe\docker_engine",
    "$HOME/.docker/run/docker.sock",
];

/// Result of resolving the container daemon socket and the host URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketAndHost {
    /// Socket URI to mount into containers, or `-` to skip mounting.
    pub socket: String,
    /// Host URI (`DOCKER_HOST` value or discovered default).
    pub host: String,
}

/// Expands `$VAR` and `${VAR}` placeholders like Go's `os.ExpandEnv`.
///
/// Undefined variables expand to the empty string. A lone `$` or malformed
/// `${...` sequence is copied literally, matching Go's `os.Expand` behavior
/// for the subset act uses.
pub fn expand_env(template: &str, lookup: &impl Fn(&str) -> Option<String>) -> String {
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'$' {
            let Some(ch) = template[i..].chars().next() else {
                break;
            };
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        i += 1;
        if i >= bytes.len() {
            out.push('$');
            break;
        }
        let (name, next) = if bytes[i] == b'{' {
            let Some(close_rel) = template[i + 1..].find('}') else {
                out.push_str(&template[start..]);
                break;
            };
            let name = &template[i + 1..i + 1 + close_rel];
            (name.to_owned(), i + 1 + close_rel + 1)
        } else {
            let mut end = i;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if end == i {
                out.push('$');
                i = end;
                continue;
            }
            (template[i..end].to_owned(), end)
        };
        if let Some(value) = lookup(&name) {
            out.push_str(&value);
        }
        i = next;
    }
    out
}

/// Reports whether `daemon_path` has a valid `scheme://` prefix.
///
/// Mirrors `isDockerHostURI` in `pkg/container/docker_socket.go @9ae6f10`: the scheme
/// must consist only of ASCII letters (an empty scheme also passes, matching
/// Go's `strings.IndexFunc` check).
pub fn is_docker_host_uri(daemon_path: &str) -> bool {
    if let Some(proto_index) = daemon_path.find("://") {
        let scheme = &daemon_path[..proto_index];
        return scheme.chars().all(|c| c.is_ascii_alphabetic());
    }
    false
}

fn to_slash(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

/// Locates the daemon socket from `DOCKER_HOST` or the common locations.
///
/// Returns `Some(uri)` when `DOCKER_HOST` is present (even if empty, matching
/// Go's `os.LookupEnv`) or a location exists, otherwise `None`.
/// Mirrors `socketLocation` in `pkg/container/docker_socket.go @9ae6f10`.
pub fn socket_location(
    env: &impl Fn(&str) -> Option<String>,
    exists: &impl Fn(&str) -> bool,
    common_locations: &[&str],
) -> Option<String> {
    if let Some(docker_host) = env("DOCKER_HOST") {
        return Some(docker_host);
    }

    for template in common_locations {
        let path = expand_env(template, env);
        if exists(&path) {
            if template.starts_with(r"\\.\") {
                return Some(format!("npipe://{}", to_slash(&path)));
            }
            return Some(format!("unix://{}", to_slash(&path)));
        }
    }

    None
}

/// Resolves the socket to mount and the host URI for the container daemon.
///
/// Ports the case table of `GetSocketAndHost` in
/// `pkg/container/docker_socket.go @9ae6f10`: `DOCKER_HOST` is never overridden, a `-`
/// container socket skips mounting, an omitted or invalid socket falls back to
/// defaults, and a valid `scheme://` socket can supply the host URI.
///
/// # Errors
///
/// Returns [`ContainerError::InvalidArgument`] when neither `DOCKER_HOST` nor
/// a default socket exists and the supplied `container_socket` is not a URI.
pub fn get_socket_and_host(
    container_socket: &str,
    env: &impl Fn(&str) -> Option<String>,
    exists: &impl Fn(&str) -> bool,
    common_locations: &[&str],
) -> Result<SocketAndHost, ContainerError> {
    let discovered = socket_location(env, exists, common_locations);
    let mut has_docker_host = discovered.is_some();
    let mut socket_host = SocketAndHost {
        socket: container_socket.to_owned(),
        host: discovered.unwrap_or_default(),
    };

    if !has_docker_host
        && (socket_host.socket == "-"
            || !is_docker_host_uri(&socket_host.socket)
            || socket_host.socket.is_empty())
    {
        let fallback = socket_location(env, exists, common_locations);
        has_docker_host = fallback.is_some();
        socket_host.host = fallback.unwrap_or_default();
    }

    if !has_docker_host
        && !socket_host.socket.is_empty()
        && !is_docker_host_uri(&socket_host.socket)
    {
        return Err(ContainerError::invalid_argument(format!(
            "DOCKER_HOST was not set, couldn't be found in the usual locations, and the container daemon socket ('{}') is invalid",
            socket_host.socket
        )));
    }

    if socket_host.socket.is_empty() && has_docker_host {
        socket_host.socket = socket_host.host.clone();
    }

    if socket_host.socket.is_empty() {
        let fallback = socket_location(env, exists, common_locations).unwrap_or_default();
        socket_host.socket = fallback;
    }

    if has_docker_host {
        return Ok(socket_host);
    }

    if is_docker_host_uri(&socket_host.socket) {
        socket_host.host = socket_host.socket.clone();
        return Ok(socket_host);
    }

    Err(ContainerError::invalid_argument(format!(
        "no DOCKER_HOST and an invalid container socket '{}'",
        socket_host.socket
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    type EnvMap = HashMap<&'static str, String>;

    fn env_of(map: &EnvMap) -> impl Fn(&str) -> Option<String> + '_ {
        move |key| map.get(key).cloned()
    }

    fn no_env() -> impl Fn(&str) -> Option<String> {
        |_| None
    }

    fn exists_in<'a>(paths: &'a [&'static str]) -> impl Fn(&str) -> bool + 'a {
        move |path| paths.contains(&path)
    }

    #[test]
    fn with_socket_and_docker_host_keeps_both() {
        let mut env = EnvMap::new();
        env.insert("DOCKER_HOST", "unix:///my/docker/host.sock".into());
        let ret = get_socket_and_host(
            "/path/to/my.socket",
            &env_of(&env),
            &exists_in(&[]),
            COMMON_SOCKET_LOCATIONS,
        )
        .unwrap();
        assert_eq!(
            ret,
            SocketAndHost {
                socket: "/path/to/my.socket".into(),
                host: "unix:///my/docker/host.sock".into(),
            }
        );
    }

    #[test]
    fn no_socket_defaults_to_docker_host() {
        let mut env = EnvMap::new();
        env.insert("DOCKER_HOST", "unix:///my/docker/host.sock".into());
        let ret = get_socket_and_host("", &env_of(&env), &exists_in(&[]), COMMON_SOCKET_LOCATIONS)
            .unwrap();
        assert_eq!(
            ret,
            SocketAndHost {
                socket: "unix:///my/docker/host.sock".into(),
                host: "unix:///my/docker/host.sock".into(),
            }
        );
    }

    #[test]
    fn only_socket_uses_default_host_location() {
        let default = "/var/run/docker.sock";
        let ret = get_socket_and_host(
            "/path/to/my.socket",
            &no_env(),
            &exists_in(&[default]),
            COMMON_SOCKET_LOCATIONS,
        )
        .unwrap();
        let default_socket =
            socket_location(&no_env(), &exists_in(&[default]), COMMON_SOCKET_LOCATIONS);
        assert_eq!(
            default_socket.as_deref(),
            Some("unix:///var/run/docker.sock")
        );
        assert_eq!(ret.socket, "/path/to/my.socket");
        assert_eq!(ret.host, "unix:///var/run/docker.sock");
    }

    #[test]
    fn dash_does_not_mount() {
        let mut env = EnvMap::new();
        env.insert("DOCKER_HOST", "unix:///my/docker/host.sock".into());
        let ret = get_socket_and_host("-", &env_of(&env), &exists_in(&[]), COMMON_SOCKET_LOCATIONS)
            .unwrap();
        assert_eq!(
            ret,
            SocketAndHost {
                socket: "-".into(),
                host: "unix:///my/docker/host.sock".into(),
            }
        );
    }

    #[test]
    fn no_host_no_socket_uses_default() {
        let default = "/run/podman/podman.sock";
        let ret = get_socket_and_host(
            "",
            &no_env(),
            &exists_in(&[default]),
            COMMON_SOCKET_LOCATIONS,
        )
        .unwrap();
        let default_socket =
            socket_location(&no_env(), &exists_in(&[default]), COMMON_SOCKET_LOCATIONS).unwrap();
        assert_eq!(default_socket, "unix:///run/podman/podman.sock");
        assert_eq!(
            ret,
            SocketAndHost {
                socket: default_socket.clone(),
                host: default_socket,
            }
        );
    }

    #[test]
    fn no_host_no_socket_default_location_from_custom_probe() {
        let temp = tempfile::Builder::new()
            .prefix("act-")
            .suffix(".sock")
            .tempfile()
            .unwrap();
        let path = temp.path().to_string_lossy().replace('\\', "/");
        let locations = [path.as_str()];
        let ret = get_socket_and_host("", &no_env(), &|p| p == path, &locations).unwrap();
        let unix_socket = format!("unix://{path}");
        let default_socket = socket_location(&no_env(), &|p| p == path, &locations).unwrap();
        assert_eq!(default_socket, unix_socket);
        assert_eq!(
            ret,
            SocketAndHost {
                socket: unix_socket.clone(),
                host: unix_socket,
            }
        );
    }

    #[test]
    fn no_host_invalid_socket_is_an_error() {
        let locations = ["/unusual", "/socket", "/location"];
        let ret = get_socket_and_host(
            "/my/socket/path.sock",
            &no_env(),
            &exists_in(&[]),
            &locations,
        );
        assert!(ret.is_err());
    }

    #[test]
    fn only_socket_valid_but_unusual_location_sets_host() {
        let locations = ["/unusual", "/location"];
        let socket_uri = "unix:///path/to/my.socket";
        let ret = get_socket_and_host(socket_uri, &no_env(), &exists_in(&[]), &locations).unwrap();
        assert_eq!(ret.host, socket_uri);
    }

    #[test]
    fn docker_host_uri_requires_alphabetic_scheme() {
        assert!(is_docker_host_uri("unix:///var/run/docker.sock"));
        assert!(is_docker_host_uri("npipe:////./pipe/docker_engine"));
        assert!(is_docker_host_uri("tcp://127.0.0.1:2375"));
        assert!(!is_docker_host_uri("/path/to/my.socket"));
        assert!(!is_docker_host_uri("/path://with/colon"));
        assert!(!is_docker_host_uri("unix+foo:///socket"));
        assert!(is_docker_host_uri("://empty-scheme"));
    }

    #[test]
    fn expand_env_handles_braces_and_missing_vars() {
        let env: EnvMap = [("HOME", "/home/u".to_owned())].into_iter().collect();
        assert_eq!(
            expand_env("$HOME/.colima/${HOME}/x$MISSING", &env_of(&env)),
            "/home/u/.colima//home/u/x"
        );
        assert_eq!(expand_env("cost$", &env_of(&env)), "cost$");
        assert_eq!(expand_env("$1x", &env_of(&env)), "");
    }

    #[test]
    fn socket_location_prefers_docker_host_even_when_empty() {
        let mut env = EnvMap::new();
        env.insert("DOCKER_HOST", String::new());
        let found = socket_location(
            &env_of(&env),
            &exists_in(&["/var/run/docker.sock"]),
            COMMON_SOCKET_LOCATIONS,
        );
        assert_eq!(found.as_deref(), Some(""));
    }
}
