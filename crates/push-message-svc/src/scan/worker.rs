//! The scan worker: it leases the files that wait for a verdict, scans each one with the
//! [`Scanner`], and records what comes back. Anything but a clean verdict, after the retries,
//! quarantines the file.

use std::sync::Arc;
use std::time::Duration;

use chrono::TimeDelta;
use futures_util::future::join_all;
use push_domain::{Attachment, Clock, DomainResult, Messaging, Notifier, ScanState, Store};
use tokio_util::sync::CancellationToken;

use super::{Scanner, Verdict};
use crate::attachment_bytes::AttachmentBytes;
use crate::files_config::ScanConfig;
use crate::verify_stream::verified;

/// How long the worker waits when there was nothing to scan.
const POLL: Duration = Duration::from_secs(2);
/// The wait before the first retry; it doubles for each one after.
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// The longest wait between two tries.
const RETRY_CAP: Duration = Duration::from_secs(30);
/// The time a lease keeps beyond the scans and waits it covers.
const LEASE_SLACK: Duration = Duration::from_secs(60);
/// The files whose bytes are released in one pass.
const RELEASE_BATCH: u32 = 64;

/// Scans the files that wait for a verdict.
pub struct ScanWorker<S, C, N> {
    messaging: Arc<Messaging<S, C, N>>,
    bytes: AttachmentBytes,
    scanner: Arc<dyn Scanner>,
    config: ScanConfig,
    retry_delay: Duration,
}

impl<S, C, N> ScanWorker<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    pub fn new(
        messaging: Arc<Messaging<S, C, N>>,
        bytes: AttachmentBytes,
        scanner: Arc<dyn Scanner>,
        config: ScanConfig,
    ) -> Self {
        Self {
            messaging,
            bytes,
            scanner,
            config,
            retry_delay: RETRY_DELAY,
        }
    }

    /// Waits `delay` before the first retry instead of a second.
    pub fn with_retry_delay(mut self, delay: Duration) -> Self {
        self.retry_delay = delay;
        self
    }

    /// Works until `shutdown`: scans what waits, at once again while the files fill the
    /// worker's concurrency, else after a short wait.
    pub async fn run(&self, shutdown: CancellationToken) {
        let mut wait = Duration::ZERO;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
            let round = tokio::select! {
                () = shutdown.cancelled() => return,
                round = self.work() => round,
            };
            wait = match round {
                Ok(scanned) if scanned >= self.config.concurrency => Duration::ZERO,
                Ok(_) => POLL,
                Err(error) => {
                    tracing::warn!(%error, "scanning attachments failed");
                    POLL
                }
            };
        }
    }

    /// One round: leases up to the concurrency of files, scans them side by side, records
    /// their verdicts, then releases the bytes of quarantined files that are due. The number
    /// of files scanned.
    pub async fn work(&self) -> DomainResult<usize> {
        let store = self.messaging.attachment_store();
        let now = self.messaging.now();
        let limit = u32::try_from(self.config.concurrency).unwrap_or(u32::MAX);
        let claimed = store.claim_pending_scans(now, self.lease(), limit).await?;
        let scanned = claimed.len();
        join_all(claimed.into_iter().map(|file| self.settle(file))).await;
        self.release_due().await?;
        Ok(scanned)
    }

    /// How long a lease holds a file: every try and every wait of its scan, and a minute more.
    fn lease(&self) -> TimeDelta {
        let tries = self.config.retries + 1;
        let each = self.config.timeout + RETRY_CAP;
        let total = each * tries + LEASE_SLACK;
        TimeDelta::from_std(total).unwrap_or_else(|_| TimeDelta::hours(24))
    }

    /// Scans `file` and records the verdict. A verdict that cannot be recorded is left: the
    /// file is still pending, and its lease runs out and gives it to the next round.
    async fn settle(&self, file: Attachment) {
        let verdict = self.verdict(&file).await;
        let state = match verdict {
            Verdict::Clean => ScanState::Clean,
            Verdict::Infected | Verdict::Error => ScanState::Quarantined,
        };
        let id = file.id;
        let recorded = self.messaging.record_scan_verdict(id, state).await;
        match recorded {
            Ok(_) => tracing::info!(attachment_id = %id.0, ?verdict, "attachment scanned"),
            Err(error) => {
                tracing::warn!(attachment_id = %id.0, %error, "a verdict was not recorded")
            }
        }
    }

    /// The verdict on `file`, trying again after an error up to the configured retries.
    async fn verdict(&self, file: &Attachment) -> Verdict {
        let mut delay = self.retry_delay;
        let mut verdict = self.attempt(file).await;
        for _ in 0..self.config.retries {
            if verdict != Verdict::Error {
                break;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(RETRY_CAP);
            verdict = self.attempt(file).await;
        }
        verdict
    }

    /// One try: the stored bytes, checked against their digest as they go, to the scanner.
    /// Bytes that cannot be read, or that are not the ones that were stored, are an error.
    async fn attempt(&self, file: &Attachment) -> Verdict {
        let store = self.messaging.attachment_store();
        let record = store.blob_record(file.id).await;
        let Ok(Some(record)) = record else {
            return Verdict::Error;
        };
        let Ok(Some(read)) = self.bytes.read(file.id, &record).await else {
            return Verdict::Error;
        };
        let body = verified(read.body, &file.sha256);
        self.scanner.scan(file.id, body).await
    }

    /// Releases the bytes of quarantined files whose retention is over.
    async fn release_due(&self) -> DomainResult<()> {
        let retention = TimeDelta::from_std(self.config.quarantine_retention)
            .unwrap_or_else(|_| TimeDelta::days(365));
        let due = self.messaging.now() - retention;
        let store = self.messaging.attachment_store();
        let released = store.release_quarantined(due, RELEASE_BATCH).await?;
        if !released.is_empty() {
            let count = released.len();
            tracing::info!(count, "bytes of quarantined attachments released");
        }
        Ok(())
    }
}
