//! Deleting an agent, in one place for the three who may: its owner, an admin and the
//! operator. The owner's route and the staff's `delete_enrolled_agent` run the same
//! function in their own transaction; each takes the locks in the same order (the owner's
//! account row, the agent's row, then its devices) before it calls it.

use sqlx::PgConnection;
use uuid::Uuid;

use crate::agents::HUMAN_ACCOUNT;
use crate::computers::sessions::tell_of_session;
use crate::devices::revoke_devices;
use crate::error::AuthError;
use crate::outbox::{self, Event};
use crate::rules::Invalid;
use crate::service::Auth;

/// An external identity moved into `auth.released_identity` by [`release_identities`].
pub(crate) struct Released {
    provider: String,
    issuer: String,
    subject: String,
    client_app_id: Option<Uuid>,
}

/// Moves every external identity of `agent` into `auth.released_identity` (spec R1-R3),
/// whatever its provider, so the identity can be enrolled again; the account keeps its
/// history. Call inside the transaction that disables the account; it returns the
/// released rows and the caller logs them after commit.
async fn release_identities(
    connection: &mut PgConnection,
    agent: Uuid,
) -> Result<Vec<Released>, AuthError> {
    let released: Vec<(String, String, String, Option<Uuid>)> = sqlx::query_as(
        "WITH gone AS (DELETE FROM auth.external_identity WHERE user_id = $1 \
         RETURNING identity_id, provider, issuer, subject, user_id, created_at), \
         kept AS (INSERT INTO auth.released_identity \
         (identity_id, provider, issuer, subject, user_id, created_at) \
         SELECT identity_id, provider, issuer, subject, user_id, created_at FROM gone \
         RETURNING provider, issuer, subject, user_id) \
         SELECT k.provider, k.issuer, k.subject, e.client_app_id FROM kept k \
         LEFT JOIN auth.agent_enrollment e USING (user_id) ORDER BY k.provider, k.issuer, k.subject",
    )
    .bind(agent)
    .fetch_all(connection)
    .await?;
    Ok(released
        .into_iter()
        .map(|(provider, issuer, subject, client_app_id)| Released {
            provider,
            issuer,
            subject,
            client_app_id,
        })
        .collect())
}

/// Locks the row of `agent`, an enabled agent of `owner`, and says whether it is enrolled.
/// `AgentNotFound` if it is not one, or is deleted. The owner's row must be locked first.
pub(crate) async fn lock_owned_agent(
    connection: &mut PgConnection,
    agent: Uuid,
    owner: Uuid,
) -> Result<bool, AuthError> {
    let found: Option<bool> = sqlx::query_scalar(
        "SELECT email_verified_at IS NOT NULL FROM auth.user_account \
         WHERE user_id = $1 AND owner_user_id = $2 AND kind = 'agent' \
         AND disabled_at IS NULL FOR UPDATE",
    )
    .bind(agent)
    .bind(owner)
    .fetch_optional(connection)
    .await?;
    found.ok_or(AuthError::AgentNotFound)
}

/// Deletes `agent`, whose row (and its owner's before it) the caller has locked. An
/// enrolled agent is disabled: `user.deleted` is written, its devices are revoked and its
/// identities are released, so peers see a tombstone. A waiting agent has no history and
/// its row goes. The caller commits and then logs the returned identities with
/// [`log_released`].
pub(crate) async fn remove_agent(
    connection: &mut PgConnection,
    agent: Uuid,
    is_enrolled: bool,
) -> Result<Vec<Released>, AuthError> {
    if !is_enrolled {
        sqlx::query("DELETE FROM auth.user_account WHERE user_id = $1")
            .bind(agent)
            .execute(connection)
            .await?;
        return Ok(Vec::new());
    }
    sqlx::query("UPDATE auth.user_account SET disabled_at = now() WHERE user_id = $1")
        .bind(agent)
        .execute(&mut *connection)
        .await?;
    // Peers keep seeing it, as a tombstone; message-svc flags their chats.
    outbox::write(connection, &Event::UserDeleted { user_id: agent }).await?;
    let devices: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT user_id, device_id FROM auth.device WHERE user_id = $1 \
         AND revoked_at IS NULL ORDER BY device_id FOR UPDATE",
    )
    .bind(agent)
    .fetch_all(&mut *connection)
    .await?;
    revoke_devices(connection, &devices).await?;
    release_identities(connection, agent).await
}

/// Logs the identities [`remove_agent`] released, after the commit.
pub(crate) fn log_released(agent: Uuid, owner: Uuid, released: Vec<Released>) {
    for row in released {
        tracing::info!(
            target: "security", event = "auth.agent.identity_released", user_id = %agent,
            owner_user_id = %owner, provider = %row.provider, issuer = %row.issuer,
            subject = %row.subject, client_app_id = ?row.client_app_id,
            "a deleted agent's identity was released"
        );
    }
}

/// Whether `user_id` is still an enabled, verified human admin. A plain read inside the
/// caller's transaction, after its locks: it takes no lock, so it adds no lock order.
async fn is_admin_now(connection: &mut PgConnection, user_id: Uuid) -> Result<bool, AuthError> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM auth.user_account a WHERE a.user_id = $1 \
         AND {HUMAN_ACCOUNT} AND a.disabled_at IS NULL AND a.email_verified_at IS NOT NULL \
         AND a.is_admin)"
    ))
    .bind(user_id)
    .fetch_one(connection)
    .await?)
}

impl Auth {
    /// Deletes the enrolled, enabled agent `agent` for an admin or the operator, whether its
    /// owner is enabled or not, and answers the owner. Unknown id: `UserNotFound`; a person
    /// or an app account: `Invalid`; a waiting or deleted agent: `AgentNotFound`.
    ///
    /// The owner is read first, then locked, then the agent is locked and checked again, so
    /// this takes the locks in the order of the owner's own delete: a second delete, or the
    /// owner's, waits and then finds the agent gone. A delete cannot be undone, so for an
    /// `admin` the flag and `disabled_at` are read again after the locks; one who is no
    /// longer an active admin gets `NotFound` and nothing changes. The operator passes none.
    pub(crate) async fn delete_enrolled_agent(
        &self,
        agent: Uuid,
        admin: Option<Uuid>,
    ) -> Result<Uuid, AuthError> {
        let mut tx = self.pool.begin().await?;
        let row: Option<(bool, Option<Uuid>)> = sqlx::query_as(
            "SELECT kind = 'agent', owner_user_id FROM auth.user_account WHERE user_id = $1",
        )
        .bind(agent)
        .fetch_optional(&mut *tx)
        .await?;
        let (is_agent, owner) = row.ok_or(AuthError::UserNotFound)?;
        if !is_agent {
            return Err(AuthError::Invalid(Invalid {
                field: "user_id",
                reason: "only an agent can be deleted this way",
            }));
        }
        let owner = owner.ok_or(AuthError::AgentNotFound)?;
        sqlx::query("SELECT 1 FROM auth.user_account WHERE user_id = $1 FOR UPDATE")
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        if !lock_owned_agent(&mut tx, agent, owner).await? {
            return Err(AuthError::AgentNotFound);
        }
        if let Some(admin) = admin
            && !is_admin_now(&mut tx, admin).await?
        {
            return Err(AuthError::NotFound);
        }
        let released = remove_agent(&mut tx, agent, true).await?;
        tell_of_session(&mut tx, (agent, owner)).await?;
        tx.commit().await?;
        log_released(agent, owner, released);
        Ok(owner)
    }
}
