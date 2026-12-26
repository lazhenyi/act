//! Deterministic local-HTTP coverage for ReplaceGheActionWithGithubCom.
//!
//! The mock git server answers the first unauthenticated request with a Basic
//! challenge and any authenticated request with 404, so tests can assert the
//! rewritten fetch URL and the injected Basic credential without needing a real
//! GitHub or GHES endpoint.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use act_core::logging::{EventSink, LogEvent};
use act_runner::{Config, Runner};
use act_workflow::WorkflowPlanner;
use act_workflow::parse_workflow;

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<LogEvent>>,
}

impl EventSink for RecordingSink {
    fn emit(&self, event: &LogEvent) {
        self.events.lock().expect("lock").push(event.clone());
    }
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    target: String,
    headers: BTreeMap<String, String>,
}

#[derive(Default)]
struct MockGitState {
    requests: Mutex<Vec<RecordedRequest>>,
}

struct MockGitServer {
    addr: SocketAddr,
    state: Arc<MockGitState>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockGitServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock git server");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let addr = listener.local_addr().expect("mock server address");
        let state = Arc::new(MockGitState::default());
        let stop = Arc::new(AtomicBool::new(false));
        let thread_state = Arc::clone(&state);
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => handle_connection(stream, &thread_state),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            state,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.state.requests.lock().expect("lock").clone()
    }
}

impl Drop for MockGitServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(mut stream: TcpStream, state: &MockGitState) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.windows(4).any(|window| window == b"\r\n\r\n") || buffer.len() > 64 * 1024
                {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(_) => return,
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    let mut lines = text.split("\r\n");
    let Some(request_line) = lines.next() else {
        return;
    };
    let mut parts = request_line.split_whitespace();
    let _method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default().to_owned();
    let mut headers = BTreeMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let authenticated = headers.contains_key("authorization");
    state
        .requests
        .lock()
        .expect("lock")
        .push(RecordedRequest { target, headers });
    let response = if authenticated {
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    } else {
        "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"mock\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    };
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = u32::from(chunk.get(1).copied().unwrap_or(0));
        let third = u32::from(chunk.get(2).copied().unwrap_or(0));
        let packed = (first << 16) | (second << 8) | third;
        out.push(TABLE[((packed >> 18) & 63) as usize] as char);
        out.push(TABLE[((packed >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((packed >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(packed & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn plan_for_single_step_action() -> act_workflow::Plan {
    let yaml = r#"
name: replace-ghe
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: org/repo@main
"#;
    let workflow = parse_workflow(yaml, false).expect("valid workflow");
    let planner = WorkflowPlanner::new(vec![workflow]);
    let (plan, error) = planner.plan_event("push");
    assert!(error.is_none(), "planner error: {error:?}");
    plan
}

fn base_config(workdir: &std::path::Path, cache: &std::path::Path) -> Config {
    Config {
        workdir: workdir.to_string_lossy().into_owned(),
        event_name: "push".to_owned(),
        platforms: BTreeMap::from([("ubuntu-latest".to_owned(), "-self-hosted".to_owned())]),
        log_output: true,
        action_cache_dir: cache.to_string_lossy().into_owned(),
        no_cache_server: true,
        process_env: BTreeMap::new(),
        ..Config::default()
    }
}

fn assert_authorization(requests: &[RecordedRequest], expected_token: &str) {
    let expected = format!(
        "Basic {}",
        base64(format!("token:{expected_token}").as_bytes())
    );
    let authorization = requests
        .iter()
        .find_map(|request| request.headers.get("authorization"))
        .unwrap_or_else(|| panic!("no Authorization header in requests: {requests:?}"));
    assert_eq!(authorization, &expected);
    assert!(
        requests
            .iter()
            .filter_map(|request| request.headers.get("authorization"))
            .all(|header| header == &expected),
        "every authenticated request uses the expected token: {requests:?}"
    );
}

fn assert_info_refs_request(requests: &[RecordedRequest], base_url: &str) {
    assert!(!requests.is_empty(), "mock server received no requests");
    let expected_host = base_url.trim_start_matches("http://");
    for request in requests {
        assert_eq!(
            request.target, "/org/repo/info/refs?service=git-upload-pack",
            "unexpected request target: {request:?}"
        );
        assert_eq!(
            request.headers.get("host").map(String::as_str),
            Some(expected_host),
            "unexpected Host header: {request:?}"
        );
    }
}

#[tokio::test]
async fn replacement_rewrites_target_url_and_injects_replacement_token() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workdir = dir.path().join("work");
    let cache = dir.path().join("cache");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let server = MockGitServer::start();
    let mut config = base_config(&workdir, &cache);
    config.github_instance = "https://ghes.invalid".to_owned();
    config.token = "configured-token".to_owned();
    config.replace_ghe_action_with_github_com = vec!["org/repo".to_owned()];
    config.replace_ghe_action_token_with_github_com = "replacement-token".to_owned();
    config.replace_ghe_action_github_com_url = server.base_url();
    let mut plan = plan_for_single_step_action();
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config).expect("runner");
    let error = runner
        .run_plan(&mut plan, sink)
        .await
        .expect_err("mock server returns 404 after authentication");
    let message = error.to_string();
    assert!(
        message.contains(&format!("{}/org/repo", server.base_url())),
        "fetch error should name the rewritten target: {message}"
    );
    assert!(
        !message.contains("ghes.invalid"),
        "replacement must not contact the GHES host: {message}"
    );
    let requests = server.requests();
    assert_info_refs_request(&requests, &server.base_url());
    assert_authorization(&requests, "replacement-token");
    assert!(
        requests.iter().all(|request| {
            request
                .headers
                .get("authorization")
                .is_none_or(|value| !value.contains("configured-token"))
        }),
        "configured token must not be sent to the replacement host: {requests:?}"
    );
}

#[tokio::test]
async fn unreplaced_action_uses_configured_ghes_instance_and_token() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workdir = dir.path().join("work");
    let cache = dir.path().join("cache");
    std::fs::create_dir_all(&workdir).expect("workdir");
    let server = MockGitServer::start();
    let mut config = base_config(&workdir, &cache);
    config.github_instance = server.base_url();
    config.token = "configured-token".to_owned();
    config.replace_ghe_action_with_github_com = vec!["other/repo".to_owned()];
    config.replace_ghe_action_token_with_github_com = "replacement-token".to_owned();
    config.replace_ghe_action_github_com_url = "http://127.0.0.1:9".to_owned();
    let mut plan = plan_for_single_step_action();
    let sink = Arc::new(RecordingSink::default());
    let runner = Runner::new(config).expect("runner");
    let error = runner
        .run_plan(&mut plan, sink)
        .await
        .expect_err("mock server returns 404 after authentication");
    let message = error.to_string();
    assert!(
        message.contains(&format!("{}/org/repo", server.base_url())),
        "unreplaced action should use the configured GHES instance: {message}"
    );
    let requests = server.requests();
    assert_info_refs_request(&requests, &server.base_url());
    assert_authorization(&requests, "configured-token");
}
