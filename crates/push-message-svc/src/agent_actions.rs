//! `RecordAgentActions` on the wire: an agent's batch of turns, tool calls, MCP calls and
//! permission prompts, from protobuf to the domain with the bounds of the protocol
//! (docs/audit-trail.md).

mod payloads;
#[cfg(test)]
mod tests;

use push_domain::audit::{AgentActionBatch, AgentEvent, AgentVersions};
use push_domain::{Clock, ConversationId, Messaging, Notifier, Store, UserId};
use push_proto::v1::{AgentAction, ClientVersions, Done, RecordAgentActions, response};
use tonic::Status;

use self::payloads::{payload, software};
use crate::convert::{domain_error, from_micros, invalid, parse_id};
use crate::correlation::{from_ids, optional_id};

/// The most actions in one batch.
const MAX_ACTIONS: usize = 100;

/// `RecordAgentActions`: records the batch for `agent`, the user the gateway verified.
pub(crate) async fn record<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    agent: UserId,
    call: RecordAgentActions,
) -> Result<response::Body, Status> {
    let batch = batch(call)?;
    messaging
        .record_agent_actions(agent, batch)
        .await
        .map_err(domain_error)?;
    Ok(response::Body::Done(Done {}))
}

fn batch(call: RecordAgentActions) -> Result<AgentActionBatch, Status> {
    if !call.fits_in_frame() {
        return Err(invalid("a batch is at most 127 KiB: split it"));
    }
    if call.actions.len() > MAX_ACTIONS {
        return Err(invalid(format!(
            "a batch holds at most {MAX_ACTIONS} actions"
        )));
    }
    let batch_id = parse_id(&call.batch_id, "batch_id", std::convert::identity)?;
    let received = call.actions.len();
    let mut events = Vec::with_capacity(received);
    for action in call.actions {
        events.extend(event(action)?);
    }
    if events.len() < received {
        tracing::warn!(
            dropped = received - events.len(),
            "agent actions dropped for a destination that is not a plain host"
        );
    }
    Ok(AgentActionBatch {
        batch_id,
        events,
        versions: call.versions.as_ref().map(versions).transpose()?,
        dropped: call.dropped,
    })
}

/// The event of `action`; `None` when its payload is dropped.
fn event(action: AgentAction) -> Result<Option<AgentEvent>, Status> {
    optional_id(&action.event_id, "event_id")?;
    let body = action
        .event
        .ok_or_else(|| invalid("an action needs an event"))?;
    let correlation = from_ids(
        &action.correlation_id,
        &action.turn_id,
        &action.trigger_message_id,
    )?;
    let conversation = optional_id(&action.conversation_id, "conversation_id")?;
    let client_ts = match action.client_ts {
        0 => None,
        micros => Some(from_micros(micros)?),
    };
    Ok(payload(body)?.map(|payload| AgentEvent {
        client_ts,
        correlation,
        conversation: conversation.map(ConversationId),
        payload,
    }))
}

fn versions(versions: &ClientVersions) -> Result<AgentVersions, Status> {
    let text =
        |value: &str, field: &str| software(value, field).map(|label| label.as_str().to_owned());
    Ok(AgentVersions {
        bridge: text(&versions.bridge, "bridge")?,
        tray: text(&versions.tray, "tray")?,
        backend_name: text(&versions.backend_name, "backend_name")?,
        backend_version: text(&versions.backend_version, "backend_version")?,
    })
}
