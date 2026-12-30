//! An archived session comes back when its owner writes to it. message-svc knows of the message,
//! so it is asked before the owner's lists are shown.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::life::tell_owner;
use crate::Auth;
use crate::directory::Directory;
use crate::error::AuthError;

/// The most sessions that one question names.
const BATCH: usize = 100;

impl Auth {
    /// Brings back the archived sessions of `owner` that got a message since. Without an answer
    /// of message-svc they stay archived until the next look: the lists are worth more.
    pub(crate) async fn wake_sessions(&self, directory: &dyn Directory, owner: Uuid) {
        if self.computers.is_none() {
            return;
        }
        if let Err(error) = self.try_wake(directory, owner).await {
            tracing::warn!(%error, "archived sessions could not be checked for new messages");
        }
    }

    async fn try_wake(&self, directory: &dyn Directory, owner: Uuid) -> Result<(), AuthError> {
        let archived: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(
            "SELECT s.user_id, s.archived_at FROM auth.session_agent s \
             JOIN auth.user_account a USING (user_id) WHERE a.owner_user_id = $1 \
             AND a.disabled_at IS NULL AND s.archived_at IS NOT NULL ORDER BY s.user_id",
        )
        .bind(owner)
        .fetch_all(&self.pool)
        .await?;
        for batch in archived.chunks(BATCH) {
            let written = directory.written_since(owner, batch).await?;
            if !written.is_empty() {
                self.wake(owner, &written).await?;
            }
        }
        Ok(())
    }

    async fn wake(&self, owner: Uuid, agents: &[Uuid]) -> Result<(), AuthError> {
        let mut tx = self.pool.begin().await?;
        let woken = sqlx::query(
            "UPDATE auth.session_agent s SET archived_at = NULL, woken_at = now() \
             FROM auth.user_account a WHERE a.user_id = s.user_id AND a.owner_user_id = $1 \
             AND s.user_id = ANY($2) AND s.archived_at IS NOT NULL",
        )
        .bind(owner)
        .bind(agents)
        .execute(&mut *tx)
        .await?;
        if woken.rows_affected() > 0 {
            tell_owner(&mut tx, owner).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
