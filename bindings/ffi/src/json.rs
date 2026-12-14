//! The data push-sdk's bindings hand to apps (spec §8.5), as JSON, in one place: the Node
//! binding gives these values to JavaScript as objects and the C binding as UTF-8 strings,
//! so both show the same fields and, above all, the same error codes as
//! [`SdkError::code`].
//!
//! Field names and enum values are camelCase (`clientMsgId`, `"requestedOut"`); error
//! codes keep the SDK's snake_case (`"wrong_key"`). Ids are UUID strings; times are
//! microseconds since the Unix epoch, as in the SDK (they stay below 2^53, so JavaScript
//! numbers hold them exactly), except fields named `…Ms` (activity, presence and calls),
//! which are milliseconds. Bytes (an image's thumbnail and SHA-256, an image to send) are
//! standard, padded base64. The schema is documented in `docs/sdk-bindings.md`.
//!
//! Nothing here logs. The database key never passes through JSON: the bindings take it as
//! bytes ([`config`]).

use std::str::FromStr;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use push_sdk::{
    Account, Activity, ActivityState, AgentSettings, AttachmentInfo, AttachmentLink, CallDirection,
    CallEvent, CallState, CallStatus, ConnectionState, Contact, ContactState, Conversation,
    ConversationKind, DatabaseKey, Device, Event, IceCandidate, ImageUpload, InboundPolicy, Invite,
    Message, MessageKind, MessageStatus, OutboxKind, OutgoingAction, OutgoingKind, OutgoingPolicy,
    OutgoingState, Platform, Presence, PresenceState, Profile, SdkError, SdpKind,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// An error: `{"code", "message", "retryable", "retryAfterS"}`. `code` is
/// [`SdkError::code`], identical in Rust, Node and C.
pub fn error(error: &SdkError) -> Value {
    let retry_after_s = match error {
        SdkError::Server { retry_after_s, .. } => *retry_after_s,
        _ => None,
    };
    json!({
        "code": error.code(),
        "message": error.to_string(),
        "retryable": error.is_retryable(),
        "retryAfterS": retry_after_s,
    })
}

/// `{"state": "offline" | "connecting" | "connected" | "reconnecting" | "signedOut" |
/// "deviceRemoved" | "openedElsewhere"}`, with `attempt` and `retryInMs` while
/// reconnecting.
pub fn connection_state(state: ConnectionState) -> Value {
    let name = match state {
        ConnectionState::Offline => "offline",
        ConnectionState::Connecting => "connecting",
        ConnectionState::Connected => "connected",
        ConnectionState::Reconnecting {
            attempt,
            retry_in_ms,
        } => {
            return json!({
                "state": "reconnecting",
                "attempt": attempt,
                "retryInMs": retry_in_ms,
            });
        }
        ConnectionState::SignedOut => "signedOut",
        ConnectionState::DeviceRemoved => "deviceRemoved",
        ConnectionState::OpenedElsewhere => "openedElsewhere",
    };
    json!({ "state": name })
}

pub fn account(account: &Account) -> Value {
    json!({
        "userId": account.user_id.to_string(),
        "deviceId": account.device_id.to_string(),
    })
}

/// The owner's agent list: camelCase fields, including the effective `limit`.
pub fn owned_agents(list: &push_sdk::OwnedAgents) -> Value {
    json!({
        "limit": list.limit,
        "agents": list.agents.iter().map(|agent| json!({
            "userId": agent.user_id.to_string(), "handle": agent.handle,
            "displayName": agent.display_name, "kind": agent.kind,
            "ownerUserId": agent.owner_user_id.to_string(), "state": agent.state,
            "expiresAt": agent.expires_at, "clientAppId": agent.client_app_id,
            "credential": agent.credential, "keyThumbprint": agent.key_thumbprint,
            "devices": agent.devices.iter().map(|device| json!({
                "deviceId": device.device_id.to_string(), "name": device.name,
                "platform": device.platform, "createdAt": device.created_at,
                "lastSeenAt": device.last_seen_at,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod owned_agent_contract {
    #[test]
    fn owned_agents_keeps_the_effective_limit_in_bindings() {
        let list: push_sdk::OwnedAgents = serde_json::from_value(serde_json::json!({
            "limit":10,"agents":[{
                "user_id":"0190f5c4-0000-7000-8000-000000000001",
                "owner_user_id":"0190f5c4-0000-7000-8000-000000000002",
                "handle":"worker","display_name":"Worker","kind":"agent","state":"active",
                "expires_at":null,"client_app_id":null,"credential":"agent-key",
                "key_thumbprint":"thumbprint","devices":[{
                    "device_id":"0190f5c4-0000-7000-8000-000000000003",
                    "name":"Machine","platform":"desktop","created_at":"2026-12-14T10:00:00Z",
                    "last_seen_at":null
                }]
            }]
        }))
        .unwrap();
        let shown = super::owned_agents(&list);
        assert_eq!(shown["limit"], 10);
        assert_eq!(
            shown["agents"][0]["userId"],
            list.agents[0].user_id.to_string()
        );
        assert_eq!(shown["agents"][0]["displayName"], "Worker");
        assert_eq!(shown["agents"][0]["keyThumbprint"], "thumbprint");
        assert_eq!(
            shown["agents"][0]["devices"][0]["createdAt"],
            "2026-12-14T10:00:00Z"
        );
        assert!(shown["agents"][0]["devices"][0]["lastSeenAt"].is_null());
    }
}

pub fn message(message: &Message) -> Value {
    let kind = match message.kind {
        MessageKind::Text => "text",
        MessageKind::System => "system",
        MessageKind::Rich => "rich",
        MessageKind::Answer => "answer",
    };
    let status = match message.status {
        MessageStatus::Pending => "pending",
        MessageStatus::Sent => "sent",
        MessageStatus::Delivered => "delivered",
        MessageStatus::Read => "read",
        MessageStatus::Received => "received",
    };
    json!({
        "conversationId": message.conversation_id.to_string(),
        "clientMsgId": message.client_msg_id.to_string(),
        "messageId": message.message_id.map(|id| id.to_string()),
        "seq": message.seq,
        "senderId": message.sender_id.to_string(),
        "kind": kind,
        "body": message.body,
        "clientTs": message.client_ts,
        "serverTs": message.server_ts,
        "editedAt": message.edited_at,
        "deleted": message.deleted,
        "status": status,
        "answerSeq": message.answer_seq,
        "cardSeq": message.card_seq,
        "attachments": list(&message.attachments, attachment),
    })
}

/// An image on a message: `{id, mediaType, size, width, height, thumbnail, sha256}`, the
/// thumbnail (a WebP image) and the SHA-256 (32 bytes) as base64.
pub fn attachment(attachment: &AttachmentInfo) -> Value {
    json!({
        "id": attachment.id.to_string(),
        "mediaType": attachment.media_type,
        "size": attachment.size,
        "width": attachment.width,
        "height": attachment.height,
        "thumbnail": base64(&attachment.thumbnail),
        "sha256": base64(&attachment.sha256),
    })
}

/// `{url, expiresAt}`: a link to a full image that needs no token until it expires; never
/// log it.
pub fn attachment_link(link: &AttachmentLink) -> Value {
    json!({ "url": link.url, "expiresAt": link.expires_at })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ImageFields {
    media_type: String,
    data: String,
}

/// The images to send from `[{"mediaType", "data"}]`, `data` the image's bytes as base64
/// (standard alphabet, padded). The SDK checks the images themselves.
pub fn images(value: Value) -> Result<Vec<ImageUpload>, SdkError> {
    let fields: Vec<ImageFields> = serde_json::from_value(value)
        .map_err(|error| SdkError::Invalid(format!("images: {error}")))?;
    fields
        .into_iter()
        .map(|image| {
            let bytes = from_base64(&image.data)
                .ok_or_else(|| SdkError::Invalid("an image's data is not base64".to_owned()))?;
            Ok(ImageUpload {
                bytes,
                media_type: image.media_type,
            })
        })
        .collect()
}

/// `bytes` as standard, padded base64.
fn base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// The bytes of standard, padded base64; `None` for anything else.
fn from_base64(text: &str) -> Option<Vec<u8>> {
    STANDARD.decode(text).ok()
}

pub fn conversation(conversation: &Conversation) -> Value {
    let kind = match conversation.kind {
        ConversationKind::Direct => "direct",
        ConversationKind::Group => "group",
        ConversationKind::Unknown => "unknown",
    };
    json!({
        "id": conversation.id.to_string(),
        "kind": kind,
        "peer": conversation.peer.map(|peer| peer.to_string()),
        "title": conversation.title,
        "lastSeq": conversation.last_seq,
        "readSeq": conversation.read_seq,
        "unread": conversation.unread,
        "peerDeliveredSeq": conversation.peer_delivered_seq,
        "peerReadSeq": conversation.peer_read_seq,
        "updatedAt": conversation.updated_at,
        "hidden": conversation.hidden,
        "peerDeleted": conversation.peer_deleted,
    })
}

pub fn contact(contact: &Contact) -> Value {
    json!({ "userId": contact.user_id.to_string(), "state": contact_state(contact.state) })
}

fn contact_state(state: ContactState) -> &'static str {
    match state {
        ContactState::None => "none",
        ContactState::RequestedOut => "requestedOut",
        ContactState::RequestedIn => "requestedIn",
        ContactState::Accepted => "accepted",
        ContactState::Blocked => "blocked",
    }
}

pub fn invite(invite: &Invite) -> Value {
    json!({
        "code": invite.code,
        "expiresAt": invite.expires_at,
        "maxUses": invite.max_uses,
        "uses": invite.uses,
    })
}

pub fn profile(profile: &Profile) -> Value {
    json!({
        "userId": profile.user_id.to_string(),
        "handle": profile.handle,
        "displayName": profile.display_name,
        "kind": profile.kind,
        "ownerUserId": profile.owner_user_id.map(|id| id.to_string()),
        "ownerDisplayName": profile.owner_display_name,
        "ownerHandle": profile.owner_handle,
        "deleted": profile.deleted,
    })
}

pub fn device(device: &Device) -> Value {
    json!({
        "deviceId": device.device_id.to_string(),
        "name": device.name,
        "platform": device.platform,
        "createdAt": device.created_at,
        "lastSeenAt": device.last_seen_at,
        "current": device.current,
    })
}

/// Another member's live activity: `{conversationId, userId, state, label, expiresAtMs}`.
/// `expiresAtMs` is milliseconds since the Unix epoch on this device's clock.
pub fn activity(activity: &Activity) -> Value {
    let state = match activity.state {
        ActivityState::Typing => "typing",
        ActivityState::Working => "working",
        ActivityState::Waiting => "waiting",
        ActivityState::Idle => "idle",
    };
    json!({
        "conversationId": activity.conversation_id.to_string(),
        "userId": activity.user_id.to_string(),
        "state": state,
        "label": activity.label,
        "expiresAtMs": activity.expires_at_ms,
    })
}

/// `{userId, state, lastSeenMs}`: `state` is `unknown`, `online` or `offline`;
/// `lastSeenMs` (offline only, else `null`) is milliseconds since the Unix epoch.
pub fn presence(presence: &Presence) -> Value {
    let state = match presence.state {
        PresenceState::Unknown => "unknown",
        PresenceState::Online => "online",
        PresenceState::Offline => "offline",
    };
    json!({
        "userId": presence.user_id.to_string(),
        "state": state,
        "lastSeenMs": presence.last_seen_ms,
    })
}

/// `{candidate, sdpMid, sdpMLineIndex, usernameFragment, endOfCandidates}`, as an
/// `RTCIceCandidateInit` plus the end-of-candidates flag.
pub fn ice_candidate(candidate: &IceCandidate) -> Value {
    json!({
        "candidate": candidate.candidate,
        "sdpMid": candidate.sdp_mid,
        "sdpMLineIndex": candidate.sdp_mline_index,
        "usernameFragment": candidate.username_fragment,
        "endOfCandidates": candidate.end_of_candidates,
    })
}

/// `{callId, peerUserId, direction, status, offerSdp, expiresAtMs, answeredAtMs,
/// thisDevice}`: `direction` is `incoming` or `outgoing`, `status` `ringing` or `active`.
pub fn call_state(state: &CallState) -> Value {
    let direction = match state.direction {
        CallDirection::Incoming => "incoming",
        CallDirection::Outgoing => "outgoing",
    };
    let status = match state.status {
        CallStatus::Ringing => "ringing",
        CallStatus::Active => "active",
    };
    json!({
        "callId": state.call_id.to_string(),
        "peerUserId": state.peer_user_id.to_string(),
        "direction": direction,
        "status": status,
        "offerSdp": state.offer_sdp,
        "expiresAtMs": state.expires_at_ms,
        "answeredAtMs": state.answered_at_ms,
        "thisDevice": state.this_device,
    })
}

/// A call event: `{"type": "incoming" | "accepted" | "taken" | "ended" | "peerIce" |
/// "peerRenegotiate" | "error" | "synced" | "historyChanged", …}` (see
/// `docs/sdk-bindings.md`). The SDP and candidates are included: the app needs them.
pub fn call_event(event: &CallEvent) -> Value {
    let sdp_kind = |kind: &SdpKind| match kind {
        SdpKind::Offer => "offer",
        SdpKind::Answer => "answer",
    };
    match event {
        CallEvent::Incoming {
            call_id,
            caller_id,
            offer_sdp,
            expires_at_ms,
        } => json!({
            "type": "incoming",
            "callId": call_id.to_string(),
            "callerId": caller_id.to_string(),
            "offerSdp": offer_sdp,
            "expiresAtMs": expires_at_ms,
        }),
        CallEvent::Accepted {
            call_id,
            answer_sdp,
            answered_device_id,
        } => json!({
            "type": "accepted",
            "callId": call_id.to_string(),
            "answerSdp": answer_sdp,
            "answeredDeviceId": answered_device_id.to_string(),
        }),
        CallEvent::Taken { call_id } => {
            json!({"type": "taken", "callId": call_id.to_string()})
        }
        CallEvent::Ended {
            call_id,
            reason,
            duration_s,
        } => json!({
            "type": "ended",
            "callId": call_id.to_string(),
            "reason": reason.as_str(),
            "durationS": duration_s,
        }),
        CallEvent::PeerIce { call_id, candidate } => json!({
            "type": "peerIce",
            "callId": call_id.to_string(),
            "candidate": ice_candidate(candidate),
        }),
        CallEvent::PeerRenegotiate { call_id, sdp, kind } => json!({
            "type": "peerRenegotiate",
            "callId": call_id.to_string(),
            "sdp": sdp,
            "kind": sdp_kind(kind),
        }),
        CallEvent::Error {
            call_id,
            error: failure,
            ..
        } => json!({
            "type": "error",
            "callId": call_id.to_string(),
            "error": error(failure),
        }),
        CallEvent::Synced { calls, gone } => json!({
            "type": "synced",
            "calls": list(calls, call_state),
            "gone": gone.iter().map(ToString::to_string).collect::<Vec<_>>(),
        }),
        CallEvent::HistoryChanged { latest_ended_at_ms } => json!({
            "type": "historyChanged",
            "latestEndedAtMs": latest_ended_at_ms,
        }),
    }
}

/// Each of `items` with `shape`, as an array.
pub fn list<T>(items: &[T], shape: impl Fn(&T) -> Value) -> Value {
    Value::Array(items.iter().map(shape).collect())
}

/// An event: `{"type": …}` and its fields (see `docs/sdk-bindings.md`).
pub fn event(event: &Event) -> Value {
    match event {
        Event::ConnectionStateChanged(state) => {
            let mut value = connection_state(*state);
            value["type"] = json!("connectionStateChanged");
            value
        }
        Event::MessageAdded(added) => json!({"type": "messageAdded", "message": message(added)}),
        Event::MessageSent(sent) => json!({"type": "messageSent", "message": message(sent)}),
        Event::MessageEdited(edited) => {
            json!({"type": "messageEdited", "message": message(edited)})
        }
        Event::MessageDeleted(deleted) => {
            json!({"type": "messageDeleted", "message": message(deleted)})
        }
        Event::SendFailed {
            conversation_id,
            client_msg_id,
            kind,
            error: failure,
        } => {
            let kind = match kind {
                OutboxKind::Send => "send",
                OutboxKind::Edit => "edit",
                OutboxKind::Delete => "delete",
            };
            json!({
                "type": "sendFailed",
                "conversationId": conversation_id.to_string(),
                "clientMsgId": client_msg_id.to_string(),
                "kind": kind,
                "error": error(failure),
            })
        }
        Event::ReceiptChanged {
            conversation_id,
            peer_delivered_seq,
            peer_read_seq,
        } => json!({
            "type": "receiptChanged",
            "conversationId": conversation_id.to_string(),
            "peerDeliveredSeq": peer_delivered_seq,
            "peerReadSeq": peer_read_seq,
        }),
        Event::ConversationChanged(changed) => {
            json!({"type": "conversationChanged", "conversation": conversation(changed)})
        }
        Event::ContactChanged(changed) => {
            json!({"type": "contactChanged", "contact": contact(changed)})
        }
        Event::SignedOut => json!({"type": "signedOut"}),
        Event::DeviceRemoved => json!({"type": "deviceRemoved"}),
        Event::OpenedElsewhere => json!({"type": "openedElsewhere"}),
        Event::EventsLost => json!({"type": "eventsLost"}),
        Event::ActivityChanged(changed) => {
            json!({"type": "activityChanged", "activity": activity(changed)})
        }
        Event::PresenceChanged(changed) => {
            json!({"type": "presenceChanged", "presence": presence(changed)})
        }
        Event::Call(call) => json!({"type": "call", "call": call_event(call)}),
        Event::AgentRequestWaiting { agent, requester } => json!({
            "type": "agentRequestWaiting",
            "agentId": agent.to_string(),
            "requesterId": requester.to_string(),
        }),
        Event::AgentContactChanged { agent, user, state } => json!({
            "type": "agentContactChanged",
            "agentId": agent.to_string(),
            "userId": user.to_string(),
            "state": contact_state(*state),
        }),
        Event::AgentSettingsChanged(settings) => json!({
            "type": "agentSettingsChanged",
            "settings": agent_settings(settings),
        }),
        Event::OutgoingActionChanged(action) => json!({
            "type": "outgoingActionChanged",
            "action": outgoing_action(action),
        }),
    }
}

fn outgoing_policy(policy: OutgoingPolicy) -> &'static str {
    match policy {
        OutgoingPolicy::Allowed => "allowed",
        OutgoingPolicy::Ask => "ask",
        OutgoingPolicy::Off => "off",
    }
}

/// `{"inbound": "ownerOnly" | "ownerAgents" | "contacts", "requests", "chats", "groups",
/// "calls"}`, each of the last four `"allowed"`, `"ask"` or `"off"`.
pub fn agent_settings(settings: &AgentSettings) -> Value {
    let inbound = match settings.inbound {
        InboundPolicy::OwnerOnly => "ownerOnly",
        InboundPolicy::OwnerAgents => "ownerAgents",
        InboundPolicy::Contacts => "contacts",
    };
    json!({
        "inbound": inbound,
        "requests": outgoing_policy(settings.requests),
        "chats": outgoing_policy(settings.chats),
        "groups": outgoing_policy(settings.groups),
        "calls": outgoing_policy(settings.calls),
    })
}

/// `{"actionId", "agentId", "kind", "targetId", "conversationId", "title", "memberIds",
/// "state", "error", "createdAtMs", "resolvedAtMs"}`.
pub fn outgoing_action(action: &OutgoingAction) -> Value {
    let kind = match action.kind {
        OutgoingKind::Request => "request",
        OutgoingKind::Chat => "chat",
        OutgoingKind::Group => "group",
        OutgoingKind::Invite => "invite",
        OutgoingKind::Call => "call",
    };
    let state = match action.state {
        OutgoingState::Waiting => "waiting",
        OutgoingState::Approved => "approved",
        OutgoingState::OwnerDeclined => "ownerDeclined",
        OutgoingState::Expired => "expired",
        OutgoingState::Failed => "failed",
    };
    json!({
        "actionId": action.action_id,
        "agentId": action.agent.to_string(),
        "kind": kind,
        "targetId": action.target.map(|target| target.to_string()),
        "conversationId": action.conversation.map(|conversation| conversation.to_string()),
        "title": action.title,
        "memberIds": action.members.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "state": state,
        "error": action.error,
        "createdAtMs": action.created_at_ms,
        "resolvedAtMs": action.resolved_at_ms,
    })
}

/// The settings an app opens a client with, as the bindings receive them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfigFields {
    auth_url: String,
    socket_url: String,
    database_path: String,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    request_timeout_ms: Option<u64>,
    #[serde(default)]
    allow_insecure_transport: bool,
    #[serde(default)]
    attachments: bool,
}

/// A [`push_sdk::Config`] from `{"authUrl", "socketUrl", "databasePath", "host"?,
/// "requestTimeoutMs"?, "allowInsecureTransport"?, "attachments"?}` and, apart from the
/// JSON so it never sits in a string, the database key's 32 bytes. An unknown field is
/// refused, so a misspelt setting is not silently dropped.
pub fn config(value: Value, database_key: Option<&[u8]>) -> Result<push_sdk::Config, SdkError> {
    let fields: ConfigFields = serde_json::from_value(value)
        .map_err(|error| SdkError::Invalid(format!("config: {error}")))?;
    let mut config =
        push_sdk::Config::new(&fields.auth_url, &fields.socket_url, &fields.database_path);
    config.host = fields.host.filter(|host| !host.is_empty());
    if let Some(timeout) = fields.request_timeout_ms {
        config.request_timeout = Duration::from_millis(timeout);
    }
    config.allow_insecure_transport = fields.allow_insecure_transport;
    config.attachments = fields.attachments;
    config.database_key = database_key.map(DatabaseKey::from_bytes).transpose()?;
    Ok(config)
}

/// `"ios"`, `"android"`, `"web"`, `"desktop"` or `"other"`.
pub fn platform(name: &str) -> Result<Platform, SdkError> {
    Ok(match name {
        "ios" => Platform::Ios,
        "android" => Platform::Android,
        "web" => Platform::Web,
        "desktop" => Platform::Desktop,
        "other" => Platform::Other,
        _ => return Err(SdkError::Invalid(format!("unknown platform {name:?}"))),
    })
}

/// `"typing"`, `"working"`, `"waiting"` or `"idle"`.
pub fn activity_state(name: &str) -> Result<ActivityState, SdkError> {
    Ok(match name {
        "typing" => ActivityState::Typing,
        "working" => ActivityState::Working,
        "waiting" => ActivityState::Waiting,
        "idle" => ActivityState::Idle,
        _ => {
            return Err(SdkError::Invalid(format!(
                "unknown activity state {name:?}"
            )));
        }
    })
}

/// An id from its UUID string; `invalid` naming `what` otherwise.
pub fn id<T: FromStr>(text: &str, what: &str) -> Result<T, SdkError> {
    text.parse()
        .map_err(|_| SdkError::Invalid(format!("{what} is not an id")))
}

#[cfg(test)]
mod tests {
    use push_sdk::{ClientMsgId, ConversationId, DeviceId, UserId};

    use super::*;

    #[test]
    fn errors_carry_the_sdk_codes_unchanged() {
        let cases = [
            SdkError::Timeout,
            SdkError::UnexpectedAnswer("x".to_owned()),
            SdkError::ConnectionBusy,
            SdkError::EncryptionUnavailable,
            SdkError::WrongKey,
            SdkError::Offline,
            SdkError::Invalid("empty".to_owned()),
            SdkError::Server {
                code: "rate_limited".to_owned(),
                message: "slow down".to_owned(),
                retryable: true,
                retry_after_s: Some(7),
                action_id: None,
            },
        ];
        for case in &cases {
            let shown = error(case);
            assert_eq!(shown["code"], case.code(), "{case:?}");
            assert_eq!(shown["retryable"], case.is_retryable(), "{case:?}");
        }
        assert_eq!(error(&cases[0])["code"], "timeout");
        assert_eq!(error(&cases[0])["retryable"], false);
        assert_eq!(error(&cases[1])["retryable"], false);
        assert_eq!(error(&cases[2])["retryable"], true);
        assert_eq!(error(&cases[3])["code"], "encryption_unavailable");
        assert_eq!(error(&cases[4])["code"], "wrong_key");
        assert_eq!(error(&cases[7])["retryAfterS"], 7);
        assert_eq!(error(&cases[0])["retryAfterS"], Value::Null);
    }

    #[test]
    fn events_have_a_type_and_camel_case_fields() {
        let state = event(&Event::ConnectionStateChanged(
            ConnectionState::Reconnecting {
                attempt: 2,
                retry_in_ms: 1500,
            },
        ));
        assert_eq!(
            state,
            json!({"type": "connectionStateChanged", "state": "reconnecting", "attempt": 2, "retryInMs": 1500})
        );
        let (conversation_id, client_msg_id) = (ConversationId::new(), ClientMsgId::new());
        let failed = event(&Event::SendFailed {
            conversation_id,
            client_msg_id,
            kind: OutboxKind::Edit,
            error: SdkError::Server {
                code: "not_contact".to_owned(),
                message: "not a contact".to_owned(),
                retryable: false,
                retry_after_s: None,
                action_id: None,
            },
        });
        assert_eq!(failed["type"], "sendFailed");
        assert_eq!(failed["clientMsgId"], client_msg_id.to_string());
        assert_eq!(failed["kind"], "edit");
        assert_eq!(failed["error"]["code"], "not_contact");
        assert_eq!(event(&Event::EventsLost), json!({"type": "eventsLost"}));
        let sender = UserId::new();
        let text = Message {
            conversation_id,
            client_msg_id,
            message_id: None,
            seq: Some(4),
            sender_id: sender,
            kind: MessageKind::Text,
            body: Some("hi".to_owned()),
            client_ts: None,
            server_ts: Some(1_760_000_000_000_000),
            edited_at: None,
            deleted: false,
            status: MessageStatus::Received,
            answer_seq: None,
            card_seq: None,
            attachments: Vec::new(),
        };
        let added = event(&Event::MessageAdded(text.clone()));
        assert_eq!(added["message"]["senderId"], sender.to_string());
        assert_eq!(added["message"]["serverTs"], 1_760_000_000_000_000_i64);
        assert_eq!(added["message"]["messageId"], Value::Null);
        assert_eq!(added["message"]["status"], "received");
        assert_eq!(added["message"]["answerSeq"], Value::Null);
        let answer = |kind, answer_seq, card_seq| {
            message(&Message {
                kind,
                answer_seq,
                card_seq,
                ..text.clone()
            })
        };
        let card = answer(MessageKind::Rich, Some(5), None);
        assert_eq!(
            (&card["kind"], &card["answerSeq"]),
            (&json!("rich"), &json!(5))
        );
        let reply = answer(MessageKind::Answer, None, Some(4));
        assert_eq!(
            (&reply["kind"], &reply["cardSeq"]),
            (&json!("answer"), &json!(4))
        );
        let account = account(&Account {
            user_id: sender,
            device_id: DeviceId::new(),
        });
        assert_eq!(account["userId"], sender.to_string());
    }

    #[test]
    fn a_message_lists_its_attachments_with_the_bytes_as_base64() {
        let id = push_sdk::AttachmentId::new();
        let shown = message(&Message {
            conversation_id: ConversationId::new(),
            client_msg_id: ClientMsgId::new(),
            message_id: None,
            seq: Some(1),
            sender_id: UserId::new(),
            kind: MessageKind::Text,
            body: Some("look".to_owned()),
            client_ts: None,
            server_ts: None,
            edited_at: None,
            deleted: false,
            status: MessageStatus::Received,
            answer_seq: None,
            card_seq: None,
            attachments: vec![AttachmentInfo {
                id,
                media_type: "image/png".to_owned(),
                size: 70,
                width: 3,
                height: 2,
                thumbnail: b"RIFF\x0c\0\0\0WEBPfake".to_vec(),
                sha256: vec![0xff; 32],
            }],
        });
        assert_eq!(
            shown["attachments"],
            json!([{
                "id": id.to_string(),
                "mediaType": "image/png",
                "size": 70,
                "width": 3,
                "height": 2,
                "thumbnail": "UklGRgwAAABXRUJQZmFrZQ==",
                "sha256": "//////////////////////////////////////////8=",
            }])
        );
        assert_eq!(
            attachment_link(&AttachmentLink {
                url: "https://push.example/v1/attachments/x?sig=s".to_owned(),
                expires_at: 1_760_000_300_000_000,
            }),
            json!({"url": "https://push.example/v1/attachments/x?sig=s",
                   "expiresAt": 1_760_000_300_000_000_i64})
        );
    }

    #[test]
    fn images_to_send_come_as_media_types_and_base64_data() {
        let parsed = images(json!([
            {"mediaType": "image/png", "data": "iVBORw0KGgo="},
            {"mediaType": "image/gif", "data": "R0lG"},
        ]))
        .unwrap();
        assert_eq!(
            parsed,
            vec![
                ImageUpload {
                    bytes: b"\x89PNG\r\n\x1a\n".to_vec(),
                    media_type: "image/png".to_owned(),
                },
                ImageUpload {
                    bytes: b"GIF".to_vec(),
                    media_type: "image/gif".to_owned(),
                },
            ]
        );
        for refused in [
            json!({"mediaType": "image/png", "data": "R0lG"}),
            json!([{"mediaType": "image/png"}]),
            json!([{"mediaType": "image/png", "data": "not base64!"}]),
            json!([{"mediaType": "image/png", "data": "R0lG", "name": "a.png"}]),
        ] {
            assert_eq!(
                images(refused.clone()).unwrap_err().code(),
                "invalid",
                "{refused}"
            );
        }
    }

    #[test]
    fn base64_round_trips_every_length_and_refuses_what_is_not_base64() {
        let data: Vec<u8> = (0..=255).collect();
        for len in 0..data.len() {
            let text = base64(&data[..len]);
            assert_eq!(text.len() % 4, 0);
            assert_eq!(from_base64(&text).as_deref(), Some(&data[..len]), "{len}");
        }
        assert_eq!(base64(b"GIF8"), "R0lGOA==");
        for refused in [
            "R0lGOA=",
            "R0lGOA=x",
            "R0l=OA==",
            "R0lG\nOA==",
            "=AAA",
            "R0lGO===",
        ] {
            assert_eq!(from_base64(refused), None, "{refused}");
        }
    }

    #[test]
    fn activity_and_presence_events_carry_their_fields() {
        let (conversation_id, user_id) = (ConversationId::new(), UserId::new());
        let typing = Activity {
            conversation_id,
            user_id,
            state: ActivityState::Working,
            label: Some("Running tests".to_owned()),
            expires_at_ms: 1_760_000_008_000,
        };
        assert_eq!(
            event(&Event::ActivityChanged(typing.clone())),
            json!({"type": "activityChanged", "activity": {
                "conversationId": conversation_id.to_string(),
                "userId": user_id.to_string(),
                "state": "working",
                "label": "Running tests",
                "expiresAtMs": 1_760_000_008_000_i64,
            }})
        );
        let idle = activity(&Activity {
            state: ActivityState::Idle,
            label: None,
            ..typing
        });
        assert_eq!(
            (&idle["state"], &idle["label"]),
            (&json!("idle"), &Value::Null)
        );
        let offline = Presence {
            user_id,
            state: PresenceState::Offline,
            last_seen_ms: Some(1_760_000_040_000),
        };
        assert_eq!(
            event(&Event::PresenceChanged(offline)),
            json!({"type": "presenceChanged", "presence": {
                "userId": user_id.to_string(),
                "state": "offline",
                "lastSeenMs": 1_760_000_040_000_i64,
            }})
        );
        let unknown = presence(&Presence {
            state: PresenceState::Unknown,
            last_seen_ms: None,
            ..offline
        });
        assert_eq!(
            (&unknown["state"], &unknown["lastSeenMs"]),
            (&json!("unknown"), &Value::Null)
        );
        let online = PresenceState::Online;
        assert_eq!(
            presence(&Presence {
                state: online,
                ..offline
            })["state"],
            "online"
        );
        for (name, state) in [
            ("typing", ActivityState::Typing),
            ("working", ActivityState::Working),
            ("waiting", ActivityState::Waiting),
            ("idle", ActivityState::Idle),
        ] {
            assert_eq!(activity_state(name).unwrap(), state);
        }
        assert_eq!(activity_state("Typing").unwrap_err().code(), "invalid");
    }

    #[test]
    fn call_events_are_nested_under_call() {
        let (call_id, peer) = (push_sdk::CallId::new(), UserId::new());
        assert_eq!(
            event(&Event::Call(CallEvent::Incoming {
                call_id,
                caller_id: peer,
                offer_sdp: "v=0".to_owned(),
                expires_at_ms: 1_760_000_030_000,
            })),
            json!({"type": "call", "call": {
                "type": "incoming",
                "callId": call_id.to_string(),
                "callerId": peer.to_string(),
                "offerSdp": "v=0",
                "expiresAtMs": 1_760_000_030_000_i64,
            }})
        );
        let ice = event(&Event::Call(CallEvent::PeerIce {
            call_id,
            candidate: IceCandidate::end_of_candidates(),
        }));
        assert_eq!(
            ice["call"],
            json!({"type": "peerIce", "callId": call_id.to_string(), "candidate": {
                "candidate": "",
                "sdpMid": null,
                "sdpMLineIndex": null,
                "usernameFragment": null,
                "endOfCandidates": true,
            }})
        );
        let refused = call_event(&CallEvent::Error {
            call_id,
            code: push_sdk::CallErrorCode::AlreadyAnswered,
            error: SdkError::Server {
                code: "already_answered".to_owned(),
                message: "answered".to_owned(),
                retryable: false,
                retry_after_s: None,
                action_id: None,
            },
        });
        assert_eq!(refused["type"], "error");
        assert_eq!(refused["error"]["code"], "already_answered");
        let gone = push_sdk::CallId::new();
        let synced = call_event(&CallEvent::Synced {
            calls: vec![CallState {
                call_id,
                peer_user_id: peer,
                direction: CallDirection::Outgoing,
                status: CallStatus::Active,
                offer_sdp: None,
                expires_at_ms: None,
                answered_at_ms: Some(1_760_000_000_000),
                this_device: true,
            }],
            gone: vec![gone],
        });
        assert_eq!(
            synced,
            json!({"type": "synced", "calls": [{
                "callId": call_id.to_string(),
                "peerUserId": peer.to_string(),
                "direction": "outgoing",
                "status": "active",
                "offerSdp": null,
                "expiresAtMs": null,
                "answeredAtMs": 1_760_000_000_000_i64,
                "thisDevice": true,
            }], "gone": [gone.to_string()]})
        );
        let ended = call_event(&CallEvent::Ended {
            call_id,
            reason: push_sdk::CallEndReason::Missed,
            duration_s: None,
        });
        assert_eq!(
            (&ended["reason"], &ended["durationS"]),
            (&json!("missed"), &Value::Null)
        );
    }

    fn settings() -> AgentSettings {
        AgentSettings {
            inbound: InboundPolicy::OwnerAgents,
            requests: OutgoingPolicy::Ask,
            chats: OutgoingPolicy::Allowed,
            groups: OutgoingPolicy::Off,
            calls: OutgoingPolicy::Ask,
        }
    }

    fn action(agent: UserId) -> OutgoingAction {
        OutgoingAction {
            action_id: "0190f5c4-0000-7000-8000-0000000000aa".to_owned(),
            agent,
            kind: OutgoingKind::Request,
            target: Some(agent),
            conversation: None,
            title: None,
            members: Vec::new(),
            state: OutgoingState::OwnerDeclined,
            error: None,
            created_at_ms: 1,
            resolved_at_ms: Some(2),
        }
    }

    #[test]
    fn agent_settings_and_actions_are_camel_case() {
        let agent = UserId::new();
        assert_eq!(
            event(&Event::AgentSettingsChanged(settings())),
            json!({"type": "agentSettingsChanged", "settings": {"inbound": "ownerAgents",
                   "requests": "ask", "chats": "allowed", "groups": "off", "calls": "ask"}})
        );
        assert_eq!(
            event(&Event::OutgoingActionChanged(action(agent))),
            json!({"type": "outgoingActionChanged", "action": {
                "actionId": "0190f5c4-0000-7000-8000-0000000000aa",
                "agentId": agent.to_string(), "kind": "request",
                "targetId": agent.to_string(), "conversationId": null, "title": null,
                "memberIds": [], "state": "ownerDeclined", "error": null,
                "createdAtMs": 1, "resolvedAtMs": 2}})
        );
    }

    #[test]
    fn a_config_takes_known_fields_and_the_key_as_bytes() {
        let value = json!({
            "authUrl": "http://127.0.0.1:1",
            "socketUrl": "ws://127.0.0.1:1/v1/socket",
            "databasePath": ":memory:",
            "host": "push.local",
            "requestTimeoutMs": 2500,
        });
        let opened = config(value.clone(), Some(&[7; 32])).unwrap();
        assert_eq!(opened.host.as_deref(), Some("push.local"));
        assert_eq!(opened.request_timeout, Duration::from_millis(2500));
        assert!(!opened.allow_insecure_transport);
        let mut insecure = value.clone();
        insecure["allowInsecureTransport"] = json!(true);
        assert!(config(insecure, None).unwrap().allow_insecure_transport);
        assert!(!opened.attachments, "off by default");
        let mut attachments = value.clone();
        attachments["attachments"] = json!(true);
        assert!(config(attachments, None).unwrap().attachments);
        assert!(opened.database_key.is_some());
        assert_eq!(config(value.clone(), None).unwrap().database_key, None);
        assert_eq!(
            config(value.clone(), Some(&[7; 31])).unwrap_err().code(),
            "invalid"
        );
        let mut misspelt = value;
        misspelt["databaseKey"] = json!("00");
        assert_eq!(config(misspelt, None).unwrap_err().code(), "invalid");
        assert_eq!(platform("desktop").unwrap(), Platform::Desktop);
        assert_eq!(platform("toaster").unwrap_err().code(), "invalid");
        assert!(id::<UserId>("not an id", "userId").is_err());
    }

    /// docs/sdk-bindings.md tells app developers every code the SDK makes, whether it is
    /// retryable, and every event.
    #[test]
    fn the_bindings_guide_names_every_error_code_and_event() {
        let guide = include_str!("../../../docs/sdk-bindings.md");
        let text = String::new;
        let errors = [
            SdkError::Invalid(text()),
            SdkError::NotSignedIn,
            SdkError::DeviceRemoved,
            SdkError::OpenedElsewhere,
            SdkError::Offline,
            SdkError::Disconnected,
            SdkError::Timeout,
            SdkError::UnexpectedAnswer(text()),
            SdkError::ConnectionBusy,
            SdkError::Network(text()),
            SdkError::Storage(text()),
            SdkError::WrongKey,
            SdkError::EncryptionUnavailable,
            SdkError::Secrets(text()),
            SdkError::Signer(text()),
            SdkError::Closed,
        ];
        for failure in &errors {
            let retryable = if failure.is_retryable() { "yes" } else { "no" };
            let row = format!("| `{}` | {retryable} |", failure.code());
            assert!(guide.contains(&row), "{row}");
        }
        assert!(guide.contains("| `panic` | no |"));
        let (conversation_id, user) = (ConversationId::new(), UserId::new());
        let message = Message {
            conversation_id,
            client_msg_id: ClientMsgId::new(),
            message_id: None,
            seq: None,
            sender_id: user,
            kind: MessageKind::Text,
            body: None,
            client_ts: None,
            server_ts: None,
            edited_at: None,
            deleted: false,
            status: MessageStatus::Pending,
            answer_seq: None,
            card_seq: None,
            attachments: Vec::new(),
        };
        let events = [
            Event::ConnectionStateChanged(ConnectionState::Offline),
            Event::MessageAdded(message.clone()),
            Event::MessageSent(message.clone()),
            Event::MessageEdited(message.clone()),
            Event::MessageDeleted(message),
            Event::SendFailed {
                conversation_id,
                client_msg_id: ClientMsgId::new(),
                kind: OutboxKind::Send,
                error: SdkError::Offline,
            },
            Event::ReceiptChanged {
                conversation_id,
                peer_delivered_seq: 0,
                peer_read_seq: 0,
            },
            Event::ConversationChanged(Conversation {
                id: conversation_id,
                kind: ConversationKind::Direct,
                peer: Some(user),
                title: None,
                last_seq: 0,
                read_seq: 0,
                unread: 0,
                peer_delivered_seq: 0,
                peer_read_seq: 0,
                updated_at: 0,
                hidden: false,
                peer_deleted: false,
                started_by_agent: false,
            }),
            Event::ContactChanged(Contact {
                user_id: user,
                state: ContactState::Accepted,
            }),
            Event::SignedOut,
            Event::DeviceRemoved,
            Event::OpenedElsewhere,
            Event::EventsLost,
            Event::ActivityChanged(Activity {
                conversation_id,
                user_id: user,
                state: ActivityState::Typing,
                label: None,
                expires_at_ms: 0,
            }),
            Event::PresenceChanged(Presence {
                user_id: user,
                state: PresenceState::Online,
                last_seen_ms: None,
            }),
            Event::AgentRequestWaiting {
                agent: user,
                requester: user,
            },
            Event::AgentContactChanged {
                agent: user,
                user,
                state: ContactState::Accepted,
            },
            Event::AgentSettingsChanged(settings()),
            Event::OutgoingActionChanged(action(user)),
        ];
        for shown in events.iter().map(event) {
            let row = format!("| `{}` |", shown["type"].as_str().unwrap());
            assert!(guide.contains(&row), "{row}");
        }
        let call_id = push_sdk::CallId::new();
        let calls = [
            CallEvent::Incoming {
                call_id,
                caller_id: user,
                offer_sdp: text(),
                expires_at_ms: 0,
            },
            CallEvent::Accepted {
                call_id,
                answer_sdp: text(),
                answered_device_id: DeviceId::new(),
            },
            CallEvent::Taken { call_id },
            CallEvent::Ended {
                call_id,
                reason: push_sdk::CallEndReason::Completed,
                duration_s: None,
            },
            CallEvent::PeerIce {
                call_id,
                candidate: IceCandidate::end_of_candidates(),
            },
            CallEvent::PeerRenegotiate {
                call_id,
                sdp: text(),
                kind: SdpKind::Offer,
            },
            CallEvent::Error {
                call_id,
                code: push_sdk::CallErrorCode::InCall,
                error: SdkError::Offline,
            },
            CallEvent::Synced {
                calls: Vec::new(),
                gone: Vec::new(),
            },
            CallEvent::HistoryChanged {
                latest_ended_at_ms: None,
            },
        ];
        for shown in calls.into_iter().map(|call| event(&Event::Call(call))) {
            assert!(guide.contains(&format!("| `{}` |", shown["type"].as_str().unwrap())));
            let row = format!("| `call.{}` |", shown["call"]["type"].as_str().unwrap());
            assert!(guide.contains(&row), "{row}");
        }
    }
}
