//! Network helpers used to compute configuration defaults.

use std::net::{IpAddr, UdpSocket};

/// Best-effort outbound IP address of this machine.
///
/// Connects a UDP socket to a public address and reads the local address
/// chosen by the routing table. No packets are sent. Returns `None` when no
/// route is available.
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
