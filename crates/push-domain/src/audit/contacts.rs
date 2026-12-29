//! Records of contact requests and decisions.
//!
//! An agent's requests are its owner's to decide, or its policy's at once. The record then
//! names the agent as the actor and says who decided.

use push_audit::record::system::{ContactChange, ContactChanged, Decider};
use push_audit::record::{Payload, RecordKind};

use super::Draft;
use super::allowed::connection_version;
use super::invites::invite_id;
use super::system::{Moment, parties};
use crate::error::DomainResult;
use crate::ids::UserId;
use crate::model::{AgentPolicy, ContactState};
use crate::store::Tx;

/// One step between two users: a request, a decision, a block or its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContactStep {
    actor: UserId,
    peer: UserId,
    change: ContactChange,
    decided_by: Option<Decider>,
    /// The version of the policy that decided.
    policy_version: Option<String>,
    /// The server made the change.
    automatic: bool,
    /// The code of the invite whose redemption was the consent. The record holds the
    /// invite's id instead.
    invite_code: Option<String>,
}

impl ContactStep {
    /// `actor` makes `change` toward `peer`.
    pub(crate) fn new(actor: UserId, peer: UserId, change: ContactChange) -> Self {
        Self {
            actor,
            peer,
            change,
            decided_by: None,
            policy_version: None,
            automatic: false,
            invite_code: None,
        }
    }

    /// The same step, made by redeeming the invite with `code`.
    pub(crate) fn invite(self, code: &str) -> Self {
        Self {
            invite_code: Some(code.to_string()),
            ..self
        }
    }

    /// The same step, decided by the actor's owner when `by_owner`.
    pub(crate) fn owner_if(self, by_owner: bool) -> Self {
        Self {
            decided_by: by_owner.then_some(Decider::Owner),
            ..self
        }
    }
}

/// A contact request from `from` to `to`, with both rows before it and what it became.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Request {
    from: UserId,
    to: UserId,
    mine: Option<ContactState>,
    theirs: Option<ContactState>,
    /// `None`: the request was refused.
    result: Option<ContactState>,
    /// The agent's policy refused it.
    refused: bool,
    /// The agent's policy that decided it, if one did.
    policy: Option<AgentPolicy>,
}

impl Request {
    /// The request of `(from, to)`: their rows `(mine, theirs)` before it, then the
    /// requester's resulting state, whether the agent's policy refused it and the policy
    /// that decided it.
    pub(crate) fn new(
        (from, to): (UserId, UserId),
        (mine, theirs): (Option<ContactState>, Option<ContactState>),
        (result, refused): (Option<ContactState>, bool),
        policy: Option<AgentPolicy>,
    ) -> Self {
        Self {
            from,
            to,
            mine,
            theirs,
            result,
            refused,
            policy,
        }
    }
}

/// Queues the steps of a contact request. A request that changes nothing is not recorded.
pub(crate) async fn contact_requested<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    request: &Request,
) -> DomainResult<()> {
    if at.recording(RecordKind::ContactChanged).is_none() {
        return Ok(());
    }
    for step in request_steps(request) {
        contact_changed(tx, at, step).await?;
    }
    Ok(())
}

/// Queues one contact step, when the rule records a change between its users.
pub(crate) async fn contact_changed<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    step: ContactStep,
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::ContactChanged) else {
        return Ok(());
    };
    let Some(states) = parties(tx, settings, &[step.actor, step.peer]).await? else {
        return Ok(());
    };
    let invite_id = match step.invite_code.as_deref() {
        Some(code) => Some(invite_id(tx, code).await?),
        None => None,
    };
    let payload = Payload::ContactChanged(ContactChanged {
        peer: step.peer.0,
        change: step.change,
        decided_by: step.decided_by,
        automatic: step.automatic,
        invite_id,
    });
    let actor = super::rule::actor(&states, step.actor);
    let mut record = Draft::new(actor, at.now, payload).build(settings);
    record.policy_version = step.policy_version;
    super::enqueue(tx, settings, &record).await
}

/// Queues the end of a deleted agent's relationship with `peer`, when there is one to end:
/// the agent's own row, or the peer's row that is not a block. Call it before the rows go.
pub(crate) async fn contact_removed<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    (agent, peer): (UserId, UserId),
) -> DomainResult<()> {
    if at.recording(RecordKind::ContactChanged).is_none() {
        return Ok(());
    }
    let theirs = tx.get_contact(peer, agent).await?;
    let ends = tx.get_contact(agent, peer).await?.is_some()
        || theirs.is_some_and(|state| state != ContactState::Blocked);
    if !ends {
        return Ok(());
    }
    let step = ContactStep {
        automatic: true,
        ..ContactStep::new(agent, peer, ContactChange::Removed)
    };
    contact_changed(tx, at, step).await
}

/// What a request did. A request that meets the peer's own request accepts it. A request
/// to an agent may be decided at once by its policy. A request repeated while it waits,
/// or while the peer's block hides it, did nothing.
fn request_steps(request: &Request) -> Vec<ContactStep> {
    let (from, to) = (request.from, request.to);
    match (request.mine, request.theirs) {
        (Some(ContactState::Accepted), _)
        | (_, Some(ContactState::RequestedIn))
        | (Some(ContactState::RequestedOut), Some(ContactState::Blocked)) => Vec::new(),
        (_, Some(ContactState::RequestedOut)) => {
            vec![ContactStep::new(from, to, ContactChange::Accepted)]
        }
        (_, Some(ContactState::Blocked)) => {
            vec![ContactStep::new(from, to, ContactChange::Requested)]
        }
        _ => new_request_steps(request),
    }
}

fn new_request_steps(request: &Request) -> Vec<ContactStep> {
    let (from, to) = (request.from, request.to);
    let decision = match (request.result, request.refused) {
        (Some(ContactState::Accepted), _) => Some(ContactChange::Accepted),
        (_, true) => Some(ContactChange::Declined),
        _ => None,
    };
    let decided = decision.map(|change| ContactStep {
        decided_by: Some(Decider::Policy),
        policy_version: request.policy.map(connection_version),
        ..ContactStep::new(to, from, change)
    });
    // A request the policy holds waits for the owner: its record names the policy, so the
    // owner's later decision has the reference in force when it was held.
    let held = decision.is_none().then_some(request.policy).flatten();
    let requested = ContactStep {
        policy_version: held.map(connection_version),
        ..ContactStep::new(from, to, ContactChange::Requested)
    };
    [Some(requested), decided].into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(mine: Option<ContactState>, theirs: Option<ContactState>) -> Request {
        Request {
            from: UserId::new(),
            to: UserId::new(),
            mine,
            theirs,
            result: Some(ContactState::RequestedOut),
            refused: false,
            policy: None,
        }
    }

    fn changes(request: &Request) -> Vec<(ContactChange, Option<Decider>)> {
        request_steps(request)
            .iter()
            .map(|step| (step.change, step.decided_by))
            .collect()
    }

    #[test]
    fn a_request_that_changes_nothing_has_no_steps() {
        let accepted = request(Some(ContactState::Accepted), None);
        assert_eq!(changes(&accepted), []);
        let pending = request(None, Some(ContactState::RequestedIn));
        assert_eq!(changes(&pending), []);
    }

    #[test]
    fn a_request_meeting_the_peers_request_accepts_it() {
        let mutual = request(
            Some(ContactState::RequestedIn),
            Some(ContactState::RequestedOut),
        );
        assert_eq!(changes(&mutual), [(ContactChange::Accepted, None)]);
        let hidden = request(None, Some(ContactState::Blocked));
        assert_eq!(changes(&hidden), [(ContactChange::Requested, None)]);
        let again = request(
            Some(ContactState::RequestedOut),
            Some(ContactState::Blocked),
        );
        assert_eq!(changes(&again), [], "a repeated request to a blocker");
    }

    #[test]
    fn an_agents_policy_decides_a_new_request_at_once() {
        let accepted = Request {
            result: Some(ContactState::Accepted),
            ..request(None, None)
        };
        let steps = request_steps(&accepted);
        assert_eq!(
            (steps[1].actor, steps[1].peer),
            (accepted.to, accepted.from)
        );
        assert_eq!(
            changes(&accepted),
            [
                (ContactChange::Requested, None),
                (ContactChange::Accepted, Some(Decider::Policy))
            ]
        );
        let refused = Request {
            refused: true,
            ..request(None, None)
        };
        assert_eq!(
            changes(&refused)[1],
            (ContactChange::Declined, Some(Decider::Policy))
        );
        assert_eq!(changes(&request(None, None)).len(), 1, "held or a person");
    }

    #[test]
    fn a_request_the_policy_holds_names_that_policy() {
        let held = Request {
            policy: Some(AgentPolicy::Ask),
            ..request(None, None)
        };
        let steps = request_steps(&held);
        assert_eq!(steps.len(), 1);
        assert_eq!(
            steps[0].policy_version,
            Some(connection_version(AgentPolicy::Ask))
        );
        assert_eq!(request_steps(&request(None, None))[0].policy_version, None);
    }
}
