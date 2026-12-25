//! Whom a download by access token is for: a member who may see the message, or the owner of
//! an agent who may.

use super::{Attachment, AttachmentId};
use crate::agent_chat_limit::AgentChatTx;
use crate::clock::Clock;
use crate::error::DomainResult;
use crate::ids::UserId;
use crate::notify::Notifier;
use crate::service::Messaging;
use crate::store::{Store, Tx};

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// The attachment `user` may download with nothing but their sign-in: what a link of
    /// their own gives ([`Self::download_target`]), else what an owner link for one of their
    /// agents gives ([`Self::owner_download_target`]). `None` otherwise.
    pub async fn token_download_target(
        &self,
        user: UserId,
        attachment: AttachmentId,
    ) -> DomainResult<Option<Attachment>> {
        if let Some(found) = self.download_target(attachment, user).await? {
            return Ok(Some(found));
        }
        for agent in self.own_agents_beside(user, attachment).await? {
            let found = self.owner_download_target(user, agent, attachment).await?;
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// The agents of `owner` in the chat that `attachment` was sent to.
    async fn own_agents_beside(
        &self,
        owner: UserId,
        attachment: AttachmentId,
    ) -> DomainResult<Vec<UserId>> {
        let found = self.store.get(attachment).await?;
        let Some(chat) = found.and_then(|found| found.conversation) else {
            return Ok(Vec::new());
        };
        let mut tx = self.store.begin().await?;
        let agents = tx.owned_agents_in(chat, owner).await?;
        tx.rollback().await?;
        Ok(agents)
    }
}
