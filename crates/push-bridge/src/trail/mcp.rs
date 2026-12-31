//! MCP records from a control client: placed in the turn that ran while the request did, or named
//! ambiguous when none or several did.

use push_audit::Destination;
use push_bridge_control::McpRecord;

use super::{Trail, events, ids::Placed};

/// MCP records the bridge takes in one second.
const PER_SECOND: u32 = 60;

/// Why a record was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpRefused {
    /// More than sixty in a second.
    TooFast,
    /// The destination is not a host with an optional port.
    Destination,
}

/// The records taken in the current second.
#[derive(Default)]
pub(super) struct Rate {
    second: i64,
    taken: u32,
}

impl Rate {
    fn allow(&mut self, at_ms: i64) -> bool {
        let second = at_ms.div_euclid(1_000);
        if second != self.second {
            *self = Rate { second, taken: 0 };
        }
        self.taken += 1;
        self.taken <= PER_SECOND
    }
}

impl Trail {
    /// Notes an MCP request that passed through a control client. It belongs to the turn that ran
    /// while it did, or to none the bridge can name.
    pub fn mcp(&self, record: McpRecord, now_ms: i64) -> Result<(), McpRefused> {
        let mut state = self.lock();
        if !state.mcp_rate.allow(now_ms) {
            return Err(McpRefused::TooFast);
        }
        Destination::parse(&record.destination).map_err(|_| McpRefused::Destination)?;
        let started = record.started_ms;
        let ended = started.saturating_add(i64::try_from(record.duration_ms).unwrap_or(i64::MAX));
        let placed = state.ids.place(started, ended);
        let scope = match &placed {
            Placed::Exact(ids, conversation) => Some((*ids, *conversation)),
            Placed::Ambiguous(_) => None,
        };
        state.note(started, scope, events::mcp_call(record, &placed));
        drop(state);
        self.wake_if_full();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use push_bridge_control::McpOutcome;
    use push_proto::v1::agent_action::Event;
    use push_sdk::ConversationId;
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::trail::{End, TurnKey};

    fn record(started_ms: i64, duration_ms: u64) -> McpRecord {
        McpRecord {
            connection: "notes".into(),
            destination: "api.example.com:8443".into(),
            method: "tools/call".into(),
            tool: Some("search".into()),
            arguments: Some(json!({ "query": "weekly report" })),
            status: McpOutcome::Ok,
            error_code: None,
            result_size: Some(10),
            started_ms,
            duration_ms,
        }
    }

    fn mcp_of(
        trail: &Trail,
    ) -> (
        push_sdk::agent_actions::AgentAction,
        push_sdk::agent_actions::AgentMcpCall,
    ) {
        let action = trail.buffered().pop().unwrap();
        let Some(Event::McpCall(call)) = action.event.clone() else {
            panic!("an MCP call");
        };
        (action, call)
    }

    #[test]
    fn a_call_during_one_turn_belongs_to_it() {
        let trail = Trail::new();
        let conversation = ConversationId(Uuid::now_v7());
        trail.turn_started(TurnKey::Owner, Some(conversation), false, 1_000);

        trail.mcp(record(1_500, 100), 1_600).unwrap();

        let started = trail.buffered().remove(0);
        let (action, call) = mcp_of(&trail);
        assert!(!call.ambiguous && call.candidate_turns.is_empty());
        assert_eq!(action.turn_id, started.turn_id);
        assert_eq!(action.correlation_id, started.correlation_id);
        assert_eq!(action.conversation_id, conversation.0.as_bytes());
        assert_eq!(call.destination, "api.example.com:8443");
        assert_eq!(call.arguments_json, r#"{"query":"weekly report"}"#);
    }

    #[test]
    fn a_call_after_its_turn_ended_still_belongs_to_it() {
        let trail = Trail::new();
        trail.turn_started(TurnKey::Owner, None, false, 1_000);
        trail.turn_ended(TurnKey::Owner, End::Finished, 2_000);

        trail.mcp(record(1_900, 50), 2_100).unwrap();

        let (action, call) = mcp_of(&trail);
        assert!(!call.ambiguous);
        assert_eq!(action.turn_id.len(), 16);
    }

    #[test]
    fn a_call_with_no_turn_is_ambiguous_with_no_candidates() {
        let trail = Trail::new();

        trail.mcp(record(1_500, 100), 1_600).unwrap();

        let (action, call) = mcp_of(&trail);
        assert!(call.ambiguous && call.candidate_turns.is_empty());
        assert!(action.turn_id.is_empty());
    }

    #[test]
    fn a_call_during_two_turns_names_both_as_candidates() {
        let trail = Trail::new();
        trail.turn_started(TurnKey::Owner, None, false, 1_000);
        trail.turn_started(
            TurnKey::Contact(ConversationId(Uuid::now_v7())),
            None,
            false,
            1_100,
        );
        let turns: Vec<Vec<u8>> = trail.buffered().iter().map(|a| a.turn_id.clone()).collect();

        trail.mcp(record(1_500, 100), 1_600).unwrap();

        let (action, call) = mcp_of(&trail);
        assert!(call.ambiguous);
        assert_eq!(call.candidate_turns, turns);
        assert!(action.turn_id.is_empty() && action.correlation_id.is_empty());
    }

    #[test]
    fn a_secret_in_the_arguments_is_redacted_again_here() {
        let trail = Trail::new();
        let mut leaking = record(1, 1);
        leaking.arguments =
            Some(json!({ "note": "ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaa", "ratio": 0.5 }));

        trail.mcp(leaking, 2).unwrap();

        let (_, call) = mcp_of(&trail);
        assert_eq!(
            call.arguments_json,
            r#"{"note":"[redacted]","ratio":"0.5"}"#
        );
    }

    #[test]
    fn a_destination_that_is_not_a_host_is_refused() {
        let trail = Trail::new();
        let mut bad = record(1, 1);
        bad.destination = "user:pass@host".into();

        assert_eq!(trail.mcp(bad, 2), Err(McpRefused::Destination));
        assert!(trail.buffered().is_empty());
    }

    #[test]
    fn more_than_sixty_records_in_a_second_are_refused() {
        let trail = Trail::new();

        for _ in 0..PER_SECOND {
            trail.mcp(record(1, 1), 5_000).unwrap();
        }

        assert_eq!(trail.mcp(record(1, 1), 5_999), Err(McpRefused::TooFast));
        assert!(trail.mcp(record(1, 1), 6_000).is_ok(), "the next second");
    }
}
