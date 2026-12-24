//! Event sink that batches structured runner events and streams them to the
//! scheduler.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use act_core::logging::{EventSink, LogEvent};
use act_core::mask::{mask_json_value, mask_values};
use act_protocol::{LogRecord, StdioMessage};
use act_runner::MaskRegistry;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, mpsc};

use crate::client::SchedulerClient;

/// Shared writer used by the stdio transport for log and completion frames.
pub(crate) type SharedWriter = Arc<Mutex<Box<dyn tokio::io::AsyncWrite + Unpin + Send>>>;

/// Writes one newline-delimited protocol frame to a shared writer.
pub(crate) async fn write_stdio_message(
    writer: &SharedWriter,
    message: &StdioMessage,
) -> std::io::Result<()> {
    let line = message
        .to_line()
        .map_err(|error| std::io::Error::other(format!("encode stdio frame: {error}")))?;
    let mut guard = writer.lock().await;
    guard.write_all(line.as_bytes()).await?;
    guard.flush().await
}

/// Converts one runner event into its wire representation with local masking.
pub(crate) fn to_log_record(
    seq: u64,
    event: &LogEvent,
    secrets: &[String],
    masks: &[String],
) -> LogRecord {
    let mask = |value: &str| mask_values(value, secrets, masks);
    let mut extra = event.extra.clone();
    for value in extra.values_mut() {
        mask_json_value(value, secrets, masks);
    }
    let mut matrix = event.matrix.clone();
    if let Some(matrix) = matrix.as_mut() {
        for value in matrix.values_mut() {
            mask_json_value(value, secrets, masks);
        }
    }
    LogRecord {
        seq,
        timestamp: event.timestamp.to_rfc3339(),
        level: event.level.as_str().to_owned(),
        message: mask(&event.message),
        job: event.job.as_deref().map(mask),
        job_id: event.job_id.as_deref().map(mask),
        step: event.step.as_deref().map(mask),
        step_id: event.step_id.iter().map(|value| mask(value)).collect(),
        stage: event.stage.as_deref().map(mask),
        matrix,
        dryrun: event.dryrun,
        raw_output: event.raw_output,
        extra,
    }
}

/// Synchronous event sink backed by an unbounded channel to the flusher task.
pub(crate) struct RemoteSink {
    sender: mpsc::UnboundedSender<LogRecord>,
    sequence: AtomicU64,
    masks: MaskRegistry,
    secrets: Vec<String>,
}

impl RemoteSink {
    /// Creates a sink and returns the channel receiver for the flusher.
    pub(crate) fn new(
        masks: MaskRegistry,
        secrets: Vec<String>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<LogRecord>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                sender,
                sequence: AtomicU64::new(0),
                masks,
                secrets,
            }),
            receiver,
        )
    }
}

impl EventSink for RemoteSink {
    fn emit(&self, event: &LogEvent) {
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let masks = self.masks.snapshot();
        let _ = self
            .sender
            .send(to_log_record(seq, event, &self.secrets, &masks));
    }
}

/// Background task that batches records and posts them to the scheduler.
pub(crate) struct LogFlusher {
    handle: tokio::task::JoinHandle<()>,
}

impl LogFlusher {
    /// Starts the flusher task for one lease attempt.
    pub(crate) fn spawn(
        mut receiver: mpsc::UnboundedReceiver<LogRecord>,
        client: SchedulerClient,
        worker_token: String,
        lease_id: String,
    ) -> Self {
        let handle = tokio::spawn(async move {
            const MAX_BATCH: usize = 50;
            let mut pending: Vec<LogRecord> = Vec::new();
            let mut ticker = tokio::time::interval(Duration::from_millis(150));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    maybe = receiver.recv() => {
                        match maybe {
                            Some(record) => {
                                pending.push(record);
                                if pending.len() >= MAX_BATCH {
                                    flush_batch(&client, &worker_token, &lease_id, &mut pending).await;
                                }
                            }
                            None => {
                                flush_batch(&client, &worker_token, &lease_id, &mut pending).await;
                                break;
                            }
                        }
                    }
                    _ = ticker.tick() => {
                        if !pending.is_empty() {
                            flush_batch(&client, &worker_token, &lease_id, &mut pending).await;
                        }
                    }
                }
            }
        });
        Self { handle }
    }

    /// Waits until every queued record has been sent or dropped.
    ///
    /// The caller must drop or finish the sink handle before awaiting this, so
    /// the channel closes and the flusher drains.
    pub(crate) async fn finish(self) {
        let _ = self.handle.await;
    }
}

/// Background task that streams log records as stdio protocol frames.
pub(crate) struct StdioFlusher {
    handle: tokio::task::JoinHandle<()>,
}

impl StdioFlusher {
    /// Starts the stdio flusher for one lease attempt.
    pub(crate) fn spawn(
        mut receiver: mpsc::UnboundedReceiver<LogRecord>,
        writer: SharedWriter,
    ) -> Self {
        let handle = tokio::spawn(async move {
            while let Some(record) = receiver.recv().await {
                let message = StdioMessage::Log {
                    record: Box::new(record),
                };
                if write_stdio_message(&writer, &message).await.is_err() {
                    // Keep draining so the runner sink never blocks on a dead
                    // SSH channel; the scheduler notices the closed session.
                    while receiver.recv().await.is_some() {}
                    break;
                }
            }
        });
        Self { handle }
    }

    /// Waits until every queued record has been written or dropped.
    pub(crate) async fn finish(self) {
        let _ = self.handle.await;
    }
}

async fn flush_batch(
    client: &SchedulerClient,
    worker_token: &str,
    lease_id: &str,
    pending: &mut Vec<LogRecord>,
) {
    if pending.is_empty() {
        return;
    }
    let batch = std::mem::take(pending);
    for attempt in 0..3 {
        match client
            .send_logs(worker_token, lease_id, batch.clone())
            .await
        {
            Ok(_) => return,
            Err(error) => {
                if attempt == 2 {
                    eprintln!(
                        "warning: dropping {} log records for {lease_id}: {error}",
                        batch.len()
                    );
                } else {
                    tokio::time::sleep(Duration::from_millis(100 * (attempt + 1))).await;
                }
            }
        }
    }
}
