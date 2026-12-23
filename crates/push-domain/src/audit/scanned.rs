//! The record of a content scan's verdict: the file a scan cleared or quarantined.

use push_audit::record::chat::AttachmentScanned;
use push_audit::record::{Actor, Payload, RecordKind};

use super::records::record_scan_state;
use super::{Draft, Moment};
use crate::attachments::Attachment;
use crate::error::DomainResult;
use crate::store::Tx;

/// Queues the verdict on `attachment`, as its state now is, when audit includes attachments
/// and the message that carries it was recorded when it was sent. The server is the actor:
/// no account caused the verdict.
pub(crate) async fn attachment_scanned<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    attachment: &Attachment,
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::AttachmentScanned) else {
        return Ok(());
    };
    let (Some(conversation), Some(message)) = (attachment.conversation, attachment.message) else {
        return Ok(());
    };
    if tx.audit_message(message).await?.is_none() {
        return Ok(());
    }
    let payload = Payload::AttachmentScanned(AttachmentScanned {
        attachment_id: attachment.id.0,
        scan_state: record_scan_state(attachment.file.scan_state),
    });
    let mut draft = Draft::new(Actor::service(), at.now, payload);
    draft.conversation = Some(conversation);
    super::enqueue(tx, settings, &draft.build(settings)).await
}
