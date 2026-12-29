//! An agent's settings, between message-svc and the API.

use chrono::{DateTime, Utc};
use push_proto::internal::v1 as internal;
use push_proto::v1::OutgoingPolicy;
use serde_json::{Value, json};

use super::malformed;
use crate::error::AuthError;
use crate::owner_inbound::{files_name, inbound_name};
use crate::templates::rfc3339;

/// An agent's settings as the API names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentSettings {
    /// One of [`INBOUND_POLICIES`].
    pub inbound: &'static str,
    /// One of [`INBOUND_POLICIES`]: who reaches the backend with files.
    pub files: &'static str,
    /// One of [`OUTGOING_POLICIES`] per kind of [`OUTGOING_KINDS`].
    pub outgoing: [&'static str; 4],
    /// When the pause of the agent's contact requests ends, while there is one.
    pub paused_until: Option<DateTime<Utc>>,
}

impl Default for AgentSettings {
    /// What an agent whose owner never changed anything has.
    fn default() -> Self {
        Self {
            inbound: "owner_only",
            files: "owner_only",
            outgoing: ["ask", "ask", "off", "off"],
            paused_until: None,
        }
    }
}

fn outgoing_name(policy: OutgoingPolicy) -> Result<&'static str, AuthError> {
    Ok(match policy {
        OutgoingPolicy::Allowed => "allowed",
        OutgoingPolicy::Ask => "ask",
        OutgoingPolicy::Off => "off",
        OutgoingPolicy::Unspecified => return Err(malformed("an outgoing policy")),
    })
}

pub(crate) fn settings_of(reply: internal::AgentSettingsReply) -> Result<AgentSettings, AuthError> {
    let paused_until = reply
        .contact_requests_paused_until
        .and_then(DateTime::from_timestamp_micros);
    let settings = reply
        .settings
        .ok_or_else(|| malformed("missing settings"))?;
    Ok(AgentSettings {
        inbound: inbound_name(settings.inbound())?,
        files: files_name(settings.files())?,
        outgoing: [
            outgoing_name(settings.requests())?,
            outgoing_name(settings.chats())?,
            outgoing_name(settings.groups())?,
            outgoing_name(settings.calls())?,
        ],
        paused_until,
    })
}

/// The outgoing policies as the API answers them, and when a pause of the agent's contact
/// requests ends, or null.
pub(super) fn outgoing_json(settings: AgentSettings) -> Value {
    let [requests, chats, groups, calls] = settings.outgoing;
    json!({
        "requests": requests,
        "chats": chats,
        "groups": groups,
        "calls": calls,
        "contact_requests_paused_until": settings.paused_until.map(rfc3339),
    })
}

#[cfg(test)]
mod tests {
    use push_proto::v1::{AgentSettings as WireSettings, InboundPolicy};

    use super::*;

    #[test]
    fn the_owner_sees_when_a_pause_of_contact_requests_ends() {
        let settings = WireSettings {
            inbound: InboundPolicy::OwnerOnly.into(),
            requests: OutgoingPolicy::Ask.into(),
            chats: OutgoingPolicy::Ask.into(),
            groups: OutgoingPolicy::Off.into(),
            calls: OutgoingPolicy::Off.into(),
            ..WireSettings::default()
        };
        let shown = |contact_requests_paused_until| {
            let reply = internal::AgentSettingsReply {
                settings: Some(settings),
                contact_requests_paused_until,
            };
            let shown = outgoing_json(settings_of(reply).unwrap());
            shown["contact_requests_paused_until"].clone()
        };
        assert_eq!(
            shown(Some(1_790_000_000_000_000)),
            "2026-09-21T14:13:20.000Z"
        );
        assert_eq!(shown(None), Value::Null);
    }
}
