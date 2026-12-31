//! What a password reset ends besides the old password.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::agents::end_codes;
use crate::computers::life::end_all_computers;
use crate::error::AuthError;
use crate::outbox::EndedBy;
use crate::signed_out::record_sign_out;

/// Ends every sign-in of the person, the connected computers, the unused codes for agents, and the
/// codes for computers, also those that were used and wait for approval. The caller holds the lock
/// of the account, so a computer connects or an agent enrolls before this or not at all. Returns the computers that were connected.
pub(super) async fn end_sign_ins(
    connection: &mut PgConnection,
    user_id: Uuid,
) -> Result<Vec<Uuid>, AuthError> {
    record_sign_out(&mut *connection, user_id).await?;
    // The agents of sessions are locked before any device.
    let ended = end_all_computers(&mut *connection, user_id, EndedBy::Owner).await?;
    // Device rows next, in a fixed order, like every other change to a device's tokens.
    sqlx::query(
        "SELECT device_id FROM auth.device WHERE user_id = $1 AND revoked_at IS NULL \
         ORDER BY device_id FOR UPDATE",
    )
    .bind(user_id)
    .fetch_all(&mut *connection)
    .await?;
    sqlx::query(
        "UPDATE auth.refresh_token SET revoked_at = now() WHERE revoked_at IS NULL \
         AND device_id IN (SELECT device_id FROM auth.device WHERE user_id = $1)",
    )
    .bind(user_id)
    .execute(&mut *connection)
    .await?;
    end_codes(connection, user_id).await?;
    Ok(ended)
}
