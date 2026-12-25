//! Reactions on the wire (docs/reactions.md): the two requests, the live event, and the
//! reactions on a `Deliver`.

use push_domain::{
    Clock, ConversationId, Event, MessageId, Messaging, Notifier, Reaction, ReactionChangeId,
    ReactionCursor, SetReaction, Store, UserId,
};
use push_proto::id_bytes;
use push_proto::internal::v1::notification::Kind;
use push_proto::v1::{self, ReactionChanges, ReactionEvent, SyncReactions, request, response};
use tonic::Status;

use crate::agent_chats;
use crate::convert::{domain_error, invalid, parse_id};
use crate::notify::message;

/// The most reactions a `Deliver` lists, the latest ones. A group has at most 100 members, so
/// only the reactions of people who left can pass it. It keeps the largest message in a frame.
const MAX_LISTED: usize = 200;

/// The current reactions, sorted by rev, as a `Deliver` lists them.
pub(crate) fn listed(reactions: Vec<Reaction>) -> Vec<v1::Reaction> {
    let older = reactions.len().saturating_sub(MAX_LISTED);
    reactions
        .into_iter()
        .skip(older)
        .filter_map(|reaction| {
            Some(v1::Reaction {
                user_id: id_bytes(reaction.user.0),
                emoji: reaction.emoji?,
                rev: reaction.rev,
            })
        })
        .collect()
}

pub(crate) fn event(reaction: Reaction) -> ReactionEvent {
    ReactionEvent {
        conversation_id: id_bytes(reaction.conversation.0),
        message_id: id_bytes(reaction.message.0),
        target_seq: reaction.target_seq,
        user_id: id_bytes(reaction.user.0),
        emoji: reaction.emoji.unwrap_or_default(),
        rev: reaction.rev,
        target_sender_id: id_bytes(reaction.target_sender.0),
    }
}

/// The notifications of a changed or seen reaction; none for any other event.
pub(crate) fn notifications(event_of: &Event) -> Vec<(String, Vec<u8>)> {
    match event_of {
        Event::ReactionChanged { to, reaction } => {
            let shown = event(reaction.clone());
            to.iter()
                .map(|user| message(user.0, Kind::ReactionChanged(shown.clone())))
                .collect()
        }
        Event::ReactionsSeen {
            user,
            conversation,
            rev,
        } => {
            let seen = v1::ReactionsSeen {
                conversation_id: id_bytes(conversation.0),
                rev: *rev,
            };
            vec![message(user.0, Kind::ReactionsSeen(seen))]
        }
        _ => Vec::new(),
    }
}

/// Answers `SetReaction`, `SyncReactions` and `SeeReactions`.
pub(crate) async fn request<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    body: request::Body,
) -> Result<response::Body, Status> {
    match body {
        request::Body::SetReaction(set) => {
            let command = SetReaction {
                user,
                change: parse_id(&set.change_id, "change_id", ReactionChangeId)?,
                conversation: parse_id(&set.conversation_id, "conversation_id", ConversationId)?,
                message: parse_id(&set.message_id, "message_id", MessageId)?,
                emoji: Some(set.emoji).filter(|emoji| !emoji.is_empty()),
            };
            let conversation = command.conversation;
            let reaction = messaging.set_reaction(command).await.map_err(|error| {
                agent_chats::note(conversation, &error);
                domain_error(error)
            })?;
            Ok(response::Body::Reaction(event(reaction)))
        }
        request::Body::SyncReactions(sync) => changes(messaging, user, sync).await,
        request::Body::SeeReactions(see) => {
            let conversation = parse_id(&see.conversation_id, "conversation_id", ConversationId)?;
            let seen = messaging.see_reactions(user, conversation, see.rev).await;
            seen.map_err(domain_error)?;
            Ok(response::Body::Done(v1::Done {}))
        }
        _ => Err(invalid("not a request about reactions")),
    }
}

/// Adds to each chat of a list its unseen reactions: the latest and their number. Any other
/// answer stays as it is.
pub(crate) async fn add_unseen<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    answer: &mut response::Body,
) -> Result<(), Status> {
    let response::Body::Conversations(list) = answer else {
        return Ok(());
    };
    let ids = list
        .conversations
        .iter()
        .map(|one| parse_id(&one.conversation_id, "conversation_id", ConversationId))
        .collect::<Result<Vec<_>, _>>()?;
    let mut unseen = messaging
        .unseen_reactions(user, &ids)
        .await
        .map_err(domain_error)?;
    for (one, id) in list.conversations.iter_mut().zip(&ids) {
        if let Some(unseen) = unseen.remove(id) {
            one.unseen_reaction = Some(event(unseen.latest));
            one.unseen_reactions = unseen.count;
        }
    }
    Ok(())
}

async fn changes<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    user: UserId,
    sync: SyncReactions,
) -> Result<response::Body, Status> {
    let cursors = sync
        .cursors
        .iter()
        .map(|cursor| {
            Ok(ReactionCursor {
                conversation: parse_id(&cursor.conversation_id, "conversation_id", ConversationId)?,
                rev: cursor.rev,
            })
        })
        .collect::<Result<Vec<_>, Status>>()?;
    let missed = messaging
        .sync_reactions(user, &cursors)
        .await
        .map_err(domain_error)?;
    Ok(response::Body::ReactionChanges(ReactionChanges {
        changes: missed.changes.into_iter().map(event).collect(),
        cursors: missed
            .cursors
            .into_iter()
            .map(|cursor| v1::ReactionCursor {
                conversation_id: id_bytes(cursor.conversation.0),
                rev: cursor.rev,
            })
            .collect(),
        has_more: missed.more,
    }))
}

#[cfg(test)]
mod tests;
