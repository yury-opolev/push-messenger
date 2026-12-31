//! What a password reset ends besides the old password.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::computers::approval::stop_waiting;
use crate::error::AuthError;

/// Ends every sign-in of the person, and the codes for computers that were made with one, also
/// those that were used and wait for approval. The
/// caller holds the lock of the account, so a computer connects before this or not at all.
pub(super) async fn end_sign_ins(
    connection: &mut PgConnection,
    user_id: Uuid,
) -> Result<(), AuthError> {
    // Device rows first, in a fixed order, like every other change to a device's tokens.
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
    sqlx::query("DELETE FROM auth.computer_grant WHERE owner_user_id = $1")
        .bind(user_id)
        .execute(&mut *connection)
        .await?;
    stop_waiting(connection, user_id).await
}
