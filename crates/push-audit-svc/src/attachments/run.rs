//! The loop of the copy job: a pass at once and then every [`INTERVAL`], until shutdown.

use std::sync::Arc;
use std::time::Duration;

use push_audit::{AttachmentMode, AuditConfig, EventFamily};
use push_store::Connector;
use tokio_util::sync::CancellationToken;

use super::queue::PgCopyQueue;
use super::{AttachmentSource, CopyError, CopyKeys, copy_due};
use crate::archive::Stores;
use crate::drain::Drain;
use crate::erasure::DataKeys;
use crate::sink::TrailStore;
use crate::trail::Trail;

/// How often a pass runs.
pub const INTERVAL: Duration = Duration::from_secs(30);

/// The most copies one pass makes.
const BATCH: u32 = 20;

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
    source: AttachmentSource,
    archive: TrailStore,
    keys: CopyKeys,
    trail: Trail,
}

impl CopyLoop {
    /// The job for the settings in `lookup`. `None` without an attachment store: nothing can be
    /// copied then, and message-svc has queued nothing to copy.
    pub async fn open(
        lookup: &(dyn Fn(&str) -> Option<String> + Sync),
        stores: &Stores,
        data: Option<Arc<dyn DataKeys>>,
        trail: Trail,
    ) -> Result<Option<CopyLoop>, CopyError> {
        let Some(source) = AttachmentSource::from_lookup(lookup).await? else {
            return Ok(None);
        };
        Ok(Some(CopyLoop {
            source,
            archive: stores.locked.clone(),
            keys: CopyKeys::new(stores.keys.clone(), data),
            trail,
        }))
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
        let report = copy_due(&mut queue, &self.source, &self.archive, &self.keys, BATCH).await;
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
