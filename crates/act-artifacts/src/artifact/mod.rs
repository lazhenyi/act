//! GitHub Actions artifact server: v3 upload/download routes and the v4
//! Twirp-style JSON API.
//!
//! Every route except the v4 signed upload/download URLs requires the runtime
//! bearer token; the token's run id must match the run named by the URL or
//! request body. Storage is rooted at the configured directory so a symlink
//! cannot redirect a request outside it.

pub(crate) mod query;
mod v3;
mod v4;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::error::ArtifactError;
use crate::fsroot::{clean_relative, has_path_traversal, relative_under};
use crate::storage::{
    StorageBackend, StorageConfig, StorageError, Store, TransferMode, validate_transfer_mode,
};
use crate::token::validate_authorization_token;

pub(crate) use query::{
    format_go_expiry, parse_go_expiry, parse_query, query_escape, query_get,
    trim_one_trailing_slash, uri_query_get,
};

/// Base path of the v4 artifact service RPCs.
pub const V4_ROUTE_BASE: &str = "/twirp/github.actions.results.api.v1.ArtifactService";

/// Largest request body buffered in memory while relaying through act.
pub(crate) const MAX_REQUEST_BODY: usize = 512 * 1024 * 1024;

/// Content type stored for v4 artifact archives.
pub const V4_CONTENT_ENCODING: &str = "application/zip";

/// Lifetime of a signed v4 upload or download URL.
pub(crate) const SIGNED_URL_LIFETIME_SECONDS: i64 = 60 * 60;

/// Largest JSON body the run-authorization middleware buffers for v4 RPCs.
const MAX_V4_AUTH_BODY: usize = 1 << 20;

/// Configuration for starting an artifact server.
#[derive(Debug, Clone)]
pub struct ArtifactServerConfig {
    /// Directory where uploaded artifacts are stored.
    pub path: std::path::PathBuf,
    /// Bind address (host or IP).
    pub addr: String,
    /// Bind port as a decimal string; `"0"` selects an ephemeral port.
    pub port: String,
    /// HS256 key used to validate runtime bearer tokens.
    pub auth_key: Vec<u8>,
    /// Optional `host[:port]` override used in v4 signed URLs instead of the
    /// request's `Host` header.
    pub app_url: Option<String>,
    /// Storage backend and direct-link policy.
    pub storage: StorageConfig,
}

impl Default for ArtifactServerConfig {
    fn default() -> Self {
        Self {
            path: std::path::PathBuf::new(),
            addr: "127.0.0.1".to_owned(),
            port: "34567".to_owned(),
            auth_key: Vec::new(),
            app_url: None,
            storage: StorageConfig::default(),
        }
    }
}

/// Shared server state for the artifact routes.
#[derive(Debug)]
pub(crate) struct ArtifactState {
    pub(crate) store: Store,
    pub(crate) storage: StorageConfig,
    pub(crate) auth_key: Vec<u8>,
    pub(crate) signing_key: Vec<u8>,
    pub(crate) app_url: Option<String>,
}

impl ArtifactState {
    /// Returns whether downloads may use direct presigned backend URLs.
    pub(crate) fn direct_read(&self) -> bool {
        self.storage.mode != TransferMode::Gateway && self.store.presign_read()
    }

    /// Returns whether artifact v4 uploads may use direct presigned URLs.
    pub(crate) fn direct_v4_upload(&self) -> bool {
        self.storage.mode != TransferMode::Gateway
            && self.storage.backend == StorageBackend::Azblob
            && self.store.presign_write()
    }

    /// Builds an HMAC-SHA256 signature over the length-prefixed signed-URL
    /// fields.
    pub(crate) fn build_signature(
        &self,
        endpoint: &str,
        expires: &str,
        artifact_name: &str,
        task_id: i64,
    ) -> Vec<u8> {
        use hmac::{Hmac, Mac};
        use sha2::Sha256;

        let mut mac = Hmac::<Sha256>::new_from_slice(&self.signing_key)
            .expect("HMAC accepts keys of any length");
        for field in [endpoint, expires, artifact_name, &task_id.to_string()] {
            mac.update(field.len().to_string().as_bytes());
            mac.update(&[0]);
            mac.update(field.as_bytes());
        }
        mac.finalize().into_bytes().to_vec()
    }
}

/// Handle to a running artifact server.
///
/// The server stops when [`ArtifactServer::shutdown`] is called or the handle
/// is dropped.
pub struct ArtifactServer {
    local_addr: SocketAddr,
    shutdown: CancellationToken,
    join: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ArtifactServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ArtifactServer")
            .field("local_addr", &self.local_addr)
            .finish()
    }
}

impl ArtifactServer {
    /// Binds the configured address and starts serving in the background.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactError`] when the storage root cannot be prepared, the
    /// port is not a valid `u16`, the OS random source fails, or binding the
    /// socket fails.
    pub async fn start(config: ArtifactServerConfig) -> Result<Self, ArtifactError> {
        let port: u16 = config
            .port
            .parse()
            .map_err(|_| ArtifactError::Address(format!("invalid port {:?}", config.port)))?;
        let store = Store::new(&config.storage, config.path)?;
        let v4_upload_direct =
            config.storage.backend == StorageBackend::Azblob && store.presign_write();
        validate_transfer_mode(
            "artifact",
            &config.storage,
            &[
                ("artifact downloads", store.presign_read()),
                ("artifact v4 uploads", v4_upload_direct),
            ],
        )?;
        let signing_key = new_signing_key()?;
        let state = Arc::new(ArtifactState {
            store,
            storage: config.storage,
            auth_key: config.auth_key,
            signing_key,
            app_url: config.app_url.filter(|value| !value.is_empty()),
        });
        let app = build_router(state);
        let listener = TcpListener::bind((config.addr.as_str(), port))
            .await
            .map_err(|error| ArtifactError::Bind(format!("{}:{port}: {error}", config.addr)))?;
        let local_addr = listener.local_addr()?;
        let shutdown = CancellationToken::new();
        let token = shutdown.clone();
        let join = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    token.cancelled().await;
                })
                .await;
        });
        Ok(Self {
            local_addr,
            shutdown,
            join: Some(join),
        })
    }

    /// Returns the bound socket address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Requests shutdown without waiting for the server task.
    pub fn cancel(&self) {
        self.shutdown.cancel();
    }

    /// Stops the server and waits for the task to finish.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactError::Task`] when the server task panicked.
    pub async fn shutdown(mut self) -> Result<(), ArtifactError> {
        self.shutdown.cancel();
        if let Some(join) = self.join.take()
            && let Err(error) = join.await
        {
            return Err(ArtifactError::Task(error.to_string()));
        }
        Ok(())
    }
}

impl Drop for ArtifactServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// Generates a random 32-byte artifact server auth key.
///
/// # Errors
///
/// Returns [`ArtifactError::AuthKey`] when the OS random source fails.
pub fn new_auth_key() -> Result<Vec<u8>, ArtifactError> {
    let mut key = vec![0u8; 32];
    getrandom::fill(&mut key).map_err(|error| ArtifactError::AuthKey(error.to_string()))?;
    Ok(key)
}

fn new_signing_key() -> Result<Vec<u8>, ArtifactError> {
    let mut key = vec![0u8; 32];
    getrandom::fill(&mut key).map_err(|error| {
        ArtifactError::AuthKey(format!("generate artifact url signing key: {error}"))
    })?;
    Ok(key)
}

/// Returns the current platform's OS name, mapping `macos` to `darwin`.
#[must_use]
pub fn current_goos() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}

/// Chooses the artifact server bind address.
///
/// An explicitly requested address wins; otherwise Linux jobs sharing the host
/// network namespace without service containers bind loopback, and every other
/// setup binds the machine's outbound address so bridge-networked containers
/// can reach it, falling back to loopback when no outbound address resolves.
#[must_use]
pub fn listen_address(
    goos: &str,
    network: &str,
    service_containers: bool,
    requested: &str,
    requested_set: bool,
) -> String {
    if requested_set {
        return requested.to_owned();
    }
    if goos == "linux" && !service_containers && (network.is_empty() || network == "host") {
        return "127.0.0.1".to_owned();
    }
    if let Some(ip) = act_core::net::outbound_ip() {
        return ip.to_string();
    }
    "127.0.0.1".to_owned()
}

pub(crate) fn build_router(state: Arc<ArtifactState>) -> Router {
    let mut router = Router::new()
        .route(
            "/_apis/pipelines/workflows/{run_id}/artifacts",
            post(v3::prepare_upload)
                .patch(v3::finalize_upload)
                .get(v3::list_artifacts),
        )
        .route("/upload/{run_id}", put(v3::upload_blob))
        .route("/download/{container}", get(v3::list_container))
        .route("/artifact/{*path}", get(v3::download_artifact))
        .route(&v4_path("CreateArtifact"), post(v4::create_artifact))
        .route(&v4_path("FinalizeArtifact"), post(v4::finalize_artifact))
        .route(&v4_path("ListArtifacts"), post(v4::list_artifacts))
        .route(
            &v4_path("GetSignedArtifactURL"),
            post(v4::get_signed_artifact_url),
        )
        .route(&v4_path("DeleteArtifact"), post(v4::delete_artifact))
        .route(&v4_path("UploadArtifact"), put(v4::upload_artifact))
        .route(&v4_path("DownloadArtifact"), get(v4::download_artifact))
        .fallback(not_found);
    router = router.layer(middleware::from_fn_with_state(
        state.clone(),
        require_runtime_token,
    ));
    router.with_state(state)
}

fn v4_path(endpoint: &str) -> String {
    format!("{V4_ROUTE_BASE}/{endpoint}")
}

async fn not_found() -> Response {
    plain(StatusCode::NOT_FOUND, "404 page not found\n")
}

pub(crate) fn plain(status: StatusCode, body: &'static str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body,
    )
        .into_response()
}

pub(crate) fn empty_status(status: StatusCode) -> Response {
    status.into_response()
}

pub(crate) fn json_response(status: StatusCode, body: String) -> Response {
    (status, body).into_response()
}

pub(crate) fn v4_json_response(body: impl serde::Serialize) -> Response {
    match serde_json::to_string(&body) {
        Ok(encoded) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json;charset=utf-8")],
            encoded,
        )
            .into_response(),
        Err(_) => empty_status(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

pub(crate) fn body_error(status: StatusCode, message: &'static str) -> Response {
    plain(status, message)
}

pub(crate) fn error_text(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        message.into(),
    )
        .into_response()
}

pub(crate) fn reject_run_id(run_id: &str) -> Option<Response> {
    if is_valid_run_id(run_id) {
        None
    } else {
        Some(plain(StatusCode::BAD_REQUEST, "invalid run id\n"))
    }
}

pub(crate) fn reject_path() -> Response {
    plain(StatusCode::BAD_REQUEST, "invalid path\n")
}

/// Reports whether `run_id` names a single directory below the artifact root.
pub(crate) fn is_valid_run_id(run_id: &str) -> bool {
    !run_id.is_empty()
        && run_id != "."
        && run_id != ".."
        && !run_id.contains('/')
        && !run_id.contains('\\')
}

/// Reports whether `name` is a valid artifact name.
pub(crate) fn valid_artifact_name(name: &str) -> bool {
    is_valid_run_id(name)
}

/// Extracts the run id named by a request URL path.
pub(crate) fn run_id_from_url_path(path: &str) -> Option<String> {
    if let Some(rest) = path.strip_prefix("/_apis/pipelines/workflows/") {
        let (id, _) = rest.split_once('/')?;
        if !id.is_empty() {
            return Some(id.to_owned());
        }
        return None;
    }
    for prefix in ["/upload/", "/download/", "/artifact/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            let id = rest.split('/').next().unwrap_or("");
            if !id.is_empty() {
                return Some(id.to_owned());
            }
        }
    }
    None
}

/// Reports whether `path` is a v4 RPC whose body carries a workflow run id.
pub(crate) fn is_v4_rpc(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(V4_ROUTE_BASE) else {
        return false;
    };
    let Some(endpoint) = rest.strip_prefix('/') else {
        return false;
    };
    matches!(
        endpoint,
        "CreateArtifact"
            | "FinalizeArtifact"
            | "ListArtifacts"
            | "GetSignedArtifactURL"
            | "DeleteArtifact"
    )
}

/// Extracts `workflowRunBackendId` from a JSON body.
///
/// Invalid JSON or empty bodies are not an authorization failure here; the
/// handler rejects them later. Both protobuf JSON names are accepted, with
/// `workflowRunBackendId` checked before `workflow_run_backend_id`.
pub(crate) fn workflow_run_id_from_body(body: &[u8]) -> Option<String> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let object = value.as_object()?;
    for key in ["workflowRunBackendId", "workflow_run_backend_id"] {
        match object.get(key) {
            None | Some(serde_json::Value::Null) => continue,
            Some(serde_json::Value::String(text)) if !text.is_empty() => {
                return Some(text.clone());
            }
            Some(_) => continue,
        }
    }
    None
}

fn same_run(token_run_id: i64, raw: &str) -> bool {
    raw == token_run_id.to_string()
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

async fn require_runtime_token(
    State(state): State<Arc<ArtifactState>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    if path == v4_path("UploadArtifact") || path == v4_path("DownloadArtifact") {
        return next.run(request).await;
    }
    let header_value = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let Ok(token_run_id) = validate_authorization_token(&state.auth_key, header_value, now_unix())
    else {
        return body_error(StatusCode::UNAUTHORIZED, "unauthorized\n");
    };
    if let Some(raw) = run_id_from_url_path(&path) {
        if let Some(response) = reject_run_id(&raw) {
            return response;
        }
        if !same_run(token_run_id, &raw) {
            return body_error(StatusCode::FORBIDDEN, "forbidden\n");
        }
    }
    if !is_v4_rpc(&path) {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_V4_AUTH_BODY + 1).await {
        Ok(bytes) => bytes,
        Err(_) => return body_error(StatusCode::BAD_REQUEST, "invalid request\n"),
    };
    if bytes.len() > MAX_V4_AUTH_BODY {
        return body_error(StatusCode::BAD_REQUEST, "invalid request\n");
    }
    if let Some(raw) = workflow_run_id_from_body(&bytes) {
        if let Some(response) = reject_run_id(&raw) {
            return response;
        }
        if !same_run(token_run_id, &raw) {
            return body_error(StatusCode::FORBIDDEN, "forbidden\n");
        }
    }
    let request = Request::from_parts(parts, Body::from(bytes));
    next.run(request).await
}

/// Encodes bytes with padded URL-safe base64.
pub(crate) fn base64_url_encode(input: &[u8]) -> String {
    URL_SAFE.encode(input)
}

/// Decodes padded URL-safe base64; invalid input yields `None`.
pub(crate) fn base64_url_decode(input: &str) -> Option<Vec<u8>> {
    URL_SAFE.decode(input.as_bytes()).ok()
}

/// Reports whether `host` is a valid bare authority for a signed URL.
///
/// Validates the authority with the same rules the HTTP URI parser uses.
pub(crate) fn valid_signed_url_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.chars().any(|ch| {
        ch.is_whitespace() || ch.is_control() || matches!(ch, '/' | '\\' | '?' | '#' | '@')
    }) {
        return false;
    }
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    authority.as_str() == host && !authority.host().is_empty()
}

pub(crate) fn header_host(headers: &HeaderMap) -> String {
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned()
}

pub(crate) fn resolve_signed_url_host(
    state: &ArtifactState,
    headers: &HeaderMap,
) -> Option<String> {
    if let Some(app_url) = &state.app_url {
        return Some(trim_one_trailing_slash(app_url).to_owned());
    }
    let host = header_host(headers);
    if valid_signed_url_host(&host) {
        Some(host)
    } else {
        None
    }
}

pub(crate) fn artifact_relative_path(run_id: i64, name: &str) -> Option<String> {
    if !valid_artifact_name(name) {
        return None;
    }
    let run_dir = clean_relative(&run_id.to_string());
    let dir = relative_under(&run_dir, name)?;
    relative_under(&dir, &format!("{name}.zip")).map(|path| path_to_key(&path))
}

/// Converts a validated relative path to a slash-separated storage key.
pub(crate) fn path_to_key(path: &std::path::Path) -> String {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Maps a storage failure to an internal server error response.
pub(crate) fn storage_error_response(error: &StorageError) -> Response {
    if matches!(error, StorageError::Io(_)) {
        return body_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error\n");
    }
    error_text(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("internal server error: {error}\n"),
    )
}

/// Rejects traversal in raw paths, mirroring `hasPathTraversal`.
pub(crate) fn path_has_traversal(path: &str) -> bool {
    has_path_traversal(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_url_host_validation_matches_go() {
        for (host, want) in [
            ("127.0.0.1:34567", true),
            ("act.local", true),
            ("[::1]:8080", true),
            ("", false),
            ("evil.test/path", false),
            ("user@evil.test", false),
            ("evil.test?x=1", false),
            ("evil.test#frag", false),
            ("evil.test:80/../", false),
        ] {
            assert_eq!(valid_signed_url_host(host), want, "{host:?}");
        }
    }

    #[test]
    fn run_id_extraction_and_v4_rpc_detection_match_go() {
        assert_eq!(
            run_id_from_url_path("/_apis/pipelines/workflows/12/artifacts"),
            Some("12".to_owned())
        );
        assert_eq!(run_id_from_url_path("/upload/3"), Some("3".to_owned()));
        assert_eq!(run_id_from_url_path("/download/4"), Some("4".to_owned()));
        assert_eq!(
            run_id_from_url_path("/artifact/5/a/b"),
            Some("5".to_owned())
        );
        assert_eq!(run_id_from_url_path("/upload/"), None);
        assert_eq!(run_id_from_url_path("/_apis/pipelines/workflows/1"), None);
        assert!(is_v4_rpc(&v4_path("CreateArtifact")));
        assert!(is_v4_rpc(&v4_path("DeleteArtifact")));
        assert!(!is_v4_rpc(&v4_path("UploadArtifact")));
        assert!(!is_v4_rpc("/other"));
    }

    #[test]
    fn workflow_run_id_body_accepts_both_json_names() {
        assert_eq!(
            workflow_run_id_from_body(br#"{"workflowRunBackendId":"7"}"#),
            Some("7".to_owned())
        );
        assert_eq!(
            workflow_run_id_from_body(br#"{"workflow_run_backend_id":"8"}"#),
            Some("8".to_owned())
        );
        // Invalid type on the camelCase key falls through to the snake_case key.
        assert_eq!(
            workflow_run_id_from_body(
                br#"{"workflowRunBackendId":7,"workflow_run_backend_id":"9"}"#
            ),
            Some("9".to_owned())
        );
        assert_eq!(workflow_run_id_from_body(b""), None);
        assert_eq!(workflow_run_id_from_body(b"not json"), None);
        assert_eq!(
            workflow_run_id_from_body(br#"{"workflowRunBackendId":null}"#),
            None
        );
    }
}
