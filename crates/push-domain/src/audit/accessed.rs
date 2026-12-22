//! The record of a download: who read an attachment of a message the trail recorded.

use push_audit::record::chat::AttachmentAccessed;
use push_audit::record::{Payload, RecordKind};

use super::{Draft, Moment};
use crate::attachments::Attachment;
use crate::clock::Clock;
use crate::error::DomainResult;
use crate::ids::UserId;
use crate::notify::Notifier;
use crate::service::Messaging;
use crate::store::{Store, Tx};

/// Queues the read of `attachment` by `reader`, when audit includes it and the message
/// that carries the attachment was recorded when it was sent.
async fn attachment_accessed<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    reader: UserId,
    attachment: &Attachment,
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::AttachmentAccessed) else {
        return Ok(());
    };
    let (Some(conversation), Some(message)) = (attachment.conversation, attachment.message) else {
        return Ok(());
    };
    if tx.audit_message(message).await?.is_none() {
        return Ok(());
    }
    let payload = Payload::AttachmentAccessed(AttachmentAccessed {
        message_id: message.0,
        attachment_id: attachment.id.0,
    });
    let mut draft = Draft::new(super::actor_of(tx, reader).await?, at.now, payload);
    draft.conversation = Some(conversation);
    super::enqueue(tx, settings, &draft.build(settings)).await
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Records that `reader` downloaded `attachment`, for the audit trail. It does nothing
    /// while audit is off or does not include attachments.
    pub async fn record_attachment_access(
        &self,
        reader: UserId,
        attachment: &Attachment,
    ) -> DomainResult<()> {
        if !self.audit_enabled() {
            return Ok(());
        }
        let mut tx = self.store.begin().await?;
        attachment_accessed(&mut tx, self.moment(), reader, attachment).await?;
        tx.commit().await
    }
}
