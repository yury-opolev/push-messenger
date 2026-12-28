//! Replacing a password hash that was made with outdated parameters.

use uuid::Uuid;

use super::Auth;
use crate::error::AuthError;
use crate::password::Checked;

impl Auth {
    /// Replaces `stored`, a hash of `password` with outdated parameters, and returns the hash
    /// that counts now. When something else changed it meanwhile, the password must match
    /// that hash too: another sign-in replaced it, or a reset set another password.
    pub(crate) async fn rehashed(
        &self,
        user_id: Uuid,
        password: &str,
        stored: &str,
    ) -> Result<String, AuthError> {
        let new_hash = self.hash(password.to_owned()).await?;
        let replaced = sqlx::query(
            "UPDATE auth.user_account SET password_hash = $3 \
             WHERE user_id = $1 AND password_hash = $2",
        )
        .bind(user_id)
        .bind(stored)
        .bind(&new_hash)
        .execute(&self.pool)
        .await?;
        if replaced.rows_affected() == 1 {
            return Ok(new_hash);
        }
        let current: Option<String> =
            sqlx::query_scalar("SELECT password_hash FROM auth.user_account WHERE user_id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?
                .flatten();
        let checked = self
            .check_password(password.to_owned(), current.clone())
            .await?;
        match (current, checked) {
            (Some(current), Checked::Right { .. }) => Ok(current),
            _ => Err(AuthError::InvalidCredentials),
        }
    }
}
