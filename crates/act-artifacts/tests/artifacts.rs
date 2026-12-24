//! Artifact server integration tests covering the v3 routes and v4 API.

mod support;

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use act_artifacts::{
    ArtifactServer, ArtifactServerConfig, V4_ROUTE_BASE, create_signed_authorization_token,
    listen_address, new_auth_key,
};
use support::{request, request_host, url_path};

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

fn token(key: &[u8], run: i64) -> String {
    create_signed_authorization_token(key, run, run, run, now_unix())
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

async fn start_server(base: &Path, key: Vec<u8>) -> (ArtifactServer, std::net::SocketAddr, String) {
    let server = ArtifactServer::start(ArtifactServerConfig {
        path: base.to_path_buf(),
        addr: "127.0.0.1".to_owned(),
        port: "0".to_owned(),
        auth_key: key.clone(),
        app_url: None,
        storage: Default::default(),
    })
    .await
    .expect("start artifact server");
    let addr = server.local_addr();
    (server, addr, bearer(&token(&key, 1)))
}

fn fnv32a(name: &str) -> i64 {
    let mut hash: u32 = 2_166_136_261;
    for byte in name.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    i64::from(hash)
}

#[tokio::test]
async fn new_auth_key_is_random_and_listen_address_matches_go() {
    let a = new_auth_key().expect("key");
    let b = new_auth_key().expect("key");
    assert_eq!(a.len(), 32);
    assert_ne!(a, b);

    let outbound = act_core::net::outbound_ip()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let cases = [
        ("linux", "host", false, false, "ignored", "127.0.0.1"),
        ("linux", "", false, false, "ignored", "127.0.0.1"),
        ("linux", "bridge", false, false, "", outbound.as_str()),
        ("linux", "host", true, false, "", outbound.as_str()),
        ("darwin", "host", false, false, "", outbound.as_str()),
        ("windows", "host", false, false, "", outbound.as_str()),
        ("linux", "host", false, true, "10.1.2.3", "10.1.2.3"),
        ("linux", "bridge", false, true, "127.0.0.1", "127.0.0.1"),
    ];
    for (goos, network, services, set, requested, want) in cases {
        assert_eq!(
            listen_address(goos, network, services, requested, set),
            want,
            "{goos}/{network}/{services}/{set}"
        );
    }
}

#[tokio::test]
async fn server_rejects_requests_without_valid_runtime_token() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    std::fs::create_dir_all(base.join("1").join("art")).expect("mkdir");
    std::fs::write(base.join("1/art/secret.txt"), "secret").expect("write");
    let key = new_auth_key().expect("key");
    let (server, addr, valid_bearer) = start_server(&base, key.clone()).await;
    let empty_key = create_signed_authorization_token(&[], 1, 1, 1, now_unix());
    let other_key = create_signed_authorization_token(b"some other key", 1, 1, 1, now_unix());

    let routes = [
        ("POST", "/_apis/pipelines/workflows/1/artifacts", ""),
        ("PATCH", "/_apis/pipelines/workflows/1/artifacts", ""),
        ("GET", "/_apis/pipelines/workflows/1/artifacts", ""),
        ("PUT", "/upload/1?itemPath=art/new.txt", "data"),
        ("GET", "/download/1?itemPath=art", ""),
        ("GET", "/artifact/1/art/secret.txt", ""),
        (
            "POST",
            &format!("{V4_ROUTE_BASE}/CreateArtifact"),
            r#"{"workflowRunBackendId":"1","workflowJobRunBackendId":"1","name":"x","version":4}"#,
        ),
        (
            "POST",
            &format!("{V4_ROUTE_BASE}/FinalizeArtifact"),
            r#"{"workflowRunBackendId":"1","workflowJobRunBackendId":"1","name":"x"}"#,
        ),
        (
            "POST",
            &format!("{V4_ROUTE_BASE}/ListArtifacts"),
            r#"{"workflowRunBackendId":"1","workflowJobRunBackendId":"1"}"#,
        ),
        (
            "POST",
            &format!("{V4_ROUTE_BASE}/GetSignedArtifactURL"),
            r#"{"workflowRunBackendId":"1","workflowJobRunBackendId":"1","name":"art"}"#,
        ),
        (
            "POST",
            &format!("{V4_ROUTE_BASE}/DeleteArtifact"),
            r#"{"workflowRunBackendId":"1","workflowJobRunBackendId":"1","name":"art"}"#,
        ),
    ];
    let tokens = [
        ("no token", String::new()),
        ("empty key token", format!("Bearer {empty_key}")),
        ("other key token", format!("Bearer {other_key}")),
        ("garbage token", "Bearer not-a-jwt".to_owned()),
    ];
    for (method, path, body) in routes {
        for (name, header) in &tokens {
            let headers: Vec<(&str, &str)> = if header.is_empty() {
                Vec::new()
            } else {
                vec![("Authorization", header.as_str())]
            };
            let response = request(addr, method, path, &headers, body.as_bytes()).await;
            assert_eq!(response.status, 401, "{method} {path} {name}");
        }
    }
    assert!(!base.join("1/art/new.txt").exists());
    assert_eq!(
        std::fs::read_to_string(base.join("1/art/secret.txt")).expect("secret"),
        "secret"
    );
    // Valid bearer still works.
    let response = request(
        addr,
        "GET",
        "/_apis/pipelines/workflows/1/artifacts",
        &[("Authorization", valid_bearer.as_str())],
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn server_rejects_empty_auth_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let server = ArtifactServer::start(ArtifactServerConfig {
        path: base,
        addr: "127.0.0.1".to_owned(),
        port: "0".to_owned(),
        auth_key: Vec::new(),
        app_url: None,
        storage: Default::default(),
    })
    .await
    .expect("start");
    let addr = server.local_addr();
    let signed = token(&[], 1);
    let response = request(
        addr,
        "GET",
        "/_apis/pipelines/workflows/1/artifacts",
        &[("Authorization", &format!("Bearer {signed}"))],
        b"",
    )
    .await;
    assert_eq!(response.status, 401);
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn v3_upload_download_flow_with_runtime_token() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let key = new_auth_key().expect("key");
    let (server, addr, bearer_value) = start_server(&base, key).await;
    let auth = [("Authorization", bearer_value.as_str())];

    let response = request(
        addr,
        "PUT",
        "/upload/1?itemPath=art/file.txt",
        &auth,
        b"hello",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["message"], "success");

    let response = request_host(
        addr,
        "localhost",
        "POST",
        "/_apis/pipelines/workflows/1/artifacts",
        &auth,
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(
        response.json()["fileContainerResourceUrl"],
        "http://localhost/upload/1"
    );

    let response = request(
        addr,
        "GET",
        "/_apis/pipelines/workflows/1/artifacts",
        &auth,
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    let list = response.json();
    assert_eq!(list["count"], 1);
    assert_eq!(list["value"][0]["name"], "art");

    let response = request_host(
        addr,
        "localhost",
        "GET",
        "/download/1?itemPath=art",
        &auth,
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    let items = response.json();
    assert_eq!(items["value"].as_array().unwrap().len(), 1);
    assert_eq!(items["value"][0]["path"], "art/file.txt");
    assert_eq!(items["value"][0]["itemType"], "file");
    assert_eq!(
        items["value"][0]["contentLocation"],
        "http://localhost/artifact/1/art/file.txt"
    );

    let location = items["value"][0]["contentLocation"].as_str().unwrap();
    let response = request(addr, "GET", &url_path(location), &auth, b"").await;
    assert_eq!(response.status, 200);
    assert_eq!(response.text(), "hello");

    // PATCH finalize upload.
    let response = request(
        addr,
        "PATCH",
        "/_apis/pipelines/workflows/1/artifacts",
        &auth,
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["message"], "success");
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn download_listing_relative_paths_match_go() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    std::fs::create_dir_all(base.join("1/some")).expect("mkdir");
    std::fs::write(base.join("1/some/file"), "content").expect("write");
    let key = new_auth_key().expect("key");
    let (server, addr, bearer_value) = start_server(&base, key).await;
    let auth = [("Authorization", bearer_value.as_str())];

    let response = request_host(
        addr,
        "localhost",
        "GET",
        "/download/1?itemPath=some/file",
        &auth,
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    let items = response.json();
    assert_eq!(items["value"][0]["path"], "some/file");
    assert_eq!(
        items["value"][0]["contentLocation"],
        "http://localhost/artifact/1/some/file/."
    );

    let response = request_host(
        addr,
        "localhost",
        "GET",
        "/download/1?itemPath=some",
        &auth,
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    let items = response.json();
    assert_eq!(items["value"][0]["path"], "some/file");
    assert_eq!(
        items["value"][0]["contentLocation"],
        "http://localhost/artifact/1/some/file"
    );
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn server_rejects_other_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    std::fs::create_dir_all(base.join("2/art")).expect("mkdir");
    std::fs::write(base.join("2/art/secret.txt"), "other").expect("write");
    let key = new_auth_key().expect("key");
    let (server, addr, bearer_value) = start_server(&base, key).await;
    let auth = [("Authorization", bearer_value.as_str())];

    for (method, path) in [
        ("GET", "/_apis/pipelines/workflows/2/artifacts"),
        ("PUT", "/upload/2?itemPath=art/new.txt"),
        ("GET", "/download/2?itemPath=art"),
        ("GET", "/artifact/2/art/secret.txt"),
    ] {
        let response = request(addr, method, path, &auth, b"data").await;
        assert_eq!(response.status, 403, "{method} {path}");
        assert!(!response.text().contains("other"));
    }
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/CreateArtifact"),
        &auth,
        br#"{"workflowRunBackendId":"2","workflowJobRunBackendId":"2","name":"x","version":4}"#,
    )
    .await;
    assert_eq!(response.status, 403);
    assert!(!base.join("2/x").exists());
    assert!(!base.join("2/art/new.txt").exists());
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn v4_signed_url_flow_and_tampering() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let key = new_auth_key().expect("key");
    let server = ArtifactServer::start(ArtifactServerConfig {
        path: base.clone(),
        addr: "127.0.0.1".to_owned(),
        port: "0".to_owned(),
        auth_key: key.clone(),
        app_url: None,
        storage: Default::default(),
    })
    .await
    .expect("start");
    let addr = server.local_addr();
    let bearer_value = bearer(&token(&key, 7));
    let auth = [("Authorization", bearer_value.as_str())];

    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/CreateArtifact"),
        &auth,
        br#"{"workflowRunBackendId":"7","workflowJobRunBackendId":"7","name":"art","version":4}"#,
    )
    .await;
    assert_eq!(response.status, 200);
    let created = response.json();
    assert_eq!(created["ok"], true);
    let upload_url = created["signedUploadUrl"].as_str().unwrap().to_owned();
    assert!(upload_url.contains("/UploadArtifact?sig="));

    let response = request(
        addr,
        "PUT",
        &format!("{}&comp=block", url_path(&upload_url)),
        &[],
        b"zipdata",
    )
    .await;
    assert_eq!(response.status, 201);

    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/GetSignedArtifactURL"),
        &auth,
        br#"{"workflow_run_backend_id":"7","workflow_job_run_backend_id":"7","name":"art"}"#,
    )
    .await;
    assert_eq!(response.status, 200);
    let signed = response.json();
    let download_url = signed["signedUrl"].as_str().unwrap().to_owned();

    let response = request(addr, "GET", &url_path(&download_url), &[], b"").await;
    assert_eq!(response.status, 200);
    assert_eq!(response.text(), "zipdata");

    // Tampered field in the signed URL is rejected.
    let tampered = download_url.replace("artifactName=art", "artifactName=other");
    let response = request(addr, "GET", &url_path(&tampered), &[], b"").await;
    assert_eq!(response.status, 401);
    let tampered = download_url.replace("taskID=7", "taskID=8");
    let response = request(addr, "GET", &url_path(&tampered), &[], b"").await;
    assert_eq!(response.status, 401);

    // Wrong signing key is rejected and creates no file.
    let expires = "2099-01-01 00:00:00 +0000 UTC";
    let forged = format!(
        "http://{addr}{V4_ROUTE_BASE}/UploadArtifact?sig=AAAA&expires=not-a-date&artifactName=forged&taskID=7&comp=block"
    );
    let response = request(addr, "PUT", &url_path(&forged), &[], b"payload").await;
    assert_eq!(response.status, 401);
    assert!(!base.join("7/forged/forged.zip").exists());
    let _ = expires;

    // Missing artifact download returns 404.
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/GetSignedArtifactURL"),
        &auth,
        br#"{"workflowRunBackendId":"7","name":"missing"}"#,
    )
    .await;
    assert_eq!(response.status, 200);
    let missing_url = response.json()["signedUrl"].as_str().unwrap().to_owned();
    let response = request(addr, "GET", &url_path(&missing_url), &[], b"").await;
    assert_eq!(response.status, 404);
    assert!(response.body.is_empty());

    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn v4_create_finalize_list_delete_flow() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let key = new_auth_key().expect("key");
    let server = ArtifactServer::start(ArtifactServerConfig {
        path: base.clone(),
        addr: "127.0.0.1".to_owned(),
        port: "0".to_owned(),
        auth_key: key.clone(),
        app_url: None,
        storage: Default::default(),
    })
    .await
    .expect("start");
    let addr = server.local_addr();
    let bearer_value = bearer(&token(&key, 7));
    let auth = [("Authorization", bearer_value.as_str())];

    let create = |name: &str| {
        format!(
            r#"{{"workflowRunBackendId":"7","workflowJobRunBackendId":"7","name":"{name}","version":4}}"#
        )
    };
    for name in ["art", "other"] {
        let response = request(
            addr,
            "POST",
            &format!("{V4_ROUTE_BASE}/CreateArtifact"),
            &auth,
            create(name).as_bytes(),
        )
        .await;
        assert_eq!(response.status, 200);
        let upload_url = response.json()["signedUploadUrl"]
            .as_str()
            .unwrap()
            .to_owned();
        let part = url_path(&upload_url);
        let response = request(addr, "PUT", &format!("{part}&comp=block"), &[], b"zip").await;
        assert_eq!(response.status, 201);
        let response = request(addr, "PUT", &format!("{part}&comp=appendBlock"), &[], b"!").await;
        assert_eq!(response.status, 201);
        let response = request(addr, "PUT", &format!("{part}&comp=blocklist"), &[], b"").await;
        assert_eq!(response.status, 201);
        let response = request(addr, "PUT", &format!("{part}&comp=other"), &[], b"").await;
        assert_eq!(response.status, 200);
    }

    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/FinalizeArtifact"),
        &auth,
        br#"{"workflow_run_backend_id":"7","name":"art","size":"3","hash":"sha256:abc"}"#,
    )
    .await;
    assert_eq!(response.status, 200);
    let finalized = response.json();
    assert_eq!(finalized["ok"], true);
    assert_eq!(
        finalized["artifactId"],
        fnv32a("art").to_string(),
        "int64 fields are JSON strings"
    );

    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/ListArtifacts"),
        &auth,
        br#"{"workflow_run_backend_id":"7","workflow_job_run_backend_id":"7"}"#,
    )
    .await;
    assert_eq!(response.status, 200);
    let listed = response.json();
    let artifacts = listed["artifacts"].as_array().expect("artifacts");
    assert_eq!(artifacts.len(), 2);
    let art = artifacts.iter().find(|item| item["name"] == "art").unwrap();
    assert_eq!(art["workflowRunBackendId"], "7");
    assert_eq!(art["workflowJobRunBackendId"], "7");
    assert_eq!(art["databaseId"], fnv32a("art").to_string());
    assert!(
        art.get("size").is_none() || art["size"].is_string(),
        "size is omitted at zero or encoded as a JSON string"
    );
    let created_at = art["createdAt"].as_str().expect("timestamp");
    chrono::DateTime::parse_from_rfc3339(created_at).expect("rfc3339");

    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/ListArtifacts"),
        &auth,
        br#"{"workflowRunBackendId":"7","nameFilter":"art"}"#,
    )
    .await;
    let filtered = response.json();
    assert_eq!(filtered["artifacts"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["artifacts"][0]["name"], "art");

    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/ListArtifacts"),
        &auth,
        format!(
            r#"{{"workflowRunBackendId":"7","idFilter":"{}"}}"#,
            fnv32a("other")
        )
        .as_bytes(),
    )
    .await;
    let filtered = response.json();
    assert_eq!(filtered["artifacts"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["artifacts"][0]["name"], "other");

    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/ListArtifacts"),
        &auth,
        br#"{"workflowRunBackendId":"7","nameFilter":"nope"}"#,
    )
    .await;
    let empty = response.json();
    assert!(empty.get("artifacts").is_none(), "empty repeated omitted");

    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/DeleteArtifact"),
        &auth,
        br#"{"workflowRunBackendId":"7","name":"art"}"#,
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["ok"], true);
    assert_eq!(response.json()["artifactId"], fnv32a("art").to_string());
    assert!(!base.join("7/art").exists());

    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/ListArtifacts"),
        &auth,
        br#"{"workflowRunBackendId":"7"}"#,
    )
    .await;
    let listed = response.json();
    assert_eq!(listed["artifacts"].as_array().unwrap().len(), 1);
    assert_eq!(listed["artifacts"][0]["name"], "other");
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn v4_request_validation_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let key = new_auth_key().expect("key");
    let (server, addr, bearer_value) = start_server(&base, key).await;
    let auth = [("Authorization", bearer_value.as_str())];

    // Unknown JSON field -> 500 like protojson.Unmarshal error.
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/CreateArtifact"),
        &auth,
        br#"{"workflowRunBackendId":"1","name":"x","unknownField":1}"#,
    )
    .await;
    assert_eq!(response.status, 500);
    assert!(response.body.is_empty());

    // Malformed JSON with valid token -> 500.
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/FinalizeArtifact"),
        &auth,
        b"not json",
    )
    .await;
    assert_eq!(response.status, 500);

    // A non-numeric run id does not match the token run id: rejected by the
    // authorization middleware with 403.
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/ListArtifacts"),
        &auth,
        br#"{"workflowRunBackendId":"abc"}"#,
    )
    .await;
    assert_eq!(response.status, 403);

    // Missing workflowRunBackendId passes the middleware then fails ParseInt.
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/ListArtifacts"),
        &auth,
        br#"{"workflowJobRunBackendId":"1"}"#,
    )
    .await;
    assert_eq!(response.status, 400);

    // Invalid artifact names -> 400 for create/get/delete.
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/CreateArtifact"),
        &auth,
        br#"{"workflowRunBackendId":"1","name":"../x"}"#,
    )
    .await;
    assert_eq!(response.status, 400);
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/DeleteArtifact"),
        &auth,
        br#"{"workflowRunBackendId":"1","name":"../x"}"#,
    )
    .await;
    assert_eq!(response.status, 400);

    // Missing run directory on list -> 500 empty body.
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/ListArtifacts"),
        &auth,
        br#"{"workflowRunBackendId":"1"}"#,
    )
    .await;
    assert_eq!(response.status, 500);
    assert!(response.body.is_empty());
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn reject_traversal_and_base_run_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    std::fs::create_dir_all(base.join("1/art")).expect("mkdir");
    std::fs::write(base.join("1/art/file"), "one").expect("write");
    std::fs::create_dir_all(base.join("2/other")).expect("mkdir");
    std::fs::write(base.join("2/other/file"), "two").expect("write");
    let key = new_auth_key().expect("key");
    let (server, addr, bearer_value) = start_server(&base, key).await;
    let auth = [("Authorization", bearer_value.as_str())];

    for (method, path) in [
        ("GET", "/_apis/pipelines/workflows/./artifacts"),
        ("POST", "/_apis/pipelines/workflows/./artifacts"),
        ("GET", "/_apis/pipelines/workflows/../artifacts"),
        ("PUT", "/upload/."),
        ("PUT", "/upload/..?itemPath=injected/file"),
        ("GET", "/download/."),
        ("GET", "/download/.."),
    ] {
        let response = request(addr, method, path, &auth, b"x").await;
        assert_eq!(response.status, 400, "{method} {path}");
    }

    for (method, path) in [
        ("PUT", "/upload/1?itemPath=../../2/other/file"),
        ("PUT", "/upload/1?itemPath=../2/other/file"),
        ("GET", "/download/1?itemPath=.."),
        ("GET", "/download/1?itemPath=../2/other"),
        ("GET", "/artifact/1/../../2/other/file"),
        ("GET", "/artifact/1/../2/other/file"),
    ] {
        let response = request(addr, method, path, &auth, b"x").await;
        assert_eq!(response.status, 400, "{method} {path}");
        assert!(!response.text().contains("two"));
    }
    assert!(!base.join("injected").exists());
    assert_eq!(
        std::fs::read_to_string(base.join("2/other/file")).expect("file"),
        "two"
    );
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/DeleteArtifact"),
        &auth,
        br#"{"workflowRunBackendId":"1","name":"../2"}"#,
    )
    .await;
    assert_eq!(response.status, 400);
    assert!(base.join("2/other/file").exists());
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn gzip_upload_sets_extension_and_content_encoding() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let key = new_auth_key().expect("key");
    let (server, addr, bearer_value) = start_server(&base, key).await;
    let auth = [("Authorization", bearer_value.as_str())];

    let gzip_bytes = [0x1f, 0x8b, 0x08, 0x00, 0xde, 0xad];
    let response = request(
        addr,
        "PUT",
        "/upload/1?itemPath=art/data.txt",
        &[
            ("Authorization", bearer_value.as_str()),
            ("Content-Encoding", "gzip"),
        ],
        &gzip_bytes,
    )
    .await;
    assert_eq!(response.status, 200);
    assert!(base.join("1/art/data.txt.gz__").exists());

    let response = request_host(
        addr,
        "localhost",
        "GET",
        "/download/1?itemPath=art",
        &auth,
        b"",
    )
    .await;
    let items = response.json();
    assert_eq!(items["value"][0]["path"], "art/data.txt");
    assert_eq!(
        items["value"][0]["contentLocation"],
        "http://localhost/artifact/1/art/data.txt"
    );

    let response = request(addr, "GET", "/artifact/1/art/data.txt", &auth, b"").await;
    assert_eq!(response.status, 200);
    assert_eq!(response.header("content-encoding"), Some("gzip"));
    assert_eq!(response.body, gzip_bytes);

    let response = request(addr, "GET", "/artifact/1/art/data.txt.gz__", &auth, b"").await;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, gzip_bytes);
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn upload_content_range_appends() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let key = new_auth_key().expect("key");
    let (server, addr, bearer_value) = start_server(&base, key).await;
    let auth = [("Authorization", bearer_value.as_str())];

    let response = request(
        addr,
        "PUT",
        "/upload/1?itemPath=art/log.txt",
        &auth,
        b"hello",
    )
    .await;
    assert_eq!(response.status, 200);
    let response = request(
        addr,
        "PUT",
        "/upload/1?itemPath=art/log.txt",
        &[
            ("Authorization", bearer_value.as_str()),
            ("Content-Range", "bytes 5-9/*"),
        ],
        b"world",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(
        std::fs::read_to_string(base.join("1/art/log.txt")).expect("log"),
        "helloworld"
    );

    // A range starting at byte 0 truncates the file and overwrites it.
    let response = request(
        addr,
        "PUT",
        "/upload/1?itemPath=art/log.txt",
        &[
            ("Authorization", bearer_value.as_str()),
            ("Content-Range", "bytes 0-1/*"),
        ],
        b"hi",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(
        std::fs::read_to_string(base.join("1/art/log.txt")).expect("log"),
        "hi"
    );
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn symlink_escape_is_rejected_inside_artifact_root() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(base.join("1")).expect("mkdir");
    std::fs::create_dir_all(&outside).expect("mkdir");
    std::fs::write(outside.join("secret"), "s").expect("write");
    if symlink_dir(&outside, &base.join("1/link")).is_err() {
        // Windows without symlink privileges: the WSL gate covers this case.
        return;
    }
    let key = new_auth_key().expect("key");
    let (server, addr, bearer_value) = start_server(&base, key).await;
    let auth = [("Authorization", bearer_value.as_str())];

    let response = request(addr, "GET", "/artifact/1/link/secret", &auth, b"").await;
    assert_ne!(response.status, 200);
    assert!(!response.text().contains("secret"));

    let response = request(addr, "PUT", "/upload/1?itemPath=link/evil", &auth, b"x").await;
    assert!(response.status >= 400);
    assert!(!outside.join("evil").exists());

    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/DeleteArtifact"),
        &auth,
        br#"{"workflowRunBackendId":"1","name":"link"}"#,
    )
    .await;
    assert_eq!(response.status, 200);
    assert!(outside.join("secret").exists());
    server.shutdown().await.expect("shutdown");
}

fn symlink_dir(original: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(original, link)
    }
    #[cfg(not(windows))]
    {
        std::os::unix::fs::symlink(original, link)
    }
}

#[tokio::test]
async fn artifact_server_shutdown_stops_listener() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let key = new_auth_key().expect("key");
    let server = ArtifactServer::start(ArtifactServerConfig {
        path: base,
        addr: "127.0.0.1".to_owned(),
        port: "0".to_owned(),
        auth_key: key,
        app_url: None,
        storage: Default::default(),
    })
    .await
    .expect("start");
    let addr = server.local_addr();
    assert_ne!(addr.port(), 0);
    server.shutdown().await.expect("shutdown");
    assert!(
        support::try_request_host(addr, "127.0.0.1", "GET", "/", &[], b"")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn v4_app_url_overrides_signed_url_host() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let key = new_auth_key().expect("key");
    let server = ArtifactServer::start(ArtifactServerConfig {
        path: base,
        addr: "127.0.0.1".to_owned(),
        port: "0".to_owned(),
        auth_key: key.clone(),
        app_url: Some("10.0.0.5:34567/".to_owned()),
        storage: Default::default(),
    })
    .await
    .expect("start");
    let addr = server.local_addr();
    let bearer_value = bearer(&token(&key, 1));
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/CreateArtifact"),
        &[("Authorization", bearer_value.as_str())],
        br#"{"workflowRunBackendId":"1","name":"art"}"#,
    )
    .await;
    assert_eq!(response.status, 200);
    let url = response.json()["signedUploadUrl"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(url.starts_with("http://10.0.0.5:34567/"), "{url}");
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn empty_run_directory_lists_null_value() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    std::fs::create_dir_all(base.join("1")).expect("mkdir");
    let key = new_auth_key().expect("key");
    let (server, addr, bearer_value) = start_server(&base, key).await;
    let response = request(
        addr,
        "GET",
        "/_apis/pipelines/workflows/1/artifacts",
        &[("Authorization", bearer_value.as_str())],
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    let body = response.json();
    assert_eq!(body["count"], 0);
    assert!(body["value"].is_null());
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn v4_block_list_orders_blocks_and_reports_blob_size() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().join("artifacts");
    let key = new_auth_key().expect("key");
    let server = ArtifactServer::start(ArtifactServerConfig {
        path: base.clone(),
        addr: "127.0.0.1".to_owned(),
        port: "0".to_owned(),
        auth_key: key.clone(),
        app_url: None,
        storage: Default::default(),
    })
    .await
    .expect("start");
    let addr = server.local_addr();
    let bearer_value = bearer(&token(&key, 7));
    let auth = [("Authorization", bearer_value.as_str())];
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/CreateArtifact"),
        &auth,
        br#"{"workflowRunBackendId":"7","name":"ordered","version":4}"#,
    )
    .await;
    assert_eq!(response.status, 200);
    let upload_url = response.json()["signedUploadUrl"]
        .as_str()
        .unwrap()
        .to_owned();
    let part = url_path(&upload_url);
    // Upload blocks out of order and commit in blocklist order.
    let response = request(
        addr,
        "PUT",
        &format!("{part}&comp=block&blockid=b"),
        &[],
        b"BB",
    )
    .await;
    assert_eq!(response.status, 201);
    let response = request(
        addr,
        "PUT",
        &format!("{part}&comp=block&blockid=a"),
        &[],
        b"AAAA",
    )
    .await;
    assert_eq!(response.status, 201);
    let response = request(
        addr,
        "PUT",
        &format!("{part}&comp=blocklist"),
        &[],
        b"<BlockList><Latest>a</Latest><Latest>b</Latest></BlockList>",
    )
    .await;
    assert_eq!(response.status, 201);
    assert_eq!(
        std::fs::read(base.join("7/ordered/ordered.zip")).expect("artifact"),
        b"AAAABB"
    );
    let response = request(
        addr,
        "POST",
        &format!("{V4_ROUTE_BASE}/ListArtifacts"),
        &auth,
        br#"{"workflowRunBackendId":"7"}"#,
    )
    .await;
    let listed = response.json();
    let artifacts = listed["artifacts"].as_array().expect("artifacts");
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0]["size"], "6");
    server.shutdown().await.expect("shutdown");
}
