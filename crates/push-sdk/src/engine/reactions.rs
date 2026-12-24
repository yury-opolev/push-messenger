//! Reactions on a connection (docs/reactions.md): live changes are stored as they come, and
//! `SyncReactions` brings those missed, once the conversations are listed and whenever a
//! change is missing between two that are known.

use std::collections::{HashMap, HashSet};

use push_proto::v1::frame::Body;
use push_proto::v1::{self, ReactionChanges, ReactionCursor, ReactionEvent, request};

use super::{Engine, Internal, Shared};
use crate::SdkError;
use crate::model::Event;
use crate::reactions::Revised;

/// The most conversations one request names.
const MAX_CURSORS: usize = 500;

#[derive(Default)]
pub(super) struct Reactions {
    /// Both sides list the capability.
    served: bool,
    /// The conversations that each request without an answer yet names.
    asked: HashMap<u64, Vec<Vec<u8>>>,
}

impl Reactions {
    pub(super) fn serve(&mut self, served: bool) {
        self.served = served;
    }

    pub(super) fn restart(&mut self) {
        self.asked.clear();
    }
}

impl Shared {
    /// Stores a change and tells the app when it sees a difference.
    pub fn learn_reaction(&self, event: &ReactionEvent) -> Result<(), SdkError> {
        let Some(new) = Revised::from_event(event) else {
            tracing::warn!("skipped a reaction with an unreadable id");
            return Ok(());
        };
        let changed = self.store().put_reaction(&new)?;
        if changed {
            self.emit(Event::ReactionChanged(new.reaction));
        }
        Ok(())
    }

    /// Stores the reactions that a delivered entry carries.
    pub fn learn_reactions_of(&self, entry: &v1::Deliver) {
        let taken = self.store().take_reactions(entry);
        match taken {
            Ok(changed) => {
                for reaction in changed {
                    self.emit(Event::ReactionChanged(reaction));
                }
            }
            Err(error) => tracing::warn!(code = error.code(), "could not store reactions"),
        }
    }
}

impl Engine {
    /// Asks for what was missed in every conversation.
    pub(super) fn catch_up_reactions(&mut self, out: &mut Vec<Body>) {
        if !self.reactions.served {
            return;
        }
        let cursors = self.shared.store().reaction_cursors();
        match cursors {
            Ok(cursors) => self.ask_reactions(cursors, out),
            Err(error) => {
                tracing::warn!(code = error.code(), "could not read the reaction cursors");
            }
        }
    }

    fn ask_reactions(&mut self, mut cursors: Vec<ReactionCursor>, out: &mut Vec<Body>) {
        // A question that failed is no longer open. An open one's answer is checked against
        // what is known by then.
        let internal = &self.internal;
        let asked = &mut self.reactions.asked;
        asked.retain(|request, _| internal.contains_key(request));
        let open: HashSet<&Vec<u8>> = asked.values().flatten().collect();
        cursors.retain(|cursor| !open.contains(&cursor.conversation_id));
        for part in cursors.chunks(MAX_CURSORS) {
            let named = part.iter().map(|cursor| cursor.conversation_id.clone());
            let named = named.collect();
            let sync = v1::SyncReactions {
                cursors: part.to_vec(),
            };
            let body = request::Body::SyncReactions(sync);
            let request_id = self.request(Internal::Reactions, body, out);
            self.reactions.asked.insert(request_id, named);
        }
    }
    /// Takes a reaction; any other frame is handed back.
    pub(super) fn on_reaction_frame(&mut self, body: Body, out: &mut Vec<Body>) -> Option<Body> {
        let Body::ReactionEvent(event) = body else {
            return Some(body);
        };
        self.on_reaction(&event, out);
        None
    }

    fn on_reaction(&mut self, event: &ReactionEvent, out: &mut Vec<Body>) {
        let missing = self.shared.learn_reaction(event).and_then(|()| {
            let Some(new) = Revised::from_event(event) else {
                return Ok(None);
            };
            let conversation = new.reaction.conversation_id;
            self.shared.store().follow_reaction(conversation, new.rev)
        });
        match missing {
            Ok(from) => self.ask_reactions(Vec::from_iter(from), out),
            Err(error) => tracing::warn!(code = error.code(), "could not store a reaction"),
        }
    }

    /// The missed changes arrived: stores them, then the cursors, and asks on where more wait.
    pub(super) fn on_reaction_changes(
        &mut self,
        request_id: u64,
        missed: &ReactionChanges,
        out: &mut Vec<Body>,
    ) {
        self.reactions.asked.remove(&request_id);
        for change in &missed.changes {
            if let Err(error) = self.shared.learn_reaction(change) {
                // The cursors stay: the next connection asks for these changes again.
                tracing::warn!(code = error.code(), "could not store a reaction");
                return;
            }
        }
        let mut again = Vec::new();
        for cursor in &missed.cursors {
            let missing = self.shared.store().reach_reactions(cursor);
            match missing {
                Ok(missing) => again.extend(missing.or(missed.has_more.then(|| cursor.clone()))),
                Err(error) => {
                    tracing::warn!(code = error.code(), "could not store a reaction cursor");
                }
            }
        }
        self.ask_reactions(again, out);
    }
}

#[cfg(test)]
mod tests {
    use push_domain::{ConversationId, MessageId};
    use push_proto::v1::{ConversationList, Response, response};
    use uuid::Uuid;

    use super::*;
    use crate::engine::tests::{Fixture, fixture};
    use crate::store::bytes;

    const THUMB: &str = "\u{1f44d}";

    fn served() -> Fixture {
        let mut f = fixture();
        f.engine.reactions.serve(true);
        f
    }

    fn change(f: &Fixture, message: MessageId, emoji: &str, rev: i64) -> ReactionEvent {
        ReactionEvent {
            conversation_id: bytes(f.conversation.0),
            message_id: bytes(message.0),
            target_seq: 1,
            user_id: bytes(f.peer.0),
            emoji: emoji.to_owned(),
            rev,
            target_sender_id: bytes(f.me.0),
        }
    }

    fn at(conversation: ConversationId, rev: i64) -> ReactionCursor {
        ReactionCursor {
            conversation_id: bytes(conversation.0),
            rev,
        }
    }

    /// The cursors each `SyncReactions` in `out` names, with the id of the request.
    fn asked(out: &[Body]) -> Vec<(u64, Vec<ReactionCursor>)> {
        out.iter()
            .filter_map(|body| match body {
                Body::Request(v1::Request {
                    request_id,
                    body: Some(request::Body::SyncReactions(sync)),
                }) => Some((*request_id, sync.cursors.clone())),
                _ => None,
            })
            .collect()
    }

    fn answer(request_id: u64, body: response::Body) -> Body {
        Body::Response(Response {
            request_id,
            body: Some(body),
        })
    }

    fn shown(f: &mut Fixture) -> Vec<Option<String>> {
        f.events()
            .into_iter()
            .filter_map(|event| match event {
                Event::ReactionChanged(reaction) => Some(reaction.emoji),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn live_changes_in_order_are_stored_and_told_once() {
        let mut f = served();
        let message = MessageId::new();
        for (emoji, rev) in [(THUMB, 1), ("", 2), (THUMB, 1)] {
            let event = change(&f, message, emoji, rev);
            let (back, out) = f.frame(Body::ReactionEvent(event));
            assert!(back.is_none() && asked(&out).is_empty());
        }
        // The late first change does not bring the removed one back.
        assert_eq!(shown(&mut f), [Some(THUMB.to_owned()), None]);
        assert_eq!(f.shared.store().reactions(message).unwrap(), []);
        let cursors = f.shared.store().reaction_cursors().unwrap();
        assert_eq!(cursors, [at(f.conversation, 2)]);
    }

    #[test]
    fn a_gap_asks_once_and_goes_on_until_nothing_is_missing() {
        let mut f = served();
        let (first, second) = (MessageId::new(), MessageId::new());
        let event = change(&f, first, THUMB, 3);
        let (_, out) = f.frame(Body::ReactionEvent(event));
        let requests = asked(&out);
        assert_eq!(requests[0].1, [at(f.conversation, 0)]);
        // A second gap while the question is open asks nothing more.
        let event = change(&f, first, "", 5);
        let (_, out) = f.frame(Body::ReactionEvent(event));
        assert!(asked(&out).is_empty());

        let missed = ReactionChanges {
            changes: vec![change(&f, second, THUMB, 2)],
            cursors: vec![at(f.conversation, 3)],
            has_more: false,
        };
        let body = response::Body::ReactionChanges(missed);
        let (_, out) = f.frame(answer(requests[0].0, body));
        let requests = asked(&out);
        assert_eq!(requests[0].1, [at(f.conversation, 3)], "4 is missing");

        let body = response::Body::ReactionChanges(ReactionChanges {
            changes: Vec::new(),
            cursors: vec![at(f.conversation, 4)],
            has_more: true,
        });
        let (_, out) = f.frame(answer(requests[0].0, body));
        let requests = asked(&out);
        assert_eq!(requests[0].1, [at(f.conversation, 4)], "more is waiting");
        let body = response::Body::ReactionChanges(ReactionChanges {
            changes: Vec::new(),
            cursors: vec![at(f.conversation, 5)],
            has_more: false,
        });
        let (_, out) = f.frame(answer(requests[0].0, body));
        assert!(asked(&out).is_empty());
        assert_eq!(f.shared.store().reactions(second).unwrap().len(), 1);
    }

    #[test]
    fn the_listing_starts_the_catch_up_only_where_reactions_are_served() {
        for serving in [false, true] {
            let mut f = fixture();
            f.engine.reactions.serve(serving);
            let mut out = Vec::new();
            f.engine.start(0, &mut out);
            assert!(asked(&out).is_empty());
            let listing = out.iter().find_map(|body| match body {
                Body::Request(v1::Request {
                    request_id,
                    body: Some(request::Body::ListConversations(_)),
                }) => Some(*request_id),
                _ => None,
            });
            let listed = response::Body::Conversations(ConversationList::default());
            let (_, out) = f.frame(answer(listing.unwrap(), listed));
            assert_eq!(asked(&out).len(), usize::from(serving));
        }
    }

    #[test]
    fn an_unreadable_reaction_is_skipped() {
        let mut f = served();
        let mut event = change(&f, MessageId(Uuid::nil()), THUMB, 1);
        event.user_id = vec![1];
        let (_, out) = f.frame(Body::ReactionEvent(event));
        assert!(asked(&out).is_empty() && f.events().is_empty());
    }
}
