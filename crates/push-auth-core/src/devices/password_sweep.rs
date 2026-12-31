//! While password sign-in is off: signs out the people who have a password.

use std::time::Duration;

use sqlx::Row;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::revoke_devices;
use crate::Auth;
use crate::computers::life::{end_all_computers, log_all_disconnected};
use crate::error::AuthError;
use crate::outbox::EndedBy;
use crate::signed_out::record_sign_out;

/// Devices revoked per transaction by the Entra ID-only sweep.
const SWEEP_BATCH: i64 = 500;
/// How soon the sweep looks again at what another transaction held.
const SWEEP_RETRY: Duration = Duration::from_millis(250);

impl Auth {
    /// Entra ID only (spec D16): revokes, in batches, the active devices of accounts that
    /// sign in with a password, as an admin revocation does, and ends their connected
    /// computers, until none is left. Rows another transaction holds (another replica's
    /// sweep, a refresh, an old replica's sign-in during a rolling update) are skipped and
    /// tried again shortly after, until a look that skips nothing finds nothing; so several
    /// replicas share the work, each device and computer ends once, and none is missed.
    /// Returns how many devices this call revoked (0 once nothing is left); when `shutdown`
    /// is cancelled it stops and returns what it revoked so far.
    pub async fn revoke_password_devices(
        &self,
        shutdown: &CancellationToken,
    ) -> Result<u64, AuthError> {
        let mut total = 0;
        loop {
            total += self.revoke_unlocked_password_devices().await?;
            self.end_unlocked_password_computers().await?;
            let is_left: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM auth.user_account a WHERE a.password_hash IS NOT NULL \
                 AND (EXISTS (SELECT 1 FROM auth.device d \
                 WHERE d.user_id = a.user_id AND d.revoked_at IS NULL) \
                 OR EXISTS (SELECT 1 FROM auth.computer c \
                 WHERE c.owner_user_id = a.user_id AND c.ended_at IS NULL)))",
            )
            .fetch_one(&self.pool)
            .await?;
            if !is_left {
                return Ok(total);
            }
            tokio::select! {
                () = shutdown.cancelled() => return Ok(total),
                () = tokio::time::sleep(SWEEP_RETRY) => {}
            }
        }
    }

    /// One pass of [`Auth::revoke_password_devices`] over the rows nobody holds.
    async fn revoke_unlocked_password_devices(&self) -> Result<u64, AuthError> {
        let mut total = 0;
        loop {
            let mut tx = self.pool.begin().await?;
            let rows = sqlx::query(
                "SELECT device.user_id, device.device_id FROM auth.device AS device \
                 JOIN auth.user_account AS account USING (user_id) \
                 WHERE device.revoked_at IS NULL AND account.password_hash IS NOT NULL \
                 ORDER BY device.device_id LIMIT $1 FOR UPDATE OF device SKIP LOCKED",
            )
            .bind(SWEEP_BATCH)
            .fetch_all(&mut *tx)
            .await?;
            if rows.is_empty() {
                tx.commit().await?;
                return Ok(total);
            }
            let devices: Vec<(Uuid, Uuid)> =
                rows.iter().map(|row| (row.get(0), row.get(1))).collect();
            revoke_devices(&mut tx, &devices).await?;
            tx.commit().await?;
            total += devices.len() as u64;
        }
    }

    /// Ends the connected computers of the people with a password whose account nobody holds,
    /// one person in each transaction: the account is locked before the agents and the devices.
    async fn end_unlocked_password_computers(&self) -> Result<(), AuthError> {
        loop {
            let mut tx = self.pool.begin().await?;
            let owner: Option<Uuid> = sqlx::query_scalar(
                "SELECT a.user_id FROM auth.user_account a WHERE a.password_hash IS NOT NULL \
                 AND EXISTS (SELECT 1 FROM auth.computer c \
                 WHERE c.owner_user_id = a.user_id AND c.ended_at IS NULL) \
                 ORDER BY a.user_id LIMIT 1 FOR UPDATE OF a SKIP LOCKED",
            )
            .fetch_optional(&mut *tx)
            .await?;
            let Some(owner) = owner else {
                return Ok(());
            };
            record_sign_out(&mut tx, owner).await?;
            let computers = end_all_computers(&mut tx, owner, EndedBy::Operator).await?;
            tx.commit().await?;
            log_all_disconnected(&computers, EndedBy::Operator);
        }
    }
}
