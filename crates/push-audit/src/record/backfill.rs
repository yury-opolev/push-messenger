//! Payloads of the one-time backfill of messages that were stored before the trail.
//!
//! A backfilled record is written when the backfill runs, so its `occurred_at` is the backfill
//! time. The time the chat database holds is kept apart, as stored: the trail did not witness it.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::chat::{Attachment, CardAnswer, ContentType};
use super::system::ConversationKind;
use super::time::Timestamp;

/// The backfill began. It has no family, so it is always recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillStarted {
    /// The time the backfill began: what its records say of when they were written.
    pub cutoff: Timestamp,
}

/// The backfill ended, with what it recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillFinished {
    pub cutoff: Timestamp,
    pub conversations: u64,
    pub messages: u64,
}

/// A conversation that was recorded when the backfill ran. The record lists its current
/// members, not the ones it had when it was created.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationBackfilled {
    pub conversation_kind: ConversationKind,
    /// With `content: metadata` the title is left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The creation time as the chat database stores it. The trail did not witness it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_created_at: Option<Timestamp>,
}

/// A message that was live when the backfill ran, as it is now: an edited message keeps its
/// latest body and earlier versions are not reconstructed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBackfilled {
    pub message_id: Uuid,
    pub content_type: ContentType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<CardAnswer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    /// The send time as the chat database stores it, not witnessed by the trail. It is never
    /// the record's `occurred_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_sent_at: Option<Timestamp>,
    /// The message was edited after it was sent.
    #[serde(default, skip_serializing_if = "is_false")]
    pub edited: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}
