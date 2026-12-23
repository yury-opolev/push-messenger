//! Content scans (docs/attachments.md): a file that waits for a verdict is read from the byte
//! store, handed to a [`Scanner`], and cleared or quarantined by what comes back.
//!
//! The scanner sees the plaintext of every file, so it is trusted as the server is: the
//! webhook is `https` (or a plain URL an admin allowed inside the cluster), carries a bearer
//! token, and follows no redirect. Anything but an explicit clean verdict keeps the file out
//! of reach: a scanner that fails, times out or answers something else quarantines it.

use std::sync::Arc;

use async_trait::async_trait;
use push_domain::{AttachmentId, ByteStream, Clock, Messaging, Notifier, Store};

use crate::attachment_bytes::AttachmentBytes;
use crate::attachment_settings::AttachmentSettings;
use crate::files_config::ScanMode;

mod release;
mod updates;
mod webhook;
mod worker;

pub(crate) use updates::notifications;
pub use webhook::WebhookScanner;
pub use worker::ScanWorker;

#[cfg(test)]
mod tests;

/// What a scanner says of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The scan finished and found nothing.
    Clean,
    /// The scan found something unsafe.
    Infected,
    /// The scan did not finish or was not understood. Treated as unsafe.
    Error,
}

/// A scanner of file bytes. The webhook is one; tests use fakes.
#[async_trait]
pub trait Scanner: Send + Sync {
    /// The verdict on the bytes of `id`. It never fails: a failure is [`Verdict::Error`].
    async fn scan(&self, id: AttachmentId, body: ByteStream) -> Verdict;
}

/// What runs for scans: the worker, when `settings` ask for a hook, and the release of
/// quarantined bytes, whatever the mode, so bytes quarantined before scanning was switched
/// off still go when their retention is over.
pub(crate) struct ScanTasks<S, C, N> {
    pub(crate) worker: Option<ScanWorker<S, C, N>>,
    /// The retention of quarantined bytes; none while attachments are off.
    pub(crate) retention: Option<std::time::Duration>,
}

impl<S, C, N> ScanTasks<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// Starts the release of quarantined bytes in `servers`, if attachments are on.
    pub(crate) fn release<E: Send + 'static>(
        &self,
        servers: &mut tokio::task::JoinSet<Result<(), E>>,
        messaging: &Arc<Messaging<S, C, N>>,
        shutdown: &tokio_util::sync::CancellationToken,
    ) {
        let Some(retention) = self.retention else {
            return;
        };
        let (messaging, stop) = (Arc::clone(messaging), shutdown.clone());
        servers.spawn(async move {
            release::run_release(messaging, retention, stop).await;
            Ok(())
        });
    }
}

/// The scan tasks `settings` ask for: a worker that posts to the configured webhook with a
/// hook, and the release of quarantined bytes with attachments on.
pub(crate) fn scan_tasks<S, C, N>(
    messaging: &Arc<Messaging<S, C, N>>,
    bytes: &AttachmentBytes,
    settings: Option<&AttachmentSettings>,
) -> anyhow::Result<ScanTasks<S, C, N>>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    let Some(config) = settings.map(|settings| &settings.files.scan) else {
        return Ok(ScanTasks {
            worker: None,
            retention: None,
        });
    };
    let retention = Some(config.quarantine_retention);
    if config.mode != ScanMode::Hook {
        return Ok(ScanTasks {
            worker: None,
            retention,
        });
    }
    let scanner = Arc::new(WebhookScanner::new(config)?);
    let (concurrency, retries) = (config.concurrency, config.retries);
    tracing::info!(
        concurrency,
        retries,
        "attachments are scanned before they are served"
    );
    let worker = ScanWorker::new(
        Arc::clone(messaging),
        bytes.clone(),
        scanner,
        config.clone(),
    );
    Ok(ScanTasks {
        worker: Some(worker),
        retention,
    })
}
