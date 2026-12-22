//! The release of quarantined bytes, which does not depend on a scan: bytes that a verdict
//! quarantined go once their retention is over, also after scanning was switched off.

use std::sync::Arc;
use std::time::Duration;

use chrono::TimeDelta;
use push_domain::{Clock, DomainResult, Messaging, Notifier, Store};
use tokio_util::sync::CancellationToken;

/// The files whose bytes are released in one pass.
const BATCH: u32 = 64;
/// How often the bytes are looked for when no scan worker does it.
const EVERY: Duration = Duration::from_secs(60);

/// Releases the bytes of quarantined files whose retention is over: to the deletion queue,
/// which waits for an audit copy. The number of files released.
pub(crate) async fn release_due<S, C, N>(
    messaging: &Messaging<S, C, N>,
    retention: Duration,
) -> DomainResult<usize>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    let retention = TimeDelta::from_std(retention).unwrap_or_else(|_| TimeDelta::days(365));
    let due = messaging.now() - retention;
    let released = messaging
        .attachment_store()
        .release_quarantined(due, BATCH)
        .await?;
    let count = released.len();
    if count > 0 {
        tracing::info!(count, "bytes of quarantined attachments released");
    }
    Ok(count)
}

/// Releases what is due every minute until `shutdown`.
pub(crate) async fn run_release<S, C, N>(
    messaging: Arc<Messaging<S, C, N>>,
    retention: Duration,
    shutdown: CancellationToken,
) where
    S: Store,
    C: Clock,
    N: Notifier,
{
    loop {
        if let Err(error) = release_due(&messaging, retention).await {
            tracing::warn!(%error, "releasing quarantined attachments failed");
        }
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(EVERY) => {}
        }
    }
}
