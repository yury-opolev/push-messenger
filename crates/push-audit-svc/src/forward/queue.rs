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
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout_at};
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
pub const FLUSH_LIMIT: Duration = Duration::from_secs(5);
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
    /// Starts the task that sends to `transport` until `stop`, then flushes. The task ends at
    /// most [`FLUSH_LIMIT`] after `stop`.
    pub fn start(
        name: &str,
        transport: Arc<dyn Transport>,
        stop: CancellationToken,
    ) -> (Lane, JoinHandle<()>) {
        let (sender, receiver) = mpsc::channel(QUEUE_LINES);
        let stats = Arc::new(LaneStats::default());
        let task = tokio::spawn(run(receiver, transport, stats.clone(), stop));
        let lane = Lane {
            name: name.into(),
            sender,
            stats,
        };
        (lane, task)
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

/// Takes the next batch: the first line, then more until a limit, the wait or `stop`. `None`
/// when `stop` came or the queue is closed.
pub async fn next_batch(
    receiver: &mut Receiver<Arc<str>>,
    stop: &CancellationToken,
) -> Option<Vec<Arc<str>>> {
    let first = tokio::select! {
        biased;
        () = stop.cancelled() => return None,
        line = receiver.recv() => line?,
    };
    let mut bytes = first.len();
    let mut batch = vec![first];
    let deadline = Instant::now() + BATCH_WAIT;
    while batch.len() < BATCH_LINES && bytes < BATCH_BYTES {
        let more = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            more = timeout_at(deadline, receiver.recv()) => more,
        };
        let Ok(Some(line)) = more else {
            break;
        };
        bytes += line.len();
        batch.push(line);
    }
    Some(batch)
}

/// Sends until `stop`, then flushes, and gives up on what is left [`FLUSH_LIMIT`] after `stop`.
async fn run(
    mut receiver: Receiver<Arc<str>>,
    transport: Arc<dyn Transport>,
    stats: Arc<LaneStats>,
    stop: CancellationToken,
) {
    let finished = {
        let working = work(&mut receiver, transport.as_ref(), &stats, &stop);
        let deadline = async {
            stop.cancelled().await;
            sleep(FLUSH_LIMIT).await;
        };
        tokio::select! {
            () = working => true,
            () = deadline => false,
        }
    };
    if !finished {
        stats.add_dropped(stats.take_in_flight());
    }
    receiver.close();
    while receiver.try_recv().is_ok() {
        stats.add_dropped(1);
    }
}

async fn work(
    receiver: &mut Receiver<Arc<str>>,
    transport: &dyn Transport,
    stats: &LaneStats,
    stop: &CancellationToken,
) {
    let mut left = None;
    while let Some(batch) = next_batch(receiver, stop).await {
        left = deliver(transport, batch, stats, stop).await;
        if left.is_some() {
            break;
        }
    }
    flush(receiver, left, transport, stats).await;
}

/// Sends a batch until the sink takes it or refuses it. When `stop` comes during a pause, the
/// batch is handed back for the flush.
async fn deliver(
    transport: &dyn Transport,
    batch: Vec<Arc<str>>,
    stats: &LaneStats,
    stop: &CancellationToken,
) -> Option<Vec<Arc<str>>> {
    let mut attempt = 0;
    loop {
        match send(transport, &batch, stats).await {
            Delivery::Retry => {}
            _ => return None,
        }
        tokio::select! {
            () = stop.cancelled() => return Some(batch),
            () = sleep(backoff(attempt)) => attempt += 1,
        }
    }
}

/// One attempt to send `batch`, counted as it ends. A batch that is in flight is known to
/// the stats, so a sink that never answers still has its lines counted.
async fn send(transport: &dyn Transport, batch: &[Arc<str>], stats: &LaneStats) -> Delivery {
    let count = batch.len() as u64;
    stats.set_in_flight(count);
    let answer = transport.deliver(batch).await;
    stats.take_in_flight();
    match answer {
        Delivery::Sent => stats.add_sent(count),
        Delivery::Rejected => stats.add_rejected(count),
        Delivery::Retry => {}
    }
    answer
}

/// Sends what is left once: the batch handed back, then the queue. A batch that is not taken
/// is counted as dropped.
async fn flush(
    receiver: &mut Receiver<Arc<str>>,
    left: Option<Vec<Arc<str>>>,
    transport: &dyn Transport,
    stats: &LaneStats,
) {
    let mut batches: Vec<Vec<Arc<str>>> = left.into_iter().collect();
    while !batches.is_empty() || !receiver.is_empty() {
        let batch = match batches.pop() {
            Some(batch) => batch,
            None => take_queued(receiver),
        };
        if send(transport, &batch, stats).await == Delivery::Retry {
            stats.add_dropped(batch.len() as u64);
        }
    }
}

fn take_queued(receiver: &mut Receiver<Arc<str>>) -> Vec<Arc<str>> {
    let mut batch = Vec::new();
    while batch.len() < BATCH_LINES
        && let Ok(line) = receiver.try_recv()
    {
        batch.push(line);
    }
    batch
}

#[cfg(test)]
mod tests;
