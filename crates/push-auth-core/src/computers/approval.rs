//! A typed code connects nothing by itself: the computer waits until the person approves it. A code
//! is bound to no key, so a caller could have talked the person into giving it away.
//!
//! Every read checks the time and the device that made the code, so nothing depends on the sweep.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::ComputerSettings;
use super::changes::{Changed, report, send_notice};
use super::connect::{UsedCode, lock_key};
use super::grants::lock_person;
use super::life::{lock_owner, tell_owner};
use crate::Auth;
use crate::agent_key::computer::Purpose;
use crate::devices::Caller;
use crate::error::AuthError;
use crate::outbox::{ComputerChange, ConnectedBy};

/// How long the person has to approve.
const WAIT_SECONDS: u32 = 600;

/// Whether `auth.computer AS c` of `auth.user_account AS a` waits now. A password reset ends every
/// wait itself ([`stop_waiting`]).
const WAITING: &str = "(coalesce(c.waiting_until > clock_timestamp(), false) \
     AND a.disabled_at IS NULL AND EXISTS (SELECT 1 FROM auth.device w \
     WHERE w.device_id = c.waiting_device_id AND w.revoked_at IS NULL))";

/// Ends a wait, in an `UPDATE` of a computer.
pub(super) const STOP_WAITING: &str =
    "waiting_until = NULL, waiting_name = NULL, waiting_device_id = NULL";

/// What a program learns that waits for the approval of its computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Connection {
    Waiting,
    Connected(Uuid),
    /// Declined, too late, or never there: a stranger does not learn which.
    Over,
}

/// The wait of a computer, as its owner sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Approval {
    /// The name that it would get.
    pub name: String,
    pub expires_at: DateTime<Utc>,
}

impl ComputerSettings {
    /// [`WAITING`], or never while typed codes are off.
    pub(super) fn waiting(&self) -> &'static str {
        if self.typed_codes { WAITING } else { "false" }
    }
}

/// Ends the waits of a person whose account the caller has locked. Each stays as one that is too
/// late, so that its program does not take an earlier connection for the approval.
pub(crate) async fn stop_waiting(
    connection: &mut PgConnection,
    owner: Uuid,
) -> Result<(), AuthError> {
    sqlx::query(
        "UPDATE auth.computer SET waiting_until = clock_timestamp() \
         WHERE owner_user_id = $1 AND waiting_until > clock_timestamp()",
    )
    .bind(owner)
    .execute(connection)
    .await?;
    Ok(())
}

/// Ends the waits for a key that `owner` has connected now, of everybody else. The key is locked.
pub(super) async fn stop_others(
    connection: &mut PgConnection,
    key: &str,
    owner: Uuid,
) -> Result<(), AuthError> {
    sqlx::query(&format!(
        "UPDATE auth.computer SET {STOP_WAITING} WHERE key_thumbprint = $1 \
         AND owner_user_id <> $2 AND waiting_until IS NOT NULL"
    ))
    .bind(key)
    .bind(owner)
    .execute(connection)
    .await?;
    Ok(())
}

/// Lets the computer with `key` wait for the approval of the person whose code was used. What is
/// connected or ended stays as it is.
pub(super) async fn store_waiting(
    connection: &mut PgConnection,
    key: &str,
    used: &UsedCode,
) -> Result<Uuid, AuthError> {
    let is_taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth.computer \
         WHERE key_thumbprint = $1 AND owner_user_id <> $2 AND ended_at IS NULL)",
    )
    .bind(key)
    .bind(used.owner)
    .fetch_one(&mut *connection)
    .await?;
    if is_taken {
        return Err(AuthError::IdentityInUse);
    }
    Ok(sqlx::query_scalar(
        "INSERT INTO auth.computer (computer_id, owner_user_id, name, key_thumbprint, ended_at, \
         ended_reason, was_connected, waiting_until, waiting_name, waiting_device_id) \
         VALUES ($1, $2, $3, $4, now(), 'disconnected', false, \
         clock_timestamp() + make_interval(secs => $5), $3, $6) \
         ON CONFLICT ON CONSTRAINT computer_owner_key DO UPDATE \
         SET waiting_until = EXCLUDED.waiting_until, waiting_name = EXCLUDED.waiting_name, \
         waiting_device_id = EXCLUDED.waiting_device_id RETURNING computer_id",
    )
    .bind(Uuid::now_v7())
    .bind(used.owner)
    .bind(&used.name)
    .bind(key)
    .bind(f64::from(WAIT_SECONDS))
    .bind(used.device)
    .fetch_one(connection)
    .await?)
}

impl Auth {
    /// The person approves the computer whose key has this thumbprint. Not found when it does not
    /// wait any more, or when its key is another one than the person saw.
    pub(crate) async fn approve_computer(
        &self,
        owner: Caller,
        computer: Uuid,
        key: &str,
    ) -> Result<(), AuthError> {
        let waiting = self.computer_settings()?.waiting();
        let mut tx = self.pool.begin().await?;
        lock_key(&mut tx, key).await?;
        lock_person(&mut tx, owner.user_id).await?;
        let approved: Option<(String, bool)> = sqlx::query_as(&format!(
            "UPDATE auth.computer c SET name = c.waiting_name, connected_by = 'code', \
             is_new = c.is_new OR c.ended_at IS NOT NULL, was_connected = true, \
             last_used_at = now(), ended_at = NULL, ended_reason = NULL, {STOP_WAITING} \
             FROM auth.user_account a, (SELECT ended_at FROM auth.computer \
             WHERE computer_id = $1) before \
             WHERE c.computer_id = $1 AND c.owner_user_id = $2 AND c.key_thumbprint = $3 \
             AND a.user_id = c.owner_user_id AND {waiting} \
             RETURNING c.name, before.ended_at IS NOT NULL"
        ))
        .bind(computer)
        .bind(owner.user_id)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?;
        let (name, is_new) = approved.ok_or(AuthError::NotFound)?;
        stop_others(&mut tx, key, owner.user_id).await?;
        let changed = Changed {
            computer,
            owner: owner.user_id,
            key,
            name: &name,
        };
        let by = ConnectedBy::Code;
        report(&mut tx, &changed, ComputerChange::Connected { by, is_new }).await?;
        if is_new {
            send_notice(&mut tx, (owner.user_id, &name), by).await?;
        }
        tx.commit().await?;
        tracing::info!(
            target: "security", event = "auth.computer.approved", computer_id = %computer,
            owner_user_id = %owner.user_id, "a computer was approved"
        );
        super::connect::log_connected(computer, owner.user_id, by);
        Ok(())
    }

    /// The person declines a computer that waits and is not connected. `false` when it is none.
    pub(super) async fn decline_computer(
        &self,
        owner: Caller,
        computer: Uuid,
    ) -> Result<bool, AuthError> {
        let waiting = self.computer_settings()?.waiting();
        let mut tx = self.pool.begin().await?;
        lock_owner(&mut tx, owner.user_id).await?;
        let declined = sqlx::query(&format!(
            "UPDATE auth.computer c SET {STOP_WAITING} FROM auth.user_account a \
             WHERE c.computer_id = $1 AND c.owner_user_id = $2 AND a.user_id = c.owner_user_id \
             AND c.ended_at IS NOT NULL AND {waiting}"
        ))
        .bind(computer)
        .bind(owner.user_id)
        .execute(&mut *tx)
        .await?;
        if declined.rows_affected() == 0 {
            return Ok(false);
        }
        tell_owner(&mut tx, owner.user_id).await?;
        tx.commit().await?;
        tracing::info!(
            target: "security", event = "auth.computer.declined", computer_id = %computer,
            owner_user_id = %owner.user_id, "a computer was declined"
        );
        Ok(true)
    }

    /// How the computer that signed `token` stands. An unknown key gets the same answer as one
    /// that was declined. A connected computer whose new request was not approved gets it too.
    pub(crate) async fn connection_of(&self, token: &str) -> Result<Connection, AuthError> {
        let settings = self.computer_settings()?;
        let assertion = self.use_computer_assertion(token, &Purpose::Status).await?;
        let waiting = settings.waiting();
        let rows = sqlx::query(&format!(
            "SELECT c.computer_id, {waiting}, c.waiting_until IS NULL AND c.ended_at IS NULL \
             AND a.disabled_at IS NULL \
             AND c.last_used_at > now() - make_interval(days => $2) \
             FROM auth.computer c JOIN auth.user_account a ON a.user_id = c.owner_user_id \
             WHERE c.key_thumbprint = $1"
        ))
        .bind(&assertion.thumbprint)
        .bind(i32::from(settings.unused_days))
        .fetch_all(&self.pool)
        .await?;
        if rows.iter().any(|row| row.get(1)) {
            return Ok(Connection::Waiting);
        }
        let connected = rows.iter().find(|row| row.get(2));
        Ok(connected.map_or(Connection::Over, |row| Connection::Connected(row.get(0))))
    }

    /// Removes what is left of the computers that nobody approved in time. A connected computer
    /// keeps its old request for an hour, so that its program learns that it is over.
    pub(crate) async fn remove_unapproved(&self) -> Result<(), AuthError> {
        let waiting = self.computer_settings()?.waiting();
        sqlx::query(&format!(
            "DELETE FROM auth.computer c USING auth.user_account a \
             WHERE a.user_id = c.owner_user_id AND NOT c.was_connected AND NOT {waiting}"
        ))
        .execute(&self.pool)
        .await?;
        sqlx::query(&format!(
            "UPDATE auth.computer SET {STOP_WAITING} \
             WHERE waiting_until <= clock_timestamp() - interval '1 hour'"
        ))
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
