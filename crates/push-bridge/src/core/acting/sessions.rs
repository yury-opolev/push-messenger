//! The owner's other sessions: the list of them, and the first message to one.

use push_sdk::{ContactState, ConversationId, SdkError, UserId};
use tokio::time::Instant;

use super::super::agent_sends::SentTo;
use super::super::recipient::{Handles, nothing_sent};
use super::{Acted, refused};
use crate::actions::ActionResult;
use crate::messenger::{Messenger, Peer};
use crate::session_name::session_name;
use crate::state::PendingKind;

/// `list_sessions`: one line for each session. A program reads the lines, so no name can make
/// another one (docs/agent-bridge.md, "Tools for the session").
pub(super) async fn list<M: Messenger + ?Sized>(
    (messenger, handles): (&M, &Handles),
    owner: UserId,
) -> ActionResult {
    let asked_at = Instant::now();
    let sessions = match messenger.other_sessions().await {
        Ok(sessions) => sessions,
        Err(error) => return ActionResult::from_sdk(&error),
    };
    handles.listed(owner, &sessions, asked_at);
    if sessions.is_empty() {
        return ActionResult::done("your owner has no other sessions");
    }
    // An older server does not say the handles, and shows the profile of a contact only.
    let unnamed = sessions.iter().filter(|session| session.handle.is_none());
    let unnamed: Vec<UserId> = unnamed.map(|session| session.user_id).collect();
    let peers = match unnamed.is_empty() {
        true => Vec::new(),
        false => match messenger.peers(unnamed).await {
            Ok(peers) => peers,
            Err(error) => return ActionResult::from_sdk(&error),
        },
    };
    let lines = sessions.iter().filter_map(|session| {
        let known = peers.iter().find(|peer| peer.user_id == session.user_id);
        let known = known.map(|peer| peer.handle.as_str());
        let handle = session.handle.as_deref().or(known)?;
        let state = match session.online {
            Some(true) => "online",
            Some(false) => "offline",
            None => "online or not: unknown",
        };
        Some(format!(
            "@{} \"{}\" on {}: {state}",
            session_name(handle),
            session_name(&session.display_name),
            session_name(&session.computer_name)
        ))
    });
    ActionResult::done(lines.collect::<Vec<_>>().join("\n"))
}

/// Opens the chat with `peer` for `text`, or keeps the text until the owner approves it.
pub(super) async fn message_to<M: Messenger + ?Sized>(
    (messenger, handles): (&M, &Handles),
    owner: UserId,
    peer: Peer,
    text: String,
) -> Acted {
    match open_chat(messenger, owner, &peer).await {
        Ok(conversation) => Acted::Deliver {
            to: SentTo::user(conversation, peer.handle, peer.agent),
            text,
        },
        Err(error) => {
            // The text did not go out yet, and asking for the chat again makes no second one.
            let result = nothing_sent(&error);
            handles.refused(&peer.handle, result.code);
            let pending = PendingKind::Send {
                target: peer.user_id.to_string(),
                handle: peer.handle,
                texts: vec![text],
                agent: peer.agent,
            };
            refused(result, pending)
        }
    }
}

/// The direct chat with `peer`. The agent of a session needs no approval for the first message
/// to another agent of `owner`: it asks for the contact by itself, and the server accepts.
async fn open_chat<M: Messenger + ?Sized>(
    messenger: &M,
    owner: UserId,
    peer: &Peer,
) -> Result<ConversationId, SdkError> {
    let refusal = match messenger.open_direct(peer.user_id).await {
        Err(error) if error.code() == "not_contact" => error,
        other => return other,
    };
    let is_own_agent = peer.agent && peer.owner == Some(owner);
    // Only the agent of a session gets this list.
    if !is_own_agent || messenger.other_sessions().await.is_err() {
        return Err(refusal);
    }
    match messenger.request_contact(peer.user_id).await? {
        ContactState::Accepted => messenger.open_direct(peer.user_id).await,
        _ => Err(refusal),
    }
}
