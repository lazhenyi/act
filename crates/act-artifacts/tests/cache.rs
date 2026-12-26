//! Cache server integration tests using ephemeral ports and temporary
//! directories.

mod support;

use std::net::SocketAddr;

use act_artifacts::{
    CacheError, CacheServer, CacheServerConfig, StorageConfig, TransferMode, start_cache_server,
};
use support::{request, try_request_host, url_path};

const VERSION: &str = "c19da02a2bd7e77277f1ac29ab45c09b7d46a4ee758284e26bb3045ad11d9d20";

async fn start(dir: &std::path::Path) -> (CacheServer, SocketAddr, String) {
    let server = start_cache_server(CacheServerConfig {
        dir: dir.to_path_buf(),
        custom_external_url: String::new(),
        outbound_ip: "127.0.0.1".to_owned(),
        port: 0,
        storage: Default::default(),
        retention: Default::default(),
    })
    .await
    .expect("start cache server");
    let addr = server.local_addr();
    let token = server
        .external_url()
        .rsplit('/')
        .next()
        .expect("token")
        .to_owned();
    let api = format!("/{token}/_apis/artifactcache");
    (server, addr, api)
}

async fn reserve(addr: SocketAddr, api: &str, key: &str, size: i64) -> u64 {
    let body = serde_json::json!({"key": key, "version": VERSION, "cacheSize": size});
    let response = request(
        addr,
        "POST",
        &format!("{api}/caches"),
        &[("Content-Type", "application/json")],
        body.to_string().as_bytes(),
    )
    .await;
    assert_eq!(response.status, 200);
    let id = response.json()["cacheId"].as_u64().expect("cacheId");
    assert_ne!(id, 0);
    id
}

async fn upload_chunk(addr: SocketAddr, api: &str, id: u64, content: &[u8], range: &str) -> u16 {
    request(
        addr,
        "PATCH",
        &format!("{api}/caches/{id}"),
        &[
            ("Content-Type", "application/octet-stream"),
            ("Content-Range", range),
        ],
        content,
    )
    .await
    .status as u16
}

async fn commit(addr: SocketAddr, api: &str, id: u64) -> u16 {
    request(addr, "POST", &format!("{api}/caches/{id}"), &[], b"")
        .await
        .status as u16
}

async fn upload_cache_normally(addr: SocketAddr, api: &str, key: &str, content: &[u8]) {
    let id = reserve(addr, api, key, content.len() as i64).await;
    assert_eq!(
        upload_chunk(addr, api, id, content, "bytes 0-99/*").await,
        200
    );
    assert_eq!(commit(addr, api, id).await, 200);
    let response = request(
        addr,
        "GET",
        &format!("{api}/cache?keys={key}&version={VERSION}"),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    let hit = response.json();
    assert_eq!(hit["result"], "hit");
    assert_eq!(hit["cacheKey"], key.to_lowercase());
    let location = hit["archiveLocation"].as_str().expect("location");
    let response = request(addr, "GET", &url_path(location), &[], b"").await;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, content);
}

#[tokio::test]
async fn handler_basic_flow_and_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, addr, api) = start(&dir.path().join("cache")).await;

    // get not exist
    let response = request(
        addr,
        "GET",
        &format!("{api}/cache?keys=missing&version={VERSION}"),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.status, 204);

    // bad reserve JSON
    let response = request(addr, "POST", &format!("{api}/caches"), &[], b"invalid json").await;
    assert_eq!(response.status, 400);
    assert!(response.json()["error"].is_string());

    // clean always 200
    let response = request(addr, "POST", &format!("{api}/clean"), &[], b"").await;
    assert_eq!(response.status, 200);

    // reserve and upload
    let content: Vec<u8> = (0..100u8).collect();
    upload_cache_normally(addr, &api, "reserve_and_upload", &content).await;

    // duplicate reserve yields distinct ids
    let first = reserve(addr, &api, "dup", 100).await;
    let second = reserve(addr, &api, "dup", 100).await;
    assert_ne!(first, second);

    // upload with bad id, unreserved id, invalid range
    let response = request(
        addr,
        "PATCH",
        &format!("{api}/caches/invalid_id"),
        &[("Content-Range", "bytes 0-99/*")],
        b"",
    )
    .await;
    assert_eq!(response.status, 400);
    assert_eq!(
        upload_chunk(addr, &api, 1000, b"", "bytes 0-99/*").await,
        400
    );
    let id = reserve(addr, &api, "invalid_range", 100).await;
    assert_eq!(
        upload_chunk(addr, &api, id, &content, "bytes xx-99/*").await,
        400
    );

    // upload after complete is rejected
    let id = reserve(addr, &api, "complete", 100).await;
    assert_eq!(
        upload_chunk(addr, &api, id, &content, "bytes 0-99/*").await,
        200
    );
    assert_eq!(commit(addr, &api, id).await, 200);
    assert_eq!(
        upload_chunk(addr, &api, id, &content, "bytes 0-99/*").await,
        400
    );

    // commit errors
    let response = request(addr, "POST", &format!("{api}/caches/invalid_id"), &[], b"").await;
    assert_eq!(response.status, 400);
    assert_eq!(commit(addr, &api, 9999).await, 400);
    assert_eq!(commit(addr, &api, id).await, 400);

    // commit early: size mismatch is a 500
    let id = reserve(addr, &api, "commit_early", 100).await;
    assert_eq!(
        upload_chunk(addr, &api, id, &content[..50], "bytes 0-59/*").await,
        200
    );
    assert_eq!(commit(addr, &api, id).await, 500);

    // get errors
    let response = request(
        addr,
        "GET",
        &format!("{api}/artifacts/invalid_id"),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.status, 400);
    let response = request(addr, "GET", &format!("{api}/artifacts/9999"), &[], b"").await;
    assert_eq!(response.status, 404);

    // zero size reservation stores -1 and skips size validation on commit
    let id = reserve(addr, &api, "old_actions", 0).await;
    assert_eq!(
        upload_chunk(addr, &api, id, b"abc", "bytes 0-2/*").await,
        200
    );
    assert_eq!(commit(addr, &api, id).await, 200);

    server.close().await.expect("close");
}

#[tokio::test]
async fn find_prefers_exact_keys_case_insensitively() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, addr, api) = start(&dir.path().join("cache")).await;

    let keys = ["multi_a_b_c", "multi_a_b", "multi_a"];
    let contents = [vec![1u8; 100], vec![2u8; 200], vec![3u8; 300]];
    for (key, content) in keys.iter().zip(contents.iter()) {
        upload_cache_normally(addr, &api, key, content).await;
    }
    let wanted = "multi_a_b_x,multi_a_b,multi_a";
    let response = request(
        addr,
        "GET",
        &format!("{api}/cache?keys={wanted}&version={VERSION}"),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    let hit = response.json();
    assert_eq!(hit["result"], "hit");
    assert_eq!(hit["cacheKey"], "multi_a_b");
    let response = request(
        addr,
        "GET",
        &url_path(hit["archiveLocation"].as_str().unwrap()),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.body, contents[1]);

    // Exact key preferred over a newer prefix match.
    let keys = ["exact_a", "exact_a_b_c", "exact_a_b"];
    for (index, key) in keys.iter().enumerate() {
        upload_cache_normally(addr, &api, key, &[index as u8; 10]).await;
    }
    for wanted in [
        "exact_a,exact_a_b",
        "------------------------------------------------------,exact_a,exact_a_b",
    ] {
        let response = request(
            addr,
            "GET",
            &format!("{api}/cache?keys={wanted}&version={VERSION}"),
            &[],
            b"",
        )
        .await;
        assert_eq!(response.status, 200);
        assert_eq!(response.json()["cacheKey"], "exact_a");
    }

    // Case-insensitive keys are stored and matched lowercased.
    upload_cache_normally(addr, &api, "Case_ABC", &[9u8; 100]).await;
    let response = request(
        addr,
        "GET",
        &format!("{api}/cache?keys=case_aBc&version={VERSION}"),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["cacheKey"], "case_abc");
    server.close().await.expect("close");
}

#[tokio::test]
async fn bind_address_close_and_token_prefix() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, addr, api) = start(&dir.path().join("cache")).await;
    assert_eq!(addr.ip().to_string(), "127.0.0.1");
    assert_ne!(server.actual_port(), 0);

    // Requests without the token prefix 404.
    for (method, path) in [
        ("GET", "/_apis/artifactcache/cache?keys=test&version=abc"),
        ("POST", "/_apis/artifactcache/caches"),
    ] {
        let response = request(addr, method, path, &[], b"{}").await;
        assert_eq!(response.status, 404);
    }

    // close stops the listener and is idempotent.
    server.close().await.expect("close");
    assert!(
        try_request_host(addr, "127.0.0.1", "GET", &api, &[], b"")
            .await
            .is_err()
    );
    server.close().await.expect("close again");
    let _ = api;
}

#[tokio::test]
async fn upload_failure_does_not_report_success() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("cache");
    let (mut server, addr, api) = start(&root).await;
    let id = reserve(addr, &api, "upload-failure", 4).await;

    // Replace the blob storage directory with a file so storage writes fail.
    std::fs::remove_dir_all(root.join("cache")).expect("remove cache dir");
    std::fs::write(root.join("cache"), "not a directory").expect("write blocker");

    let response = request(
        addr,
        "PATCH",
        &format!("{api}/caches/{id}"),
        &[("Content-Range", "bytes 0-3/*")],
        b"data",
    )
    .await;
    assert_eq!(response.status, 500);
    let decoded = response.json();
    assert!(decoded["error"].is_string());
    assert_eq!(decoded.as_object().unwrap().len(), 1);
    server.close().await.expect("close");
}

#[tokio::test]
async fn metadata_persists_across_restarts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("cache");
    let (mut server, addr, api) = start(&root).await;
    let content = b"persisted content";
    let id = reserve(addr, &api, "persist_key", content.len() as i64).await;
    assert_eq!(
        upload_chunk(addr, &api, id, content, "bytes 0-99/*").await,
        200
    );
    assert_eq!(commit(addr, &api, id).await, 200);
    server.close().await.expect("close");

    let (mut restarted, addr2, api2) = start(&root).await;
    let response = request(
        addr2,
        "GET",
        &format!("{api2}/cache?keys=persist_key&version={VERSION}"),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    let hit = response.json();
    assert_eq!(hit["result"], "hit");
    let response = request(
        addr2,
        "GET",
        &url_path(hit["archiveLocation"].as_str().unwrap()),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, content);

    // Sequential ids continue after restart.
    let next_id = reserve(addr2, &api2, "new_key", 1).await;
    assert!(next_id > id);
    restarted.close().await.expect("close");
}

#[tokio::test]
async fn concurrent_chunks_and_overlapping_offsets() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, addr, api) = start(&dir.path().join("cache")).await;
    let id = reserve(addr, &api, "concurrent", 11).await;

    let first = upload_chunk(addr, &api, id, b"hello ", "bytes 0-5/*");
    let second = upload_chunk(addr, &api, id, b"world", "bytes 6-10/*");
    let (first_status, second_status) = tokio::join!(first, second);
    assert_eq!(first_status, 200);
    assert_eq!(second_status, 200);
    assert_eq!(commit(addr, &api, id).await, 200);
    let response = request(
        addr,
        "GET",
        &format!("{api}/cache?keys=concurrent&version={VERSION}"),
        &[],
        b"",
    )
    .await;
    let hit = response.json();
    let response = request(
        addr,
        "GET",
        &url_path(hit["archiveLocation"].as_str().unwrap()),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.text(), "hello world");

    // Re-uploading the same offset truncates the staged chunk.
    let id = reserve(addr, &api, "overwrite", 5).await;
    assert_eq!(
        upload_chunk(addr, &api, id, b"aaaaa", "bytes 0-4/*").await,
        200
    );
    assert_eq!(
        upload_chunk(addr, &api, id, b"bbbbb", "bytes 0-4/*").await,
        200
    );
    assert_eq!(commit(addr, &api, id).await, 200);
    let response = request(
        addr,
        "GET",
        &format!("{api}/cache?keys=overwrite&version={VERSION}"),
        &[],
        b"",
    )
    .await;
    let hit = response.json();
    let response = request(
        addr,
        "GET",
        &url_path(hit["archiveLocation"].as_str().unwrap()),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.text(), "bbbbb");
    server.close().await.expect("close");
}

#[tokio::test]
async fn range_download_matches_serve_content_basics() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, addr, api) = start(&dir.path().join("cache")).await;
    let content = b"0123456789";
    upload_cache_normally(addr, &api, "range_key", content).await;
    let response = request(
        addr,
        "GET",
        &format!("{api}/cache?keys=range_key&version={VERSION}"),
        &[],
        b"",
    )
    .await;
    let location = response.json()["archiveLocation"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = url_path(&location);
    let response = request(addr, "GET", &path, &[("Range", "bytes=2-5")], b"").await;
    assert_eq!(response.status, 206);
    assert_eq!(response.header("content-range"), Some("bytes 2-5/10"));
    assert_eq!(response.text(), "2345");
    let response = request(addr, "GET", &path, &[("Range", "bytes=20-30")], b"").await;
    assert_eq!(response.status, 416);
    assert_eq!(response.header("content-range"), Some("bytes */10"));
    server.close().await.expect("close");
}

async fn cache_download_path(addr: SocketAddr, api: &str, key: &str) -> String {
    let response = request(
        addr,
        "GET",
        &format!("{api}/cache?keys={key}&version={VERSION}"),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    let location = response.json()["archiveLocation"]
        .as_str()
        .expect("archiveLocation")
        .to_owned();
    url_path(&location)
}

#[tokio::test]
async fn download_conditional_headers_and_precedence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, addr, api) = start(&dir.path().join("cache")).await;
    let content = b"conditional cache body";
    upload_cache_normally(addr, &api, "conditional_key", content).await;
    let path = cache_download_path(addr, &api, "conditional_key").await;

    let response = request(addr, "GET", &path, &[], b"").await;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, content);
    assert_eq!(response.header("accept-ranges"), Some("bytes"));
    assert_eq!(
        response.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert!(
        response
            .header("content-disposition")
            .is_some_and(|value| value.starts_with("attachment; filename=\"cache-"))
    );
    assert_eq!(
        response.header("content-length"),
        Some(content.len().to_string().as_str())
    );
    let etag = response.header("etag").expect("etag").to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");
    let last_modified = response
        .header("last-modified")
        .expect("last-modified")
        .to_owned();

    // If-None-Match matches strongly, weakly, or with `*`.
    for candidate in [etag.as_str(), "*"] {
        let response = request(addr, "GET", &path, &[("If-None-Match", candidate)], b"").await;
        assert_eq!(response.status, 304, "candidate {candidate}");
        assert!(response.body.is_empty());
        assert_eq!(response.header("etag"), Some(etag.as_str()));
        assert_eq!(
            response.header("last-modified"),
            Some(last_modified.as_str())
        );
    }
    let weak = format!("W/{etag}");
    let response = request(addr, "GET", &path, &[("If-None-Match", &weak)], b"").await;
    assert_eq!(response.status, 304);

    // If-None-Match takes precedence over If-Modified-Since.
    let response = request(
        addr,
        "GET",
        &path,
        &[
            ("If-None-Match", "\"different\""),
            ("If-Modified-Since", &last_modified),
        ],
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, content);

    // If-Modified-Since matches when the blob was not modified after it.
    let response = request(
        addr,
        "GET",
        &path,
        &[("If-Modified-Since", &last_modified)],
        b"",
    )
    .await;
    assert_eq!(response.status, 304);
    assert!(response.body.is_empty());
    let response = request(
        addr,
        "GET",
        &path,
        &[("If-Modified-Since", "Thu, 01 Jan 1970 00:00:00 GMT")],
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, content);
    server.close().await.expect("close");
}

#[tokio::test]
async fn download_if_range_and_multipart_ranges() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, addr, api) = start(&dir.path().join("cache")).await;
    let content = b"0123456789";
    upload_cache_normally(addr, &api, "multipart_range_key", content).await;
    let path = cache_download_path(addr, &api, "multipart_range_key").await;

    let full = request(addr, "GET", &path, &[], b"").await;
    let etag = full.header("etag").expect("etag").to_owned();
    let last_modified = full
        .header("last-modified")
        .expect("last-modified")
        .to_owned();

    // Multi-range response is multipart/byteranges with deterministic boundary.
    let response = request(addr, "GET", &path, &[("Range", "bytes=0-1,4-5,9-9")], b"").await;
    assert_eq!(response.status, 206);
    let content_type = response.header("content-type").expect("content-type");
    let boundary = content_type
        .strip_prefix("multipart/byteranges; boundary=")
        .expect("multipart content type");
    assert!(!boundary.is_empty());
    let expected = format!(
        "--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Range: bytes 0-1/10\r\n\r\n01\r\n--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Range: bytes 4-5/10\r\n\r\n45\r\n--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Range: bytes 9-9/10\r\n\r\n9\r\n--{boundary}--\r\n"
    );
    assert_eq!(response.text(), expected);
    assert!(response.header("content-range").is_none());
    assert_eq!(
        response.header("content-length"),
        Some(expected.len().to_string().as_str())
    );

    // Suffix and open-ended ranges stay single-part 206.
    let response = request(addr, "GET", &path, &[("Range", "bytes=-3")], b"").await;
    assert_eq!(response.status, 206);
    assert_eq!(response.header("content-range"), Some("bytes 7-9/10"));
    assert_eq!(response.text(), "789");
    let response = request(addr, "GET", &path, &[("Range", "bytes=7-")], b"").await;
    assert_eq!(response.status, 206);
    assert_eq!(response.header("content-range"), Some("bytes 7-9/10"));
    assert_eq!(response.text(), "789");

    // If-Range with a matching strong ETag or date serves the range.
    let response = request(
        addr,
        "GET",
        &path,
        &[("Range", "bytes=2-3"), ("If-Range", &etag)],
        b"",
    )
    .await;
    assert_eq!(response.status, 206);
    assert_eq!(response.text(), "23");
    let response = request(
        addr,
        "GET",
        &path,
        &[("Range", "bytes=2-3"), ("If-Range", &last_modified)],
        b"",
    )
    .await;
    assert_eq!(response.status, 206);
    assert_eq!(response.text(), "23");

    // Mismatched or weak If-Range validators fall back to the full response.
    for candidate in ["\"stale\"".to_owned(), format!("W/{etag}")] {
        let response = request(
            addr,
            "GET",
            &path,
            &[("Range", "bytes=2-3"), ("If-Range", &candidate)],
            b"",
        )
        .await;
        assert_eq!(response.status, 200, "candidate {candidate}");
        assert_eq!(response.body, content);
        assert!(response.header("content-range").is_none());
    }

    // Unsatisfiable single and multi-range requests return 416.
    for range in ["bytes=20-30", "bytes=20-21,30-31", "bytes=abc"] {
        let response = request(addr, "GET", &path, &[("Range", range)], b"").await;
        assert_eq!(response.status, 416, "range {range}");
        assert_eq!(response.header("content-range"), Some("bytes */10"));
    }
    server.close().await.expect("close");
}

#[tokio::test]
async fn download_head_and_content_sniffing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut server, addr, api) = start(&dir.path().join("cache")).await;
    let cases: [(&str, &[u8], &str, Option<&str>); 5] = [
        (
            "sniff_gzip",
            &[0x1f, 0x8b, 0x08, 0x00, 0x01, 0x02],
            "application/gzip",
            Some(".tar.gz"),
        ),
        (
            "sniff_zip",
            b"PK\x03\x04rest-of-zip",
            "application/zip",
            Some(".zip"),
        ),
        (
            "sniff_json",
            b"  {\"key\":true}",
            "application/json",
            Some(".json"),
        ),
        (
            "sniff_text",
            b"plain text line\n",
            "text/plain; charset=utf-8",
            Some(".txt"),
        ),
        (
            "sniff_binary",
            &[0x00, 0x01, 0x02, 0xff],
            "application/octet-stream",
            None,
        ),
    ];
    for (key, content, expected_type, expected_suffix) in cases {
        upload_cache_normally(addr, &api, key, content).await;
        let path = cache_download_path(addr, &api, key).await;
        let response = request(addr, "GET", &path, &[], b"").await;
        assert_eq!(response.status, 200, "key {key}");
        assert_eq!(
            response.header("content-type"),
            Some(expected_type),
            "key {key}"
        );
        match expected_suffix {
            Some(suffix) => {
                let disposition = response
                    .header("content-disposition")
                    .unwrap_or_else(|| panic!("missing disposition for {key}"));
                assert!(
                    disposition.starts_with("attachment; filename=\"cache-"),
                    "{disposition}"
                );
                assert!(
                    disposition.trim_end_matches('"').ends_with(suffix),
                    "{disposition}"
                );
            }
            None => assert!(response.header("content-disposition").is_none(), "{key}"),
        }
        assert_eq!(response.body, content, "key {key}");

        // HEAD mirrors GET headers without a body.
        let head = request(addr, "HEAD", &path, &[], b"").await;
        assert_eq!(head.status, 200, "key {key}");
        assert!(head.body.is_empty(), "key {key}");
        assert_eq!(head.header("content-type"), Some(expected_type));
        assert_eq!(
            head.header("content-length"),
            Some(content.len().to_string().as_str())
        );
        assert_eq!(head.header("etag"), response.header("etag"), "key {key}");
        assert_eq!(head.header("accept-ranges"), Some("bytes"));
    }

    // HEAD on a range request reports the range headers without a body.
    let head = request(
        addr,
        "HEAD",
        &cache_download_path(addr, &api, "sniff_text").await,
        &[("Range", "bytes=0-4")],
        b"",
    )
    .await;
    assert_eq!(head.status, 206);
    assert!(head.body.is_empty());
    assert_eq!(head.header("content-range"), Some("bytes 0-4/16"));
    assert_eq!(head.header("content-length"), Some("5"));
    server.close().await.expect("close");
}

#[tokio::test]
async fn direct_mode_rejects_backends_without_presigned_downloads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let error = start_cache_server(CacheServerConfig {
        dir: dir.path().to_path_buf(),
        custom_external_url: String::new(),
        outbound_ip: "127.0.0.1".to_owned(),
        port: 0,
        storage: StorageConfig {
            mode: TransferMode::Direct,
            ..StorageConfig::default()
        },
        retention: Default::default(),
    })
    .await
    .expect_err("local backend cannot presign cache downloads");
    assert!(matches!(error, CacheError::Storage(_)), "{error}");
    let message = error.to_string();
    assert!(message.contains("cache downloads"), "{message}");
    assert!(
        message.contains("--cache-server-storage-mode auto or gateway"),
        "{message}"
    );
}

#[tokio::test]
async fn direct_mode_starts_with_presigned_remote_backend() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut options = std::collections::BTreeMap::new();
    for (key, value) in [
        ("bucket", "demo"),
        ("region", "us-east-1"),
        ("endpoint", "http://127.0.0.1:1"),
        ("access_key_id", "access"),
        ("secret_access_key", "secret"),
    ] {
        options.insert(key.to_owned(), value.to_owned());
    }
    let mut server = start_cache_server(CacheServerConfig {
        dir: dir.path().to_path_buf(),
        custom_external_url: String::new(),
        outbound_ip: "127.0.0.1".to_owned(),
        port: 0,
        storage: StorageConfig {
            backend: act_artifacts::StorageBackend::S3,
            prefix: "act/cache".to_owned(),
            mode: TransferMode::Direct,
            options,
        },
        retention: Default::default(),
    })
    .await
    .expect("S3 backend supports presigned reads and backend-mediated uploads");
    let addr = server.local_addr();
    let token = server
        .external_url()
        .rsplit('/')
        .next()
        .expect("token")
        .to_owned();
    let api = format!("/{token}/_apis/artifactcache");
    // Metadata lookup misses do not touch the backend.
    let response = request(
        addr,
        "GET",
        &format!("{api}/cache?keys=missing&version={VERSION}"),
        &[],
        b"",
    )
    .await;
    assert_eq!(response.status, 204);
    server.close().await.expect("close");
}
