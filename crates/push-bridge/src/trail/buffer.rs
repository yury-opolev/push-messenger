//! The bridge's buffer of agent actions: bounded, in memory, and sent in batches that fit a
//! frame. What does not fit in the buffer is counted, not lost silently.

use std::collections::VecDeque;

use push_proto::v1::{self, agent_action::Event};
use push_sdk::agent_actions::{AgentAction, ClientVersions, RecordBatch};
use uuid::Uuid;

/// Actions the buffer keeps; a full buffer drops the newest.
pub(super) const CAPACITY: usize = 2_000;
/// Actions that make a batch worth sending at once.
pub(super) const BATCH_ACTIONS: usize = 50;

#[derive(Default)]
pub(super) struct Buffer {
    waiting: VecDeque<AgentAction>,
    /// The batch sent and not answered yet: sent again, with the same id, until it is.
    held: Option<RecordBatch>,
    dropped: u32,
}

impl Buffer {
    /// Keeps `action`; `false` when the buffer is full and the action was dropped.
    pub fn push(&mut self, action: AgentAction) -> bool {
        if self.len() >= CAPACITY {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        self.waiting.push_back(action);
        true
    }

    /// Actions kept, waiting or held in a batch.
    pub fn len(&self) -> usize {
        self.waiting.len() + self.held.as_ref().map_or(0, |held| held.actions.len())
    }

    /// Whether a batch is worth sending before the timer fires.
    pub fn is_full_batch(&self) -> bool {
        self.waiting.len() >= BATCH_ACTIONS
    }

    /// The actions waiting, oldest first (what tests and a shutdown look at).
    pub fn waiting(&self) -> Vec<AgentAction> {
        self.waiting.iter().cloned().collect()
    }

    /// Forgets everything: the server does not record agent actions.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The batch to send now: the unanswered one again, else the oldest waiting actions that
    /// fit a frame. `None` when there is nothing to say. `versions` go with a new batch, even
    /// an empty one; `arguments`: whether the server keeps arguments.
    pub fn next_batch(
        &mut self,
        arguments: bool,
        versions: Option<ClientVersions>,
    ) -> Option<RecordBatch> {
        if self.held.is_none() {
            if self.waiting.is_empty() && self.dropped == 0 && versions.is_none() {
                return None;
            }
            let actions = self.take(arguments, versions.as_ref());
            self.held = Some(RecordBatch {
                batch_id: Uuid::now_v7(),
                actions,
                versions,
                dropped: std::mem::take(&mut self.dropped),
            });
        }
        self.held.clone()
    }

    /// The oldest waiting actions that fit a frame together with `versions`. An action that
    /// does not fit alone is dropped and counted.
    fn take(&mut self, arguments: bool, versions: Option<&ClientVersions>) -> Vec<AgentAction> {
        let mut sized = v1::RecordAgentActions {
            batch_id: Uuid::nil().as_bytes().to_vec(),
            versions: versions.cloned(),
            ..v1::RecordAgentActions::default()
        };
        while sized.actions.len() < BATCH_ACTIONS {
            let Some(mut action) = self.waiting.pop_front() else {
                break;
            };
            if !arguments {
                without_arguments(&mut action);
            }
            sized.actions.push(action);
            if sized.fits_in_frame() {
                continue;
            }
            let too_big = sized.actions.pop().expect("an action was just pushed");
            if sized.actions.is_empty() {
                self.dropped = self.dropped.saturating_add(1);
            } else {
                self.waiting.push_front(too_big);
                break;
            }
        }
        sized.actions
    }

    /// The server answered the held batch.
    pub fn answered(&mut self) {
        self.held = None;
    }

    /// The server refused the held batch for good: its actions are counted as dropped.
    pub fn rejected(&mut self) {
        if let Some(held) = self.held.take() {
            let lost = u32::try_from(held.actions.len()).unwrap_or(u32::MAX);
            self.dropped = self
                .dropped
                .saturating_add(lost)
                .saturating_add(held.dropped);
        }
    }
}

/// The action without the arguments the server would not keep.
fn without_arguments(action: &mut AgentAction) {
    match &mut action.event {
        Some(Event::ToolCall(call)) => call.arguments_json.clear(),
        Some(Event::McpCall(call)) => call.arguments_json.clear(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use push_sdk::agent_actions::{AgentToolCall, AgentTurn};

    use super::*;

    fn turn() -> AgentAction {
        AgentAction {
            event: Some(Event::Turn(AgentTurn::default())),
            ..AgentAction::default()
        }
    }

    fn call(arguments: usize) -> AgentAction {
        AgentAction {
            event: Some(Event::ToolCall(AgentToolCall {
                action: "send_message".into(),
                arguments_json: "a".repeat(arguments),
                ..AgentToolCall::default()
            })),
            ..AgentAction::default()
        }
    }

    #[test]
    fn a_full_buffer_drops_the_newest_and_counts_them() {
        let mut buffer = Buffer::default();
        for _ in 0..CAPACITY {
            assert!(buffer.push(turn()));
        }

        assert!(!buffer.push(turn()));
        assert!(!buffer.push(turn()));
        let batch = buffer.next_batch(true, None).unwrap();

        assert_eq!(buffer.len(), CAPACITY - BATCH_ACTIONS + BATCH_ACTIONS);
        assert_eq!(batch.dropped, 2);
        assert_eq!(batch.actions.len(), BATCH_ACTIONS);
    }

    #[test]
    fn the_held_batch_is_sent_again_with_its_id_until_it_is_answered() {
        let mut buffer = Buffer::default();
        buffer.push(turn());
        let first = buffer.next_batch(true, None).unwrap();
        buffer.push(turn());

        let again = buffer.next_batch(true, None).unwrap();
        assert_eq!(again, first);

        buffer.answered();
        let next = buffer.next_batch(true, None).unwrap();
        assert_ne!(next.batch_id, first.batch_id);
        assert_eq!(next.actions.len(), 1);
    }

    #[test]
    fn nothing_waiting_and_no_versions_is_no_batch() {
        let mut buffer = Buffer::default();

        assert!(buffer.next_batch(true, None).is_none());
        let versions = Some(ClientVersions::default());
        let empty = buffer.next_batch(true, versions.clone()).unwrap();
        assert!(empty.actions.is_empty());
        assert_eq!(empty.versions, versions);
    }

    #[test]
    fn a_batch_is_split_by_size_so_no_batch_exceeds_a_frame() {
        let mut buffer = Buffer::default();
        for _ in 0..BATCH_ACTIONS {
            buffer.push(call(4096));
        }
        let mut sent = 0;

        while let Some(batch) = buffer.next_batch(true, None) {
            let message = v1::RecordAgentActions {
                batch_id: batch.batch_id.as_bytes().to_vec(),
                actions: batch.actions.clone(),
                versions: batch.versions.clone(),
                dropped: batch.dropped,
            };
            assert!(message.fits_in_frame());
            assert!(!batch.actions.is_empty());
            sent += batch.actions.len();
            buffer.answered();
        }

        assert_eq!(sent, BATCH_ACTIONS);
    }

    #[test]
    fn arguments_are_left_out_when_the_server_does_not_keep_them() {
        let mut buffer = Buffer::default();
        buffer.push(call(10));

        let batch = buffer.next_batch(false, None).unwrap();

        let Some(Event::ToolCall(sent)) = &batch.actions[0].event else {
            panic!("a tool call");
        };
        assert!(sent.arguments_json.is_empty());
        assert_eq!(sent.action, "send_message");
    }

    #[test]
    fn a_refused_batch_is_counted_as_dropped() {
        let mut buffer = Buffer::default();
        buffer.push(turn());
        buffer.push(turn());
        buffer.next_batch(true, None).unwrap();

        buffer.rejected();

        let next = buffer.next_batch(true, None).unwrap();
        assert_eq!((next.actions.len(), next.dropped), (0, 2));
    }
}
