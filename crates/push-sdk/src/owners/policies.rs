//! An agent's outgoing policies, as its owner reads and changes them.

use crate::SdkError;
use crate::auth::{millis, unreadable};
use crate::outgoing::OutgoingPolicy;

/// An agent's outgoing policy, one per kind of action (spec 2026-11-09 proactive agents).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutgoingPolicies {
    /// Contact requests.
    pub requests: OutgoingPolicy,
    /// New direct chats with someone other than the owner.
    pub chats: OutgoingPolicy,
    /// Creating groups and adding members to them.
    pub groups: OutgoingPolicy,
    /// Calls to someone other than the owner.
    pub calls: OutgoingPolicy,
    /// While too many of the agent's contact requests were refused or declined: when it can send
    /// them again, in milliseconds since the Unix epoch.
    pub contact_requests_paused_until_ms: Option<i64>,
}

/// A change of an agent's outgoing policy: the kinds given change, the others stay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct OutgoingPolicyUpdate {
    pub requests: Option<OutgoingPolicy>,
    pub chats: Option<OutgoingPolicy>,
    pub groups: Option<OutgoingPolicy>,
    pub calls: Option<OutgoingPolicy>,
}

pub(super) fn outgoing_policies(answer: &serde_json::Value) -> Result<OutgoingPolicies, SdkError> {
    let read = |kind: &str| {
        answer[kind]
            .as_str()
            .and_then(OutgoingPolicy::from_name)
            .ok_or_else(|| unreadable("the agent's outgoing policy"))
    };
    Ok(OutgoingPolicies {
        requests: read("requests")?,
        chats: read("chats")?,
        groups: read("groups")?,
        calls: read("calls")?,
        contact_requests_paused_until_ms: answer["contact_requests_paused_until"]
            .as_str()
            .and_then(millis),
    })
}
