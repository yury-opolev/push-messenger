//! The loop of the copy job: a pass at once and then every [`INTERVAL`], until shutdown.

use std::sync::Arc;
use std::time::Duration;

use push_audit::{AttachmentMode, AuditConfig, EventFamily};
use push_store::Connector;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::queue::PgCopyQueue;
use super::{
    AttachmentSource, CopyError, CopyKeys, CopyQueue, CopyReport, SourceSettings, copy_rows,
};
use crate::archive::Stores;
use crate::drain::Drain;
use crate::erasure::DataKeys;
use crate::sink::TrailStore;
use crate::trail::Trail;

/// How often a pass runs.
pub const INTERVAL: Duration = Duration::from_secs(30);

/// The most copies one pass makes.
const BATCH: u32 = 5;

/// Whether the settings keep the bytes of attachments, so that copies are queued and push-audit
/// must be able to make them.
pub fn wanted(audit: &AuditConfig) -> bool {
    audit.enabled
        && audit.attachments == AttachmentMode::Bytes
        && audit.include.contains(&EventFamily::Attachments)
}

/// What the copy job works with.
#[derive(Clone)]
pub struct CopyLoop {
    settings: SourceSettings,
    /// The source, opened when the first copy is due and kept.
    source: Arc<Mutex<Option<AttachmentSource>>>,
    archive: TrailStore,
    keys: CopyKeys,
    trail: Trail,
}

impl CopyLoop {
    /// The job for the settings in `lookup`. `None` without an attachment store: nothing can be
    /// copied then. The store and its key are opened when a copy is due, not here, so an
    /// identity that may not reach them stops nothing until there is a copy to make.
    pub fn open(
        lookup: &(dyn Fn(&str) -> Option<String> + Sync),
        stores: &Stores,
        data: Option<Arc<dyn DataKeys>>,
        trail: Trail,
    ) -> Option<CopyLoop> {
        let settings = SourceSettings::from_lookup(lookup)?;
        Some(CopyLoop::with_settings(settings, stores, data, trail))
    }

    /// The job with `settings` for the attachment store.
    pub fn with_settings(
        settings: SourceSettings,
        stores: &Stores,
        data: Option<Arc<dyn DataKeys>>,
        trail: Trail,
    ) -> CopyLoop {
        CopyLoop {
            settings,
            source: Arc::default(),
            archive: stores.locked.clone(),
            keys: CopyKeys::new(stores.keys.clone(), data),
            trail,
        }
    }

    /// The source, opened on first use. A source that cannot open is tried again next pass.
    async fn source(&self) -> Result<AttachmentSource, CopyError> {
        let mut opened = self.source.lock().await;
        if let Some(source) = opened.as_ref() {
            return Ok(source.clone());
        }
        let source = self.settings.open().await?;
        *opened = Some(source.clone());
        Ok(source)
    }

    /// One pass on a connection of its own.
    pub async fn once(&self, connector: &Connector) -> Result<(), CopyError> {
        let mut drain = Drain::connect(&connector.options())
            .await
            .map_err(|error| CopyError::Invalid(error.to_string()))?;
        let mut queue = PgCopyQueue {
            connection: &mut drain.connection,
            trail: &self.trail,
        };
        let report = self.copy(&mut queue).await;
        let closed = drain.close().await;
        let report = report?;
        if let Err(error) = closed {
            tracing::warn!(error = %error, "the copy job's connection did not close");
        }
        if report.copied + report.failed + report.retried > 0 {
            tracing::info!(
                copied = report.copied,
                failed = report.failed,
                retried = report.retried,
                "the attachment copy pass is done"
            );
        }
        Ok(())
    }

    /// Copies the rows that are due. With none, the source is not even opened.
    async fn copy(&self, queue: &mut PgCopyQueue<'_>) -> Result<CopyReport, CopyError> {
        let rows = queue.due(BATCH).await?;
        if rows.is_empty() {
            return Ok(CopyReport::default());
        }
        let source = match self.source().await {
            Ok(source) => source,
            Err(error) => {
                let _ = queue.release(&rows).await;
                return Err(error);
            }
        };
        copy_rows(queue, rows, &source, &self.archive, &self.keys).await
    }

    async fn run(&self, connector: &Connector, shutdown: &CancellationToken) {
        loop {
            if let Err(error) = self.once(connector).await {
                tracing::warn!(error = %error, "the copy pass failed; it tries again");
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(INTERVAL) => {}
            }
        }
    }

    /// Runs the job on a task of its own, which stops with `shutdown`.
    pub fn start(self, connector: Connector, shutdown: &CancellationToken) {
        let stop = shutdown.clone();
        tokio::spawn(async move { self.run(&connector, &stop).await });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_audit_that_keeps_attachment_bytes_needs_a_source() {
        let on = AuditConfig {
            enabled: true,
            attachments: AttachmentMode::Bytes,
            include: vec![EventFamily::Attachments],
            ..AuditConfig::default()
        };
        let hash = AuditConfig {
            attachments: AttachmentMode::Hash,
            ..on.clone()
        };
        let no_family = AuditConfig {
            include: vec![EventFamily::Messages],
            ..on.clone()
        };
        let off = AuditConfig {
            enabled: false,
            ..on.clone()
        };

        assert!(wanted(&on));
        assert!(![hash, no_family, off].iter().any(wanted));
    }
}
