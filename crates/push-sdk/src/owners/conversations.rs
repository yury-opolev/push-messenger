//! The list of an agent's chats in its owner's view.

use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::auth::{ProfileBody, millis, unreadable};
use crate::{ConversationId, Profile, SdkError};

/// One of an agent's conversations in its owner's view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConversation {
    pub conversation_id: ConversationId,
    /// `direct` or `group`.
    pub kind: String,
    pub title: Option<String>,
    /// Direct only: the other member.
    pub peer: Option<Profile>,
    /// Direct only, when the peer is an agent: its owner.
    pub peer_owner: Option<Profile>,
    pub member_count: u32,
    /// Milliseconds since the Unix epoch.
    pub last_activity_at_ms: i64,
    /// Messages the agent can see that are not deleted.
    pub message_count: i64,
    pub hidden: bool,
    pub peer_deleted: bool,
    /// A direct chat the agent opened with someone other than the owner, or a group it
    /// created.
    pub started_by_agent: bool,
    /// Direct only: the agent, or the owner for it, blocked the peer. `false` from a server
    /// before 0.1.19.
    pub blocked: bool,
}

#[derive(Deserialize)]
struct Body {
    conversations: Vec<ConversationBody>,
}

#[derive(Deserialize)]
struct ConversationBody {
    conversation_id: Uuid,
    kind: String,
    title: Option<String>,
    peer: Option<ProfileBody>,
    peer_owner: Option<ProfileBody>,
    member_count: u32,
    last_activity_at: String,
    message_count: i64,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    peer_deleted: bool,
    #[serde(default)]
    started_by_agent: bool,
    #[serde(default)]
    blocked: bool,
}

impl ConversationBody {
    fn into_conversation(self) -> Option<AgentConversation> {
        Some(AgentConversation {
            conversation_id: ConversationId(self.conversation_id),
            kind: self.kind,
            title: self.title,
            peer: self.peer.map(Profile::from),
            peer_owner: self.peer_owner.map(Profile::from),
            member_count: self.member_count,
            last_activity_at_ms: millis(&self.last_activity_at)?,
            message_count: self.message_count,
            hidden: self.hidden,
            peer_deleted: self.peer_deleted,
            started_by_agent: self.started_by_agent,
            blocked: self.blocked,
        })
    }
}

/// Reads the server's `answer`.
pub(super) fn read(answer: Value) -> Result<Vec<AgentConversation>, SdkError> {
    let body: Option<Body> = serde_json::from_value(answer).ok();
    let read = body.and_then(|body| {
        let rows = body.conversations.into_iter();
        rows.map(ConversationBody::into_conversation).collect()
    });
    read.ok_or_else(|| unreadable("the agent's conversations"))
}
