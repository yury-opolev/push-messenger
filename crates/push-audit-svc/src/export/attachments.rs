//! The attachments that the records of an export refer to, listed with what the trail keeps of
//! them. The bytes are not copied: a copy comes with a later stage.

use push_audit::record::chat::{Attachment, AttachmentProof};
use push_audit::record::{Body, Payload};
use push_audit::{Hash, decode_line};
use serde::Serialize;
use uuid::Uuid;

/// One attachment named by a record: its metadata and its proof, as the line holds them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AttachmentEntry {
    pub record_id: Uuid,
    pub attachment_id: Uuid,
    pub name: String,
    pub content_type: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<Hash>,
    /// The archive object that holds a copy of the bytes, when the trail keeps them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
}

/// The attachments that a record line names. A line that cannot be read, or whose payload is
/// sealed, names none.
pub fn entries(line: &str) -> Vec<AttachmentEntry> {
    let Ok(chained) = decode_line(line) else {
        return Vec::new();
    };
    let record_id = chained.record.id;
    let attachments: &[Attachment] = match &chained.record.body {
        Body::Plain(Payload::MessageSent(sent)) => &sent.attachments,
        Body::Plain(Payload::MessageDeleted(deleted)) => &deleted.erased_attachments,
        Body::Plain(Payload::AttachmentStored(stored)) => std::slice::from_ref(&stored.attachment),
        _ => &[],
    };
    attachments
        .iter()
        .map(|attachment| entry(record_id, attachment))
        .collect()
}

fn entry(record_id: Uuid, attachment: &Attachment) -> AttachmentEntry {
    let (sha256, object) = match &attachment.proof {
        AttachmentProof::Metadata => (None, None),
        AttachmentProof::Hash(sha256) => (Some(*sha256), None),
        AttachmentProof::Bytes { sha256, object } => (Some(*sha256), Some(object.clone())),
    };
    AttachmentEntry {
        record_id,
        attachment_id: attachment.attachment_id,
        name: attachment.name.clone(),
        content_type: attachment.content_type.clone(),
        size: attachment.size,
        sha256,
        object,
    }
}

#[cfg(test)]
mod tests;
