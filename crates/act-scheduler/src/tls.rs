//! Built-in TLS listener for the scheduler control plane.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

/// TLS certificate and key files loaded when the scheduler starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerTls {
    /// PEM certificate chain file (leaf certificate first).
    pub cert_path: PathBuf,
    /// PEM private key file matching the leaf certificate.
    pub key_path: PathBuf,
}

/// Loads the server certificate chain and key into a TLS acceptor.
///
/// # Errors
///
/// Returns a diagnostic message when a PEM file is missing, malformed, or the
/// certificate and key do not form a valid server configuration.
pub(crate) fn load_tls_acceptor(tls: &SchedulerTls) -> Result<TlsAcceptor, String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&tls.cert_path)
        .map_err(|error| format!("read certificate {}: {error}", tls.cert_path.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("parse certificate {}: {error}", tls.cert_path.display()))?;
    if certs.is_empty() {
        return Err(format!(
            "certificate file {} contains no certificates",
            tls.cert_path.display()
        ));
    }
    let key = PrivateKeyDer::from_pem_file(&tls.key_path)
        .map_err(|error| format!("read private key {}: {error}", tls.key_path.display()))?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| format!("configure TLS: {error}"))?
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .map_err(|error| format!("configure TLS: {error}"))?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Returns true when a bind address only listens on a loopback interface.
pub(crate) fn is_loopback_bind(addr: &str) -> bool {
    let host = if let Some(rest) = addr.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else if let Some((host, _port)) = addr.rsplit_once(':') {
        host
    } else {
        addr
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// `axum::serve::Listener` adapter performing a TLS handshake per connection.
pub(crate) struct TlsListener {
    inner: TcpListener,
    acceptor: TlsAcceptor,
}

impl TlsListener {
    pub(crate) fn new(inner: TcpListener, acceptor: TlsAcceptor) -> Self {
        Self { inner, acceptor }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, addr)) => match self.acceptor.accept(stream).await {
                    Ok(stream) => return (stream, addr),
                    Err(error) => {
                        eprintln!("TLS handshake failed from {addr}: {error}");
                    }
                },
                Err(error) => {
                    eprintln!("accept failed: {error}");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use super::is_loopback_bind;

    #[test]
    fn detects_loopback_bind_addresses() {
        assert!(is_loopback_bind("127.0.0.1:8080"));
        assert!(is_loopback_bind("127.0.0.1:0"));
        assert!(is_loopback_bind("[::1]:8080"));
        assert!(is_loopback_bind("localhost:8080"));
        assert!(!is_loopback_bind("0.0.0.0:8080"));
        assert!(!is_loopback_bind("192.168.1.10:8080"));
        assert!(!is_loopback_bind(":8080"));
    }
}
