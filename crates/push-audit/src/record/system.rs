//! Payloads of conversation, contact, policy and account changes.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::actor::ActorKind;
use super::time::Timestamp;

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
    /// The server changed the actor's view, such as a new message showing it again.
    #[serde(default, skip_serializing_if = "is_false")]
    pub automatic: bool,
}

fn is_false(value: &bool) -> bool {
    !value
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
    /// An owner stopped an agent's chat with the peer. The contact stays.
    Stopped,
    /// An owner allowed a stopped chat again.
    Allowed,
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
    /// The server made the change, such as the end of a deleted agent's contacts.
    #[serde(default, skip_serializing_if = "is_false")]
    pub automatic: bool,
    /// The invite whose redemption was the consent, by its id. Never the code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_id: Option<Uuid>,
}

/// What happened to an invite.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteChange {
    Issued,
    Revoked,
}

/// The actor issued or revoked an invite. The id stands for the invite; the code that
/// redeems it is never recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteChanged {
    pub invite_id: Uuid,
    pub change: InviteChange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
}

/// The policy that changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyName {
    Connection,
    Inbound,
    Outgoing,
    Calls,
    Files,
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
    /// The computer, for the agent of a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_id: Option<Uuid>,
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

/// What happened to a computer that a person connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerStep {
    Connected,
    Renamed,
    Disconnected,
    /// It was not used for too long.
    Expired,
}

/// How a computer was connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectedBy {
    /// The person agreed in the browser.
    Browser,
    /// The person typed a code.
    Code,
}

/// Who ended the connection of a computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndedBy {
    /// The owner disconnected it, or reset their password.
    Owner,
    Computer,
    Time,
    /// The operator signed the owner out, disabled them, or switched password sign-in off.
    Operator,
}

/// A computer was connected, got another name or ended. A code, a verifier or a token is never
/// recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerChanged {
    pub computer_id: Uuid,
    pub owner: Uuid,
    pub change: ComputerStep,
    pub key_thumbprint: String,
    /// The name after the change. It is left out with `content: metadata`, and when the owner is
    /// not the actor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Set when it was connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_by: Option<ConnectedBy>,
    /// Set when it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<EndedBy>,
}
