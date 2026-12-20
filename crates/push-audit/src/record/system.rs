//! Payloads of conversation, contact, policy and account changes.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::actor::ActorKind;

/// A direct conversation or a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationKind {
    Direct,
    Group,
}

/// A new conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationCreated {
    pub conversation_kind: ConversationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// A group with a new title. With `content: metadata` the title is left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationRenamed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// How the members of a conversation changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MembershipChange {
    Added,
    Removed,
    Left,
    RoleChanged,
}

/// Members added, removed or leaving, or a new role. The record lists the members after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MembershipChanged {
    pub change: MembershipChange,
    pub members: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// The actor hid or showed a conversation again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationHidden {
    pub hidden: bool,
}

/// A step of a contact request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactChange {
    Requested,
    Accepted,
    Declined,
    Blocked,
    Unblocked,
    /// An owner ended an agent's contact or its own request.
    Removed,
}

/// Who decided for an agent, when the agent did not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decider {
    /// The agent's owner.
    Owner,
    /// The agent's connection policy, at once.
    Policy,
}

/// A contact request or decision between the actor and a peer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactChanged {
    pub peer: Uuid,
    pub change: ContactChange,
    /// Set when the actor is an agent and its owner or its policy decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<Decider>,
}

/// The policy that changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyName {
    Connection,
    Inbound,
    Outgoing,
    Calls,
}

/// A new policy value for an account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyChanged {
    pub subject: Uuid,
    pub policy: PolicyName,
    pub value: String,
    pub policy_version: String,
}

/// An agent enrolled by its owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEnrolled {
    pub agent: Uuid,
    pub owner: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_thumbprint: Option<String>,
}

/// A deleted person or agent. Its records stay for `retention.deletedAccountDays`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDeleted {
    pub account: Uuid,
    pub account_kind: ActorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Uuid>,
}

/// A decision of a person on a held action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approved,
    Declined,
}

/// An owner approved or declined an action that an agent's policy held.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldActionDecided {
    /// The `action_id` of the `agent.action` record that was held.
    pub action_id: Uuid,
    pub decision: Decision,
    pub approver: Uuid,
}
