//! The read-only view of an agent's history (spec 2026-11-06 agent connections and the
//! owner view, §5.1), for its owner and for an admin: conversations, messages, attachment
//! links and calls. The route handlers in `owners` and `admin_view` find the owner and the
//! agent; each `answer_*` here builds the answer for an agent already found, and fills the
//! audit line with what it reads.

use axum::Json;
use axum::extract::Query;
use axum::extract::rejection::QueryRejection;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::DateTime;
use push_proto::fallback_text;
use push_proto::v1::{ContentType, ConversationKind, Deliver, EntryKind};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api::Api;
use crate::audit::OwnerAudit;
use crate::calls::{CallCursor, CallEntry};
use crate::error::AuthError;
use crate::owners::{malformed, path_user, profiles_of, user};
use crate::rules::Invalid;
use crate::templates::rfc3339;

/// The agent whose history is read, with its real owner: after the ownership check of an
/// owner route, or after the admin gate.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ViewedAgent {
    pub owner: Uuid,
    pub agent: Uuid,
}

/// The ids in the path of an attachment link, as the caller wrote them.
pub(crate) struct AttachmentPath {
    pub conversation_id: String,
    pub message_id: String,
    pub attachment_id: String,
}

/// `GET /v1/agents/{agent_id}/conversations`: the agent's conversations, newest activity
/// first, with the peer (direct) and the peer's owner (when the peer is an agent) as
/// profiles. Read only.
pub(crate) async fn answer_conversations(
    api: &Api,
    viewed: ViewedAgent,
    audit: &mut OwnerAudit,
) -> Result<Response, AuthError> {
    let ViewedAgent { owner, agent } = viewed;
    let conversations = api.agent_owners.conversations(owner, agent).await?;
    let mut users = Vec::new();
    for conversation in &conversations {
        if let Some(id) = &conversation.peer_user_id {
            users.push(user(id)?);
        }
    }
    let profiles = profiles_of(api, agent, &users).await?;
    let profile = |id: &Option<Vec<u8>>| -> Result<Value, AuthError> {
        match id {
            None => Ok(Value::Null),
            Some(id) => {
                let id = user(id)?;
                let at = users.iter().position(|user| *user == id);
                Ok(at.map_or(Value::Null, |at| profiles[at].clone()))
            }
        }
    };
    let mut listed = Vec::with_capacity(conversations.len());
    for conversation in &conversations {
        let kind = match conversation.kind() {
            ConversationKind::Direct => "direct",
            ConversationKind::Group => "group",
            ConversationKind::Unspecified => return Err(malformed("a conversation kind")),
        };
        let peer = profile(&conversation.peer_user_id)?;
        listed.push(json!({
            "conversation_id": user(&conversation.conversation_id)?,
            "kind": kind,
            "title": conversation.title,
            "peer": peer,
            "peer_owner": owner_of_peer(&peer),
            "member_count": conversation.member_count,
            "last_activity_at": time(conversation.last_activity_at)?,
            "message_count": conversation.message_count,
            "hidden": conversation.hidden,
            "peer_deleted": conversation.peer_deleted,
            "started_by_agent": conversation.started_by_agent,
            "blocked": conversation.blocked,
        }));
    }
    audit.count = Some(listed.len());
    Ok(Json(json!({ "conversations": listed })).into_response())
}

/// `GET /v1/agents/{agent_id}/conversations/{conversation_id}/messages?before_seq=&limit=`:
/// `{"entries": [...], "has_more"}`, oldest first, the page the agent's own history
/// request gets. Read only: no read position or delivery cursor of the agent moves.
pub(crate) async fn answer_messages(
    api: &Api,
    viewed: ViewedAgent,
    conversation_id: &str,
    query: Result<Query<HistoryQuery>, QueryRejection>,
    audit: &mut OwnerAudit,
) -> Result<Response, AuthError> {
    let ViewedAgent { owner, agent } = viewed;
    let conversation = path_user(conversation_id)?;
    audit.conversation = Some(conversation);
    let Ok(Query(query)) = query else {
        return Err(AuthError::Invalid(Invalid {
            field: "query",
            reason: "expected before_seq and limit only once each",
        }));
    };
    let before_seq = query
        .before_seq
        .as_deref()
        .map(|seq| {
            seq.parse::<i64>()
                .ok()
                .filter(|seq| *seq >= 1)
                .ok_or(AuthError::Invalid(Invalid {
                    field: "before_seq",
                    reason: "expected a whole number of at least 1",
                }))
        })
        .transpose()?;
    let limit = page_limit(query.limit.as_deref())?;
    let page = api
        .agent_owners
        .history(owner, agent, conversation, before_seq, limit)
        .await?;
    let entries = page
        .entries
        .iter()
        .map(entry_json)
        .collect::<Result<Vec<_>, _>>()?;
    audit.count = Some(entries.len());
    Ok(Json(json!({ "entries": entries, "has_more": page.has_more })).into_response())
}

/// `GET /v1/agents/{agent_id}/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link`:
/// a scoped, expiring link to one attachment. Read only.
pub(crate) async fn answer_attachment_link(
    api: &Api,
    viewed: ViewedAgent,
    path: AttachmentPath,
    audit: &mut OwnerAudit,
) -> Result<Response, AuthError> {
    let ViewedAgent { owner, agent } = viewed;
    let conversation = path_user(&path.conversation_id)?;
    audit.conversation = Some(conversation);
    let reply = api
        .agent_owners
        .attachment_link(
            owner,
            agent,
            conversation,
            path_user(&path.message_id)?,
            path_user(&path.attachment_id)?,
        )
        .await?;
    let mut answer = json!({ "expires_at": time(reply.expires_at)? });
    // The parts of a form that the server does not take are empty: they are left out.
    for (name, part) in [
        ("url", reply.url),
        ("url_without_signature", reply.url_without_signature),
        ("signature", reply.signature),
    ] {
        if !part.is_empty() {
            answer[name] = part.into();
        }
    }
    Ok(Json(answer).into_response())
}

/// `GET /v1/agents/{agent_id}/calls?before=<cursor>&limit=N`: the agent's call history as
/// `GET /v1/calls` answers the agent (`{calls, next?}`). Read only.
pub(crate) async fn answer_calls(
    api: &Api,
    viewed: ViewedAgent,
    query: Result<Query<CallsQuery>, QueryRejection>,
    audit: &mut OwnerAudit,
) -> Result<Response, AuthError> {
    let ViewedAgent { owner, agent } = viewed;
    let Ok(Query(query)) = query else {
        return Err(AuthError::Invalid(Invalid {
            field: "query",
            reason: "expected before and limit only once each",
        }));
    };
    let limit = page_limit(query.limit.as_deref())?;
    let before = query
        .before
        .as_deref()
        .map(|text| {
            CallCursor::decode(text).ok_or(AuthError::Invalid(Invalid {
                field: "before",
                reason: "expected a cursor from an earlier answer",
            }))
        })
        .transpose()?;
    let calls = api.agent_owners.calls(owner, agent, before, limit).await?;
    audit.count = Some(calls.len());
    let mut answer = json!({
        "calls": calls.iter().map(CallEntry::to_json).collect::<Vec<_>>(),
    });
    if let (Some(last), true, Value::Object(fields)) =
        (calls.last(), calls.len() == limit as usize, &mut answer)
    {
        fields.insert("next".to_owned(), Value::String(last.cursor.encode()));
    }
    Ok(Json(answer).into_response())
}

/// A peer agent's owner as its profile names them (the notice data), or null.
fn owner_of_peer(peer: &Value) -> Value {
    if peer["owner_user_id"].is_null() {
        return Value::Null;
    }
    json!({
        "user_id": peer["owner_user_id"],
        "handle": peer["owner_handle"].as_str().unwrap_or_default(),
        "display_name": peer["owner_display_name"].as_str().unwrap_or_default(),
        "kind": "user",
        "owner_user_id": null,
        "owner_display_name": null,
        "owner_handle": null,
        "deleted": false,
        "state": "active",
    })
}

/// A time in microseconds as the API writes times.
fn time(micros: i64) -> Result<String, AuthError> {
    DateTime::from_timestamp_micros(micros)
        .map(rfc3339)
        .ok_or_else(|| malformed("a time"))
}

/// The current reactions to a message, as the owner view lists them.
fn reactions_json(entry: &Deliver) -> Result<Vec<Value>, AuthError> {
    entry
        .reactions
        .iter()
        .map(|reaction| Ok(json!({ "user_id": user(&reaction.user_id)?, "emoji": reaction.emoji })))
        .collect::<Result<Vec<_>, AuthError>>()
}

/// One history entry as the owner view shows it: what the agent's client gets, with the
/// body as text (every body is UTF-8: text, a card, an answer or a system event).
/// The fallback body and attachment count are retained alongside Deliver metadata.
fn entry_json(entry: &Deliver) -> Result<Value, AuthError> {
    let kind = match entry.kind() {
        EntryKind::Message => "message",
        EntryKind::System => "system",
        EntryKind::Edit => "edit",
        EntryKind::Delete => "delete",
        EntryKind::Unspecified => return Err(malformed("an entry kind")),
    };
    let content_type = match entry.content_type() {
        ContentType::Text => "text",
        ContentType::Rich => "rich",
        ContentType::Answer => "answer",
        ContentType::SystemEvent => "system",
        ContentType::Unspecified => return Err(malformed("a content type")),
    };
    let body = match &entry.body {
        Some(body) => Some(
            String::from_utf8(fallback_text(entry.attachments.len(), body))
                .map_err(|_| malformed("a body that is not UTF-8"))?,
        ),
        None => None,
    };
    let attachments = entry
        .attachments
        .iter()
        .map(|attachment| {
            Ok(json!({
                "attachment_id": user(&attachment.attachment_id)?,
                "media_type": attachment.media_type,
                "size": attachment.size,
                "width": attachment.width,
                "height": attachment.height,
                "thumbnail": STANDARD.encode(&attachment.thumbnail),
                "sha256": STANDARD.encode(&attachment.sha256),
            }))
        })
        .collect::<Result<Vec<_>, AuthError>>()?;
    Ok(json!({
        "seq": entry.seq,
        "message_id": user(&entry.message_id)?,
        "client_msg_id": user(&entry.client_msg_id)?,
        "kind": kind,
        "sender_id": user(&entry.sender_id)?,
        "content_type": content_type,
        "body": body,
        "deleted": entry.deleted,
        "target_seq": entry.target_seq,
        "answer_seq": entry.answer_seq,
        "client_ts": entry.client_ts.map(time).transpose()?,
        "server_ts": time(entry.server_ts)?,
        "edited_at": entry.edited_at.map(time).transpose()?,
        "edit_seq": entry.edit_seq,
        "attachments": entry.attachments.len(),
        "attachment_metadata": attachments,
        "reactions": reactions_json(entry)?,
    }))
}

#[derive(Deserialize)]
pub(crate) struct HistoryQuery {
    #[serde(default)]
    before_seq: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

pub(crate) fn page_limit(limit: Option<&str>) -> Result<u32, AuthError> {
    match limit {
        None => Ok(50),
        Some(limit) => limit
            .parse::<u32>()
            .ok()
            .filter(|limit| (1..=100).contains(limit))
            .ok_or(AuthError::Invalid(Invalid {
                field: "limit",
                reason: "expected a whole number from 1 to 100",
            })),
    }
}

#[derive(Deserialize)]
pub(crate) struct CallsQuery {
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use push_proto::id_bytes;
    use push_proto::v1;

    #[test]
    fn owner_history_lists_the_reactions_of_a_message() {
        let reader = Uuid::new_v4();
        let entry = Deliver {
            message_id: id_bytes(Uuid::new_v4()),
            client_msg_id: id_bytes(Uuid::new_v4()),
            sender_id: id_bytes(Uuid::new_v4()),
            kind: EntryKind::Message.into(),
            content_type: ContentType::Text.into(),
            reactions: vec![v1::Reaction {
                user_id: id_bytes(reader),
                emoji: "\u{1f44d}".to_owned(),
                rev: 4,
            }],
            ..Deliver::default()
        };
        assert_eq!(
            entry_json(&entry).unwrap()["reactions"],
            json!([{ "user_id": reader, "emoji": "\u{1f44d}" }])
        );
    }

    #[test]
    fn owner_history_exposes_deliver_metadata_without_changing_caption_fallback() {
        let attachment = Uuid::new_v4();
        let mut entry = Deliver {
            message_id: id_bytes(Uuid::new_v4()),
            client_msg_id: id_bytes(Uuid::new_v4()),
            sender_id: id_bytes(Uuid::new_v4()),
            kind: EntryKind::Message.into(),
            content_type: ContentType::Text.into(),
            body: Some(b"caption".to_vec()),
            server_ts: 1_790_000_000_000_000,
            attachments: vec![v1::Attachment {
                attachment_id: id_bytes(attachment),
                media_type: "image/png".into(),
                size: 1024,
                width: 20,
                height: 30,
                thumbnail: vec![0, 1, 255],
                sha256: vec![42; 32],
                ..Default::default()
            }],
            ..Deliver::default()
        };
        let json = entry_json(&entry).unwrap();
        assert_eq!(json["attachments"], 1);
        assert_eq!(json["body"], "[image] caption");
        assert_eq!(
            json["attachment_metadata"],
            json!([{
                "attachment_id": attachment,
                "media_type": "image/png",
                "size": 1024,
                "width": 20,
                "height": 30,
                "thumbnail": "AAH/",
                "sha256": "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio="
            }])
        );

        entry.body = None;
        assert_eq!(entry_json(&entry).unwrap()["body"], Value::Null);
        entry.attachments.clear();
        assert_eq!(
            entry_json(&entry).unwrap()["attachment_metadata"],
            json!([])
        );
    }
}
