//! The one-time audit backfill, run in the background (docs/audit-trail.md, "Backfill").
//!
//! Every replica with `backfill: true` loops over [`Messaging::backfill_batch`]: each batch is
//! one transaction that locks the backfill's row, so replicas take turns and the backfill runs
//! once. It waits while the sink is down or the outbox is busy, so it never competes with live
//! chat for the outbox.

use std::sync::Arc;
use std::time::Duration;

use push_domain::audit::BackfillStep;
use push_domain::{Messaging, Notifier, Store, SystemClock};
use tokio_util::sync::CancellationToken;

/// Messages per batch: one transaction each.
pub(crate) const BATCH: u32 = 200;

/// How long the loop rests after a batch, and after a wait or a failure.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pace {
    pub between: Duration,
    pub wait: Duration,
}

/// A short rest between batches, half a minute when the sink is busy.
pub(crate) const PACE: Pace = Pace {
    between: Duration::from_millis(100),
    wait: Duration::from_secs(30),
};

/// Starts the loop in the background, for a run with audit on and `backfill: true`.
pub(crate) fn start<S, N>(
    messaging: &Arc<Messaging<S, SystemClock, N>>,
    shutdown: &CancellationToken,
) where
    S: Store + 'static,
    N: Notifier + 'static,
{
    if messaging.backfill_enabled() {
        tokio::spawn(backfill(Arc::clone(messaging), PACE, shutdown.clone()));
    }
}

/// Runs the backfill until it is done or `shutdown`. Logs where it starts and ends; a failed
/// batch is tried again after a wait.
pub(crate) async fn backfill<S: Store, N: Notifier>(
    messaging: Arc<Messaging<S, SystemClock, N>>,
    pace: Pace,
    shutdown: CancellationToken,
) {
    let mut read = 0;
    loop {
        let rest = match messaging.backfill_batch(BATCH).await {
            Ok(BackfillStep::Done) => {
                tracing::info!(read, "audit backfill: nothing left to do");
                return;
            }
            Ok(BackfillStep::Moved(moved)) => {
                read += moved;
                pace.between
            }
            Ok(BackfillStep::TooSmall) => {
                tracing::error!(
                    "audit backfill: audit.buffer.maxRecords is too small for it; raise it or turn the backfill off"
                );
                return;
            }
            Ok(BackfillStep::Waiting) => {
                tracing::info!(read, "audit backfill: waiting for the sink");
                pace.wait
            }
            Err(error) => {
                tracing::warn!(%error, read, "audit backfill: a batch failed");
                pace.wait
            }
        };
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(rest) => {}
        }
    }
}

#[cfg(test)]
mod tests;
