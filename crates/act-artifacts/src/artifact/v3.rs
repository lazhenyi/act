//! Artifact v3 upload and download routes.
//!
//! Mirrors `uploads` and `downloads` in `pkg/artifacts/server.go:205-427
//! @9ae6f10`: prepare/finalize upload, blob upload with gzip and range
//! handling, artifact listing, container listing, and file download.

use std::io::Write as _;
use std::path::{Component, Path as FsPath};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde::Serialize;

use super::*;

/// The `.gz__` suffix appended to gzip-encoded uploads.
///
/// Mirrors `gzipExtension` (`pkg/artifacts/server.go:149 @9ae6f10`).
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
/// Mirrors the prepare route in `pkg/artifacts/server.go:206-223 @9ae6f10`.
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
/// Mirrors the upload route in `pkg/artifacts/server.go:225-281 @9ae6f10`.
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
    let content_range = headers
        .get(header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let append = !content_range.is_empty() && !content_range.starts_with("bytes 0-");
    let file = if append {
        state.base.open_appendable(&relative)
    } else {
        state.base.open_writable(&relative)
    }
    .map_err_internal();
    let mut file = match file {
        Ok(file) => file,
        Err(response) => return response,
    };
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return body_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error\n");
        };
        if file.write_all(&chunk).is_err() {
            return body_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error\n");
        }
    }
    if file.flush().is_err() {
        return body_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error\n");
    }
    let body = serde_json::to_string(&ResponseMessage {
        message: "success".to_owned(),
    })
    .unwrap_or_default();
    json_response(StatusCode::OK, body)
}

/// `PATCH /_apis/pipelines/workflows/:runId/artifacts`
///
/// Mirrors the finalize route in `pkg/artifacts/server.go:283-299 @9ae6f10`.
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
/// Mirrors the artifact list route in `pkg/artifacts/server.go:303-336
/// @9ae6f10`.
pub(super) async fn list_artifacts(
    State(state): State<Arc<ArtifactState>>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = reject_run_id(&run_id) {
        return response;
    }
    let entries = match state.base.read_dir_sorted(FsPath::new(&run_id)) {
        Ok(entries) => entries,
        Err(_) => {
            return body_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error\n");
        }
    };
    let host = header_host(&headers);
    let count = entries.len();
    let value = if entries.is_empty() {
        None
    } else {
        Some(
            entries
                .into_iter()
                .map(|(name, _)| NamedFileContainerResourceUrl {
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
/// Mirrors the container list route in `pkg/artifacts/server.go:338-388
/// @9ae6f10`, including the `"."` relative path emitted for a single-file
/// root and the raw `itemPath` prefix in `contentLocation`.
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
    let files = match state.base.walk_files(&relative) {
        Ok(files) => files,
        Err(_) => {
            return body_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error\n");
        }
    };
    let host = header_host(&headers);
    let value = if files.is_empty() {
        None
    } else {
        let mut items = Vec::with_capacity(files.len());
        for file in files {
            let mut rel = path_to_slashes(&file);
            if let Some(stripped) = rel.strip_suffix(GZIP_EXTENSION) {
                rel = stripped.to_owned();
            }
            let item = slash_clean_join(&item_path, &rel);
            items.push(ContainerItem {
                path: item,
                item_type: "file".to_owned(),
                content_location: format!("http://{host}/artifact/{container}/{item_path}/{rel}"),
            });
        }
        Some(items)
    };
    let body = serde_json::to_string(&ContainerItemResponse { value }).unwrap_or_default();
    json_response(StatusCode::OK, body)
}

/// `GET /artifact/*path`
///
/// Mirrors the download route in `pkg/artifacts/server.go:390-426 @9ae6f10`:
/// traversal is rejected before splitting the run id, missing plain files fall
/// back to a `.gz__` sibling with `Content-Encoding: gzip`, and any other
/// open failure is an internal error.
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
    match state.base.open_read(&relative) {
        Ok(file) => file_response(file),
        Err(_) => {
            let gzip_path = append_suffix(&relative, GZIP_EXTENSION);
            match state.base.open_read(&gzip_path) {
                Ok(file) => {
                    let mut response = file_response(file);
                    response.headers_mut().insert(
                        header::CONTENT_ENCODING,
                        "gzip"
                            .parse()
                            .unwrap_or_else(|_| header::HeaderValue::from_static("gzip")),
                    );
                    response
                }
                Err(_) => body_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error\n"),
            }
        }
    }
}

fn path_to_slashes(path: &FsPath) -> String {
    let parts: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::CurDir => Some(".".to_owned()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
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

fn file_response(file: cap_std::fs::File) -> Response {
    let std_file = file.into_std();
    let tokio_file = tokio::fs::File::from_std(std_file);
    let stream = tokio_util::io::ReaderStream::new(tokio_file);
    (StatusCode::OK, Body::from_stream(stream)).into_response()
}

trait MapInternal {
    type Output;
    fn map_err_internal(self) -> Result<Self::Output, Response>;
}

impl<T> MapInternal for std::io::Result<T> {
    type Output = T;
    fn map_err_internal(self) -> Result<T, Response> {
        self.map_err(|_| body_error(StatusCode::INTERNAL_SERVER_ERROR, "internal server error\n"))
    }
}
