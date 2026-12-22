//! The records of what an agent did: its turns, tool calls, MCP calls and permission
//! prompts. The agent's bridge sends them in batches (docs/audit-trail.md).

use chrono::{DateTime, Utc};
use push_audit::record::agent::{ActionTaken, ActionsDropped, McpCall, PermissionDecision};
use push_audit::record::{Actor, Payload, Timestamp};
use push_audit::{Content, EventFamily};
use uuid::Uuid;

use super::{AgentVersions, AuditMember, AuditSettings, Draft, offer, recorded_among, rule};
use crate::clock::Clock;
use crate::correlation::SendCorrelation;
use crate::error::{DomainError, DomainResult};
use crate::ids::{ConversationId, UserId};
use crate::notify::Notifier;
use crate::service::Messaging;
use crate::store::{Store, Tx};

/// One thing an agent did. The payload is one of the agent kinds: a turn, an action, an MCP
/// call, a permission decision or a loop pause.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentEvent {
    /// When the agent's bridge saw it, by the bridge's clock.
    pub client_ts: Option<DateTime<Utc>>,
    pub correlation: Option<SendCorrelation>,
    /// The conversation the event belongs to, if any.
    pub conversation: Option<ConversationId>,
    pub payload: Payload,
}

/// Events an agent's bridge sends together.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentActionBatch {
    /// Chosen by the bridge. A batch sent again with the same id is recorded once.
    pub batch_id: Uuid,
    pub events: Vec<AgentEvent>,
    /// The software of the bridge, when it reports it.
    pub versions: Option<AgentVersions>,
    /// Events the bridge dropped since its last batch because its buffer was full.
    pub dropped: u32,
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Records the events of an agent's batch for the audit trail, in one transaction.
    /// `NotAvailable` while audit is off or leaves agent actions out of `include`;
    /// `NotAllowed` unless `agent` is an agent.
    ///
    /// An event of a conversation is recorded only if the agent is a current member and the
    /// rule records the conversation. An event without a conversation is recorded unless
    /// the agent's opt-out counts. With `content: metadata`, arguments are left out. A full
    /// outbox refuses an event and counts it, but the batch is still accepted, and
    /// events that the bridge dropped, or of a conversation the agent is not in, are counted in
    /// one `agent.actions_dropped` record. Also,
    /// `failClosed` does not refuse a batch. The same `batch_id` from the same agent is
    /// answered and records nothing.
    pub async fn record_agent_actions(
        &self,
        agent: UserId,
        batch: AgentActionBatch,
    ) -> DomainResult<()> {
        let settings = self
            .audit
            .as_deref()
            .filter(|settings| {
                settings
                    .config()
                    .include
                    .contains(&EventFamily::AgentActions)
            })
            .ok_or(DomainError::NotAvailable(
                "agent actions are not recorded on this server",
            ))?;
        let now = self.clock.now();
        let mut tx = self.store.begin().await?;
        let result = record_batch(&mut tx, settings, agent, batch, now).await;
        match result {
            Ok(()) => tx.commit().await,
            Err(error) => {
                tx.rollback().await?;
                Err(error)
            }
        }
    }
}

async fn record_batch<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    agent: UserId,
    batch: AgentActionBatch,
    now: DateTime<Utc>,
) -> DomainResult<()> {
    let states = tx.audit_members(&[agent]).await?;
    if states.first().is_none_or(|state| state.owner.is_none()) {
        return Err(DomainError::NotAllowed);
    }
    if !tx.claim_agent_batch(batch.batch_id, agent, now).await? {
        return Ok(());
    }
    if let Some(versions) = &batch.versions {
        tx.report_agent_client(agent, versions, now).await?;
    }
    let actor = rule::actor(&states, agent);
    let mut gap = ActionsDropped {
        buffer_full: batch.dropped,
        not_member: 0,
    };
    for event in batch.events {
        match record_event(tx, settings, (&actor, &states[0]), event, now).await? {
            Verdict::NotMember => gap.not_member += 1,
            Verdict::Recorded | Verdict::NotRecorded => {}
        }
    }
    if gap.buffer_full > 0 || gap.not_member > 0 {
        let gap = AgentEvent {
            client_ts: None,
            correlation: None,
            conversation: None,
            payload: Payload::ActionsDropped(gap),
        };
        record_event(tx, settings, (&actor, &states[0]), gap, now).await?;
    }
    Ok(())
}

/// What became of an event.
enum Verdict {
    Recorded,
    /// The rule does not record it, or the agent opted out.
    NotRecorded,
    /// The agent is not a member of the event's conversation.
    NotMember,
}

/// Queues the record of `event` when the rule records it. `who` is the agent's actor and
/// audit state.
async fn record_event<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    who: (&Actor, &AuditMember),
    event: AgentEvent,
    now: DateTime<Utc>,
) -> DomainResult<Verdict> {
    let (actor, state) = who;
    let Some(payload) = attributed(event.payload, state) else {
        return Ok(Verdict::NotMember);
    };
    let verdict = verdict(tx, settings, state, event.conversation).await?;
    if !matches!(verdict, Verdict::Recorded) {
        return Ok(verdict);
    }
    let mut draft = Draft::new(actor.clone(), now, with_content(settings, payload));
    draft.conversation = event.conversation;
    let mut record = draft.build(settings);
    record.client_ts = event.client_ts.map(Timestamp);
    record.correlation = event.correlation.map(Into::into);
    offer(tx, settings, &record).await?;
    Ok(Verdict::Recorded)
}

/// Whether the rule records an event of `conversation` by the agent with this state.
async fn verdict<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    agent: &AuditMember,
    conversation: Option<ConversationId>,
) -> DomainResult<Verdict> {
    let Some(conversation) = conversation else {
        let counts = rule::counts_opt_out(settings.config(), agent);
        return Ok(if counts {
            Verdict::NotRecorded
        } else {
            Verdict::Recorded
        });
    };
    let members = tx.members(conversation).await?;
    if !members
        .iter()
        .any(|row| row.is_current() && row.user_id == agent.user)
    {
        return Ok(Verdict::NotMember);
    }
    let recorded = recorded_among(tx, settings, &members).await?;
    Ok(if recorded {
        Verdict::Recorded
    } else {
        Verdict::NotRecorded
    })
}
/// A person's answer to a permission prompt is the agent's owner's: the server names the
/// owner as the approver and refuses a payload that names anyone else, because the bridge
/// is the agent's own code. An expired prompt has no approver.
fn attributed(payload: Payload, agent: &AuditMember) -> Option<Payload> {
    let Payload::PermissionDecided(mut decided) = payload else {
        return Some(payload);
    };
    let owner = agent.owner.map(|owner| owner.0);
    decided.approver = match (decided.decision, decided.approver) {
        (PermissionDecision::Expired, _) => None,
        (_, Some(claimed)) if Some(claimed) != owner => return None,
        _ => owner,
    };
    Some(Payload::PermissionDecided(decided))
}

/// The payload as the settings keep it: without arguments for `content: metadata`.
fn with_content(settings: &AuditSettings, payload: Payload) -> Payload {
    if settings.config().content == Content::Full {
        return payload;
    }
    match payload {
        Payload::ActionTaken(action) => Payload::ActionTaken(ActionTaken {
            arguments: None,
            ..action
        }),
        Payload::McpCall(call) => Payload::McpCall(McpCall {
            arguments: None,
            ..call
        }),
        other => other,
    }
}
