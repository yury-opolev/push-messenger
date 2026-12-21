//! Records of calls: metadata only. Audio and transcripts are never recorded.

use std::collections::HashSet;

use push_audit::Label;
use push_audit::record::chat::{CallDirection as RecordDirection, CallEnded};
use push_audit::record::{Payload, RecordKind, Timestamp};
use uuid::Uuid;

use super::system::{Moment, parties};
use super::{Draft, rule};
use crate::calls::{CallDirection, CallHistoryRow};
use crate::error::{DomainError, DomainResult};
use crate::ids::UserId;
use crate::store::Tx;

/// Queues one record for each call among `rows` that the rule records between its two
/// participants. The caller is the actor, so the caller's row stands for the call. Only a
/// caller row in `stored`, the rows that this write stored, is recorded, and only once:
/// writing a call again records nothing.
pub(crate) async fn call_ended<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    rows: &[CallHistoryRow],
    stored: &[(UserId, Uuid)],
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::CallEnded) else {
        return Ok(());
    };
    // Each stored row is taken once, so a row given twice is recorded once.
    let mut unrecorded: HashSet<(UserId, Uuid)> = stored.iter().copied().collect();
    let callers: Vec<&CallHistoryRow> = rows
        .iter()
        .filter(|row| row.direction == CallDirection::Out)
        .filter(|row| unrecorded.remove(&(row.user, row.call_id)))
        .collect();
    for row in callers {
        let Some(states) = parties(tx, settings, &[row.user, row.peer]).await? else {
            continue;
        };
        let payload = Payload::CallEnded(call(row)?);
        let actor = rule::actor(&states, row.user);
        let record = Draft::new(actor, row.ended_at, payload).build(settings);
        super::enqueue(tx, settings, &record).await?;
    }
    Ok(())
}

/// The caller's view of a call: who, when, how long and how it ended.
fn call(row: &CallHistoryRow) -> DomainResult<CallEnded> {
    let outcome = Label::parse(row.outcome.as_str())
        .map_err(|_| DomainError::Store("a call outcome is not a label".into()))?;
    Ok(CallEnded {
        call_id: row.call_id,
        peer: row.peer.0,
        direction: RecordDirection::Outgoing,
        started_at: Timestamp(row.started_at),
        answered_at: row.answered_at.map(Timestamp),
        ended_at: Timestamp(row.ended_at),
        duration_s: u64::from(row.duration_s),
        outcome,
        started_by_agent: row.started_by_agent,
    })
}
