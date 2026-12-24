//! Artifact v3 upload and download routes.
//!
//! Covers prepare/finalize upload, blob upload with gzip and range handling,
//! artifact listing, container listing, and file download.

use std::collections::BTreeSet;
use std::path::{Component, Path as FsPath};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde::Serialize;

use super::*;

/// The `.gz__` suffix appended to gzip-encoded uploads.
const GZIP_EXTENSION: &str = ".gz__";

#[derive(Serialize)]
struct FileContainerResourceUrl {
    #[serde(rename = "fileContainerResourceUrl")]
    file_container_resource_url: String,
}

#[derive(Serialize)]
struct NamedFileContainerResourceUrl {
    name: String,
    #[serde(rename = "fileContainerResourceUrl")]
    file_container_resource_url: String,
}

#[derive(Serialize)]
struct NamedFileContainerResourceUrlResponse {
    count: usize,
    value: Option<Vec<NamedFileContainerResourceUrl>>,
}

#[derive(Serialize)]
struct ContainerItem {
    path: String,
    #[serde(rename = "itemType")]
    item_type: String,
    #[serde(rename = "contentLocation")]
    content_location: String,
}

#[derive(Serialize)]
struct ContainerItemResponse {
    value: Option<Vec<ContainerItem>>,
}

#[derive(Serialize)]
struct ResponseMessage {
    message: String,
}

/// `POST /_apis/pipelines/workflows/:runId/artifacts`
///
/// Prepares an artifact upload and returns the per-run upload URL.
pub(super) async fn prepare_upload(
    State(_state): State<Arc<ArtifactState>>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = reject_run_id(&run_id) {
        return response;
    }
    let host = header_host(&headers);
    let body = serde_json::to_string(&FileContainerResourceUrl {
        file_container_resource_url: format!("http://{host}/upload/{run_id}"),
    })
    .unwrap_or_default();
    json_response(StatusCode::OK, body)
}

/// `PUT /upload/:runId`
///
/// Gzip bodies are stored under a `.gz__` suffix; a non-zero `Content-Range`
/// appends instead of truncating, and the request path must stay below the
/// run directory.
pub(super) async fn upload_blob(
    State(state): State<Arc<ArtifactState>>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    if let Some(response) = reject_run_id(&run_id) {
        return response;
    }
    let mut item_path = uri_query_get(&uri, "itemPath");
    let gzip = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        == Some("gzip");
    if gzip {
        item_path.push_str(GZIP_EXTENSION);
    }
    let Some(relative) = relative_under(FsPath::new(&run_id), &item_path) else {
        return reject_path();
    };
    let key = path_to_key(&relative);
    let content_range = headers
        .get(header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let append = !content_range.is_empty() && !content_range.starts_with("bytes 0-");
    let bytes: Bytes = match axum::body::to_bytes(body, MAX_REQUEST_BODY).await {
        Ok(bytes) => bytes,
        Err(_) => return body_error(StatusCode::PAYLOAD_TOO_LARGE, "payload too large\n"),
    };
    let result = if append {
        state.store.append(&key, bytes).await
    } else {
        state.store.write(&key, bytes).await
    };
    if let Err(error) = result {
        return storage_error_response(&error);
    }
    let body = serde_json::to_string(&ResponseMessage {
        message: "success".to_owned(),
    })
    .unwrap_or_default();
    json_response(StatusCode::OK, body)
}

/// `PATCH /_apis/pipelines/workflows/:runId/artifacts`
///
/// Acknowledges finalizing an artifact upload with a success message.
pub(super) async fn finalize_upload(
    State(_state): State<Arc<ArtifactState>>,
    Path(run_id): Path<String>,
) -> Response {
    if let Some(response) = reject_run_id(&run_id) {
        return response;
    }
    let body = serde_json::to_string(&ResponseMessage {
        message: "success".to_owned(),
    })
    .unwrap_or_default();
    json_response(StatusCode::OK, body)
}

/// `GET /_apis/pipelines/workflows/:runId/artifacts`
///
/// Lists artifacts stored for the run with their download container URLs.
pub(super) async fn list_artifacts(
    State(state): State<Arc<ArtifactState>>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = reject_run_id(&run_id) {
        return response;
    }
    let keys = match state.store.list_keys(&run_id).await {
        Ok(keys) => keys,
        Err(error) => return storage_error_response(&error),
    };
    let prefix = format!("{run_id}/");
    let mut names = BTreeSet::new();
    for key in keys {
        if let Some(rest) = key.strip_prefix(&prefix) {
            if let Some((name, _)) = rest.split_once('/') {
                names.insert(name.to_owned());
            } else if !rest.is_empty() {
                names.insert(rest.to_owned());
            }
        }
    }
    let names: Vec<String> = names.into_iter().collect();
    let host = header_host(&headers);
    let count = names.len();
    let value = if names.is_empty() {
        None
    } else {
        Some(
            names
                .into_iter()
                .map(|name| NamedFileContainerResourceUrl {
                    name,
                    file_container_resource_url: format!("http://{host}/download/{run_id}"),
                })
                .collect(),
        )
    };
    let body = serde_json::to_string(&NamedFileContainerResourceUrlResponse { count, value })
        .unwrap_or_default();
    json_response(StatusCode::OK, body)
}

/// `GET /download/:container`
///
/// Lists files below the requested container, including the `"."` relative
/// path emitted for a single-file root and the raw `itemPath` prefix in
/// `contentLocation`.
pub(super) async fn list_container(
    State(state): State<Arc<ArtifactState>>,
    Path(container): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if let Some(response) = reject_run_id(&container) {
        return response;
    }
    let item_path = uri_query_get(&uri, "itemPath");
    let Some(relative) = relative_under(FsPath::new(&container), &item_path) else {
        return reject_path();
    };
    let base = path_to_key(&relative);
    let mut keys = match state.store.list_keys(&base).await {
        Ok(keys) => keys,
        Err(error) => return storage_error_response(&error),
    };
    if keys.is_empty() && state.store.stat(&base).await.ok().flatten().is_some() {
        keys.push(base.clone());
    }
    let host = header_host(&headers);
    let value = if keys.is_empty() {
        None
    } else {
        let base_prefix = format!("{base}/");
        let mut items = Vec::with_capacity(keys.len());
        for key in keys {
            let raw_rel = key.strip_prefix(&base_prefix).unwrap_or(&key);
            let rel = if key == base { "." } else { raw_rel };
            let rel = rel.strip_suffix(GZIP_EXTENSION).unwrap_or(rel).to_owned();
            let item = slash_clean_join(&item_path, &rel);
            let gateway_url = format!("http://{host}/artifact/{container}/{item_path}/{rel}");
            let content_location = if state.direct_read()
                && !key.ends_with(GZIP_EXTENSION)
                && let Ok(Some(url)) = state
                    .store
                    .presign_get(
                        &key,
                        Duration::from_secs(SIGNED_URL_LIFETIME_SECONDS as u64),
                    )
                    .await
            {
                url
            } else {
                gateway_url
            };
            items.push(ContainerItem {
                path: item,
                item_type: "file".to_owned(),
                content_location,
            });
        }
        Some(items)
    };
    let body = serde_json::to_string(&ContainerItemResponse { value }).unwrap_or_default();
    json_response(StatusCode::OK, body)
}

/// `GET /artifact/*path`
///
/// Traversal is rejected before splitting the run id, missing plain files fall
/// back to a `.gz__` sibling with `Content-Encoding: gzip`, and any other open
/// failure is an internal error.
pub(super) async fn download_artifact(
    State(state): State<Arc<ArtifactState>>,
    Path(path): Path<String>,
) -> Response {
    let raw = path.strip_prefix('/').unwrap_or(&path);
    if path_has_traversal(raw) {
        return reject_path();
    }
    let Some((run_id, rest)) = raw.split_once('/') else {
        return body_error(StatusCode::BAD_REQUEST, "invalid run id\n");
    };
    if let Some(response) = reject_run_id(run_id) {
        return response;
    }
    let Some(relative) = relative_under(FsPath::new(run_id), rest) else {
        return reject_path();
    };
    let key = path_to_key(&relative);
    match state.store.read(&key).await {
        Ok(Some(blob)) => (StatusCode::OK, blob.into_body()).into_response(),
        Ok(None) => {
            let gzip_key = format!("{key}{GZIP_EXTENSION}");
            match state.store.read(&gzip_key).await {
                Ok(Some(blob)) => {
                    let mut response = (StatusCode::OK, blob.into_body()).into_response();
                    response.headers_mut().insert(
                        header::CONTENT_ENCODING,
                        "gzip"
                            .parse()
                            .unwrap_or_else(|_| header::HeaderValue::from_static("gzip")),
                    );
                    response
                }
                Ok(None) => {
                    body_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error\n")
                }
                Err(error) => storage_error_response(&error),
            }
        }
        Err(error) => storage_error_response(&error),
    }
}

fn slash_clean_join(base: &str, rel: &str) -> String {
    let joined = if base.is_empty() {
        rel.to_owned()
    } else {
        format!("{base}/{rel}")
    };
    let cleaned = clean_relative(&joined);
    let parts: Vec<String> = cleaned
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::ParentDir => None,
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}
