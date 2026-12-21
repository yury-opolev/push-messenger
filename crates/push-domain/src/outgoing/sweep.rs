//! The sweeper's part for outgoing actions: expiry and pruning.

use super::{LIMIT_WINDOW, OUTGOING_EXPIRY, RESOLVED_KEPT};
use crate::clock::Clock;
use crate::error::DomainResult;
use crate::notify::{Event, Notifier};
use crate::service::Messaging;
use crate::store::{Store, Tx};

/// Waiting actions expired per sweep.
const EXPIRY_BATCH: u32 = 100;

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// The sweeper's part for outgoing actions: actions waiting for [`OUTGOING_EXPIRY`]
    /// end `Expired` (the owner and the agent are told), resolved actions go
    /// [`RESOLVED_KEPT`] after their resolution, and action log rows after a day. Returns
    /// how many actions expired.
    pub(crate) async fn sweep_outgoing(&self) -> DomainResult<u32> {
        let now = self.clock.now();
        let mut tx = self.store.begin().await?;
        let expired = tx
            .expire_outgoing(now - OUTGOING_EXPIRY, now, EXPIRY_BATCH)
            .await?;
        let mut events = Vec::with_capacity(expired.len() * 2);
        for action in &expired {
            if let Some(owner) = tx.agent_owner(action.agent).await? {
                events.push(Event::Outgoing {
                    to: owner,
                    action: action.clone(),
                });
            }
            events.push(Event::Outgoing {
                to: action.agent,
                action: action.clone(),
            });
        }
        tx.prune_outgoing(now - RESOLVED_KEPT).await?;
        tx.prune_agent_actions(now - LIMIT_WINDOW).await?;
        tx.commit().await?;
        self.publish(events).await;
        Ok(u32::try_from(expired.len()).unwrap_or(u32::MAX))
    }
}
