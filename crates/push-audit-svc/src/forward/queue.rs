//! The queue of one forwarding sink: a bounded buffer that the archive fills without ever
//! waiting, and a task that sends the lines in batches.
//!
//! A full buffer drops the newest line and counts it. A batch that cannot be delivered is
//! tried again with growing pauses; a batch that the sink refuses for good is dropped and
//! counted. Nothing here can slow the drain.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rand::Rng;
use tokio::sync::mpsc::{self, Receiver, Sender};
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::sync::CancellationToken;

use super::metrics::LaneStats;

/// The lines a sink may hold back. More are dropped.
pub const QUEUE_LINES: usize = 10_000;
/// The most lines in a batch.
const BATCH_LINES: usize = 500;
/// The most bytes in a batch, unless one line is larger.
const BATCH_BYTES: usize = 1 << 20;
/// How long a batch waits for more lines.
const BATCH_WAIT: Duration = Duration::from_secs(2);
/// How long the lines left at shutdown get to be sent.
const FLUSH_LIMIT: Duration = Duration::from_secs(5);
const BACKOFF_FIRST_MS: u64 = 1_000;
const BACKOFF_LAST_MS: u64 = 60_000;

/// What became of a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    /// The sink may accept the batch later: a failure to connect, a timeout or a server error.
    Retry,
    /// The sink refused the batch for good.
    Rejected,
}

/// Sends batches of record lines to one sink.
#[async_trait]
pub trait Transport: Send + Sync {
    async fn deliver(&self, lines: &[Arc<str>]) -> Delivery;
}

/// The entry of one sink: what the archive offers, and the numbers it keeps.
#[derive(Clone)]
pub struct Lane {
    pub(super) name: Arc<str>,
    sender: Sender<Arc<str>>,
    pub(super) stats: Arc<LaneStats>,
}

impl Lane {
    /// Starts the task that sends to `transport` until `shutdown`, then flushes.
    pub fn start(name: &str, transport: Arc<dyn Transport>, shutdown: CancellationToken) -> Lane {
        let (sender, receiver) = mpsc::channel(QUEUE_LINES);
        let stats = Arc::new(LaneStats::default());
        tokio::spawn(run(receiver, transport, stats.clone(), shutdown));
        Lane {
            name: name.into(),
            sender,
            stats,
        }
    }

    /// Queues the lines without waiting. A line that does not fit is dropped and counted.
    pub fn offer(&self, lines: &[Arc<str>]) {
        let dropped = lines
            .iter()
            .filter(|line| self.sender.try_send(Arc::clone(line)).is_err())
            .count();
        if dropped > 0 {
            self.stats.drop_lines(&self.name, dropped as u64);
        }
    }

    /// How many lines wait.
    pub fn queued(&self) -> usize {
        QUEUE_LINES - self.sender.capacity()
    }

    pub fn stats(&self) -> &LaneStats {
        &self.stats
    }
}

/// How long to wait before attempt `attempt` of a batch: a random time that grows from one
/// second to one minute.
pub fn backoff(attempt: u32) -> Duration {
    let ceiling = BACKOFF_FIRST_MS
        .saturating_mul(1 << attempt.min(6))
        .min(BACKOFF_LAST_MS);
    Duration::from_millis(rand::rng().random_range(BACKOFF_FIRST_MS..=ceiling))
}

/// Takes the next batch: the first line, then more until a limit or the wait is over. `None`
/// when `shutdown` came or the queue is closed.
pub async fn next_batch(
    receiver: &mut Receiver<Arc<str>>,
    shutdown: &CancellationToken,
) -> Option<Vec<Arc<str>>> {
    let first = tokio::select! {
        biased;
        () = shutdown.cancelled() => return None,
        line = receiver.recv() => line?,
    };
    let mut bytes = first.len();
    let mut batch = vec![first];
    let deadline = Instant::now() + BATCH_WAIT;
    while batch.len() < BATCH_LINES && bytes < BATCH_BYTES {
        let Ok(Some(line)) = timeout_at(deadline, receiver.recv()).await else {
            break;
        };
        bytes += line.len();
        batch.push(line);
    }
    Some(batch)
}

async fn run(
    mut receiver: Receiver<Arc<str>>,
    transport: Arc<dyn Transport>,
    stats: Arc<LaneStats>,
    shutdown: CancellationToken,
) {
    while let Some(batch) = next_batch(&mut receiver, &shutdown).await {
        deliver(transport.as_ref(), &batch, &stats, &shutdown).await;
    }
    flush(&mut receiver, transport.as_ref(), &stats).await;
}

/// Sends a batch until the sink takes it or refuses it, or `shutdown` comes.
async fn deliver(
    transport: &dyn Transport,
    batch: &[Arc<str>],
    stats: &LaneStats,
    shutdown: &CancellationToken,
) {
    let count = batch.len() as u64;
    let mut attempt = 0;
    loop {
        let answer = tokio::select! {
            biased;
            answer = transport.deliver(batch) => answer,
            () = shutdown.cancelled() => return stats.add_dropped(count),
        };
        match answer {
            Delivery::Sent => return stats.add_sent(count),
            Delivery::Rejected => return stats.add_rejected(count),
            Delivery::Retry => {}
        }
        tokio::select! {
            () = shutdown.cancelled() => return stats.add_dropped(count),
            () = sleep(backoff(attempt)) => attempt += 1,
        }
    }
}

/// Sends what is left once, for at most [`FLUSH_LIMIT`], and counts what stays behind.
async fn flush(receiver: &mut Receiver<Arc<str>>, transport: &dyn Transport, stats: &LaneStats) {
    let sending = async {
        while let Ok(first) = receiver.try_recv() {
            let mut batch = vec![first];
            while batch.len() < BATCH_LINES
                && let Ok(line) = receiver.try_recv()
            {
                batch.push(line);
            }
            let count = batch.len() as u64;
            match transport.deliver(&batch).await {
                Delivery::Sent => stats.add_sent(count),
                Delivery::Rejected => stats.add_rejected(count),
                Delivery::Retry => stats.add_dropped(count),
            }
        }
    };
    let _ = timeout(FLUSH_LIMIT, sending).await;
    receiver.close();
    while receiver.try_recv().is_ok() {
        stats.add_dropped(1);
    }
}

#[cfg(test)]
mod tests;
