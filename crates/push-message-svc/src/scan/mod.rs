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

/// The worker `settings` ask for: one that posts to the configured webhook. None while
/// attachments are off or nothing is scanned.
pub(crate) fn scan_worker<S, C, N>(
    messaging: &Arc<Messaging<S, C, N>>,
    bytes: &AttachmentBytes,
    settings: Option<&AttachmentSettings>,
) -> anyhow::Result<Option<ScanWorker<S, C, N>>>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    let scan = settings.map(|settings| &settings.files.scan);
    let Some(config) = scan.filter(|config| config.mode == ScanMode::Hook) else {
        return Ok(None);
    };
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
    Ok(Some(worker))
}
