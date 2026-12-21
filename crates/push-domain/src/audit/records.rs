//! The records of messages, edits and deletes, built inside the chat transaction.

use push_audit::record::chat::{
    Attachment as RecordAttachment, AttachmentProof, CardAnswer, ContentType as RecordContentType,
    MessageDeleted, MessageEdited, MessageSent,
};
use push_audit::record::{Payload, RecordKind};
use push_audit::{AttachmentMode, Content, EventFamily, Hash, SinkFailure};

use super::transition::announce;
use super::{AuditSettings, Queued, Recording, current, evaluate, queue};
use crate::attachments::Attachment;
use crate::correlation::SendCorrelation;
use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, MessageId};
use crate::model::{ContentType, Entry, EntryKind, Member, SendReceipt};
use crate::notify::Event;
use crate::store::Tx;
use crate::templates::AnswerBody;

/// Queues the record of a message just sent, when audit is on and the rule records it.
/// `members` are every member row that the send loaded. When the send finds that the
/// conversation started or stopped being recorded, as after the settings changed, it
/// tells the members: the events to publish after the commit. With `onSinkFailure:
/// failClosed`, a send in a recorded conversation fails with `AuditUnavailable` while the
/// sink writer's heartbeat is stale or the outbox is full.
pub(crate) async fn sent<T: Tx>(
    tx: &mut T,
    settings: Option<&AuditSettings>,
    members: &[Member],
    receipt: &SendReceipt,
    correlation: Option<SendCorrelation>,
) -> DomainResult<Vec<Event>> {
    let Some(settings) = settings else {
        return Ok(Vec::new());
    };
    let Some(conversation) = current(members).first().map(|row| row.conversation_id) else {
        return Ok(Vec::new());
    };
    let at = receipt.server_ts;
    let evaluation = evaluate(tx, settings, conversation, members, at).await?;
    if evaluation.recorded {
        check_sink(tx, settings).await?;
        record_sent(tx, settings, &evaluation.recording, receipt, correlation).await?;
    }
    announce(tx, settings, &evaluation, None, at).await
}

/// Queues the record of a message that the rule records.
async fn record_sent<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    recording: &Recording<'_>,
    receipt: &SendReceipt,
    correlation: Option<SendCorrelation>,
) -> DomainResult<()> {
    // The body is eligible for the trail in full whether or not `messages` is included.
    let content = settings.config().content;
    let captured = (content == Content::Full).then_some(receipt.seq);
    tx.mark_audit_message(recording.conversation, receipt.message_id, captured)
        .await?;
    if !settings.includes(RecordKind::MessageSent) {
        return Ok(());
    }
    let entry = appended(tx, recording.conversation, receipt).await?;
    let attachments = attachments(tx, settings, entry.message_id).await?;
    let payload = Payload::MessageSent(MessageSent {
        message_id: entry.message_id.0,
        client_msg_id: Some(entry.client_msg_id.0),
        content_type: content_type(entry.content_type),
        body: text(content, entry.body.as_deref()),
        answer: card_answer(&entry),
        attachments,
    });
    let queued = Queued {
        payload,
        correlation: correlation.map(Into::into),
    };
    let queued = queue(tx, settings, recording, &entry, queued).await?;
    match queued || !fail_closed(settings) {
        true => Ok(()),
        false => Err(DomainError::AuditUnavailable),
    }
}

fn fail_closed(settings: &AuditSettings) -> bool {
    settings.config().on_sink_failure == SinkFailure::FailClosed
}

/// With `failClosed`, refuses a send while the sink writer's heartbeat is stale or the
/// outbox is full, whether or not the settings record the send itself.
async fn check_sink<T: Tx>(tx: &mut T, settings: &AuditSettings) -> DomainResult<()> {
    let bound = settings.config().buffer.max_records;
    if !fail_closed(settings) || tx.audit_sink_admits(bound).await? {
        return Ok(());
    }
    Err(DomainError::AuditUnavailable)
}

/// Queues the record of `change`, an edit or delete of `target`, when audit is on and the
/// rule recorded `target` when it was sent. Call it before the target's body and
/// attachments are erased.
///
/// The record holds the body being replaced or erased only if that revision was written
/// under the rule while audit was on with `content: full`. A body written while audit was
/// off, or in metadata mode, stays out. Each edit updates that revision even when `edits`
/// is not included, so the families are chosen independently.
pub(crate) async fn changed<T: Tx>(
    tx: &mut T,
    settings: Option<&AuditSettings>,
    members: &[Member],
    target: &Entry,
    change: &Entry,
) -> DomainResult<()> {
    let Some(settings) = settings else {
        return Ok(());
    };
    let Some(message) = tx.audit_message(target.message_id).await? else {
        return Ok(());
    };
    let content = settings.config().content;
    let latest = target.edit_seq.unwrap_or(target.seq);
    let replaced = (message.captured_seq == Some(latest))
        .then_some(target.body.as_deref())
        .flatten();
    let edit = change.kind == EntryKind::Edit;
    if edit {
        let captured = (content == Content::Full).then_some(change.seq);
        tx.mark_audit_message(target.conversation_id, target.message_id, captured)
            .await?;
    }
    let kind = if edit {
        RecordKind::MessageEdited
    } else {
        RecordKind::MessageDeleted
    };
    if !settings.includes(kind) {
        return Ok(());
    }
    let payload = if edit {
        Payload::MessageEdited(MessageEdited {
            message_id: target.message_id.0,
            previous_body: text(content, replaced),
            body: text(content, change.body.as_deref()),
        })
    } else {
        Payload::MessageDeleted(MessageDeleted {
            message_id: target.message_id.0,
            erased_body: text(content, replaced),
            erased_attachments: attachments(tx, settings, target.message_id).await?,
        })
    };
    let recording = Recording {
        conversation: target.conversation_id,
        states: tx.audit_members(&[change.sender_id]).await?,
        members,
    };
    queue(tx, settings, &recording, change, payload)
        .await
        .map(drop)
}

/// The entry this transaction appended, as stored.
async fn appended<T: Tx>(
    tx: &mut T,
    conversation: ConversationId,
    receipt: &SendReceipt,
) -> DomainResult<Entry> {
    tx.entry_by_message_id(conversation, receipt.message_id)
        .await?
        .ok_or_else(|| DomainError::Store("the appended entry is missing".into()))
}
/// A body as the record keeps it: not at all with `content: metadata`.
fn text(content: Content, body: Option<&[u8]>) -> Option<String> {
    match content {
        Content::Full => body.map(|body| String::from_utf8_lossy(body).into_owned()),
        Content::Metadata => None,
    }
}

fn content_type(content_type: ContentType) -> RecordContentType {
    match content_type {
        ContentType::Rich => RecordContentType::Rich,
        ContentType::Answer => RecordContentType::Answer,
        // Only a text can be sent besides these; a system event cannot.
        ContentType::Text | ContentType::SystemEvent => RecordContentType::Text,
    }
}

/// The card and the options an answer chose. They are metadata, so every setting keeps them.
fn card_answer(entry: &Entry) -> Option<CardAnswer> {
    if entry.content_type != ContentType::Answer {
        return None;
    }
    let answer = AnswerBody::parse(entry.body.as_deref()?).ok()?;
    Some(CardAnswer {
        card_message_id: answer.card,
        option_ids: answer.values,
    })
}

/// The attachments of `message` as the record lists them, when `include` selects them.
async fn attachments<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    message: MessageId,
) -> DomainResult<Vec<RecordAttachment>> {
    let config = settings.config();
    if !config.include.contains(&EventFamily::Attachments) {
        return Ok(Vec::new());
    }
    let stored = tx.attachments_of(&[message]).await?;
    Ok(stored
        .iter()
        .map(|attachment| record_attachment(config.attachments, attachment))
        .collect())
}

/// An attachment's metadata and, unless the settings keep only metadata, its SHA-256.
///
/// The copy of the bytes that `attachments: bytes` asks for is made later, by the sink
/// writer, so the record holds the hash until then.
fn record_attachment(mode: AttachmentMode, attachment: &Attachment) -> RecordAttachment {
    let digest = <[u8; 32]>::try_from(attachment.sha256.as_slice()).ok();
    let proof = match (mode, digest) {
        (AttachmentMode::Metadata, _) | (_, None) => AttachmentProof::Metadata,
        (_, Some(digest)) => AttachmentProof::Hash(Hash(digest)),
    };
    RecordAttachment {
        attachment_id: attachment.id.0,
        name: String::new(),
        content_type: attachment.media_type.clone(),
        size: attachment.size,
        proof,
    }
}
