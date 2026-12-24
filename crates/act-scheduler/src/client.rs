//! Convenience HTTP client for submitting and inspecting runs.

use std::path::PathBuf;
use std::sync::Arc;

use act_protocol::{
    ErrorBody, RunLogsResponse, RunStatusResponse, SubmitRunRequest, SubmitRunResponse,
};
use reqwest::Client;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs;
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Errors returned by scheduler client calls.
#[derive(Debug, Error)]
pub enum SchedulerClientError {
    /// Transport or decoding failure.
    #[error("scheduler request failed: {0}")]
    Transport(String),
    /// Scheduler returned a non-success HTTP status.
    #[error("scheduler returned {status}: {message}")]
    Rejected {
        /// HTTP status code.
        status: u16,
        /// Scheduler error message.
        message: String,
    },
    /// Invalid or unusable TLS client configuration.
    #[error("TLS configuration error: {0}")]
    Tls(String),
}

impl From<reqwest::Error> for SchedulerClientError {
    fn from(error: reqwest::Error) -> Self {
        Self::Transport(error.to_string())
    }
}

/// TLS trust settings for [`SchedulerClient`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchedulerClientTls {
    /// PEM CA certificate or bundle that extends the trusted roots.
    pub ca_cert_path: Option<PathBuf>,
    /// Expected SHA-256 fingerprint of the scheduler certificate in hex.
    ///
    /// Mutually exclusive with `ca_cert_path` and `insecure_tls`.
    pub tls_fingerprint: Option<String>,
    /// Explicitly accept any server certificate; intended for tests and
    /// trusted lab networks only.
    pub insecure_tls: bool,
}

/// Authenticated client for the run endpoints.
#[derive(Debug, Clone)]
pub struct SchedulerClient {
    http: Client,
    base_url: String,
    admin_token: String,
}

impl SchedulerClient {
    /// Creates a client rooted at `base_url` using the admin/enrollment token
    /// and the platform trust store.
    ///
    /// # Errors
    ///
    /// Returns an error when the underlying HTTP client cannot be built.
    pub fn new(
        base_url: &str,
        admin_token: impl Into<String>,
    ) -> Result<Self, SchedulerClientError> {
        Self::with_tls(base_url, admin_token, &SchedulerClientTls::default())
    }

    /// Creates a client with explicit TLS trust settings.
    ///
    /// # Errors
    ///
    /// Returns an error when the TLS options are contradictory, the CA file
    /// cannot be read, or the HTTP client cannot be built.
    pub fn with_tls(
        base_url: &str,
        admin_token: impl Into<String>,
        tls: &SchedulerClientTls,
    ) -> Result<Self, SchedulerClientError> {
        let http = build_http_client(tls)?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            admin_token: admin_token.into(),
        })
    }

    async fn decode<T: serde::de::DeserializeOwned>(
        response: reqwest::Response,
    ) -> Result<T, SchedulerClientError> {
        let status = response.status();
        if status.is_success() {
            return response
                .json::<T>()
                .await
                .map_err(SchedulerClientError::from);
        }
        let message = response
            .json::<ErrorBody>()
            .await
            .map(|body| body.error)
            .unwrap_or_else(|_| status.to_string());
        Err(SchedulerClientError::Rejected {
            status: status.as_u16(),
            message,
        })
    }

    /// Submits a run for planning and scheduling.
    ///
    /// # Errors
    ///
    /// Returns an error when the scheduler rejects or cannot be reached.
    pub async fn submit(
        &self,
        request: &SubmitRunRequest,
    ) -> Result<SubmitRunResponse, SchedulerClientError> {
        let response = self
            .http
            .post(format!("{}/api/v1/runs", self.base_url))
            .bearer_auth(&self.admin_token)
            .json(request)
            .send()
            .await?;
        Self::decode(response).await
    }

    /// Fetches the status of one run.
    ///
    /// # Errors
    ///
    /// Returns an error when the run does not exist or the scheduler cannot be reached.
    pub async fn status(&self, run_id: &str) -> Result<RunStatusResponse, SchedulerClientError> {
        let response = self
            .http
            .get(format!("{}/api/v1/runs/{run_id}", self.base_url))
            .bearer_auth(&self.admin_token)
            .send()
            .await?;
        Self::decode(response).await
    }

    /// Fetches masked logs for one run.
    ///
    /// # Errors
    ///
    /// Returns an error when the run does not exist or the scheduler cannot be reached.
    pub async fn logs(&self, run_id: &str) -> Result<RunLogsResponse, SchedulerClientError> {
        let response = self
            .http
            .get(format!("{}/api/v1/runs/{run_id}/logs", self.base_url))
            .bearer_auth(&self.admin_token)
            .send()
            .await?;
        Self::decode(response).await
    }

    /// Cancels one run.
    ///
    /// # Errors
    ///
    /// Returns an error when the run does not exist or the scheduler cannot be reached.
    pub async fn cancel(&self, run_id: &str) -> Result<RunStatusResponse, SchedulerClientError> {
        let response = self
            .http
            .post(format!("{}/api/v1/runs/{run_id}/cancel", self.base_url))
            .bearer_auth(&self.admin_token)
            .send()
            .await?;
        Self::decode(response).await
    }
}

fn parse_fingerprint(input: &str) -> Result<[u8; 32], SchedulerClientError> {
    let cleaned: String = input
        .chars()
        .filter(|ch| !matches!(ch, ':' | '-' | ' ' | '\t'))
        .collect();
    if cleaned.len() != 64 || !cleaned.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(SchedulerClientError::Tls(
            "TLS fingerprint must be 64 hex characters (32 bytes)".to_owned(),
        ));
    }
    let mut bytes = [0_u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(&cleaned[start..start + 2], 16)
            .map_err(|error| SchedulerClientError::Tls(format!("invalid fingerprint: {error}")))?;
    }
    Ok(bytes)
}

#[derive(Debug)]
struct FingerprintVerifier {
    expected: [u8; 32],
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let digest = Sha256::digest(end_entity.as_ref());
        if digest.as_slice() == self.expected.as_slice() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "server certificate fingerprint mismatch".to_owned(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let provider = aws_lc_rs::default_provider();
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let provider = aws_lc_rs::default_provider();
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn build_http_client(tls: &SchedulerClientTls) -> Result<Client, SchedulerClientError> {
    let modes = usize::from(tls.ca_cert_path.is_some())
        + usize::from(tls.tls_fingerprint.is_some())
        + usize::from(tls.insecure_tls);
    if modes > 1 {
        return Err(SchedulerClientError::Tls(
            "ca_cert_path, tls_fingerprint, and insecure_tls are mutually exclusive".to_owned(),
        ));
    }
    let builder = Client::builder();
    let builder = if let Some(path) = &tls.ca_cert_path {
        let pem = std::fs::read(path).map_err(|error| {
            SchedulerClientError::Tls(format!("read CA {}: {error}", path.display()))
        })?;
        let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|error| {
            SchedulerClientError::Tls(format!("parse CA {}: {error}", path.display()))
        })?;
        let mut builder = builder;
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
        builder
    } else if let Some(fingerprint) = &tls.tls_fingerprint {
        let expected = parse_fingerprint(fingerprint)?;
        let config =
            rustls::ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|error| SchedulerClientError::Tls(error.to_string()))?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(FingerprintVerifier { expected }))
                .with_no_client_auth();
        builder.use_preconfigured_tls(config)
    } else if tls.insecure_tls {
        builder.tls_danger_accept_invalid_certs(true)
    } else {
        builder
    };
    builder.build().map_err(SchedulerClientError::from)
}
