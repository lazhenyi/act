//! GitHub Actions cache server (`_apis/artifactcache` protocol).
//!
//! Mirrors `pkg/artifactcache/handler.go`, `model.go`, and `storage.go`
//! @9ae6f10. Cache metadata is kept in `<dir>/metadata.json` with atomic
//! rename replacement instead of Go's embedded bbolt store; records keep the
//! same fields, ids are allocated sequentially from 1, cache keys are matched
//! case-insensitively, blob layout matches Go, and garbage collection follows
//! the same age and duplicate-key rules.

mod storage;

use std::collections::BTreeMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use act_core::config::paths::{PlatformOs, user_home_dir};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::artifact::query::{parse_query, query_get};
use crate::error::CacheError;
use storage::{CacheStorage, CommitError};

/// Path prefix below the per-run URL token.
///
/// Mirrors `apiPath` (`pkg/artifactcache/handler.go:28-30 @9ae6f10`).
pub const API_PATH: &str = "/_apis/artifactcache";

const KEEP_USED_SECONDS: i64 = 30 * 24 * 60 * 60;
const KEEP_UNUSED_SECONDS: i64 = 7 * 24 * 60 * 60;
const KEEP_TEMP_SECONDS: i64 = 5 * 60;
const KEEP_OLD_SECONDS: i64 = 5 * 60;
const GC_INTERVAL: Duration = Duration::from_secs(60 * 60);
const JSON_CONTENT_TYPE: &str = "application/json; charset=utf-8";

/// Configuration for starting a cache server.
#[derive(Debug, Clone, Default)]
pub struct CacheServerConfig {
    /// Base directory for cache blobs and metadata. An empty path uses
    /// `<user home>/.cache/actcache` like Go's `StartHandler`.
    pub dir: PathBuf,
    /// External base URL advertised instead of the bound address.
    pub custom_external_url: String,
    /// Address to bind and advertise. Empty uses the machine outbound IP.
    pub outbound_ip: String,
    /// Bind port; `0` selects an ephemeral port.
    pub port: u16,
}

/// Handle to a running cache server.
///
/// [`CacheServer::close`] stops the listener and server; dropping the handle
/// also requests shutdown.
pub struct CacheServer {
    state: Arc<CacheState>,
    local_addr: SocketAddr,
    shutdown: CancellationToken,
    join: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for CacheServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CacheServer")
            .field("local_addr", &self.local_addr)
            .field("external_url", &self.external_url())
            .finish()
    }
}

impl CacheServer {
    /// Returns the actual bound port (useful when configured with port 0).
    #[must_use]
    pub fn actual_port(&self) -> u16 {
        self.local_addr.port()
    }

    /// Returns the base URL including the random token prefix.
    #[must_use]
    pub fn external_url(&self) -> String {
        self.state.external_url()
    }

    /// Returns the bound socket address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Requires no further requests and waits for the server task to end.
    ///
    /// # Errors
    ///
    /// Returns [`CacheError::Task`] when the server task panicked.
    pub async fn close(&mut self) -> Result<(), CacheError> {
        self.shutdown.cancel();
        if let Some(join) = self.join.take()
            && let Err(error) = join.await
        {
            return Err(CacheError::Task(error.to_string()));
        }
        Ok(())
    }
}

impl Drop for CacheServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// Starts the cache server.
///
/// Mirrors `StartHandler` (`pkg/artifactcache/handler.go:48-127 @9ae6f10`):
/// resolves the default directory and outbound address, generates a random
/// URL token, runs garbage collection, binds the listener (port 0 picks an
/// ephemeral port), and serves requests in the background.
///
/// # Errors
///
/// Returns [`CacheError`] for an unresolvable home/outbound address, metadata
/// load or directory failures, token generation failure, or a bind failure.
pub async fn start_cache_server(config: CacheServerConfig) -> Result<CacheServer, CacheError> {
    let dir = if config.dir.as_os_str().is_empty() {
        let home = user_home_dir(PlatformOs::CURRENT, &|key| std::env::var(key).ok())
            .ok_or_else(|| CacheError::HomeDir("home directory not found".to_owned()))?;
        home.join(".cache").join("actcache")
    } else {
        config.dir.clone()
    };
    std::fs::create_dir_all(&dir).map_err(|error| CacheError::path(&dir, error))?;
    let storage = CacheStorage::new(dir.join("cache"))
        .map_err(|error| CacheError::path(dir.join("cache"), error))?;
    let outbound_ip = if config.outbound_ip.is_empty() {
        act_core::net::outbound_ip()
            .map(|ip| ip.to_string())
            .ok_or(CacheError::OutboundIp)?
    } else {
        config.outbound_ip.clone()
    };
    let token = random_token()?;
    let metadata_path = dir.join("metadata.json");
    let store = load_store(&metadata_path, &dir)?;
    let listener = TcpListener::bind((outbound_ip.as_str(), config.port))
        .await
        .map_err(|error| CacheError::Bind(format!("{}:{}: {error}", outbound_ip, config.port)))?;
    let local_addr = listener.local_addr()?;
    let state = Arc::new(CacheState {
        dir,
        metadata_path,
        storage,
        token,
        outbound_ip,
        custom_external_url: config.custom_external_url,
        port: local_addr.port(),
        store: Mutex::new(store),
        gc_at: Mutex::new(None),
        gcing: AtomicBool::new(false),
    });
    state.gc_if_due();
    let app = build_router(state.clone());
    let shutdown = CancellationToken::new();
    let token = shutdown.clone();
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                token.cancelled().await;
            })
            .await;
    });
    Ok(CacheServer {
        state,
        local_addr,
        shutdown,
        join: Some(join),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CacheRecord {
    id: u64,
    key: String,
    version: String,
    cache_size: i64,
    complete: bool,
    used_at: i64,
    created_at: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedMetadata {
    next_id: u64,
    caches: Vec<CacheRecord>,
}

impl Default for PersistedMetadata {
    fn default() -> Self {
        Self {
            next_id: 1,
            caches: Vec::new(),
        }
    }
}

struct StoreData {
    next_id: u64,
    caches: BTreeMap<u64, CacheRecord>,
}

struct CacheState {
    dir: PathBuf,
    metadata_path: PathBuf,
    storage: CacheStorage,
    token: String,
    outbound_ip: String,
    custom_external_url: String,
    port: u16,
    store: Mutex<StoreData>,
    gc_at: Mutex<Option<Instant>>,
    gcing: AtomicBool,
}

impl CacheState {
    fn external_url(&self) -> String {
        if !self.custom_external_url.is_empty() {
            format!("{}/{}", self.custom_external_url, self.token)
        } else {
            format!("http://{}:{}/{}", self.outbound_ip, self.port, self.token)
        }
    }

    fn persist(&self, store: &StoreData) -> Result<(), CacheError> {
        let metadata = PersistedMetadata {
            next_id: store.next_id,
            caches: store.caches.values().cloned().collect(),
        };
        let encoded = serde_json::to_vec(&metadata)
            .map_err(|error| CacheError::Metadata(error.to_string()))?;
        let tmp = self.dir.join("metadata.json.tmp");
        let mut file =
            std::fs::File::create(&tmp).map_err(|error| CacheError::path(&tmp, error))?;
        use std::io::Write as _;
        file.write_all(&encoded)
            .map_err(|error| CacheError::path(&tmp, error))?;
        let _ = file.sync_all();
        drop(file);
        if std::fs::rename(&tmp, &self.metadata_path).is_err() {
            // Windows cannot always replace an existing destination.
            let _ = std::fs::remove_file(&self.metadata_path);
            std::fs::rename(&tmp, &self.metadata_path)
                .map_err(|error| CacheError::path(&self.metadata_path, error))?;
        }
        Ok(())
    }

    fn gc_if_due(&self) {
        if self
            .gcing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let mut gc_at = self.gc_at.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = *gc_at
            && last.elapsed() < GC_INTERVAL
        {
            drop(gc_at);
            self.gcing.store(false, Ordering::SeqCst);
            return;
        }
        *gc_at = Some(Instant::now());
        drop(gc_at);
        self.run_gc(now_unix());
        self.gcing.store(false, Ordering::SeqCst);
    }

    fn run_gc(&self, now: i64) {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed = Vec::new();
        for (id, record) in &store.caches {
            let stale_incomplete = !record.complete && record.used_at < now - KEEP_TEMP_SECONDS;
            let unused = record.used_at < now - KEEP_UNUSED_SECONDS;
            let too_old = record.created_at < now - KEEP_USED_SECONDS;
            if stale_incomplete || unused || too_old {
                removed.push(*id);
            }
        }
        for id in removed {
            remove_record(&mut store, &self.storage, id);
        }

        type GroupKey = (String, String);
        type GroupMember = (i64, u64, i64);
        let mut groups: BTreeMap<GroupKey, Vec<GroupMember>> = BTreeMap::new();
        for record in store.caches.values() {
            if record.complete {
                groups
                    .entry((record.key.clone(), record.version.clone()))
                    .or_default()
                    .push((record.created_at, record.id, record.used_at));
            }
        }
        let mut old = Vec::new();
        for members in groups.values() {
            if members.len() <= 1 {
                continue;
            }
            let mut sorted = members.clone();
            sorted.sort_by_key(|(created_at, id, _)| (*created_at, *id));
            for (_, id, used_at) in &sorted[..sorted.len() - 1] {
                if now - *used_at < KEEP_OLD_SECONDS {
                    continue;
                }
                old.push(*id);
            }
        }
        if !old.is_empty() {
            for id in old {
                remove_record(&mut store, &self.storage, id);
            }
        }
        if let Err(error) = self.persist(&store) {
            let _ = error;
        }
    }
}

fn remove_record(store: &mut StoreData, storage: &CacheStorage, id: u64) {
    if store.caches.remove(&id).is_some() {
        storage.remove(id);
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

fn random_token() -> Result<String, CacheError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| CacheError::Token(error.to_string()))?;
    let mut token = String::with_capacity(32);
    for byte in bytes {
        token.push_str(&format!("{byte:02x}"));
    }
    Ok(token)
}

fn load_store(metadata_path: &Path, dir: &Path) -> Result<StoreData, CacheError> {
    match std::fs::read(metadata_path) {
        Ok(bytes) => {
            let metadata: PersistedMetadata = serde_json::from_slice(&bytes).map_err(|error| {
                CacheError::Metadata(format!("{}: {error}", metadata_path.display()))
            })?;
            let mut caches = BTreeMap::new();
            for record in metadata.caches {
                caches.insert(record.id, record);
            }
            let next_id = metadata
                .next_id
                .max(caches.keys().next_back().copied().unwrap_or(0) + 1);
            Ok(StoreData { next_id, caches })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(StoreData {
            next_id: 1,
            caches: BTreeMap::new(),
        }),
        Err(error) => Err(CacheError::path(dir, error)),
    }
}

// --- HTTP handlers ---

#[derive(Serialize)]
struct CacheHitResponse {
    #[serde(rename = "archiveLocation")]
    archive_location: String,
    #[serde(rename = "cacheKey")]
    cache_key: String,
    result: String,
}

#[derive(Serialize)]
struct ReserveResponse {
    #[serde(rename = "cacheId")]
    cache_id: u64,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

#[derive(Deserialize)]
struct ReserveRequest {
    #[serde(default)]
    key: String,
    #[serde(default)]
    version: String,
    #[serde(rename = "cacheSize", default)]
    cache_size: i64,
}

fn json_body(status: StatusCode, body: impl Serialize) -> Response {
    let encoded = serde_json::to_string(&body).unwrap_or_else(|_| "{}".to_owned());
    (status, [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)], encoded).into_response()
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response {
    json_body(
        status,
        ErrorResponse {
            error: message.into(),
        },
    )
}

fn no_content() -> Response {
    (
        StatusCode::NO_CONTENT,
        [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)],
    )
        .into_response()
}

fn build_router(state: Arc<CacheState>) -> Router {
    let base = format!("/{}{}", state.token, API_PATH);
    Router::new()
        .route(&format!("{base}/cache"), get(find))
        .route(&format!("{base}/caches"), post(reserve))
        .route(&format!("{base}/caches/{{id}}"), patch(upload).post(commit))
        .route(&format!("{base}/artifacts/{{id}}"), get(get_artifact))
        .route(&format!("{base}/clean"), post(clean))
        .fallback(|| async {
            (
                StatusCode::NOT_FOUND,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                "404 page not found\n",
            )
        })
        .layer(middleware::from_fn_with_state(state.clone(), gc_middleware))
        .with_state(state)
}

async fn gc_middleware(
    State(state): State<Arc<CacheState>>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let response = next.run(request).await;
    let state = state.clone();
    tokio::spawn(async move {
        state.gc_if_due();
    });
    response
}

fn find_cache<'a>(store: &'a StoreData, keys: &[String], version: &str) -> Option<&'a CacheRecord> {
    for prefix in keys {
        let mut exact: Option<&CacheRecord> = None;
        for cache in store.caches.values() {
            if cache.complete
                && cache.version == version
                && cache.key == *prefix
                && exact.is_none_or(|current| {
                    (cache.created_at, cache.id) > (current.created_at, current.id)
                })
            {
                exact = Some(cache);
            }
        }
        if let Some(found) = exact {
            return Some(found);
        }
        let mut partial: Option<&CacheRecord> = None;
        for cache in store.caches.values() {
            if cache.complete
                && cache.version == version
                && cache.key.starts_with(prefix.as_str())
                && partial.is_none_or(|current| {
                    (cache.created_at, cache.id) > (current.created_at, current.id)
                })
            {
                partial = Some(cache);
            }
        }
        if let Some(found) = partial {
            return Some(found);
        }
    }
    None
}

async fn find(State(state): State<Arc<CacheState>>, uri: Uri) -> Response {
    let pairs = parse_query(uri.query().unwrap_or(""));
    let keys: Vec<String> = query_get(&pairs, "keys")
        .split(',')
        .map(str::to_lowercase)
        .collect();
    let version = query_get(&pairs, "version");
    let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cache) = find_cache(&store, &keys, &version).cloned() else {
        return no_content();
    };
    match state.storage.exist(cache.id) {
        Ok(true) => json_body(
            StatusCode::OK,
            CacheHitResponse {
                archive_location: format!(
                    "{}{}/artifacts/{}",
                    state.external_url(),
                    API_PATH,
                    cache.id
                ),
                cache_key: cache.key.clone(),
                result: "hit".to_owned(),
            },
        ),
        Ok(false) => {
            store.caches.remove(&cache.id);
            let _ = state.persist(&store);
            no_content()
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

async fn reserve(State(state): State<Arc<CacheState>>, body: Body) -> Response {
    let bytes = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let request: ReserveRequest = match serde_json::from_slice(&bytes) {
        Ok(request) => request,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let key = request.key.to_lowercase();
    let size = if request.cache_size == 0 {
        -1
    } else {
        request.cache_size
    };
    let now = now_unix();
    let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
    let id = store.next_id;
    store.next_id = store.next_id.saturating_add(1);
    store.caches.insert(
        id,
        CacheRecord {
            id,
            key,
            version: request.version,
            cache_size: size,
            complete: false,
            used_at: now,
            created_at: now,
        },
    );
    if let Err(error) = state.persist(&store) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
    }
    json_body(StatusCode::OK, ReserveResponse { cache_id: id })
}

fn parse_content_range(header: &str) -> Result<(i64, i64), String> {
    let stripped = header.strip_prefix("bytes ").unwrap_or(header);
    let range = stripped.split('/').next().unwrap_or("");
    let (start_text, stop_text) = range.split_once('-').unwrap_or((range, ""));
    let start = start_text
        .parse::<i64>()
        .map_err(|error| format!("parse {range:?}: {error}"))?;
    let stop = stop_text
        .parse::<i64>()
        .map_err(|error| format!("parse {range:?}: {error}"))?;
    Ok((start, stop))
}

async fn upload(
    State(state): State<Arc<CacheState>>,
    AxumPath(id_text): AxumPath<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(id) = id_text.parse::<u64>() else {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("invalid cache id {id_text:?}"),
        );
    };
    {
        let store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        let Some(cache) = store.caches.get(&id) else {
            return error_response(StatusCode::BAD_REQUEST, format!("cache {id}: not reserved"));
        };
        if cache.complete {
            return error_response(
                StatusCode::BAD_REQUEST,
                format!("cache {} {:?}: already complete", cache.id, cache.key),
            );
        }
    }
    let content_range = headers
        .get(header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let (start, _stop) = match parse_content_range(content_range) {
        Ok(range) => range,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, error),
    };
    let bytes = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(error) = state.storage.write(id, start, &bytes) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
    }
    if let Some(cache) = store.caches.get_mut(&id) {
        cache.used_at = now_unix();
    }
    let _ = state.persist(&store);
    json_body(StatusCode::OK, serde_json::json!({}))
}

async fn commit(
    State(state): State<Arc<CacheState>>,
    AxumPath(id_text): AxumPath<String>,
) -> Response {
    let Ok(id) = id_text.parse::<u64>() else {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("invalid cache id {id_text:?}"),
        );
    };
    let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cache) = store.caches.get(&id) else {
        return error_response(StatusCode::BAD_REQUEST, format!("cache {id}: not reserved"));
    };
    if cache.complete {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("cache {} {:?}: already complete", cache.id, cache.key),
        );
    }
    let size = cache.cache_size;
    let written = match state.storage.commit(id, size) {
        Ok(written) => written,
        Err(CommitError::Io(error)) => {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
        Err(error @ CommitError::Broken { .. }) => {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    if let Some(cache) = store.caches.get_mut(&id) {
        cache.cache_size = written;
        cache.complete = true;
    }
    if let Err(error) = state.persist(&store) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
    }
    json_body(StatusCode::OK, serde_json::json!({}))
}

async fn get_artifact(
    State(state): State<Arc<CacheState>>,
    AxumPath(id_text): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let Ok(id) = id_text.parse::<u64>() else {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("invalid cache id {id_text:?}"),
        );
    };
    {
        let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cache) = store.caches.get_mut(&id) {
            cache.used_at = now_unix();
            let _ = state.persist(&store);
        }
    }
    match state.storage.open_regular(id) {
        Ok(Some((file, metadata))) => serve_file(file, &metadata, &headers),
        Ok(None) | Err(_) => (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "404 page not found\n",
        )
            .into_response(),
    }
}

fn serve_file(
    file: cap_std::fs::File,
    metadata: &cap_std::fs::Metadata,
    headers: &HeaderMap,
) -> Response {
    let len = metadata.len();
    let mut std_file = file.into_std();
    let modified = metadata.modified().ok().map(|time| time.into_std());
    let mut status = StatusCode::OK;
    let mut content_range = None;
    let mut partial: Option<(u64, u64)> = None;
    if let Some(range_header) = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        && let Some(spec) = range_header.strip_prefix("bytes=")
        && !spec.contains(',')
    {
        match parse_byte_range(spec, len) {
            Some((first, last)) => {
                status = StatusCode::PARTIAL_CONTENT;
                content_range = Some(format!("bytes {first}-{last}/{len}"));
                partial = Some((first, last));
            }
            None => {
                return (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, format!("bytes */{len}"))],
                )
                    .into_response();
            }
        }
    }
    let body = if let Some((first, last)) = partial {
        if std_file.seek(SeekFrom::Start(first)).is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let count = usize::try_from(last - first + 1).unwrap_or(0);
        let mut buffer = vec![0u8; count];
        if std_file.read_exact(&mut buffer).is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        Body::from(buffer)
    } else {
        let tokio_file = tokio::fs::File::from_std(std_file);
        Body::from_stream(tokio_util::io::ReaderStream::new(tokio_file))
    };
    let mut response = (status, body).into_response();
    let response_headers = response.headers_mut();
    response_headers.insert(
        header::ACCEPT_RANGES,
        header::HeaderValue::from_static("bytes"),
    );
    response_headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/octet-stream"),
    );
    if let Some(modified) = modified
        && let Ok(formatted) = header::HeaderValue::from_str(&httpdate::fmt_http_date(modified))
    {
        response_headers.insert(header::LAST_MODIFIED, formatted);
    }
    if let Some(range) = content_range
        && let Ok(value) = header::HeaderValue::from_str(&range)
    {
        response_headers.insert(header::CONTENT_RANGE, value);
    }
    response
}

fn parse_byte_range(spec: &str, len: u64) -> Option<(u64, u64)> {
    if len == 0 {
        return None;
    }
    let (start_text, end_text) = spec.split_once('-')?;
    if start_text.is_empty() {
        let suffix: u64 = end_text.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = len.saturating_sub(suffix);
        return Some((start, len - 1));
    }
    let start: u64 = start_text.parse().ok()?;
    if start >= len {
        return None;
    }
    let end = if end_text.is_empty() {
        len - 1
    } else {
        let end: u64 = end_text.parse().ok()?;
        end.min(len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

async fn clean(State(_state): State<Arc<CacheState>>) -> Response {
    json_body(StatusCode::OK, serde_json::json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state(dir: &Path) -> Arc<CacheState> {
        Arc::new(CacheState {
            dir: dir.to_path_buf(),
            metadata_path: dir.join("metadata.json"),
            storage: CacheStorage::new(dir.join("cache")).expect("storage"),
            token: "token".to_owned(),
            outbound_ip: "127.0.0.1".to_owned(),
            custom_external_url: String::new(),
            port: 12345,
            store: Mutex::new(StoreData {
                next_id: 1,
                caches: BTreeMap::new(),
            }),
            gc_at: Mutex::new(None),
            gcing: AtomicBool::new(false),
        })
    }

    fn insert(state: &CacheState, record: CacheRecord) {
        let id = record.id;
        let mut store = state.store.lock().expect("lock");
        store.caches.insert(id, record);
        if id >= store.next_id {
            store.next_id = id + 1;
        }
    }

    #[test]
    fn parse_content_range_matches_go() {
        assert_eq!(parse_content_range("bytes 0-99/*").unwrap(), (0, 99));
        assert_eq!(parse_content_range("bytes 11-22/100").unwrap(), (11, 22));
        assert_eq!(parse_content_range("0-5").unwrap(), (0, 5));
        assert!(parse_content_range("bytes xx-99/*").is_err());
        assert!(parse_content_range("bytes 0").is_err());
        assert!(parse_content_range("").is_err());
    }

    #[test]
    fn external_url_uses_custom_prefix_when_set() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = test_state(dir.path());
        assert_eq!(state.external_url(), "http://127.0.0.1:12345/token");
        let dir = tempfile::tempdir().expect("tempdir");
        let mut state = test_state(dir.path());
        Arc::get_mut(&mut state)
            .expect("unique")
            .custom_external_url = "https://cache.example.com".to_owned();
        assert_eq!(state.external_url(), "https://cache.example.com/token");
        Arc::get_mut(&mut state)
            .expect("unique")
            .custom_external_url = "https://cache.example.com/".to_owned();
        assert_eq!(state.external_url(), "https://cache.example.com//token");
    }

    #[test]
    fn gc_cache_matches_go_rules() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = test_state(dir.path());
        let now = now_unix();
        let hour = 3600;
        let day = 24 * hour;
        let cases = [
            (1u64, "test_key_1", true, now, now - hour, true),
            (
                2,
                "test_key_2",
                false,
                now - (KEEP_TEMP_SECONDS + 1),
                now - (KEEP_TEMP_SECONDS + hour),
                false,
            ),
            (
                3,
                "test_key_3",
                true,
                now - (KEEP_UNUSED_SECONDS + 1),
                now - (KEEP_UNUSED_SECONDS + hour),
                false,
            ),
            (
                4,
                "test_key_4",
                true,
                now,
                now - (KEEP_USED_SECONDS + 1),
                false,
            ),
            (
                5,
                "test_key_1",
                true,
                now - (KEEP_OLD_SECONDS - 60),
                now - (hour + 1),
                true,
            ),
            (
                6,
                "test_key_1",
                true,
                now - (KEEP_OLD_SECONDS + 1),
                now - (hour + 1),
                false,
            ),
            (
                7,
                "test_key_old_unused",
                true,
                now - (KEEP_UNUSED_SECONDS + day),
                now - day,
                false,
            ),
        ];
        for (id, key, complete, used_at, created_at, _) in cases {
            insert(
                &state,
                CacheRecord {
                    id,
                    key: key.to_owned(),
                    version: "test_version".to_owned(),
                    cache_size: 10,
                    complete,
                    used_at,
                    created_at,
                },
            );
        }
        // Create a blob for a removed entry and a kept entry.
        let removed_blob = state.dir.join("cache/03/3");
        let kept_blob = state.dir.join("cache/01/1");
        std::fs::create_dir_all(removed_blob.parent().unwrap()).expect("mkdir");
        std::fs::create_dir_all(kept_blob.parent().unwrap()).expect("mkdir");
        std::fs::write(&removed_blob, "x").expect("write");
        std::fs::write(&kept_blob, "x").expect("write");

        state.run_gc(now);
        let store = state.store.lock().expect("lock");
        for (id, key, _, _, _, kept) in cases {
            assert_eq!(store.caches.contains_key(&id), kept, "case {id} {key}");
        }
        assert!(!removed_blob.exists());
        assert!(kept_blob.exists());
    }

    #[test]
    fn gc_if_due_is_throttled_to_hourly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = test_state(dir.path());
        let now = now_unix();
        insert(
            &state,
            CacheRecord {
                id: 9,
                key: "stale".to_owned(),
                version: "v".to_owned(),
                cache_size: 0,
                complete: false,
                used_at: now - KEEP_TEMP_SECONDS - 10,
                created_at: now - 1000,
            },
        );
        *state.gc_at.lock().expect("lock") = Some(Instant::now());
        state.gc_if_due();
        assert!(state.store.lock().expect("lock").caches.contains_key(&9));
        let earlier = Instant::now()
            .checked_sub(Duration::from_secs(3601))
            .expect("instant");
        *state.gc_at.lock().expect("lock") = Some(earlier);
        state.gc_if_due();
        assert!(!state.store.lock().expect("lock").caches.contains_key(&9));
    }
}
