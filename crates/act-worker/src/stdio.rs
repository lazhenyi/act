//! SSH-friendly stdio transport for one job attempt.
//!
//! The scheduler starts `act-worker --stdio` over SSH, sends one
//! [`act_protocol::StdioMessage::Lease`] frame on stdin, and receives log
//! frames followed by one completion frame on stdout. Secrets and the job
//! payload therefore stay inside the encrypted SSH channel.
use crate::WorkerOptions;
use crate::execute::{LogOutput, run_lease_with_output};
use crate::sink::{SharedWriter, write_stdio_message};
use act_container::ContainerRuntime;
use act_protocol::{JobLease, StdioMessage};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// Errors returned by the stdio worker transport.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StdioError {
    /// Reading or writing the stdio channel failed.
    #[error("stdio transport I/O error: {0}")]
    Io(String),
    /// The first frame was not a valid lease assignment.
    #[error("stdio protocol error: {0}")]
    Protocol(String),
}

/// Runs one job from stdin/stdout without a scheduler HTTP connection.
///
/// # Errors
///
/// Returns [`StdioError`] when the first frame is missing/invalid or the
/// output channel cannot be written.
pub async fn run_stdio(
    options: &WorkerOptions,
    runtime: Option<Arc<dyn ContainerRuntime>>,
) -> Result<(), StdioError> {
    run_stdio_with_io(options, runtime, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Runs the stdio protocol against arbitrary reader/writer halves.
///
/// # Errors
///
/// Returns [`StdioError`] when the lease frame is missing/invalid or output
/// frame writes fail.
pub async fn run_stdio_with_io<R, W>(
    options: &WorkerOptions,
    runtime: Option<Arc<dyn ContainerRuntime>>,
    reader: R,
    writer: W,
) -> Result<(), StdioError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    let read = reader
        .read_line(&mut line)
        .await
        .map_err(|error| StdioError::Io(format!("read lease frame: {error}")))?;
    if read == 0 {
        return Err(StdioError::Protocol(
            "stdin closed before lease frame".to_owned(),
        ));
    }
    let message = StdioMessage::from_line(&line)
        .map_err(|error| StdioError::Protocol(format!("decode lease frame: {error}")))?;
    let lease: JobLease = match message {
        StdioMessage::Lease { lease } => *lease,
        other => {
            return Err(StdioError::Protocol(format!(
                "expected lease frame, got {other:?}"
            )));
        }
    };
    line.clear();
    let writer: SharedWriter = Arc::new(Mutex::new(Box::new(writer)));
    write_stdio_message(
        &writer,
        &StdioMessage::Hello {
            protocol_version: act_protocol::PROTOCOL_VERSION,
            worker_id: format!("stdio-{}", lease.job.job_key),
        },
    )
    .await
    .map_err(|error| StdioError::Io(format!("write hello frame: {error}")))?;

    let cancellation = CancellationToken::new();
    let job = run_lease_with_output(
        options,
        runtime,
        &lease,
        cancellation.clone(),
        LogOutput::Stdio {
            writer: writer.clone(),
        },
    );
    tokio::pin!(job);
    let mut stdin_open = true;
    let completion = loop {
        tokio::select! {
            completion = &mut job => break completion,
            read = reader.read_line(&mut line), if stdin_open => {
                match read {
                    Ok(0) => {
                        stdin_open = false;
                        cancellation.cancel();
                    }
                    Ok(_) => {
                        if let Ok(StdioMessage::Cancel) = StdioMessage::from_line(&line) {
                            cancellation.cancel();
                        }
                        line.clear();
                    }
                    Err(_) => {
                        stdin_open = false;
                        cancellation.cancel();
                    }
                }
            }
        }
    };
    write_stdio_message(
        &writer,
        &StdioMessage::Completion {
            completion: Box::new(completion),
        },
    )
    .await
    .map_err(|error| StdioError::Io(format!("write completion frame: {error}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_empty_lease_input() {
        let options = WorkerOptions::new("", "", "stdio-test");
        let (mut client, server) = tokio::io::duplex(1024);
        use tokio::io::AsyncWriteExt;
        client.write_all(b"").await.expect("write");
        drop(client);
        let error = run_stdio_with_io(&options, None, server, tokio::io::sink())
            .await
            .expect_err("empty input must fail");
        assert!(matches!(error, StdioError::Protocol(_)));
    }

    #[tokio::test]
    async fn runs_job_over_stdio_and_emits_completion() {
        use act_protocol::{
            JobLease, JobResultKind, JobSpec, PROTOCOL_VERSION, RunOptions, WorkspaceSpec,
        };
        use tokio::io::AsyncWriteExt;
        let workspace = tempfile::tempdir().expect("workspace");
        let worker_root = tempfile::tempdir().expect("worker root");
        let mut options = WorkerOptions::new("", "", "stdio-test");
        options.workspace_root = worker_root.path().to_path_buf();
        options.action_cache_dir = worker_root.path().join("action-cache");
        options.platforms.insert(
            "linux".to_owned(),
            act_core::config::host_platform::HOST_PLATFORM_IMAGE.to_owned(),
        );
        let workflow_source = if cfg!(windows) {
            "on: push\njobs:\n  test:\n    runs-on: linux\n    steps:\n      - shell: cmd\n        run: echo stdio-ok\n"
        } else {
            "on: push\njobs:\n  test:\n    runs-on: linux\n    steps:\n      - shell: sh\n        run: echo stdio-ok\n"
        };
        let lease = JobLease {
            protocol_version: PROTOCOL_VERSION,
            lease_id: "lease-stdio-1".to_owned(),
            attempt: 1,
            lease_expires_unix_ms: 0,
            renew_after_ms: 1000,
            job: JobSpec {
                protocol_version: PROTOCOL_VERSION,
                run_id: "run-1".to_owned(),
                job_key: "job-1".to_owned(),
                job_id: "test".to_owned(),
                job_name: "test".to_owned(),
                workflow_file: ".github/workflows/ci.yml".to_owned(),
                workflow_source: workflow_source.to_owned(),
                event_name: "push".to_owned(),
                event_json: "{}".to_owned(),
                options: RunOptions {
                    workspace: Some(WorkspaceSpec::LocalPath {
                        path: workspace.path().to_string_lossy().into_owned(),
                    }),
                    ..RunOptions::default()
                },
                runtime: None,
                completed_jobs: Default::default(),
                labels: vec!["linux".to_owned()],
                timeout_ms: None,
            },
        };
        let (mut client, server) = tokio::io::duplex(1024 * 1024);
        let line = StdioMessage::Lease {
            lease: Box::new(lease),
        }
        .to_line()
        .expect("encode lease");
        client
            .write_all(line.as_bytes())
            .await
            .expect("write lease");
        let (reader, writer) = tokio::io::split(server);
        run_stdio_with_io(&options, None, reader, writer)
            .await
            .expect("stdio job");
        let reader = BufReader::new(client);
        let mut lines = reader.lines();
        let mut saw_hello = false;
        let mut saw_completion = false;
        let mut log_text = String::new();
        while let Some(line) = lines.next_line().await.expect("read frame") {
            match StdioMessage::from_line(&line).expect("decode frame") {
                StdioMessage::Hello { .. } => saw_hello = true,
                StdioMessage::Log { record } => log_text.push_str(&record.message),
                StdioMessage::Completion { completion } => {
                    assert_eq!(
                        completion.result,
                        JobResultKind::Success,
                        "message: {:?}, logs: {log_text}",
                        completion.message
                    );
                    saw_completion = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_hello);
        assert!(saw_completion);
        assert!(log_text.contains("stdio-ok"), "logs were {log_text:?}");
    }

    #[tokio::test]
    async fn cancel_frame_stops_running_job_promptly() {
        use act_protocol::{
            JobLease, JobResultKind, JobSpec, PROTOCOL_VERSION, RunOptions, WorkspaceSpec,
        };
        use tokio::io::AsyncWriteExt;
        let workspace = tempfile::tempdir().expect("workspace");
        let worker_root = tempfile::tempdir().expect("worker root");
        let mut options = WorkerOptions::new("", "", "stdio-cancel-test");
        options.workspace_root = worker_root.path().to_path_buf();
        options.action_cache_dir = worker_root.path().join("action-cache");
        options.platforms.insert(
            "linux".to_owned(),
            act_core::config::host_platform::HOST_PLATFORM_IMAGE.to_owned(),
        );
        let workflow_source = if cfg!(windows) {
            "on: push\njobs:\n  test:\n    runs-on: linux\n    steps:\n      - shell: cmd\n        run: ping -n 20 127.0.0.1 >nul\n"
        } else {
            "on: push\njobs:\n  test:\n    runs-on: linux\n    steps:\n      - shell: sh\n        run: sleep 20\n"
        };
        let lease = JobLease {
            protocol_version: PROTOCOL_VERSION,
            lease_id: "lease-stdio-cancel".to_owned(),
            attempt: 1,
            lease_expires_unix_ms: 0,
            renew_after_ms: 1000,
            job: JobSpec {
                protocol_version: PROTOCOL_VERSION,
                run_id: "run-cancel".to_owned(),
                job_key: "job-cancel".to_owned(),
                job_id: "test".to_owned(),
                job_name: "test".to_owned(),
                workflow_file: ".github/workflows/ci.yml".to_owned(),
                workflow_source: workflow_source.to_owned(),
                event_name: "push".to_owned(),
                event_json: "{}".to_owned(),
                options: RunOptions {
                    workspace: Some(WorkspaceSpec::LocalPath {
                        path: workspace.path().to_string_lossy().into_owned(),
                    }),
                    ..RunOptions::default()
                },
                runtime: None,
                completed_jobs: Default::default(),
                labels: vec!["linux".to_owned()],
                timeout_ms: None,
            },
        };
        let (client, server) = tokio::io::duplex(1024 * 1024);
        let (client_read, mut client_write) = tokio::io::split(client);
        let (reader, writer) = tokio::io::split(server);
        let worker =
            tokio::spawn(async move { run_stdio_with_io(&options, None, reader, writer).await });
        let lease_line = StdioMessage::Lease {
            lease: Box::new(lease),
        }
        .to_line()
        .expect("encode lease");
        client_write
            .write_all(lease_line.as_bytes())
            .await
            .expect("write lease");
        client_write.flush().await.expect("flush lease");
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        client_write
            .write_all(
                StdioMessage::Cancel
                    .to_line()
                    .expect("encode cancel")
                    .as_bytes(),
            )
            .await
            .expect("write cancel");
        client_write.flush().await.expect("flush cancel");
        tokio::time::timeout(std::time::Duration::from_secs(5), worker)
            .await
            .expect("worker must react to cancel promptly")
            .expect("join worker")
            .expect("worker result");
        let reader = BufReader::new(client_read);
        let mut lines = reader.lines();
        let mut saw_cancelled = false;
        while let Some(line) = lines.next_line().await.expect("read frame") {
            if let StdioMessage::Completion { completion } =
                StdioMessage::from_line(&line).expect("decode frame")
            {
                assert_eq!(completion.result, JobResultKind::Cancelled);
                saw_cancelled = true;
                break;
            }
        }
        assert!(saw_cancelled, "missing cancelled completion frame");
    }
}
