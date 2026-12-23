//! Network helpers used to compute configuration defaults.

use std::net::{IpAddr, UdpSocket};

/// Best-effort outbound IP address of this machine.
///
/// Mirrors the primary strategy of `GetOutboundIP` in
/// `pkg/common/outbound_ip.go:13-19` @9ae6f10: "connect" a UDP socket to a
/// public address and read the local address chosen by the routing table.
/// No packets are sent. The interface-enumeration fallback is not ported yet,
/// so `None` is returned when no route is available.
pub fn outbound_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let local = socket.local_addr().ok()?;
    Some(local.ip())
}

#[cfg(test)]
mod tests {
    use super::outbound_ip;

    #[test]
    fn outbound_ip_is_either_absent_or_valid() {
        // The result depends on host routing; only validate shape.
        if let Some(ip) = outbound_ip() {
            assert!(!ip.is_unspecified());
        }
    }
}
