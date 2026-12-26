//! Docker-style port and expose specification parsing.

use super::*;

// --- port parsing ---

fn split_port_parts(raw: &str) -> (String, String, String) {
    let parts: Vec<&str> = raw.split(':').collect();
    match parts.len() {
        1 => (String::new(), String::new(), parts[0].to_owned()),
        2 => (String::new(), parts[0].to_owned(), parts[1].to_owned()),
        3 => (
            parts[0].to_owned(),
            parts[1].to_owned(),
            parts[2].to_owned(),
        ),
        len => (
            parts[..len - 2].join(":"),
            parts[len - 2].to_owned(),
            parts[len - 1].to_owned(),
        ),
    }
}

fn split_proto_port(raw: &str) -> (String, String) {
    let (port, proto) = raw
        .split_once('/')
        .map_or((raw, ""), |(port, proto)| (port, proto));
    if port.is_empty() {
        return (String::new(), String::new());
    }
    let proto = if proto.is_empty() { "tcp" } else { proto };
    (proto.to_owned(), port.to_owned())
}

fn validate_proto(proto: &str) -> Result<(), RunnerError> {
    match proto {
        "tcp" | "udp" | "sctp" => Ok(()),
        other => Err(RunnerError::Message {
            message: format!("invalid proto: {other}"),
        }),
    }
}

fn parse_port_range(value: &str) -> Result<(u16, u16), ()> {
    if let Some((start, end)) = value.split_once('-') {
        let start = start.parse::<u16>().map_err(|_| ())?;
        let end = end.parse::<u16>().map_err(|_| ())?;
        if end < start {
            return Err(());
        }
        Ok((start, end))
    } else {
        let port = value.parse::<u16>().map_err(|_| ())?;
        Ok((port, port))
    }
}

/// Parses Docker-style port specifications.
///
/// Accepts `[ip:][hostPort:]containerPort[/proto]`, including port ranges and
/// IPv6 host IPs in brackets.
///
/// # Errors
///
/// Returns [`RunnerError::Message`] with the corresponding error text for
/// invalid ports, protocols, IPs, or mismatched ranges.
pub fn parse_port_specs(ports: &[String]) -> Result<(Vec<String>, Vec<PortBinding>), RunnerError> {
    let mut exposed = Vec::new();
    let mut bindings = Vec::new();
    for raw_port in ports {
        let (mut ip, host_port, container_port_with_proto) = split_port_parts(raw_port);
        let (proto, container_port) = split_proto_port(&container_port_with_proto);
        let proto = proto.to_lowercase();
        validate_proto(&proto)?;
        if !ip.is_empty() && ip.starts_with('[') {
            let stripped = ip
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .ok_or_else(|| RunnerError::Message {
                    message: format!("invalid IP address {ip}: missing ']' in address"),
                })?;
            ip = stripped.to_owned();
        }
        if !ip.is_empty() && ip.parse::<IpAddr>().is_err() {
            return Err(RunnerError::Message {
                message: format!("invalid IP address: {ip}"),
            });
        }
        if container_port.is_empty() {
            return Err(RunnerError::Message {
                message: format!("no port specified: {raw_port}<empty>"),
            });
        }
        let (start_port, end_port) =
            parse_port_range(&container_port).map_err(|()| RunnerError::Message {
                message: format!("invalid containerPort: {container_port}"),
            })?;
        let mut host_range: Option<(u16, u16)> = None;
        if !host_port.is_empty() {
            let (start_host, end_host) =
                parse_port_range(&host_port).map_err(|()| RunnerError::Message {
                    message: format!("invalid hostPort: {host_port}"),
                })?;
            if (end_port - start_port) != (end_host - start_host) && end_port != start_port {
                return Err(RunnerError::Message {
                    message: format!(
                        "invalid ranges specified for container and host Ports: {container_port} and {host_port}"
                    ),
                });
            }
            host_range = Some((start_host, end_host));
        }
        let count = u32::from(end_port) - u32::from(start_port) + 1;
        for offset in 0..count {
            let container = format!("{}/{}", u32::from(start_port) + offset, proto);
            let host = match host_range {
                Some((start_host, end_host)) => {
                    let mut port = format!("{}", u32::from(start_host) + offset);
                    if count == 1 && start_host != end_host {
                        port.push_str(&format!("-{end_host}"));
                    }
                    port
                }
                None => String::new(),
            };
            if !exposed.contains(&container) {
                exposed.push(container.clone());
            }
            bindings.push(PortBinding {
                container_port: container,
                host_ip: (!ip.is_empty()).then(|| ip.clone()),
                host_port: host,
            });
        }
    }
    Ok((exposed, bindings))
}

pub(super) fn expand_exposed_ports(ports: &[String]) -> Result<Vec<String>, RunnerError> {
    let mut exposed = Vec::new();
    for raw in ports {
        let (proto, port_range) = split_proto_port(raw);
        let proto = proto.to_lowercase();
        validate_proto(&proto)?;
        if port_range.is_empty() {
            return Err(RunnerError::Message {
                message: format!(
                    "invalid range format for --expose: no port specified: {raw}<empty>"
                ),
            });
        }
        let (start, end) = parse_port_range(&port_range).map_err(|()| RunnerError::Message {
            message: format!(
                "invalid range format for --expose: invalid containerPort: {port_range}"
            ),
        })?;
        for value in start..=end {
            let entry = format!("{value}/{proto}");
            if !exposed.contains(&entry) {
                exposed.push(entry);
            }
        }
    }
    Ok(exposed)
}
