//! The verdict of a content scan (docs/attachments.md): a pending file becomes clean or
//! quarantined once, and everyone who sees its message is told again, so their clients show
//! the file as a download or as blocked without a new sync.

use crate::attachments::Attachment;
use crate::attachments::files::{ScanState, ScanTx};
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
    /// The verdict, the record of the trail (if it recorded the message) and the entry
    /// that is published again commit in one transaction. If any of them fails, the file stays
    /// pending and the verdict can be given again. The entry goes to every current member
    /// who may see it.
    pub async fn record_scan_verdict(
        &self,
        id: AttachmentId,
        verdict: ScanState,
    ) -> DomainResult<bool> {
        let now = self.clock.now();
        let mut tx = self.store.begin().await?;
        // The row is read by the change itself, under its lock: a send that claimed the file
        // just before is seen, so the record and the update are never decided on a stale read.
        let moved = tx
            .set_scan_state(id, ScanState::Pending, verdict, now)
            .await?;
        let Some(attachment) = moved else {
            tx.rollback().await?;
            return Ok(false);
        };
        let update = match (attachment.conversation, attachment.message) {
            (Some(conversation), Some(message)) => {
                crate::audit::attachment_scanned(&mut tx, self.moment_at(now), &attachment).await?;
                updated_entry(&mut tx, conversation, message).await?
            }
            _ => None,
        };
        tx.commit().await?;
        self.publish(update.into_iter().collect()).await;
        Ok(true)
    }
}

/// The event that shows the current state of `message` to the members who may see it, unless
/// the message is gone. A member who joined after the message, or rejoined after it, never saw
/// the entry and is not told of it.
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
    let mut members = tx.members(conversation).await?;
    members.retain(|member| member.visible_from_seq <= entry.seq);
    let attachments: Vec<Attachment> = tx.attachments_of(&[message]).await?;
    let reactions = tx.reactions_to(&[message]).await?;
    Ok(Some(Event::EntryUpdated {
        to: current_member_ids(&members),
        entry: Box::new(entry),
        attachments,
        reactions,
    }))
}
#[cfg(test)]
mod tests {
    use push_audit::record::chat::ScanState as RecordScan;
    use push_audit::record::{ActorKind, Body, Payload, RecordKind};
    use push_audit::{AttachmentMode, AuditConfig, EventFamily};

    use super::*;
    use crate::attachments::files::{AttachmentFileStore, FileUpload, StorageQuota};
    use crate::attachments::files::{AttachmentKind, FileMeta};
    use crate::attachments::{AttachmentStore, BlobRecord, Quota};
    use crate::audit::AuditTx;
    use crate::audit::attachment_copy_tests::{encrypted, sent_as, sent_with};
    use crate::ids::{ClientMsgId, DeviceId};
    use crate::model::ContentType;
    use crate::send::SendMessage;
    use crate::testing::TestService;
    use crate::testing::{befriend, user};
    use chrono::Utc;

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
                    ..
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
    async fn a_member_who_joined_after_the_message_is_not_told_of_its_file() {
        let (svc, _) = crate::testing::service();
        let svc = svc.with_attachments(true).with_max_files_per_message(1);
        let [alice, bob, carol] = [user(&svc).await, user(&svc).await, user(&svc).await];
        befriend(&svc, alice, bob).await;
        befriend(&svc, alice, carol).await;
        let group = svc.create_group(alice, "Team", &[bob]).await.unwrap();
        let device = DeviceId::new();
        svc.register_device(device, alice).await.unwrap();
        let id = AttachmentId::new();
        let file = FileUpload {
            attachment: Attachment {
                id,
                uploader: alice,
                conversation: None,
                message: None,
                ordinal: 0,
                media_type: "application/pdf".into(),
                size: 3,
                width: 0,
                height: 0,
                sha256: vec![7; 32],
                thumbnail: Vec::new(),
                created_at: Utc::now(),
                claimed_at: None,
                file: FileMeta::default(),
            },
            blob: BlobRecord::postgres(id),
            meta: pending_file(),
            storage: StorageQuota::default(),
            max_file_bytes: 0,
            session: None,
        };
        svc.store.reserve_blob(id).await.unwrap();
        let quota = Quota {
            uploads_per_hour: 10,
            bytes_per_day: 1 << 20,
        };
        svc.store
            .put_file(file, &quota, 3, Utc::now())
            .await
            .unwrap();
        let message = SendMessage {
            sender: alice,
            device,
            conversation: group,
            client_msg_id: ClientMsgId::new(),
            content_type: ContentType::Text,
            body: b"see".to_vec(),
            client_ts: None,
            attachments: vec![id],
            files_allowed: true,
            correlation: None,
            approvals_off: None,
        };
        svc.send_message(message).await.unwrap();
        svc.add_members(alice, group, &[carol]).await.unwrap();
        svc.notifier.take();

        svc.record_scan_verdict(id, ScanState::Clean).await.unwrap();

        let events = svc.notifier.take();
        let [Event::EntryUpdated { to, .. }] = events.as_slice() else {
            panic!("expected one entry update, got {events:?}");
        };
        let mut expected = vec![alice, bob];
        expected.sort();
        assert_eq!(to, &expected, "carol joined after the message");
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
