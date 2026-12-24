//! Artifact v4 JSON API (Twirp-style RPC and signed upload/download URLs).
//!
//! Requests accept both the lowerCamelCase protobuf JSON names and the
//! original snake_case field names, reject unknown fields, and treat `null` as
//! the field default. Responses use
//! lowerCamelCase names, encode 64-bit integers as decimal strings, omit
//! default values, and emit timestamps as RFC 3339 UTC.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::{DateTime, Local, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::{Map, Value};

use super::*;

// --- Protobuf JSON requests (field numbers documented beside each name) ---

#[derive(Debug, Default)]
struct CreateArtifactRequest {
    /// Field 1: `workflow_run_backend_id`.
    workflow_run_backend_id: String,
    /// Field 3: `name`.
    name: String,
}

#[derive(Debug, Default)]
struct FinalizeArtifactRequest {
    /// Field 1: `workflow_run_backend_id`.
    workflow_run_backend_id: String,
    /// Field 3: `name`.
    name: String,
}

#[derive(Debug, Default)]
struct ListArtifactsRequest {
    /// Field 1: `workflow_run_backend_id`.
    workflow_run_backend_id: String,
    /// Field 2: `workflow_job_run_backend_id`.
    workflow_job_run_backend_id: String,
    /// Field 3: `name_filter` (`google.protobuf.StringValue`).
    name_filter: Option<String>,
    /// Field 4: `id_filter` (`google.protobuf.Int64Value`).
    id_filter: Option<i64>,
}

#[derive(Debug, Default)]
struct GetSignedArtifactUrlRequest {
    /// Field 1: `workflow_run_backend_id`.
    workflow_run_backend_id: String,
    /// Field 3: `name`.
    name: String,
}

#[derive(Debug, Default)]
struct DeleteArtifactRequest {
    /// Field 1: `workflow_run_backend_id`.
    workflow_run_backend_id: String,
    /// Field 3: `name`.
    name: String,
}

// --- Protobuf JSON responses ---

#[derive(Serialize)]
struct CreateArtifactResponse {
    #[serde(skip_serializing_if = "is_false")]
    ok: bool,
    #[serde(rename = "signedUploadUrl", skip_serializing_if = "String::is_empty")]
    signed_upload_url: String,
}

#[derive(Serialize)]
struct FinalizeArtifactResponse {
    #[serde(skip_serializing_if = "is_false")]
    ok: bool,
    #[serde(
        rename = "artifactId",
        serialize_with = "serialize_i64_string",
        skip_serializing_if = "is_zero"
    )]
    artifact_id: i64,
}

#[derive(Serialize)]
struct ListArtifactsResponse {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    artifacts: Vec<MonolithArtifact>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MonolithArtifact {
    #[serde(skip_serializing_if = "String::is_empty")]
    workflow_run_backend_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    workflow_job_run_backend_id: String,
    #[serde(
        serialize_with = "serialize_i64_string",
        skip_serializing_if = "is_zero"
    )]
    database_id: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    name: String,
    #[serde(
        serialize_with = "serialize_i64_string",
        skip_serializing_if = "is_zero"
    )]
    size: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    created_at: String,
}

#[derive(Serialize)]
struct GetSignedArtifactUrlResponse {
    #[serde(rename = "signedUrl", skip_serializing_if = "String::is_empty")]
    signed_url: String,
}

#[derive(Serialize)]
struct DeleteArtifactResponse {
    #[serde(skip_serializing_if = "is_false")]
    ok: bool,
    #[serde(
        rename = "artifactId",
        serialize_with = "serialize_i64_string",
        skip_serializing_if = "is_zero"
    )]
    artifact_id: i64,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

fn serialize_i64_string<S: serde::Serializer>(
    value: &i64,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&value.to_string())
}

// --- JSON field parsing ---

type ParseResult<T> = Result<T, ()>;

fn parse_object(bytes: &[u8]) -> ParseResult<Map<String, Value>> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(());
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ())?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(()),
    }
}

fn json_string(value: &Value) -> ParseResult<String> {
    match value {
        Value::Null => Ok(String::new()),
        Value::String(text) => Ok(text.clone()),
        _ => Err(()),
    }
}

fn json_int64(value: &Value) -> ParseResult<i64> {
    match value {
        Value::Null => Ok(0),
        Value::String(text) => text.parse::<i64>().map_err(|_| ()),
        Value::Number(number) => number.as_i64().ok_or(()),
        _ => Err(()),
    }
}

fn json_wrapper_string(value: &Value) -> ParseResult<Option<String>> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text.clone())),
        _ => Err(()),
    }
}

fn json_wrapper_int64(value: &Value) -> ParseResult<Option<i64>> {
    match value {
        Value::Null => Ok(None),
        _ => json_int64(value).map(Some),
    }
}

fn json_timestamp(value: &Value) -> ParseResult<()> {
    match value {
        Value::Null => Ok(()),
        Value::String(text) => {
            DateTime::parse_from_rfc3339(text).map_err(|_| ())?;
            Ok(())
        }
        _ => Err(()),
    }
}

fn parse_create_request(bytes: &[u8]) -> ParseResult<CreateArtifactRequest> {
    let object = parse_object(bytes)?;
    let mut request = CreateArtifactRequest::default();
    for (key, value) in &object {
        match key.as_str() {
            "workflowRunBackendId" | "workflow_run_backend_id" => {
                request.workflow_run_backend_id = json_string(value)?;
            }
            "workflowJobRunBackendId" | "workflow_job_run_backend_id" => {
                json_string(value)?;
            }
            "name" => request.name = json_string(value)?,
            "expiresAt" | "expires_at" => json_timestamp(value)?,
            "version" => {
                let version = json_int64(value)?;
                if !(i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&version) {
                    return Err(());
                }
            }
            _ => return Err(()),
        }
    }
    Ok(request)
}

fn parse_finalize_request(bytes: &[u8]) -> ParseResult<FinalizeArtifactRequest> {
    let object = parse_object(bytes)?;
    let mut request = FinalizeArtifactRequest::default();
    for (key, value) in &object {
        match key.as_str() {
            "workflowRunBackendId" | "workflow_run_backend_id" => {
                request.workflow_run_backend_id = json_string(value)?;
            }
            "workflowJobRunBackendId" | "workflow_job_run_backend_id" => {
                json_string(value)?;
            }
            "name" => request.name = json_string(value)?,
            "size" => {
                json_int64(value)?;
            }
            "hash" => {
                json_wrapper_string(value)?;
            }
            _ => return Err(()),
        }
    }
    Ok(request)
}

fn parse_list_request(bytes: &[u8]) -> ParseResult<ListArtifactsRequest> {
    let object = parse_object(bytes)?;
    let mut request = ListArtifactsRequest::default();
    for (key, value) in &object {
        match key.as_str() {
            "workflowRunBackendId" | "workflow_run_backend_id" => {
                request.workflow_run_backend_id = json_string(value)?;
            }
            "workflowJobRunBackendId" | "workflow_job_run_backend_id" => {
                request.workflow_job_run_backend_id = json_string(value)?;
            }
            "nameFilter" | "name_filter" => {
                request.name_filter = json_wrapper_string(value)?;
            }
            "idFilter" | "id_filter" => request.id_filter = json_wrapper_int64(value)?,
            _ => return Err(()),
        }
    }
    Ok(request)
}

fn parse_signed_url_request(bytes: &[u8]) -> ParseResult<GetSignedArtifactUrlRequest> {
    let object = parse_object(bytes)?;
    let mut request = GetSignedArtifactUrlRequest::default();
    for (key, value) in &object {
        match key.as_str() {
            "workflowRunBackendId" | "workflow_run_backend_id" => {
                request.workflow_run_backend_id = json_string(value)?;
            }
            "workflowJobRunBackendId" | "workflow_job_run_backend_id" => {
                json_string(value)?;
            }
            "name" => request.name = json_string(value)?,
            _ => return Err(()),
        }
    }
    Ok(request)
}

fn parse_delete_request(bytes: &[u8]) -> ParseResult<DeleteArtifactRequest> {
    let object = parse_object(bytes)?;
    let mut request = DeleteArtifactRequest::default();
    for (key, value) in &object {
        match key.as_str() {
            "workflowRunBackendId" | "workflow_run_backend_id" => {
                request.workflow_run_backend_id = json_string(value)?;
            }
            "workflowJobRunBackendId" | "workflow_job_run_backend_id" => {
                json_string(value)?;
            }
            "name" => request.name = json_string(value)?,
            _ => return Err(()),
        }
    }
    Ok(request)
}

async fn read_body(body: Body) -> ParseResult<Vec<u8>> {
    axum::body::to_bytes(body, MAX_REQUEST_BODY)
        .await
        .map(|bytes| bytes.to_vec())
        .map_err(|_| ())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

fn block_stage_key(artifact_key: &str, block_id: &str) -> String {
    let encoded: String = block_id
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{artifact_key}.blocks/{encoded}")
}

fn parse_block_list(body: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(body);
    let mut ids = Vec::new();
    for tag in ["Latest", "Uncommitted", "Committed"] {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        let mut rest = text.as_ref();
        while let Some(start) = rest.find(&open) {
            let after = &rest[start + open.len()..];
            let Some(end) = after.find(&close) else {
                break;
            };
            let value = after[..end].trim();
            if !value.is_empty() {
                ids.push(percent_decode_xml(value));
            }
            rest = &after[end + close.len()..];
        }
    }
    ids
}

fn percent_decode_xml(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn validate_run_id_v4(raw: &str) -> Option<i64> {
    raw.parse::<i64>().ok()
}

/// FNV-1a 32-bit hash of an artifact name, exposed as `i64`.
pub(crate) fn artifact_name_to_id(name: &str) -> i64 {
    let mut hash: u32 = 2_166_136_261;
    for byte in name.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    i64::from(hash)
}

fn verify_signature(
    state: &ArtifactState,
    uri: &Uri,
    endpoint: &str,
) -> Result<(i64, String), Response> {
    let pairs = parse_query(uri.query().unwrap_or(""));
    let raw_task_id = query_get(&pairs, "taskID");
    let signature = query_get(&pairs, "sig");
    let expires = query_get(&pairs, "expires");
    let artifact_name = query_get(&pairs, "artifactName");
    let task_id = raw_task_id.parse::<i64>().unwrap_or(0);
    let decoded = base64_url_decode(&signature);
    let expected = state.build_signature(endpoint, &expires, &artifact_name, task_id);
    if !decoded
        .as_deref()
        .is_some_and(|signature| constant_time_eq(signature, &expected))
    {
        return Err(empty_status(StatusCode::UNAUTHORIZED));
    }
    let now_utc = Utc::now();
    let parsed = parse_go_expiry(&expires);
    let valid = parsed.is_some_and(|timestamp| {
        let lifetime = chrono::Duration::seconds(SIGNED_URL_LIFETIME_SECONDS + 60);
        timestamp >= now_utc && timestamp <= now_utc + lifetime
    });
    if !valid {
        return Err(empty_status(StatusCode::UNAUTHORIZED));
    }
    Ok((task_id, artifact_name))
}

fn build_artifact_url(
    state: &ArtifactState,
    host: &str,
    endpoint: &str,
    artifact_name: &str,
    task_id: i64,
) -> String {
    let expires =
        format_go_expiry(Local::now() + chrono::Duration::seconds(SIGNED_URL_LIFETIME_SECONDS));
    let signature = state.build_signature(endpoint, &expires, artifact_name, task_id);
    format!(
        "http://{host}{V4_ROUTE_BASE}/{endpoint}?sig={}&expires={}&artifactName={}&taskID={task_id}",
        base64_url_encode(&signature),
        query_escape(&expires),
        query_escape(artifact_name),
    )
}

/// `POST CreateArtifact`
pub(super) async fn create_artifact(
    State(state): State<Arc<ArtifactState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(bytes) = read_body(body).await else {
        return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let Ok(request) = parse_create_request(&bytes) else {
        return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let Some(run_id) = validate_run_id_v4(&request.workflow_run_backend_id) else {
        return empty_status(StatusCode::BAD_REQUEST);
    };
    let Some(relative) = artifact_relative_path(run_id, &request.name) else {
        return empty_status(StatusCode::BAD_REQUEST);
    };
    if let Err(error) = state.store.write(&relative, Bytes::new()).await {
        return storage_error_response(&error);
    }
    let signed_upload_url = if state.direct_v4_upload() {
        match state
            .store
            .presign_put(
                &relative,
                Duration::from_secs(SIGNED_URL_LIFETIME_SECONDS as u64),
            )
            .await
        {
            Ok(Some(url)) => url,
            Ok(None) => {
                let Some(host) = resolve_signed_url_host(&state, &headers) else {
                    return empty_status(StatusCode::BAD_REQUEST);
                };
                build_artifact_url(&state, &host, "UploadArtifact", &request.name, run_id)
            }
            Err(error) => return storage_error_response(&error),
        }
    } else {
        let Some(host) = resolve_signed_url_host(&state, &headers) else {
            return empty_status(StatusCode::BAD_REQUEST);
        };
        build_artifact_url(&state, &host, "UploadArtifact", &request.name, run_id)
    };
    v4_json_response(CreateArtifactResponse {
        ok: true,
        signed_upload_url,
    })
}

/// `PUT UploadArtifact` (signed URL; no bearer token)
pub(super) async fn upload_artifact(
    State(state): State<Arc<ArtifactState>>,
    uri: Uri,
    body: Body,
) -> Response {
    let (task_id, artifact_name) = match verify_signature(&state, &uri, "UploadArtifact") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(relative) = artifact_relative_path(task_id, &artifact_name) else {
        return empty_status(StatusCode::BAD_REQUEST);
    };
    let comp = uri_query_get(&uri, "comp");
    let block_id = uri_query_get(&uri, "blockid");
    match comp.as_str() {
        "block" | "appendBlock" => {
            let Ok(bytes) = read_body(body).await else {
                return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
            };
            let result = if block_id.is_empty() {
                state.store.append(&relative, Bytes::from(bytes)).await
            } else {
                let stage = block_stage_key(&relative, &block_id);
                state.store.write(&stage, Bytes::from(bytes)).await
            };
            if let Err(error) = result {
                return storage_error_response(&error);
            }
            empty_status(StatusCode::CREATED)
        }
        "blocklist" => {
            let Ok(bytes) = read_body(body).await else {
                return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
            };
            let mut parts = Vec::new();
            for id in parse_block_list(&bytes) {
                let stage = block_stage_key(&relative, &id);
                if state.store.exists(&stage).await.unwrap_or(false) {
                    parts.push(stage);
                }
            }
            if !parts.is_empty()
                && let Err(error) = state.store.compose(&relative, &parts).await
            {
                return storage_error_response(&error);
            }
            let _ = state.store.delete(&format!("{relative}.blocks")).await;
            empty_status(StatusCode::CREATED)
        }
        _ => empty_status(StatusCode::OK),
    }
}

/// `POST FinalizeArtifact`
pub(super) async fn finalize_artifact(
    State(_state): State<Arc<ArtifactState>>,
    body: Body,
) -> Response {
    let Ok(bytes) = read_body(body).await else {
        return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let Ok(request) = parse_finalize_request(&bytes) else {
        return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    if validate_run_id_v4(&request.workflow_run_backend_id).is_none() {
        return empty_status(StatusCode::BAD_REQUEST);
    }
    v4_json_response(FinalizeArtifactResponse {
        ok: true,
        artifact_id: artifact_name_to_id(&request.name),
    })
}

/// `POST ListArtifacts`
pub(super) async fn list_artifacts(
    State(state): State<Arc<ArtifactState>>,
    body: Body,
) -> Response {
    let Ok(bytes) = read_body(body).await else {
        return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let Ok(request) = parse_list_request(&bytes) else {
        return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let Some(run_id) = validate_run_id_v4(&request.workflow_run_backend_id) else {
        return empty_status(StatusCode::BAD_REQUEST);
    };
    let run_key = run_id.to_string();
    let keys = match state.store.list_keys(&run_key).await {
        Ok(keys) => keys,
        Err(error) => return storage_error_response(&error),
    };
    if keys.is_empty() {
        match state.store.stat(&run_key).await {
            Ok(Some(_)) => {}
            Ok(None) => return empty_status(StatusCode::INTERNAL_SERVER_ERROR),
            Err(error) => return storage_error_response(&error),
        }
    }
    let prefix = format!("{run_key}/");
    let mut names = BTreeSet::new();
    for key in keys {
        if let Some(rest) = key.strip_prefix(&prefix)
            && let Some((name, _)) = rest.split_once('/')
        {
            names.insert(name.to_owned());
        }
    }
    let mut artifacts = Vec::new();
    for name in names {
        let Some(artifact_key) = artifact_relative_path(run_id, &name) else {
            continue;
        };
        let Some(metadata) = state.store.stat(&artifact_key).await.unwrap_or(None) else {
            continue;
        };
        let id = artifact_name_to_id(&name);
        if let Some(filter) = &request.name_filter
            && filter != &name
        {
            continue;
        }
        if let Some(filter) = request.id_filter
            && filter != id
        {
            continue;
        }
        let size = i64::try_from(metadata.len).unwrap_or(i64::MAX);
        let created_at = metadata
            .modified
            .map(format_timestamp)
            .unwrap_or_else(|| format_timestamp(std::time::SystemTime::now()));
        artifacts.push(MonolithArtifact {
            workflow_run_backend_id: request.workflow_run_backend_id.clone(),
            workflow_job_run_backend_id: request.workflow_job_run_backend_id.clone(),
            database_id: id,
            name,
            size,
            created_at,
        });
    }
    v4_json_response(ListArtifactsResponse { artifacts })
}

fn format_timestamp(time: std::time::SystemTime) -> String {
    let datetime: DateTime<Utc> = time.into();
    datetime.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

/// `POST GetSignedArtifactURL`
pub(super) async fn get_signed_artifact_url(
    State(state): State<Arc<ArtifactState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(bytes) = read_body(body).await else {
        return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let Ok(request) = parse_signed_url_request(&bytes) else {
        return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let Some(run_id) = validate_run_id_v4(&request.workflow_run_backend_id) else {
        return empty_status(StatusCode::BAD_REQUEST);
    };
    if !valid_artifact_name(&request.name) {
        return empty_status(StatusCode::BAD_REQUEST);
    }
    let Some(artifact_key) = artifact_relative_path(run_id, &request.name) else {
        return empty_status(StatusCode::BAD_REQUEST);
    };
    let signed_url = if state.direct_read() {
        match state
            .store
            .presign_get(
                &artifact_key,
                Duration::from_secs(SIGNED_URL_LIFETIME_SECONDS as u64),
            )
            .await
        {
            Ok(Some(url)) => url,
            Ok(None) => {
                let Some(host) = resolve_signed_url_host(&state, &headers) else {
                    return empty_status(StatusCode::BAD_REQUEST);
                };
                build_artifact_url(&state, &host, "DownloadArtifact", &request.name, run_id)
            }
            Err(error) => return storage_error_response(&error),
        }
    } else {
        let Some(host) = resolve_signed_url_host(&state, &headers) else {
            return empty_status(StatusCode::BAD_REQUEST);
        };
        build_artifact_url(&state, &host, "DownloadArtifact", &request.name, run_id)
    };
    v4_json_response(GetSignedArtifactUrlResponse { signed_url })
}

/// `GET DownloadArtifact` (signed URL; no bearer token)
pub(super) async fn download_artifact(
    State(state): State<Arc<ArtifactState>>,
    uri: Uri,
) -> Response {
    let (task_id, artifact_name) = match verify_signature(&state, &uri, "DownloadArtifact") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(relative) = artifact_relative_path(task_id, &artifact_name) else {
        return empty_status(StatusCode::BAD_REQUEST);
    };
    match state.store.read(&relative).await {
        Ok(Some(blob)) => (StatusCode::OK, blob.into_body()).into_response(),
        Ok(None) => empty_status(StatusCode::NOT_FOUND),
        Err(error) => storage_error_response(&error),
    }
}

/// `POST DeleteArtifact`
pub(super) async fn delete_artifact(
    State(state): State<Arc<ArtifactState>>,
    body: Body,
) -> Response {
    let Ok(bytes) = read_body(body).await else {
        return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let Ok(request) = parse_delete_request(&bytes) else {
        return empty_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let Some(run_id) = validate_run_id_v4(&request.workflow_run_backend_id) else {
        return empty_status(StatusCode::BAD_REQUEST);
    };
    if !valid_artifact_name(&request.name) {
        return empty_status(StatusCode::BAD_REQUEST);
    }
    let Some(relative) = relative_under(&PathBuf::from(run_id.to_string()), &request.name) else {
        return empty_status(StatusCode::BAD_REQUEST);
    };
    let _ = state.store.delete(&path_to_key(&relative)).await;
    v4_json_response(DeleteArtifactResponse {
        ok: true,
        artifact_id: artifact_name_to_id(&request.name),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state(dir: &std::path::Path) -> ArtifactState {
        let storage = StorageConfig::default();
        ArtifactState {
            store: Store::new(&storage, dir.to_path_buf()).expect("store"),
            storage,
            auth_key: Vec::new(),
            signing_key: vec![0xba, 0xdb, 0xee, 0xf0],
            app_url: Some("localhost".to_owned()),
        }
    }

    fn uri_of(url: &str) -> Uri {
        url.parse::<Uri>().expect("uri")
    }

    #[test]
    fn v4_signature_fields_are_not_interchangeable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = test_state(dir.path());
        let signed = build_artifact_url(&state, "localhost", "DownloadArtifact", "a1", 2);
        let uri = uri_of(&signed);
        assert_eq!(
            verify_signature(&state, &uri, "DownloadArtifact").expect("valid"),
            (2, "a1".to_owned())
        );

        let tampered = signed
            .replace("artifactName=a1", "artifactName=a")
            .replace("taskID=2", "taskID=12");
        let error = verify_signature(&state, &uri_of(&tampered), "DownloadArtifact")
            .expect_err("tampered rejected");
        assert_eq!(error.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn v4_signature_rejects_far_future_and_past_expiry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = test_state(dir.path());
        for delta_hours in [24 * 365, -1] {
            let expires = format_go_expiry(Local::now() + chrono::Duration::hours(delta_hours));
            let signature = state.build_signature("DownloadArtifact", &expires, "a1", 1);
            let target = format!(
                "http://localhost{V4_ROUTE_BASE}/DownloadArtifact?sig={}&expires={}&artifactName=a1&taskID=1",
                base64_url_encode(&signature),
                query_escape(&expires)
            );
            let error = verify_signature(&state, &uri_of(&target), "DownloadArtifact")
                .expect_err("expired rejected");
            assert_eq!(error.status(), StatusCode::UNAUTHORIZED);
        }
    }

    #[test]
    fn artifact_name_to_id_matches_fnv32a() {
        // FNV-1a 32-bit of "art".
        assert_eq!(artifact_name_to_id("art"), 795_810_186);
        assert_eq!(artifact_name_to_id(""), i64::from(2_166_136_261u32));
    }
}
