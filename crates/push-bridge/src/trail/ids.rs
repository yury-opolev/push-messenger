//! The ids that tie an agent's actions together: a correlation id and a turn id for each
//! turn, and the id of the message that prompted it.

use std::collections::VecDeque;

use push_sdk::{ConversationId, SendCorrelation};
use uuid::Uuid;

/// Messages remembered as possible triggers, newest last.
const LATCHES: usize = 32;
/// Ended turns remembered to place a later MCP record.
const RECENT: usize = 64;
/// Candidates named by an ambiguous MCP record.
pub(super) const MAX_CANDIDATES: usize = 16;

/// Whose turn it is: the owner's session, or the isolated session of a contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnKey {
    Owner,
    /// The direct chat of the contact.
    Contact(ConversationId),
}

/// The ids of one turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnIds {
    pub correlation: Uuid,
    pub turn: Uuid,
    /// The message that prompted the turn; none for a turn the agent started on its own.
    pub trigger: Option<Uuid>,
}

impl From<TurnIds> for SendCorrelation {
    fn from(ids: TurnIds) -> Self {
        SendCorrelation {
            correlation_id: ids.correlation,
            turn_id: Some(ids.turn),
            trigger_message_id: ids.trigger,
        }
    }
}

/// A turn that runs.
#[derive(Debug, Clone)]
pub(super) struct Active {
    pub key: TurnKey,
    pub ids: TurnIds,
    pub conversation: Option<ConversationId>,
    started_ms: i64,
    /// The error code that will end the turn as failed or timed out.
    pub error: Option<String>,
}

/// When a turn ran, to place an MCP record in it.
#[derive(Debug, Clone)]
struct Window {
    ids: TurnIds,
    conversation: Option<ConversationId>,
    started_ms: i64,
    ended_ms: Option<i64>,
}

impl Window {
    fn overlaps(&self, from_ms: i64, to_ms: i64) -> bool {
        self.started_ms <= to_ms && self.ended_ms.is_none_or(|ended| ended >= from_ms)
    }
}

/// Which turn an MCP record belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Placed {
    /// Exactly one turn ran meanwhile.
    Exact(TurnIds, Option<ConversationId>),
    /// None or several did: the record names no turn, only the turns it may belong to.
    Ambiguous(Vec<Uuid>),
}

#[derive(Default)]
pub(super) struct Ids {
    latches: VecDeque<(ConversationId, Uuid)>,
    active: Vec<Active>,
    recent: VecDeque<Window>,
}

impl Ids {
    /// Remembers `message` as what the next prompt in `conversation` answers.
    pub fn inbound(&mut self, conversation: ConversationId, message: Uuid) {
        self.latches.retain(|(chat, _)| *chat != conversation);
        if self.latches.len() == LATCHES {
            self.latches.pop_front();
        }
        self.latches.push_back((conversation, message));
    }

    /// A turn starts. `prompted`: the latest message in `conversation` is its trigger, used
    /// once. The turn it replaces, if any, ends and is returned.
    pub fn start(
        &mut self,
        key: TurnKey,
        conversation: Option<ConversationId>,
        prompted: bool,
        at_ms: i64,
    ) -> (TurnIds, Option<Active>) {
        let replaced = self.end(key, at_ms);
        let trigger = conversation
            .filter(|_| prompted)
            .and_then(|conversation| self.take_latch(conversation));
        let ids = TurnIds {
            correlation: Uuid::now_v7(),
            turn: Uuid::now_v7(),
            trigger,
        };
        self.active.push(Active {
            key,
            ids,
            conversation,
            started_ms: at_ms,
            error: None,
        });
        (ids, replaced)
    }

    fn take_latch(&mut self, conversation: ConversationId) -> Option<Uuid> {
        let index = self
            .latches
            .iter()
            .position(|(chat, _)| *chat == conversation)?;
        self.latches.remove(index).map(|(_, message)| message)
    }

    /// Notes the error that makes the running turn of `key` end as failed.
    pub fn fail(&mut self, key: TurnKey, code: &str) {
        if let Some(turn) = self.active.iter_mut().find(|turn| turn.key == key) {
            turn.error.get_or_insert_with(|| code.to_owned());
        }
    }

    /// The turn of `key` ends.
    pub fn end(&mut self, key: TurnKey, at_ms: i64) -> Option<Active> {
        let index = self.active.iter().position(|turn| turn.key == key)?;
        let turn = self.active.remove(index);
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(Window {
            ids: turn.ids,
            conversation: turn.conversation,
            started_ms: turn.started_ms,
            ended_ms: Some(at_ms),
        });
        Some(turn)
    }

    /// Every running turn ends.
    pub fn end_all(&mut self, at_ms: i64) -> Vec<Active> {
        let keys: Vec<TurnKey> = self.active.iter().map(|turn| turn.key).collect();
        keys.into_iter()
            .filter_map(|key| self.end(key, at_ms))
            .collect()
    }

    /// The turn an action or a send belongs to: the only one that runs. With none, or
    /// with several, it belongs to no turn the bridge can name.
    pub fn current(&self) -> Option<&Active> {
        match self.active.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    /// The ids of the only running turn, as a client stamps them on its sends.
    pub fn correlation(&self) -> Option<SendCorrelation> {
        self.current().map(|turn| turn.ids.into())
    }

    /// Places a request that ran from `from_ms` to `to_ms`.
    pub fn place(&self, from_ms: i64, to_ms: i64) -> Placed {
        let running = self.active.iter().map(|turn| Window {
            ids: turn.ids,
            conversation: turn.conversation,
            started_ms: turn.started_ms,
            ended_ms: None,
        });
        let mut overlapping: Vec<Window> = self
            .recent
            .iter()
            .cloned()
            .chain(running)
            .filter(|window| window.overlaps(from_ms, to_ms))
            .collect();
        match overlapping.as_slice() {
            [only] => Placed::Exact(only.ids, only.conversation),
            _ => {
                overlapping.truncate(MAX_CANDIDATES);
                Placed::Ambiguous(overlapping.iter().map(|window| window.ids.turn).collect())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat() -> ConversationId {
        ConversationId(Uuid::now_v7())
    }

    #[test]
    fn a_prompted_turn_names_the_latest_message_once() {
        let mut ids = Ids::default();
        let (conversation, message) = (chat(), Uuid::now_v7());
        ids.inbound(conversation, message);

        let (first, _) = ids.start(TurnKey::Owner, Some(conversation), true, 10);
        let (second, replaced) = ids.start(TurnKey::Owner, Some(conversation), true, 20);

        assert_eq!(first.trigger, Some(message));
        assert_eq!(second.trigger, None, "the message prompted one turn only");
        assert_eq!(replaced.unwrap().ids, first);
        assert_ne!(first.correlation, second.correlation);
        assert_ne!(first.turn, first.correlation);
    }

    #[test]
    fn a_turn_the_agent_starts_has_no_trigger() {
        let mut ids = Ids::default();
        let conversation = chat();
        ids.inbound(conversation, Uuid::now_v7());

        let (turn, _) = ids.start(TurnKey::Owner, Some(conversation), false, 10);

        assert_eq!(turn.trigger, None);
    }

    #[test]
    fn only_a_single_running_turn_gives_the_ids_of_a_send() {
        let mut ids = Ids::default();
        assert_eq!(ids.correlation(), None);
        let (owner, _) = ids.start(TurnKey::Owner, None, false, 1);
        let contact = TurnKey::Contact(ConversationId(Uuid::now_v7()));
        assert_eq!(ids.correlation().unwrap().turn_id, Some(owner.turn));

        ids.start(contact, None, false, 2);
        assert_eq!(ids.correlation(), None, "two turns run");

        ids.end(contact, 3);
        assert_eq!(ids.correlation().unwrap().correlation_id, owner.correlation);
    }

    #[test]
    fn the_message_latches_are_bounded() {
        let mut ids = Ids::default();
        let first = chat();
        ids.inbound(first, Uuid::now_v7());
        for _ in 0..LATCHES {
            ids.inbound(chat(), Uuid::now_v7());
        }

        let (turn, _) = ids.start(TurnKey::Owner, Some(first), true, 1);

        assert_eq!(turn.trigger, None);
    }

    #[test]
    fn a_request_is_placed_in_the_one_turn_that_ran_meanwhile() {
        let mut ids = Ids::default();
        let conversation = chat();
        let (first, _) = ids.start(TurnKey::Owner, Some(conversation), false, 100);
        ids.end(TurnKey::Owner, 200);
        let (second, _) = ids.start(TurnKey::Owner, None, false, 300);

        assert_eq!(
            ids.place(150, 160),
            Placed::Exact(first, Some(conversation))
        );
        assert_eq!(ids.place(310, 320), Placed::Exact(second, None));
    }

    #[test]
    fn a_request_with_no_turn_or_several_is_ambiguous() {
        let mut ids = Ids::default();
        let (first, _) = ids.start(TurnKey::Owner, None, false, 100);
        let contact = TurnKey::Contact(ConversationId(Uuid::now_v7()));
        let (second, _) = ids.start(contact, None, false, 120);

        assert_eq!(ids.place(10, 20), Placed::Ambiguous(Vec::new()));
        assert_eq!(
            ids.place(130, 140),
            Placed::Ambiguous(vec![first.turn, second.turn])
        );
    }

    #[test]
    fn a_failing_turn_keeps_its_first_error() {
        let mut ids = Ids::default();
        ids.start(TurnKey::Owner, None, false, 1);

        ids.fail(TurnKey::Owner, "first");
        ids.fail(TurnKey::Owner, "second");

        assert_eq!(
            ids.end(TurnKey::Owner, 2).unwrap().error.as_deref(),
            Some("first")
        );
    }
}
