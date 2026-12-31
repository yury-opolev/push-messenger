//! The session of one device: how a sign-in starts it, the registration of a new device, and
//! the sign-out by a session cookie (docs/browser-sessions.md).

use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::{Caller, MAX_ACTIVE_DEVICES, Tokens, revoke_devices, revoke_refresh_tokens};
use crate::Auth;
use crate::agents::HUMAN_ACCOUNT;
use crate::browser_sessions::{SessionKind, SessionTimes, not_for_agents};
use crate::error::AuthError;
use crate::tokens::{new_refresh_token, refresh_hash};

/// A device to register.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NewDevice<'a> {
    pub registration_id: Uuid,
    pub name: &'a str,
    pub platform: &'a str,
    pub kind: SessionKind,
}

impl Auth {
    /// Starts the session of a sign-in on a device: its times are set, its earlier refresh
    /// tokens are revoked and new tokens are given. The caller holds the locks of the account
    /// and the device row. A sign-in that asks for no cookie makes the device an ordinary one
    /// again. Every cookie session starts here, so here an agent is refused one.
    pub(crate) async fn start_session(
        &self,
        connection: &mut PgConnection,
        holder: (Uuid, Uuid),
        times: SessionTimes,
    ) -> Result<Tokens, AuthError> {
        if times.kind() == SessionKind::Cookie {
            check_person(&mut *connection, holder.0).await?;
        }
        set_session(&mut *connection, holder.1, times).await?;
        record_sign_in(&mut *connection, holder.0).await?;
        revoke_refresh_tokens(&mut *connection, holder.1).await?;
        self.issue_as(connection, holder, times, new_refresh_token())
            .await
    }

    /// `DELETE /v1/auth/session`: revokes the device of a cookie session by its refresh token,
    /// as [`Auth::revoke_device`] does. A token that was rotated still counts, since the
    /// browser may have lost the answer. `None` when the token ends nothing: unknown,
    /// revoked, too old, or not of a cookie session.
    pub(crate) async fn revoke_cookie_device(
        &self,
        refresh_token: &str,
    ) -> Result<Option<Caller>, AuthError> {
        let hash = refresh_hash(refresh_token);
        let mut tx = self.pool.begin().await?;
        let device: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT user_id, device_id FROM auth.device WHERE device_id = \
             (SELECT device_id FROM auth.refresh_token WHERE token_hash = $1) \
             AND revoked_at IS NULL AND cookie_signed_in_at IS NOT NULL FOR UPDATE",
        )
        .bind(hash.as_slice())
        .fetch_optional(&mut *tx)
        .await?;
        let Some((user_id, device_id)) = device else {
            return Ok(None);
        };
        // Read under the device lock: a sign-in may have replaced the token meanwhile.
        let is_live: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM auth.refresh_token WHERE token_hash = $1 \
             AND revoked_at IS NULL AND expires_at > statement_timestamp())",
        )
        .bind(hash.as_slice())
        .fetch_one(&mut *tx)
        .await?;
        if !is_live {
            return Ok(None);
        }
        revoke_devices(&mut tx, &[(user_id, device_id)]).await?;
        tx.commit().await?;
        Ok(Some(Caller { user_id, device_id }))
    }
}

/// The device that an earlier attempt of this registration made, its row locked.
pub(super) async fn registered_before(
    connection: &mut PgConnection,
    user_id: Uuid,
    device: &NewDevice<'_>,
) -> Result<Option<Uuid>, AuthError> {
    let earlier = sqlx::query(
        "SELECT device_id, revoked_at IS NULL, platform FROM auth.device \
         WHERE user_id = $1 AND registration_id = $2 FOR UPDATE",
    )
    .bind(user_id)
    .bind(device.registration_id)
    .fetch_optional(connection)
    .await?;
    let Some(earlier) = earlier else {
        return Ok(None);
    };
    if !earlier.get::<bool, _>(1) {
        return Err(AuthError::DeviceNotFound);
    }
    device.kind.check_platform(earlier.get(2))?;
    Ok(Some(earlier.get(0)))
}

/// A new device of an account whose row the caller has locked. Its session is not set yet.
pub(super) async fn insert_device(
    connection: &mut PgConnection,
    user_id: Uuid,
    device: &NewDevice<'_>,
) -> Result<Uuid, AuthError> {
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth.device WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(user_id)
    .fetch_one(&mut *connection)
    .await?;
    if active >= MAX_ACTIVE_DEVICES {
        return Err(AuthError::TooManyDevices);
    }
    let device_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth.device (device_id, user_id, name, platform, registration_id) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(device_id)
    .bind(user_id)
    .bind(device.name)
    .bind(device.platform)
    .bind(device.registration_id)
    .execute(connection)
    .await?;
    Ok(device_id)
}

/// Remembers when a person signed in. A refresh starts no session, so it does not count.
async fn record_sign_in(connection: &mut PgConnection, user_id: Uuid) -> Result<(), AuthError> {
    sqlx::query(
        "UPDATE auth.user_account SET signed_in_at = now() WHERE user_id = $1 AND kind = 'user'",
    )
    .bind(user_id)
    .execute(connection)
    .await?;
    Ok(())
}

async fn check_person(connection: &mut PgConnection, user_id: Uuid) -> Result<(), AuthError> {
    let is_person: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM auth.user_account a WHERE a.user_id = $1 \
         AND {HUMAN_ACCOUNT})"
    ))
    .bind(user_id)
    .fetch_one(connection)
    .await?;
    if is_person {
        Ok(())
    } else {
        Err(not_for_agents())
    }
}

/// Locks an account that still has this password. A reset that finished since the password
/// was checked has signed every device out, and no sign-in with the old one may follow it.
pub(super) async fn lock_password(
    connection: &mut PgConnection,
    user_id: Uuid,
    password_hash: &str,
) -> Result<(), AuthError> {
    sqlx::query(
        "SELECT 1 FROM auth.user_account WHERE user_id = $1 AND password_hash = $2 FOR UPDATE",
    )
    .bind(user_id)
    .bind(password_hash)
    .fetch_optional(connection)
    .await?
    .map(|_| ())
    .ok_or(AuthError::InvalidCredentials)
}

/// Locks an active device of the account and returns its platform.
pub(crate) async fn lock_active_device(
    connection: &mut PgConnection,
    (user_id, device_id): (Uuid, Uuid),
) -> Result<String, AuthError> {
    sqlx::query_scalar(
        "SELECT platform FROM auth.device WHERE device_id = $1 AND user_id = $2 \
         AND revoked_at IS NULL FOR UPDATE",
    )
    .bind(device_id)
    .bind(user_id)
    .fetch_optional(connection)
    .await?
    .ok_or(AuthError::DeviceNotFound)
}

/// Only a device that is signed in now may make a code. The caller holds the lock of the account.
pub(crate) async fn check_signed_in(
    connection: &mut PgConnection,
    device: Uuid,
) -> Result<(), AuthError> {
    let is_signed_in: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth.refresh_token \
         WHERE device_id = $1 AND revoked_at IS NULL)",
    )
    .bind(device)
    .fetch_one(connection)
    .await?;
    if is_signed_in {
        Ok(())
    } else {
        Err(AuthError::Unauthorized)
    }
}

/// Stores when the session of a device ends, and whether it is a cookie session.
pub(super) async fn set_session(
    connection: &mut PgConnection,
    device_id: Uuid,
    times: SessionTimes,
) -> Result<(), AuthError> {
    sqlx::query(
        "UPDATE auth.device SET session_expires_at = $2, cookie_signed_in_at = $3 \
         WHERE device_id = $1",
    )
    .bind(device_id)
    .bind(times.ends_at)
    .bind(times.cookie_signed_in_at)
    .execute(connection)
    .await?;
    Ok(())
}
