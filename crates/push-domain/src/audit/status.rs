//! What a member reads about recording: their own status and the disclosure of their
//! conversations and pending contacts. With audit off, nothing is read.

use std::collections::HashMap;

use super::disclosure::{AuditDisclosure, AuditSelf, disclose, self_status};
use super::system::Moment;
use super::{AuditTx, current};
use crate::clock::Clock;
use crate::error::DomainResult;
use crate::ids::{ConversationId, UserId};
use crate::notify::Notifier;
use crate::service::Messaging;
use crate::store::{Store, Tx};

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// `user`'s own audit status; `None` while audit is off.
    pub async fn audit_self(&self, user: UserId) -> DomainResult<Option<AuditSelf>> {
        let Some(settings) = self.audit.as_deref() else {
            return Ok(None);
        };
        let mut tx = self.store.begin().await?;
        let states = tx.audit_members(&[user]).await?;
        tx.rollback().await?;
        Ok(states
            .first()
            .map(|state| self_status(settings.config(), state)))
    }

    /// The disclosure of each of `conversations` that `viewer` is a current member of, as
    /// the viewer sees it. Empty while audit is off.
    pub async fn audit_disclosures(
        &self,
        viewer: UserId,
        conversations: &[ConversationId],
    ) -> DomainResult<HashMap<ConversationId, AuditDisclosure>> {
        let mut disclosed = HashMap::new();
        let Some(settings) = self.audit.as_deref() else {
            return Ok(disclosed);
        };
        let mut tx = self.store.begin().await?;
        for &conversation in conversations {
            let members = tx.members(conversation).await?;
            let users: Vec<UserId> = current(&members).iter().map(|row| row.user_id).collect();
            if !users.contains(&viewer) {
                continue;
            }
            let states = tx.audit_members(&users).await?;
            disclosed.insert(conversation, disclose(settings.config(), &states, viewer));
        }
        tx.rollback().await?;
        Ok(disclosed)
    }

    /// Whether a direct conversation of `viewer` with each of `peers` is or would be
    /// recorded, as the viewer sees it. Empty while audit is off.
    pub async fn audit_pair_disclosures(
        &self,
        viewer: UserId,
        peers: &[UserId],
    ) -> DomainResult<HashMap<UserId, AuditDisclosure>> {
        let mut disclosed = HashMap::new();
        let Some(settings) = self.audit.as_deref() else {
            return Ok(disclosed);
        };
        let mut tx = self.store.begin().await?;
        for &peer in peers {
            let states = tx.audit_members(&[viewer, peer]).await?;
            disclosed.insert(peer, disclose(settings.config(), &states, viewer));
        }
        tx.rollback().await?;
        Ok(disclosed)
    }
}

/// The current notice of a direct chat of `viewer` with `peer`, when it differs from the
/// `recorded` that `viewer` confirmed. `None` while audit is off or nothing was confirmed.
pub(crate) async fn notice_changed<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    (viewer, peer, confirmed): (UserId, UserId, Option<bool>),
) -> DomainResult<Option<AuditDisclosure>> {
    let (Some(settings), Some(confirmed)) = (at.audit, confirmed) else {
        return Ok(None);
    };
    let states = tx.audit_members(&[viewer, peer]).await?;
    let now = disclose(settings.config(), &states, viewer);
    Ok((now.recorded != confirmed).then_some(now))
}
