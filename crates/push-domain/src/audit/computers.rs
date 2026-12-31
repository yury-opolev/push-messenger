//! Records of the computers of a person.

use push_audit::Content;
use push_audit::record::system::{ComputerChanged, ComputerStep, EndedBy};
use push_audit::record::{Actor, ActorKind, Payload, RecordKind};

use super::{Draft, Moment};
use crate::computers::{ComputerChange, ComputerChangeStep};
use crate::error::DomainResult;
use crate::store::Tx;

/// Queues the record of `change`, once for each event. A computer runs agents, so the rule for a
/// conversation with an agent holds for it: the opt-out of its owner alone does not stop it.
pub(crate) async fn computer_changed<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    change: &ComputerChange,
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::ComputerChanged) else {
        return Ok(());
    };
    if !tx.mark_audit_computer_change(change.event).await? {
        return Ok(());
    }
    let (step, connected_by, ended_by) = match change.step {
        ComputerChangeStep::Connected { by, .. } => (ComputerStep::Connected, Some(by), None),
        ComputerChangeStep::Renamed => (ComputerStep::Renamed, None, None),
        ComputerChangeStep::Ended(EndedBy::Time) => {
            (ComputerStep::Expired, None, Some(EndedBy::Time))
        }
        ComputerChangeStep::Ended(by) => (ComputerStep::Disconnected, None, Some(by)),
    };
    let actor = match ended_by {
        // An operator ends it by a route or by the configuration. auth-svc does not say which.
        Some(EndedBy::Computer | EndedBy::Time | EndedBy::Operator) => Actor::service(),
        _ => Actor::person(change.owner.0),
    };
    // Only the records of a person are sealed and expire with the person. The name is often that
    // of the person, so a record of the server goes without it.
    let has_name = settings.config().content == Content::Full && actor.kind == ActorKind::Person;
    let payload = Payload::ComputerChanged(ComputerChanged {
        computer_id: change.computer.0,
        owner: change.owner.0,
        change: step,
        key_thumbprint: change.key_thumbprint.clone(),
        name: has_name.then(|| change.name.clone()),
        connected_by,
        ended_by,
    });
    let record = Draft::new(actor, change.at, payload).build(settings);
    super::enqueue(tx, settings, &record).await
}
