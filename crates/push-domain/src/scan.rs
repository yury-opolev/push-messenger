//! The verdict of a content scan (docs/attachments.md): a pending file becomes clean or
//! quarantined once, and everyone who sees its message is told again, so their clients show
//! the file as a download or as blocked without a new sync.

use crate::attachments::Attachment;
use crate::attachments::files::ScanState;
use crate::clock::Clock;
use crate::error::DomainResult;
use crate::ids::{AttachmentId, ConversationId, MessageId};
use crate::notify::{Event, Notifier};
use crate::service::{Messaging, current_member_ids};
use crate::store::{Store, Tx};

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Gives the pending file `id` its `verdict`, [`ScanState::Clean`] or
    /// [`ScanState::Quarantined`]. `false`, and nothing else happens, when the file is gone or
    /// already has a verdict, so a repeated or late answer changes nothing.
    ///
    /// When the file belongs to a message, the trail records the verdict (if it recorded the
    /// message) and the entry is published again to every current member, with the new state.
    pub async fn record_scan_verdict(
        &self,
        id: AttachmentId,
        verdict: ScanState,
    ) -> DomainResult<bool> {
        let now = self.clock.now();
        if !(self.store)
            .set_scan_state(id, ScanState::Pending, verdict, now)
            .await?
        {
            return Ok(false);
        }
        let Some(attachment) = self.store.get(id).await? else {
            return Ok(true);
        };
        let (Some(conversation), Some(message)) = (attachment.conversation, attachment.message)
        else {
            return Ok(true);
        };
        let mut tx = self.store.begin().await?;
        crate::audit::attachment_scanned(&mut tx, self.moment_at(now), &attachment).await?;
        let update = updated_entry(&mut tx, conversation, message).await?;
        tx.commit().await?;
        self.publish(update.into_iter().collect()).await;
        Ok(true)
    }
}

/// The event that shows the current state of `message` to its members, unless the message is
/// gone.
async fn updated_entry<T: Tx>(
    tx: &mut T,
    conversation: ConversationId,
    message: MessageId,
) -> DomainResult<Option<Event>> {
    let Some(entry) = tx.entry_by_message_id(conversation, message).await? else {
        return Ok(None);
    };
    if entry.deleted_at.is_some() {
        return Ok(None);
    }
    let members = tx.members(conversation).await?;
    let attachments: Vec<Attachment> = tx.attachments_of(&[message]).await?;
    Ok(Some(Event::EntryUpdated {
        to: current_member_ids(&members),
        entry: Box::new(entry),
        attachments,
    }))
}

#[cfg(test)]
mod tests {
    use push_audit::record::chat::ScanState as RecordScan;
    use push_audit::record::{ActorKind, Body, Payload, RecordKind};
    use push_audit::{AttachmentMode, AuditConfig, EventFamily};

    use super::*;
    use crate::attachments::AttachmentStore;
    use crate::attachments::files::{AttachmentKind, FileMeta};
    use crate::audit::AuditTx;
    use crate::audit::attachment_copy_tests::{encrypted, sent_as, sent_with};
    use crate::testing::TestService;

    fn pending_file() -> FileMeta {
        FileMeta {
            kind: AttachmentKind::File,
            file_name: "report.pdf".into(),
            scan_state: ScanState::Pending,
            upload_sha256: None,
        }
    }

    async fn sent_pending() -> (TestService, AttachmentId) {
        let (svc, id, _) = sent_as(AttachmentMode::Hash, encrypted, pending_file()).await;
        svc.notifier.take();
        (svc, id)
    }

    async fn trail(svc: &TestService) -> Vec<push_audit::record::AuditRecord> {
        let mut tx = svc.store.begin().await.unwrap();
        let rows = tx.audit_outbox(0, 100).await.unwrap();
        tx.rollback().await.unwrap();
        rows.into_iter().map(|row| row.record).collect()
    }

    #[tokio::test]
    async fn a_verdict_publishes_the_entry_again_to_every_member() {
        for verdict in [ScanState::Clean, ScanState::Quarantined] {
            let (svc, id) = sent_pending().await;
            assert_eq!(svc.record_scan_verdict(id, verdict).await, Ok(true));

            let stored = svc.store.get(id).await.unwrap().unwrap();
            let events = svc.notifier.take();
            let [
                Event::EntryUpdated {
                    to,
                    entry,
                    attachments,
                },
            ] = events.as_slice()
            else {
                panic!("expected one entry update, got {events:?}");
            };
            assert_eq!(to.len(), 2);
            assert_eq!(Some(entry.message_id), stored.message);
            assert_eq!(attachments.len(), 1);
            assert_eq!(attachments[0].id, id);
            assert_eq!(attachments[0].file.scan_state, verdict);
        }
    }

    #[tokio::test]
    async fn only_the_first_verdict_counts() {
        let (svc, id) = sent_pending().await;
        assert_eq!(
            svc.record_scan_verdict(id, ScanState::Clean).await,
            Ok(true)
        );
        svc.notifier.take();

        let late = svc.record_scan_verdict(id, ScanState::Quarantined).await;
        assert_eq!(late, Ok(false));
        assert!(svc.notifier.take().is_empty());
        let state = svc.store.get(id).await.unwrap().unwrap().file.scan_state;
        assert_eq!(state, ScanState::Clean);
        let unknown = svc
            .record_scan_verdict(AttachmentId::new(), ScanState::Clean)
            .await;
        assert_eq!(unknown, Ok(false));
        let pending = svc.record_scan_verdict(id, ScanState::Pending).await;
        assert_eq!(pending, Ok(false));
    }

    #[tokio::test]
    async fn a_verdict_is_recorded_for_a_recorded_message() {
        let (svc, id) = sent_pending().await;
        svc.record_scan_verdict(id, ScanState::Quarantined)
            .await
            .unwrap();

        let scanned: Vec<_> = trail(&svc)
            .await
            .into_iter()
            .filter(|record| record.body.kind() == RecordKind::AttachmentScanned)
            .collect();
        let [record] = scanned.as_slice() else {
            panic!("expected one scan record");
        };
        assert_eq!(record.actor.kind, ActorKind::Service);
        assert!(record.conversation_id.is_some());
        let Body::Plain(Payload::AttachmentScanned(payload)) = &record.body else {
            panic!("not a plain attachment.scanned");
        };
        assert_eq!(payload.attachment_id, id.0);
        assert_eq!(payload.scan_state, RecordScan::Quarantined);
    }

    #[tokio::test]
    async fn a_verdict_is_not_recorded_when_audit_leaves_attachments_out() {
        let config = AuditConfig {
            enabled: true,
            include: vec![EventFamily::Messages],
            ..AuditConfig::default()
        };
        let (svc, id, _) = sent_with(config, encrypted, pending_file()).await;
        svc.record_scan_verdict(id, ScanState::Clean).await.unwrap();

        let recorded = trail(&svc).await;
        assert!(
            recorded
                .iter()
                .all(|record| record.body.kind() != RecordKind::AttachmentScanned)
        );
    }
}
