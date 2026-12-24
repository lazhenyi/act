//! HTTP client for scheduler control-plane endpoints.

use std::path::PathBuf;
use std::sync::Arc;

use act_protocol::{
    ErrorBody, HeartbeatRequest, HeartbeatResponse, JobCompletion, LeaseRequest, LeaseResponse,
    LogBatch, LogBatchResponse, PROTOCOL_VERSION, RenewRequest, RenewResponse, WorkerRegistration,
    WorkerRegistrationResponse,
};
use reqwest::{Client, StatusCode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs;
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// TLS trust settings used to reach the scheduler.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClientTls {
    pub(crate) ca_cert_path: Option<PathBuf>,
    pub(crate) tls_fingerprint: Option<String>,
    pub(crate) insecure_tls: bool,
}

/// Errors returned by scheduler calls.
#[derive(Debug, Error)]
pub enum WorkerClientError {
    /// Transport or decoding failure.
    #[error("scheduler request failed: {0}")]
    Transport(String),
    /// Scheduler rejected the request with a non-success status.
    #[error("scheduler returned {status}: {message}")]
    Rejected {
        /// HTTP status code.
        status: StatusCode,
        /// Response body or status reason.
        message: String,
    },
    /// The request exceeded its configured timeout.
    #[error("scheduler request timed out")]
    Timeout,
    /// Invalid or unusable TLS client configuration.
    #[error("TLS configuration error: {0}")]
    Tls(String),
}

impl From<reqwest::Error> for WorkerClientError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Transport(error.to_string())
        }
    }
}

/// Thin authenticated client for the scheduler API.
#[derive(Debug, Clone)]
pub struct SchedulerClient {
    http: Client,
    base_url: String,
}

impl SchedulerClient {
    /// Creates a client rooted at `base_url` with explicit TLS trust settings.
    ///
    /// # Errors
    ///
    /// Returns an error when TLS options conflict, the CA file cannot be read,
    /// or the HTTP client cannot be built.
    pub fn with_tls(base_url: &str, tls: &ClientTls) -> Result<Self, WorkerClientError> {
        let http = build_http_client(tls)?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
        })
    }

    async fn decode<T: serde::de::DeserializeOwned>(
        response: reqwest::Response,
    ) -> Result<T, WorkerClientError> {
        let status = response.status();
        if status.is_success() {
            return response.json::<T>().await.map_err(WorkerClientError::from);
        }
        let message = response
            .json::<ErrorBody>()
            .await
            .map(|body| body.error)
            .unwrap_or_else(|_| status.to_string());
        Err(WorkerClientError::Rejected { status, message })
    }

    /// Registers the worker using the enrollment token.
    ///
    /// # Errors
    ///
    /// Returns an error when the scheduler rejects or cannot be reached.
    pub async fn register(
        &self,
        enrollment_token: &str,
        registration: &WorkerRegistration,
    ) -> Result<WorkerRegistrationResponse, WorkerClientError> {
        let response = self
            .http
            .post(format!("{}/api/v1/workers/register", self.base_url))
            .bearer_auth(enrollment_token)
            .json(registration)
            .send()
            .await?;
        Self::decode(response).await
    }

    /// Long-polls for one job lease.
    ///
    /// # Errors
    ///
    /// Returns an error when the scheduler rejects or cannot be reached.
    pub async fn lease(
        &self,
        worker_token: &str,
        timeout_ms: u64,
    ) -> Result<Option<act_protocol::JobLease>, WorkerClientError> {
        let response = self
            .http
            .post(format!("{}/api/v1/jobs/lease", self.base_url))
            .bearer_auth(worker_token)
            .timeout(std::time::Duration::from_millis(timeout_ms + 10_000))
            .json(&LeaseRequest {
                protocol_version: PROTOCOL_VERSION,
            })
            .send()
            .await?;
        let body: LeaseResponse = Self::decode(response).await?;
        Ok(body.lease)
    }

    /// Renews one lease and learns whether the job was cancelled.
    ///
    /// # Errors
    ///
    /// Returns an error when the scheduler rejects or cannot be reached.
    pub async fn renew(
        &self,
        worker_token: &str,
        lease_id: &str,
    ) -> Result<RenewResponse, WorkerClientError> {
        let response = self
            .http
            .post(format!("{}/api/v1/leases/{lease_id}/renew", self.base_url))
            .bearer_auth(worker_token)
            .json(&RenewRequest {
                protocol_version: PROTOCOL_VERSION,
            })
            .send()
            .await?;
        Self::decode(response).await
    }

    /// Sends a worker heartbeat and receives cancelled leases.
    ///
    /// # Errors
    ///
    /// Returns an error when the scheduler rejects or cannot be reached.
    pub async fn heartbeat(
        &self,
        worker_token: &str,
        worker_id: &str,
    ) -> Result<HeartbeatResponse, WorkerClientError> {
        let response = self
            .http
            .post(format!(
                "{}/api/v1/workers/{worker_id}/heartbeat",
                self.base_url
            ))
            .bearer_auth(worker_token)
            .json(&HeartbeatRequest {
                protocol_version: PROTOCOL_VERSION,
            })
            .send()
            .await?;
        Self::decode(response).await
    }

    /// Uploads one ordered batch of log records.
    ///
    /// # Errors
    ///
    /// Returns an error when the scheduler rejects or cannot be reached.
    pub async fn send_logs(
        &self,
        worker_token: &str,
        lease_id: &str,
        records: Vec<act_protocol::LogRecord>,
    ) -> Result<LogBatchResponse, WorkerClientError> {
        let response = self
            .http
            .post(format!("{}/api/v1/leases/{lease_id}/logs", self.base_url))
            .bearer_auth(worker_token)
            .json(&LogBatch {
                protocol_version: PROTOCOL_VERSION,
                lease_id: lease_id.to_owned(),
                records,
            })
            .send()
            .await?;
        Self::decode(response).await
    }

    /// Reports terminal completion of a leased job.
    ///
    /// # Errors
    ///
    /// Returns an error when the scheduler rejects or cannot be reached.
    pub async fn complete(
        &self,
        worker_token: &str,
        lease_id: &str,
        completion: &JobCompletion,
    ) -> Result<(), WorkerClientError> {
        let response = self
            .http
            .post(format!(
                "{}/api/v1/leases/{lease_id}/complete",
                self.base_url
            ))
            .bearer_auth(worker_token)
            .json(completion)
            .send()
            .await?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            let message = response
                .json::<ErrorBody>()
                .await
                .map(|body| body.error)
                .unwrap_or_else(|_| status.to_string());
            Err(WorkerClientError::Rejected { status, message })
        }
    }
}

fn parse_fingerprint(input: &str) -> Result<[u8; 32], WorkerClientError> {
    let cleaned: String = input
        .chars()
        .filter(|ch| !matches!(ch, ':' | '-' | ' ' | '\t'))
        .collect();
    if cleaned.len() != 64 || !cleaned.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(WorkerClientError::Tls(
            "TLS fingerprint must be 64 hex characters (32 bytes)".to_owned(),
        ));
    }
    let mut bytes = [0_u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(&cleaned[start..start + 2], 16)
            .map_err(|error| WorkerClientError::Tls(format!("invalid fingerprint: {error}")))?;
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

fn build_http_client(tls: &ClientTls) -> Result<Client, WorkerClientError> {
    let modes = usize::from(tls.ca_cert_path.is_some())
        + usize::from(tls.tls_fingerprint.is_some())
        + usize::from(tls.insecure_tls);
    if modes > 1 {
        return Err(WorkerClientError::Tls(
            "ca_cert_path, tls_fingerprint, and insecure_tls are mutually exclusive".to_owned(),
        ));
    }
    let builder = Client::builder();
    let builder = if let Some(path) = &tls.ca_cert_path {
        let pem = std::fs::read(path).map_err(|error| {
            WorkerClientError::Tls(format!("read CA {}: {error}", path.display()))
        })?;
        let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|error| {
            WorkerClientError::Tls(format!("parse CA {}: {error}", path.display()))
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
                .map_err(|error| WorkerClientError::Tls(error.to_string()))?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(FingerprintVerifier { expected }))
                .with_no_client_auth();
        builder.use_preconfigured_tls(config)
    } else if tls.insecure_tls {
        builder.tls_danger_accept_invalid_certs(true)
    } else {
        builder
    };
    builder.build().map_err(WorkerClientError::from)
}
