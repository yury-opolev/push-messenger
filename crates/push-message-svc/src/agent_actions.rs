//! `RecordAgentActions` on the wire: an agent's batch of turns, tool calls, MCP calls and
//! permission prompts, from protobuf to the domain with the bounds of the protocol
//! (docs/audit-trail.md).

mod payloads;
#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicU64, Ordering};

use push_domain::audit::{AgentActionBatch, AgentEvent, AgentVersions};
use push_domain::{Clock, ConversationId, Messaging, Notifier, Store, UserId};
use push_proto::v1::{AgentAction, ClientVersions, Done, RecordAgentActions, response};
use tonic::Status;

use self::payloads::{payload, software};
use crate::convert::{domain_error, from_micros, invalid, parse_id};
use crate::correlation::{from_ids, optional_id};

/// The most actions in one batch.
const MAX_ACTIONS: usize = 100;

/// The events that a bridge reported as dropped, and those that the server skipped, in the
/// batches it accepted since it started.
static DROPPED_BY_BRIDGE: AtomicU64 = AtomicU64::new(0);
static DROPPED_BY_SERVER: AtomicU64 = AtomicU64::new(0);

/// The counter of dropped agent actions in the Prometheus text format, for `/metrics`.
pub(crate) fn render_metrics() -> String {
    let name = "push_agent_actions_dropped_total";
    let mut out = format!(
        "# HELP {name} Agent action events that never reached the trail, by who dropped them.\n# TYPE {name} counter\n"
    );
    for (by, total) in [
        ("bridge", &DROPPED_BY_BRIDGE),
        ("server", &DROPPED_BY_SERVER),
    ] {
        out.push_str(&format!(
            "{name}{{by=\"{by}\"}} {}\n",
            total.load(Ordering::Relaxed)
        ));
    }
    out
}

/// `RecordAgentActions`: records the batch for `agent`, the user the gateway verified.
pub(crate) async fn record<S: Store, C: Clock, N: Notifier>(
    messaging: &Messaging<S, C, N>,
    agent: UserId,
    call: RecordAgentActions,
) -> Result<response::Body, Status> {
    let (batch, skipped) = batch(call)?;
    let reported = batch.dropped;
    messaging
        .record_agent_actions(agent, batch)
        .await
        .map_err(domain_error)?;
    DROPPED_BY_BRIDGE.fetch_add(u64::from(reported), Ordering::Relaxed);
    DROPPED_BY_SERVER.fetch_add(skipped, Ordering::Relaxed);
    Ok(response::Body::Done(Done {}))
}

/// The batch for the domain, and how many of its actions the server skipped.
fn batch(call: RecordAgentActions) -> Result<(AgentActionBatch, u64), Status> {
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
    let skipped = received - events.len();
    if skipped > 0 {
        tracing::warn!(
            dropped = skipped,
            "agent actions dropped for a destination that is not a plain host"
        );
    }
    let batch = AgentActionBatch {
        batch_id,
        events,
        versions: call.versions.as_ref().map(versions).transpose()?,
        dropped: call.dropped,
    };
    Ok((batch, skipped as u64))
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
