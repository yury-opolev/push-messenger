//! The end of an operation that waits for the owner, and an approved contact request.

use super::{Ask, Carried, Gate, gate, still_waiting};
use crate::agents::check_pending_caps;
use crate::audit;
use crate::clock::Clock;
use crate::error::{DomainError, DomainResult};
use crate::ids::UserId;
use crate::model::{OutgoingAction, OutgoingError};
use crate::notify::{Event, Notifier};
use crate::service::Messaging;
use crate::store::{Store, Tx};

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// Ends an operation the gate made wait: commits the transaction (with the new
    /// action), tells the owner of a new one, and answers `WaitingForOwner`.
    pub(crate) async fn wait_for_owner<T>(
        &self,
        mut tx: S::Tx,
        owner: UserId,
        action: OutgoingAction,
        new: bool,
    ) -> DomainResult<T> {
        audit::action_held(&mut tx, self.moment(), &action, new).await?;
        tx.commit().await?;
        let action_id = action.action_id;
        if new {
            self.publish(vec![Event::Outgoing { to: owner, action }])
                .await;
        }
        Err(DomainError::WaitingForOwner { action_id })
    }

    /// Carries out an approved contact request to `target`, as [`Self::approve_outgoing`]
    /// describes. The agent's caps on pending requests and its pause still hold.
    pub(super) async fn carry_out_request(
        &self,
        tx: &mut S::Tx,
        action: &OutgoingAction,
        target: UserId,
        events: &mut Vec<Event>,
    ) -> DomainResult<Carried> {
        let agent = action.agent;
        tx.lock_contact_pair(agent, target).await?;
        tx.lock_users(&[agent]).await?;
        still_waiting(tx, agent, action.action_id).await?;
        check_pending_caps(tx, agent).await?;
        if tx.get_contact(agent, target).await?.is_none() {
            self.check_contact_pause(tx, agent).await?;
        }
        Ok(match self.request_on(tx, agent, target, events).await? {
            Some(_) => Carried::Done(None),
            None => Carried::Refused(OutgoingError::NotAllowed),
        })
    }

    /// The gate on its own transaction, for a path that cannot commit its own when the
    /// action waits ([`Self::add_members`]): `Ok` when the action may be carried out, and
    /// counted; otherwise the gate's answer.
    pub(crate) async fn gate_alone(
        &self,
        agent: UserId,
        owner: UserId,
        ask: Ask,
    ) -> DomainResult<()> {
        let mut tx = self.store.begin().await?;
        match gate(&mut tx, agent, ask, self.clock.now()).await? {
            Gate::Proceed => tx.commit().await,
            Gate::Waiting { action, new } => self.wait_for_owner(tx, owner, action, new).await,
        }
    }
}
