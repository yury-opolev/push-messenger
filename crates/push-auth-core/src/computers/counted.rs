//! Which computer a request counts for. A key that nobody connected counts for no computer:
//! anybody can make as many keys as they like.

use uuid::Uuid;

use crate::Auth;
use crate::agent_key::computer;
use crate::error::AuthError;
use crate::service::unix_now;

impl Auth {
    /// The connected computer that signed `token`. It does not use the assertion up, and the
    /// caller learns nothing from it.
    pub(crate) async fn computer_that_signed(
        &self,
        token: &str,
    ) -> Result<Option<Uuid>, AuthError> {
        let audience = &self.computer_settings()?.audience;
        let Ok(assertion) = computer::verify(token, audience, unix_now()) else {
            return Ok(None);
        };
        Ok(sqlx::query_scalar(
            "SELECT computer_id FROM auth.computer WHERE key_thumbprint = $1 AND ended_at IS NULL",
        )
        .bind(assertion.thumbprint)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// The computer of a session agent; none for anybody else.
    pub(crate) async fn computer_of_agent(&self, agent: Uuid) -> Result<Option<Uuid>, AuthError> {
        Ok(
            sqlx::query_scalar("SELECT computer_id FROM auth.session_agent WHERE user_id = $1")
                .bind(agent)
                .fetch_optional(&self.pool)
                .await?,
        )
    }
}
