//! GitHub Actions cache server (`_apis/artifactcache` protocol).
//!
//! Cache metadata is kept in `<dir>/metadata.json` with atomic rename
//! replacement and a cross-process lock file; records store the cache entry
//! fields, ids are allocated sequentially from 1, cache keys are matched
//! case-insensitively, blobs use the backend layout in the `storage` module,
//! and garbage collection applies age, duplicate-key, quota, and orphan rules.

mod storage;

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use act_core::config::paths::{PlatformOs, user_home_dir};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use bytes::Bytes;
use fs2::FileExt as _;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::artifact::MAX_REQUEST_BODY;
use crate::artifact::query::{parse_query, query_get};
use crate::error::CacheError;
use crate::storage::{StorageConfig, StorageError, TransferMode, validate_transfer_mode};
use storage::{CacheStorage, CommitError, blob_key_id, temp_key_id};

/// Path prefix below the per-run URL token.
pub const API_PATH: &str = "/_apis/artifactcache";

const KEEP_USED_SECONDS: i64 = 30 * 24 * 60 * 60;
const KEEP_UNUSED_SECONDS: i64 = 7 * 24 * 60 * 60;
const KEEP_TEMP_SECONDS: i64 = 5 * 60;
const KEEP_OLD_SECONDS: i64 = 5 * 60;
const GC_INTERVAL_SECONDS: u64 = 60 * 60;
const DEFAULT_MAX_SIZE_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const JSON_CONTENT_TYPE: &str = "application/json; charset=utf-8";
const MAX_RESERVE_BODY: usize = 1024 * 1024;
const PRESIGN_EXPIRE_SECONDS: u64 = 60 * 60;

/// Retention and quota policy applied by cache garbage collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheRetention {
    /// Maximum total size of complete cache blobs; `0` disables the quota.
    pub max_size_bytes: u64,
    /// Maximum number of complete cache entries; `0` disables the limit.
    pub max_entries: usize,
    /// Maximum age of any entry since creation, in seconds.
    pub keep_used_seconds: i64,
    /// Maximum time since last use before eviction, in seconds.
    pub keep_unused_seconds: i64,
    /// Maximum age of an incomplete reservation, in seconds.
    pub keep_temp_seconds: i64,
    /// Grace period for superseded duplicate keys, in seconds.
    pub keep_old_seconds: i64,
    /// Minimum interval between background garbage collection runs.
    pub gc_interval_seconds: u64,
}

impl Default for CacheRetention {
    fn default() -> Self {
        Self {
            max_size_bytes: DEFAULT_MAX_SIZE_BYTES,
            max_entries: 0,
            keep_used_seconds: KEEP_USED_SECONDS,
            keep_unused_seconds: KEEP_UNUSED_SECONDS,
            keep_temp_seconds: KEEP_TEMP_SECONDS,
            keep_old_seconds: KEEP_OLD_SECONDS,
            gc_interval_seconds: GC_INTERVAL_SECONDS,
        }
    }
}

/// Configuration for starting a cache server.
#[derive(Debug, Clone, Default)]
pub struct CacheServerConfig {
    /// Base directory for cache metadata. An empty path uses
    /// `<user home>/.cache/actcache`.
    pub dir: PathBuf,
    /// External base URL advertised instead of the bound address.
    pub custom_external_url: String,
    /// Address to bind and advertise. Empty uses the machine outbound IP.
    pub outbound_ip: String,
    /// Bind port; `0` selects an ephemeral port.
    pub port: u16,
    /// Storage backend for cache blobs and direct-link policy.
    pub storage: StorageConfig,
    /// Retention, quota, and GC policy.
    pub retention: CacheRetention,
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
/// Resolves the default directory and outbound address, generates a random URL
/// token, runs garbage collection, binds the listener (port 0 picks an
/// ephemeral port), and serves requests in the background.
///
/// # Errors
///
/// Returns [`CacheError`] for an unresolvable home/outbound address, metadata
/// load or directory failures, invalid storage configuration, token generation
/// failure, or a bind failure.
pub async fn start_cache_server(config: CacheServerConfig) -> Result<CacheServer, CacheError> {
    let dir = if config.dir.as_os_str().is_empty() {
        let home = user_home_dir(PlatformOs::CURRENT, &|key| std::env::var(key).ok())
            .ok_or_else(|| CacheError::HomeDir("home directory not found".to_owned()))?;
        home.join(".cache").join("actcache")
    } else {
        config.dir.clone()
    };
    std::fs::create_dir_all(&dir).map_err(|error| CacheError::path(&dir, error))?;
    let storage = CacheStorage::new(dir.join("cache"), &config.storage)?;
    validate_transfer_mode(
        "cache",
        &config.storage,
        &cache_direct_routes(storage.presign_read(), storage.backend_mediated_upload()),
    )?;
    let outbound_ip = if config.outbound_ip.is_empty() {
        act_core::net::outbound_ip()
            .map(|ip| ip.to_string())
            .ok_or(CacheError::OutboundIp)?
    } else {
        config.outbound_ip.clone()
    };
    let token = random_token()?;
    let metadata_path = dir.join("metadata.json");
    let _ = load_store(&metadata_path, &dir)?;
    let listener = TcpListener::bind((outbound_ip.as_str(), config.port))
        .await
        .map_err(|error| CacheError::Bind(format!("{}:{}: {error}", outbound_ip, config.port)))?;
    let local_addr = listener.local_addr()?;
    let state = Arc::new(CacheState {
        dir,
        metadata_path,
        storage,
        storage_config: config.storage,
        retention: config.retention,
        token,
        outbound_ip,
        custom_external_url: config.custom_external_url,
        port: local_addr.port(),
        gc_at: Mutex::new(None),
        gcing: AtomicBool::new(false),
    });
    state.gc_if_due().await;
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
    storage_config: StorageConfig,
    retention: CacheRetention,
    token: String,
    outbound_ip: String,
    custom_external_url: String,
    port: u16,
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

    fn gateway_artifact_url(&self, id: u64) -> String {
        format!("{}{}/artifacts/{}", self.external_url(), API_PATH, id)
    }

    fn direct_read(&self) -> bool {
        self.storage_config.mode != TransferMode::Gateway && self.storage.presign_read()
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

    /// Runs `action` against freshly loaded metadata while holding the
    /// cross-process lock file, persisting the result when `mutate` is true.
    fn with_metadata<R>(
        &self,
        mutate: bool,
        action: impl FnOnce(&mut StoreData) -> Result<R, CacheError>,
    ) -> Result<R, CacheError> {
        std::fs::create_dir_all(&self.dir).map_err(|error| CacheError::path(&self.dir, error))?;
        let lock_path = self.dir.join("metadata.lock");
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|error| CacheError::path(&lock_path, error))?;
        lock.lock_exclusive()
            .map_err(|error| CacheError::path(&lock_path, error))?;
        let result = (|| {
            let mut store = load_store(&self.metadata_path, &self.dir)?;
            let output = action(&mut store)?;
            if mutate {
                self.persist(&store)?;
            }
            Ok(output)
        })();
        let _ = lock.unlock();
        result
    }

    async fn gc_if_due(&self) {
        if self
            .gcing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let due = {
            let mut gc_at = self.gc_at.lock().unwrap_or_else(|e| e.into_inner());
            let interval = Duration::from_secs(self.retention.gc_interval_seconds);
            match *gc_at {
                Some(last) if last.elapsed() < interval => false,
                _ => {
                    *gc_at = Some(Instant::now());
                    true
                }
            }
        };
        if due {
            self.run_gc(now_unix()).await;
        }
        self.gcing.store(false, Ordering::SeqCst);
    }

    async fn run_gc(&self, now: i64) {
        let disk_keys = self.storage.list_keys().await.unwrap_or_default();
        let collected = self.with_metadata(true, |store| {
            let mut removed_ids = Vec::new();
            for (id, record) in &store.caches {
                let stale_incomplete =
                    !record.complete && record.used_at < now - self.retention.keep_temp_seconds;
                let unused = record.used_at < now - self.retention.keep_unused_seconds;
                let too_old = record.created_at < now - self.retention.keep_used_seconds;
                if stale_incomplete || unused || too_old {
                    removed_ids.push(*id);
                }
            }
            for id in removed_ids.iter() {
                store.caches.remove(id);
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
                    if now - *used_at < self.retention.keep_old_seconds {
                        continue;
                    }
                    old.push(*id);
                }
            }
            for id in old {
                if store.caches.remove(&id).is_some() {
                    removed_ids.push(id);
                }
            }
            // Enforce total size and entry count with least-recently-used order.
            let max_size = self.retention.max_size_bytes;
            let max_entries = self.retention.max_entries;
            if max_size > 0 || max_entries > 0 {
                let mut complete: Vec<(i64, u64, u64)> = store
                    .caches
                    .values()
                    .filter(|record| record.complete)
                    .map(|record| (record.used_at, record.id, record.cache_size.max(0) as u64))
                    .collect();
                let mut total: u64 = complete
                    .iter()
                    .map(|(_, _, size)| *size)
                    .fold(0u64, u64::saturating_add);
                let mut count = complete.len();
                let mut over =
                    (max_size > 0 && total > max_size) || (max_entries > 0 && count > max_entries);
                if over {
                    complete.sort_by_key(|(used_at, id, _)| (*used_at, *id));
                    for (_, id, size) in complete {
                        if !over {
                            break;
                        }
                        if store.caches.remove(&id).is_some() {
                            removed_ids.push(id);
                            total = total.saturating_sub(size);
                            count = count.saturating_sub(1);
                            over = (max_size > 0 && total > max_size)
                                || (max_entries > 0 && count > max_entries);
                        }
                    }
                }
            }
            let known: BTreeSet<u64> = store.caches.keys().copied().collect();
            let complete_ids: BTreeSet<u64> = store
                .caches
                .values()
                .filter(|record| record.complete)
                .map(|record| record.id)
                .collect();
            let mut orphan_keys = Vec::new();
            for key in &disk_keys {
                if let Some(id) = blob_key_id(key) {
                    if !complete_ids.contains(&id) {
                        orphan_keys.push(key.clone());
                    }
                } else if let Some(id) = temp_key_id(key)
                    && !known.contains(&id)
                {
                    orphan_keys.push(key.clone());
                }
            }
            Ok((removed_ids, orphan_keys))
        });
        if let Ok((removed_ids, orphan_keys)) = collected {
            for id in removed_ids {
                self.storage.remove(id).await;
            }
            for key in orphan_keys {
                self.storage.delete_key(&key).await;
            }
        }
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
            let metadata: PersistedMetadata = match serde_json::from_slice(&bytes) {
                Ok(metadata) => metadata,
                Err(_) => {
                    let backup =
                        metadata_path.with_extension(format!("json.corrupt-{}", now_unix()));
                    let _ = std::fs::rename(metadata_path, backup);
                    return Ok(StoreData {
                        next_id: 1,
                        caches: BTreeMap::new(),
                    });
                }
            };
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

fn not_found_body() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "404 page not found\n",
    )
        .into_response()
}

/// Returns the cache routes that must be direct in strict transfer mode.
///
/// Downloads use presigned GET URLs. The v1 cache client uploads with PATCH
/// chunks carrying `Content-Range`, which cannot target a presigned PUT, so
/// uploads are satisfied by backend-mediated chunk staging: each chunk is
/// written to the remote backend and composed there without local staging.
fn cache_direct_routes(
    presign_read: bool,
    backend_mediated_upload: bool,
) -> [(&'static str, bool); 2] {
    [
        ("cache downloads", presign_read),
        (
            "cache uploads (backend-mediated chunks)",
            backend_mediated_upload,
        ),
    ]
}

/// Resolves the outcome of a direct presign attempt.
///
/// In strict direct mode a missing or failed presigned URL is an error rather
/// than a silent gateway fallback; `auto` keeps the gateway fallback.
fn resolve_direct_archive(
    mode: TransferMode,
    presigned: Result<Option<String>, StorageError>,
) -> Result<Option<String>, String> {
    match mode {
        TransferMode::Gateway => Ok(None),
        TransferMode::Auto => Ok(presigned.ok().flatten()),
        TransferMode::Direct => match presigned {
            Ok(Some(url)) => Ok(Some(url)),
            Ok(None) => Err(
                "cache direct mode: backend did not produce a presigned download URL".to_owned(),
            ),
            Err(error) => Err(format!(
                "cache direct mode: presign download URL failed: {error}"
            )),
        },
    }
}

fn build_router(state: Arc<CacheState>) -> Router {
    let base = format!("/{}{}", state.token, API_PATH);
    Router::new()
        .route(&format!("{base}/cache"), get(find))
        .route(&format!("{base}/caches"), post(reserve))
        .route(&format!("{base}/caches/{{id}}"), patch(upload).post(commit))
        .route(
            &format!("{base}/artifacts/{{id}}"),
            get(get_artifact).head(get_artifact),
        )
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
        state.gc_if_due().await;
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
    let found = state.with_metadata(false, |store| {
        Ok(find_cache(store, &keys, &version).cloned())
    });
    let cache = match found {
        Ok(Some(cache)) => cache,
        Ok(None) => return no_content(),
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    match state.storage.exist(cache.id).await {
        Ok(true) => {
            let gateway_url = state.gateway_artifact_url(cache.id);
            let archive_location = if state.direct_read() {
                let presigned = state
                    .storage
                    .presign_get(cache.id, Duration::from_secs(PRESIGN_EXPIRE_SECONDS))
                    .await;
                match resolve_direct_archive(state.storage_config.mode, presigned) {
                    Ok(Some(url)) => url,
                    Ok(None) => gateway_url,
                    Err(message) => {
                        return error_response(StatusCode::INTERNAL_SERVER_ERROR, message);
                    }
                }
            } else if state.storage_config.mode == TransferMode::Direct {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!(
                        "cache storage backend {:?} has no presigned direct download capability",
                        state.storage_config.backend.as_str()
                    ),
                );
            } else {
                gateway_url
            };
            json_body(
                StatusCode::OK,
                CacheHitResponse {
                    archive_location,
                    cache_key: cache.key.clone(),
                    result: "hit".to_owned(),
                },
            )
        }
        Ok(false) => {
            let _ = state.with_metadata(true, |store| {
                store.caches.remove(&cache.id);
                Ok(())
            });
            no_content()
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

async fn reserve(State(state): State<Arc<CacheState>>, body: Body) -> Response {
    let bytes = match axum::body::to_bytes(body, MAX_RESERVE_BODY).await {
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
    let allocated = state.with_metadata(true, |store| {
        let id = store.next_id;
        store.next_id = store.next_id.saturating_add(1);
        store.caches.insert(
            id,
            CacheRecord {
                id,
                key: key.clone(),
                version: request.version.clone(),
                cache_size: size,
                complete: false,
                used_at: now,
                created_at: now,
            },
        );
        Ok(id)
    });
    match allocated {
        Ok(id) => json_body(StatusCode::OK, ReserveResponse { cache_id: id }),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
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
    let check = state.with_metadata(false, |store| {
        let Some(cache) = store.caches.get(&id) else {
            return Ok(Some(format!("cache {id}: not reserved")));
        };
        if cache.complete {
            return Ok(Some(format!(
                "cache {} {:?}: already complete",
                cache.id, cache.key
            )));
        }
        Ok(None)
    });
    match check {
        Ok(Some(message)) => return error_response(StatusCode::BAD_REQUEST, message),
        Ok(None) => {}
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
    let content_range = headers
        .get(header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let (start, _stop) = match parse_content_range(content_range) {
        Ok(range) => range,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, error),
    };
    let bytes: Bytes = match axum::body::to_bytes(body, MAX_REQUEST_BODY).await {
        Ok(bytes) => bytes,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, error.to_string()),
    };
    if let Err(error) = state.storage.write(id, start, bytes).await {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
    }
    let _ = state.with_metadata(true, |store| {
        if let Some(cache) = store.caches.get_mut(&id) {
            cache.used_at = now_unix();
        }
        Ok(())
    });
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
    let lookup = state.with_metadata(false, |store| {
        let Some(cache) = store.caches.get(&id) else {
            return Ok(Err(format!("cache {id}: not reserved")));
        };
        if cache.complete {
            return Ok(Err(format!(
                "cache {} {:?}: already complete",
                cache.id, cache.key
            )));
        }
        Ok(Ok(cache.cache_size))
    });
    let size = match lookup {
        Ok(Ok(size)) => size,
        Ok(Err(message)) => return error_response(StatusCode::BAD_REQUEST, message),
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    let written = match state.storage.commit(id, size).await {
        Ok(written) => written,
        Err(error @ (CommitError::Storage(_) | CommitError::Broken { .. })) => {
            return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let updated = state.with_metadata(true, |store| {
        if let Some(cache) = store.caches.get_mut(&id) {
            cache.cache_size = written;
            cache.complete = true;
        }
        Ok(())
    });
    if let Err(error) = updated {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
    }
    json_body(StatusCode::OK, serde_json::json!({}))
}

async fn get_artifact(
    State(state): State<Arc<CacheState>>,
    AxumPath(id_text): AxumPath<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Ok(id) = id_text.parse::<u64>() else {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!("invalid cache id {id_text:?}"),
        );
    };
    let _ = state.with_metadata(true, |store| {
        if let Some(cache) = store.caches.get_mut(&id) {
            cache.used_at = now_unix();
        }
        Ok(())
    });
    let metadata = match state.storage.stat(id).await {
        Ok(Some(metadata)) => metadata,
        Ok(None) => return not_found_body(),
        Err(_) => return not_found_body(),
    };
    let len = metadata.len;
    let etag = blob_etag(id, len, metadata.modified);
    let last_modified = metadata.modified;
    let last_modified_header = last_modified.and_then(|modified| {
        header::HeaderValue::from_str(&httpdate::fmt_http_date(modified)).ok()
    });

    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok());
    let not_modified = if let Some(inm) = if_none_match {
        etag_matches(inm, &etag)
    } else if let Some(value) = headers
        .get(header::IF_MODIFIED_SINCE)
        .and_then(|value| value.to_str().ok())
        && let Some(modified) = last_modified
        && let Ok(since) = httpdate::parse_http_date(value.trim())
        && system_time_secs(modified) <= system_time_secs(since)
    {
        true
    } else {
        false
    };
    if not_modified {
        let mut response = Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::NOT_MODIFIED.into_response());
        let response_headers = response.headers_mut();
        response_headers.insert(header::ETAG, header_value(&etag));
        response_headers.insert(
            header::ACCEPT_RANGES,
            header::HeaderValue::from_static("bytes"),
        );
        if let Some(modified) = last_modified_header {
            response_headers.insert(header::LAST_MODIFIED, modified);
        }
        return response;
    }

    let is_head = method == Method::HEAD;
    let range_header = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let range_allowed = range_header.is_some()
        && headers
            .get(header::IF_RANGE)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| if_range_matches(value, &etag, last_modified));
    let mut ranges: Option<Vec<(u64, u64)>> = None;
    if let Some(value) = range_header
        && range_allowed
    {
        match parse_range_header(value, len) {
            RangeSelection::Ignore => {}
            RangeSelection::Unsatisfiable => {
                let mut response = (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, format!("bytes */{len}"))],
                )
                    .into_response();
                response.headers_mut().insert(
                    header::ACCEPT_RANGES,
                    header::HeaderValue::from_static("bytes"),
                );
                return response;
            }
            RangeSelection::Ranges(parsed) => ranges = Some(parsed),
        }
    }

    let prefix = if len == 0 {
        Bytes::new()
    } else {
        let end = (len - 1).min(511);
        state
            .storage
            .read_range(id, 0, end)
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    let content_type = sniff_content_type(&prefix);

    let (status, body, content_range, multipart_type, content_length) = if let Some(ranges) = ranges
    {
        if ranges.len() == 1 {
            let (first, last) = ranges[0];
            let body = if is_head {
                Bytes::new()
            } else {
                match state.storage.read_range(id, first, last).await {
                    Ok(Some(bytes)) => bytes,
                    Ok(None) => return not_found_body(),
                    Err(error) => {
                        return error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            error.to_string(),
                        );
                    }
                }
            };
            (
                StatusCode::PARTIAL_CONTENT,
                Body::from(body),
                Some(format!("bytes {first}-{last}/{len}")),
                None,
                last - first + 1,
            )
        } else {
            let boundary = format!("actcache-{id:x}-{len:x}");
            let mut payload = Vec::new();
            if !is_head {
                for (first, last) in &ranges {
                    let bytes = match state.storage.read_range(id, *first, *last).await {
                        Ok(Some(bytes)) => bytes,
                        Ok(None) => return not_found_body(),
                        Err(error) => {
                            return error_response(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                error.to_string(),
                            );
                        }
                    };
                    payload.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                    payload
                        .extend_from_slice(format!("Content-Type: {content_type}\r\n").as_bytes());
                    payload.extend_from_slice(
                        format!("Content-Range: bytes {first}-{last}/{len}\r\n\r\n").as_bytes(),
                    );
                    payload.extend_from_slice(&bytes);
                    payload.extend_from_slice(b"\r\n");
                }
                payload.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            }
            let total = multipart_length(&ranges, content_type, &boundary, len);
            (
                StatusCode::PARTIAL_CONTENT,
                Body::from(payload),
                None,
                Some(format!("multipart/byteranges; boundary={boundary}")),
                total,
            )
        }
    } else if len == 0 {
        (StatusCode::OK, Body::empty(), None, None, 0)
    } else if is_head {
        (StatusCode::OK, Body::empty(), None, None, len)
    } else {
        match state.storage.open_blob(id).await {
            Ok(Some(blob)) => (StatusCode::OK, blob.into_body(), None, None, len),
            Ok(None) => return not_found_body(),
            Err(error) => {
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
        }
    };

    let mut response = (status, body).into_response();
    let response_headers = response.headers_mut();
    response_headers.insert(
        header::ACCEPT_RANGES,
        header::HeaderValue::from_static("bytes"),
    );
    match multipart_type {
        Some(value) => {
            if let Ok(header_value) = header::HeaderValue::from_str(&value) {
                response_headers.insert(header::CONTENT_TYPE, header_value);
            }
        }
        None => {
            response_headers.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static(content_type),
            );
        }
    }
    if let Ok(value) = header::HeaderValue::from_str(&content_length.to_string()) {
        response_headers.insert(header::CONTENT_LENGTH, value);
    }
    response_headers.insert(header::ETAG, header_value(&etag));
    if let Some(modified) = last_modified_header {
        response_headers.insert(header::LAST_MODIFIED, modified);
    }
    if let Some(disposition) = content_disposition(id, content_type)
        && let Ok(value) = header::HeaderValue::from_str(&disposition)
    {
        response_headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if let Some(range) = content_range
        && let Ok(value) = header::HeaderValue::from_str(&range)
    {
        response_headers.insert(header::CONTENT_RANGE, value);
    }
    response
}

fn header_value(value: &str) -> header::HeaderValue {
    header::HeaderValue::from_str(value)
        .unwrap_or_else(|_| header::HeaderValue::from_static("\"\""))
}

fn system_time_secs(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

fn blob_etag(id: u64, len: u64, modified: Option<SystemTime>) -> String {
    let modified = modified
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("\"{id:x}-{len:x}-{modified:x}\"")
}

fn normalize_etag(value: &str) -> &str {
    let trimmed = value.trim();
    trimmed.strip_prefix("W/").unwrap_or(trimmed).trim()
}

fn etag_matches(header: &str, etag: &str) -> bool {
    let current = normalize_etag(etag);
    header.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*" || normalize_etag(candidate) == current
    })
}

fn etag_strong_matches(header: &str, etag: &str) -> bool {
    let trimmed = header.trim();
    !trimmed.starts_with("W/") && trimmed == etag.trim()
}

fn if_range_matches(value: &str, etag: &str, modified: Option<SystemTime>) -> bool {
    let trimmed = value.trim();
    if trimmed.starts_with('"') || trimmed.starts_with("W/") {
        return etag_strong_matches(trimmed, etag);
    }
    if let Ok(date) = httpdate::parse_http_date(trimmed) {
        return modified
            .is_some_and(|modified| system_time_secs(modified) <= system_time_secs(date));
    }
    false
}

enum RangeSelection {
    Ignore,
    Unsatisfiable,
    Ranges(Vec<(u64, u64)>),
}

fn parse_range_header(header: &str, len: u64) -> RangeSelection {
    let Some(spec) = header.strip_prefix("bytes=") else {
        return RangeSelection::Ignore;
    };
    let mut ranges = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some(range) = parse_byte_range(part, len) {
            ranges.push(range);
        }
    }
    if ranges.is_empty() {
        RangeSelection::Unsatisfiable
    } else {
        RangeSelection::Ranges(ranges)
    }
}

fn multipart_length(ranges: &[(u64, u64)], content_type: &str, boundary: &str, len: u64) -> u64 {
    let mut total = 0u64;
    for (first, last) in ranges {
        let header = format!(
            "--{boundary}\r\nContent-Type: {content_type}\r\nContent-Range: bytes {first}-{last}/{len}\r\n\r\n"
        );
        total += header.len() as u64 + (last - first + 1) + 2;
    }
    total += format!("--{boundary}--\r\n").len() as u64;
    total
}

fn sniff_content_type(bytes: &[u8]) -> &'static str {
    if bytes.is_empty() {
        return "application/octet-stream";
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return "application/gzip";
    }
    if bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
    {
        return "application/zip";
    }
    if bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return "application/zstd";
    }
    if bytes.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) {
        return "application/x-xz";
    }
    if bytes.starts_with(b"BZh") && bytes.len() >= 4 && (b'1'..=b'9').contains(&bytes[3]) {
        return "application/x-bzip2";
    }
    if bytes.starts_with(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]) {
        return "application/x-7z-compressed";
    }
    if bytes.len() >= 262 && &bytes[257..262] == b"ustar" {
        return "application/x-tar";
    }
    if bytes.starts_with(b"%PDF-") {
        return "application/pdf";
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return "image/jpeg";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if is_text(bytes) {
        let trimmed = trim_ascii_start(bytes);
        if trimmed.starts_with(b"{") || trimmed.starts_with(b"[") {
            return "application/json";
        }
        return "text/plain; charset=utf-8";
    }
    "application/octet-stream"
}

fn trim_ascii_start(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    &bytes[start..]
}

fn is_text(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(|text| {
        !text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t' | '\u{0c}'))
    })
}

fn content_disposition(id: u64, content_type: &str) -> Option<String> {
    let extension = match content_type.split(';').next().unwrap_or(content_type) {
        "application/gzip" => "tar.gz",
        "application/zip" => "zip",
        "application/zstd" => "zst",
        "application/x-xz" => "xz",
        "application/x-bzip2" => "bz2",
        "application/x-7z-compressed" => "7z",
        "application/x-tar" => "tar",
        "application/pdf" => "pdf",
        "application/json" => "json",
        "text/plain" => "txt",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        _ => return None,
    };
    Some(format!("attachment; filename=\"cache-{id}.{extension}\""))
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

async fn clean(State(state): State<Arc<CacheState>>) -> Response {
    state.run_gc(now_unix()).await;
    json_body(StatusCode::OK, serde_json::json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state(dir: &Path) -> Arc<CacheState> {
        Arc::new(CacheState {
            dir: dir.to_path_buf(),
            metadata_path: dir.join("metadata.json"),
            storage: CacheStorage::new(dir.join("cache"), &StorageConfig::default())
                .expect("storage"),
            storage_config: StorageConfig::default(),
            retention: CacheRetention::default(),
            token: "token".to_owned(),
            outbound_ip: "127.0.0.1".to_owned(),
            custom_external_url: String::new(),
            port: 12345,
            gc_at: Mutex::new(None),
            gcing: AtomicBool::new(false),
        })
    }

    fn insert(state: &CacheState, record: CacheRecord) {
        let id = record.id;
        state
            .with_metadata(true, |store| {
                store.caches.insert(id, record);
                if id >= store.next_id {
                    store.next_id = id + 1;
                }
                Ok(())
            })
            .expect("insert");
    }

    #[test]
    fn strict_direct_cache_routes_require_downloads_and_uploads() {
        use crate::storage::StorageBackend;

        let mut config = StorageConfig {
            backend: StorageBackend::S3,
            mode: TransferMode::Direct,
            ..StorageConfig::default()
        };
        assert!(validate_transfer_mode("cache", &config, &cache_direct_routes(true, true)).is_ok());
        let downloads = validate_transfer_mode("cache", &config, &cache_direct_routes(false, true))
            .expect_err("downloads must be direct");
        assert!(
            downloads.to_string().contains("cache downloads"),
            "{downloads}"
        );
        assert!(
            downloads
                .to_string()
                .contains("--cache-server-storage-mode auto or gateway"),
            "{downloads}"
        );
        let uploads = validate_transfer_mode("cache", &config, &cache_direct_routes(true, false))
            .expect_err("uploads must be backend-mediated");
        assert!(
            uploads
                .to_string()
                .contains("cache uploads (backend-mediated chunks)"),
            "{uploads}"
        );

        for mode in [TransferMode::Auto, TransferMode::Gateway] {
            config.mode = mode;
            assert!(
                validate_transfer_mode("cache", &config, &cache_direct_routes(false, false))
                    .is_ok()
            );
        }
    }

    #[test]
    fn direct_archive_presign_outcomes_are_explicit() {
        assert_eq!(
            resolve_direct_archive(
                TransferMode::Direct,
                Ok(Some("https://example.invalid/blob".to_owned()))
            ),
            Ok(Some("https://example.invalid/blob".to_owned()))
        );
        let missing = resolve_direct_archive(TransferMode::Direct, Ok(None))
            .expect_err("missing URL must fail in strict direct mode");
        assert!(missing.contains("presigned download URL"), "{missing}");
        let failed = resolve_direct_archive(
            TransferMode::Direct,
            Err(StorageError::Remote("signing exploded".to_owned())),
        )
        .expect_err("presign error must fail in strict direct mode");
        assert!(failed.contains("signing exploded"), "{failed}");

        // Auto and gateway keep the gateway fallback behavior.
        assert_eq!(
            resolve_direct_archive(TransferMode::Auto, Ok(None)),
            Ok(None)
        );
        assert_eq!(
            resolve_direct_archive(
                TransferMode::Auto,
                Err(StorageError::Remote("signing exploded".to_owned()))
            ),
            Ok(None)
        );
        assert_eq!(
            resolve_direct_archive(
                TransferMode::Gateway,
                Ok(Some("https://example.invalid/blob".to_owned()))
            ),
            Ok(None)
        );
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

    #[tokio::test]
    async fn gc_cache_matches_go_rules() {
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

        state.run_gc(now).await;
        for (id, key, _, _, _, kept) in cases {
            let present = state
                .with_metadata(false, |store| Ok(store.caches.contains_key(&id)))
                .expect("read");
            assert_eq!(present, kept, "case {id} {key}");
        }
        assert!(!removed_blob.exists());
        assert!(kept_blob.exists());
    }

    #[tokio::test]
    async fn gc_if_due_is_throttled_to_hourly() {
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
        state.gc_if_due().await;
        let present = state
            .with_metadata(false, |store| Ok(store.caches.contains_key(&9)))
            .expect("read");
        assert!(present);
        let earlier = Instant::now()
            .checked_sub(Duration::from_secs(3601))
            .expect("instant");
        *state.gc_at.lock().expect("lock") = Some(earlier);
        state.gc_if_due().await;
        let present = state
            .with_metadata(false, |store| Ok(store.caches.contains_key(&9)))
            .expect("read");
        assert!(!present);
    }

    #[test]
    fn corrupt_metadata_is_quarantined_and_reset() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = test_state(dir.path());
        std::fs::write(&state.metadata_path, b"not json").expect("write corrupt");
        let next_id = state
            .with_metadata(true, |store| {
                let id = store.next_id;
                store.next_id += 1;
                Ok(id)
            })
            .expect("recover");
        assert_eq!(next_id, 1);
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read_dir")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains("corrupt"))
            .collect();
        assert_eq!(backups.len(), 1);
    }

    #[test]
    fn metadata_is_reloaded_across_handles_sharing_a_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = test_state(dir.path());
        let second = test_state(dir.path());
        insert(
            &first,
            CacheRecord {
                id: 5,
                key: "shared".to_owned(),
                version: "v".to_owned(),
                cache_size: 1,
                complete: true,
                used_at: 1,
                created_at: 1,
            },
        );
        let visible = second
            .with_metadata(false, |store| Ok(store.caches.contains_key(&5)))
            .expect("read second");
        assert!(visible);
    }

    #[tokio::test]
    async fn gc_enforces_quota_and_removes_orphans() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = test_state(dir.path());
        let now = now_unix();
        for (id, used_at, size) in [(1u64, now - 100, 60u64), (2, now - 10, 60)] {
            insert(
                &state,
                CacheRecord {
                    id,
                    key: format!("k{id}"),
                    version: "v".to_owned(),
                    cache_size: size as i64,
                    complete: true,
                    used_at,
                    created_at: used_at,
                },
            );
            let blob = state
                .dir
                .join("cache")
                .join(format!("{id:02x}"))
                .join(id.to_string());
            std::fs::create_dir_all(blob.parent().unwrap()).expect("mkdir");
            std::fs::write(blob, vec![0u8; size as usize]).expect("write");
        }
        let orphan = state.dir.join("cache/09/9");
        std::fs::create_dir_all(orphan.parent().unwrap()).expect("mkdir");
        std::fs::write(&orphan, "x").expect("write");
        let retention = CacheRetention {
            max_size_bytes: 100,
            ..CacheRetention::default()
        };
        let mut state_mut = Arc::try_unwrap(state).ok().expect("unique");
        state_mut.retention = retention;
        let state = Arc::new(state_mut);
        state.run_gc(now).await;
        let kept: Vec<u64> = state
            .with_metadata(false, |store| Ok(store.caches.keys().copied().collect()))
            .expect("read");
        assert_eq!(kept, vec![2]);
        assert!(!orphan.exists());
    }
}
