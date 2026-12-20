//! Records of accounts and of hiding: enrolments, deletions, hides and unhides.
//!
//! A change of no conversation is recorded as a conversation of its parties would be.

use chrono::{DateTime, Utc};
use push_audit::record::system::{AccountDeleted, AgentEnrolled, ConversationHidden};
use push_audit::record::{Actor, ActorKind, Payload, RecordKind};

use super::{AuditMember, AuditSettings, Draft, Recording, evaluate, rule, take_snapshot};
use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};
use crate::store::Tx;

/// The time of a change, with the audit settings it records under. Without settings,
/// audit is off and nothing is recorded.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Moment<'settings> {
    pub now: DateTime<Utc>,
    pub audit: Option<&'settings AuditSettings>,
}

impl<'settings> Moment<'settings> {
    /// The settings, when audit is on and `include` selects `kind`.
    pub(super) fn recording(self, kind: RecordKind) -> Option<&'settings AuditSettings> {
        self.audit.filter(|settings| settings.includes(kind))
    }
}

/// Takes the conversation's lock while audit is on, before a change of a member's view.
/// The change's record and the conversation's appends, which take the same lock, then
/// queue one after the other: only one of them takes the members list that is due.
pub(crate) async fn lock_conversation<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    conversation: ConversationId,
) -> DomainResult<()> {
    match at.audit {
        Some(_) => tx.lock_audit_conversation(conversation).await,
        None => Ok(()),
    }
}

/// The parties' audit states, when the rule records a change between them.
pub(super) async fn parties<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    users: &[UserId],
) -> DomainResult<Option<Vec<AuditMember>>> {
    let states = tx.audit_members(users).await?;
    Ok(rule::is_recorded(settings.config(), &states).then_some(states))
}

/// Queues `draft` in the conversation of `recording`. Unless the draft lists the members
/// already, it lists them when they are due.
pub(super) async fn queue_in<T: Tx>(
    tx: &mut T,
    settings: &AuditSettings,
    recording: &Recording<'_>,
    mut draft: Draft,
) -> DomainResult<()> {
    draft.conversation = Some(recording.conversation);
    if draft.members_at_time.is_none() {
        draft.members_at_time = take_snapshot(tx, recording, draft.at).await?;
    }
    tx.queue_audit_record(&draft.build(settings)).await
}

/// Queues the deletion of `user`'s account once, while audit is on. It is the marker
/// that `retention.deletedAccountDays` counts from, so neither the rule nor `include`
/// leaves it out. It holds only the account's kind and, for an agent, its owner. Records
/// queued earlier stay queued.
///
/// The mark of the trail, not chat's tombstone, guards against a replay. So a deletion
/// that chat learned of while audit was off is marked when it is replayed later.
/// auth-svc does not say who deleted the account, so the server is the actor.
pub(crate) async fn account_deleted<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    user: UserId,
) -> DomainResult<()> {
    let Some(settings) = at.audit else {
        return Ok(());
    };
    if !tx.mark_audit_account_deleted(user, at.now).await? {
        return Ok(());
    }
    let states = tx.audit_members(&[user]).await?;
    let owner = states.first().and_then(|state| state.owner);
    let account_kind = match owner {
        Some(_) => ActorKind::Agent,
        None => ActorKind::Person,
    };
    let payload = Payload::AccountDeleted(AccountDeleted {
        account: user.0,
        account_kind,
        owner: owner.map(|owner| owner.0),
    });
    let record = Draft::new(Actor::service(), at.now, payload).build(settings);
    tx.queue_audit_record(&record).await
}

/// Queues an agent's enrolment by its owner, when `enrolled` says it is new.
pub(crate) async fn agent_enrolled<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    (owner, agent): (UserId, UserId),
    enrolled: bool,
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::AgentEnrolled).filter(|_| enrolled) else {
        return Ok(());
    };
    let Some(states) = parties(tx, settings, &[owner, agent]).await? else {
        return Ok(());
    };
    // The agent's key lives in auth-svc, which does not pass its thumbprint on yet.
    let payload = Payload::AgentEnrolled(AgentEnrolled {
        agent: agent.0,
        owner: owner.0,
        key_thumbprint: None,
    });
    let record = Draft::new(rule::actor(&states, owner), at.now, payload).build(settings);
    tx.queue_audit_record(&record).await
}

/// Queues `user` hiding a conversation or showing it again, when the rule records the
/// conversation now.
pub(crate) async fn hidden<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    user: UserId,
    conversation: ConversationId,
    hidden: bool,
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::ConversationHidden) else {
        return Ok(());
    };
    let members = tx.members(conversation).await?;
    let evaluation = evaluate(tx, settings, conversation, &members, at.now).await?;
    if !evaluation.recorded {
        return Ok(());
    }
    let actor = rule::actor(&evaluation.recording.states, user);
    let payload = Payload::ConversationHidden(ConversationHidden {
        hidden,
        automatic: false,
    });
    let draft = Draft::new(actor, at.now, payload);
    queue_in(tx, settings, &evaluation.recording, draft).await
}
