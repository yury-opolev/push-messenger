//! Payloads of messages, edits, deletes, attachments and calls.
//!
//! With `content: metadata`, bodies are left out: they are `None` and do not appear in the line.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::time::Timestamp;
use crate::hash::Hash;
use crate::label::Label;

/// The content type of a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentType {
    Text,
    /// A rich message or card, with its JSON as the body.
    Rich,
    /// An answer to a card.
    Answer,
}

/// A text, rich or card message, or a card answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSent {
    pub message_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_msg_id: Option<Uuid>,
    pub content_type: ContentType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<CardAnswer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
}

/// The options chosen on a card, in the order given. They are metadata, so they stay with
/// `content: metadata`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardAnswer {
    pub card_message_id: Uuid,
    pub option_ids: Vec<String>,
}

/// An edit, with the body before and after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageEdited {
    pub message_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// A delete, with what it erased from chat storage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageDeleted {
    pub message_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erased_body: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub erased_attachments: Vec<Attachment>,
}

/// An attachment of a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "AttachmentFields", into = "AttachmentFields")]
pub struct Attachment {
    pub attachment_id: Uuid,
    pub name: String,
    pub content_type: String,
    pub size: u64,
    pub proof: AttachmentProof,
}

/// What the trail keeps of an attachment's bytes, as `attachments` in the settings says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachmentProof {
    /// `metadata`: neither `sha256` nor `object`.
    Metadata,
    /// `hash`: the SHA-256 of the bytes, as `sha256`, for proof without the bytes.
    Hash(Hash),
    /// `bytes`: `sha256`, and `object`, the archive object that holds a copy of the bytes.
    Bytes { sha256: Hash, object: String },
}

/// An attachment as its line holds it.
#[derive(Serialize, Deserialize)]
struct AttachmentFields {
    attachment_id: Uuid,
    name: String,
    content_type: String,
    size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<Hash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    object: Option<String>,
}

impl TryFrom<AttachmentFields> for Attachment {
    type Error = &'static str;

    fn try_from(fields: AttachmentFields) -> Result<Self, Self::Error> {
        let proof = match (fields.sha256, fields.object) {
            (None, None) => AttachmentProof::Metadata,
            (Some(sha256), None) => AttachmentProof::Hash(sha256),
            (Some(sha256), Some(object)) => AttachmentProof::Bytes { sha256, object },
            (None, Some(_)) => return Err("an attachment copy needs its sha256"),
        };
        Ok(Attachment {
            attachment_id: fields.attachment_id,
            name: fields.name,
            content_type: fields.content_type,
            size: fields.size,
            proof,
        })
    }
}

impl From<Attachment> for AttachmentFields {
    fn from(attachment: Attachment) -> Self {
        let (sha256, object) = match attachment.proof {
            AttachmentProof::Metadata => (None, None),
            AttachmentProof::Hash(sha256) => (Some(sha256), None),
            AttachmentProof::Bytes { sha256, object } => (Some(sha256), Some(object)),
        };
        AttachmentFields {
            attachment_id: attachment.attachment_id,
            name: attachment.name,
            content_type: attachment.content_type,
            size: attachment.size,
            sha256,
            object,
        }
    }
}

/// An attachment kept for the trail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentStored {
    pub message_id: Uuid,
    pub attachment: Attachment,
}

/// A person or agent read an attachment. The record's actor is the reader.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentAccessed {
    pub message_id: Uuid,
    pub attachment_id: Uuid,
}

/// Which way a call went, seen from the actor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

/// The metadata of a finished call. Audio and transcripts are never recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallEnded {
    pub call_id: Uuid,
    pub peer: Uuid,
    pub direction: CallDirection,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<Timestamp>,
    pub ended_at: Timestamp,
    pub duration_s: u64,
    pub outcome: Label,
    pub started_by_agent: bool,
}
