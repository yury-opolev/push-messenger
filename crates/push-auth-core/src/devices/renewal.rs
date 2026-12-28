//! `POST /v1/auth/refresh`: rotation, the repeat of a request whose answer was lost, and
//! the detection of a token that was copied (docs/token-renewal.md).

use std::time::Duration;

use rand::RngCore;
use serde::Deserialize;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::sessions::set_session;
use super::{REFRESH_GRACE, Tokens, revoke_devices, revoke_refresh_tokens, unix_now};
use crate::Auth;
use crate::browser_sessions::{MAX_LONGEST_HOURS, SessionKind, SessionTimes};
use crate::error::AuthError;
use crate::tokens::{ACCESS_TOKEN_TTL, derived_refresh_token, refresh_hash};

/// How long the same renewal may be repeated with its request id, while the token it gave
/// has not been used. In a cookie session it may be repeated until the session ends.
pub const REFRESH_REPEAT_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// What a client sends.
#[derive(Deserialize)]
pub(crate) struct RefreshBody {
    pub refresh_token: String,
    /// The same for each repeat of a request, and another one for each token.
    pub request_id: Option<Uuid>,
}

/// The device behind a refresh token, its row locked.
struct Session {
    user_id: Uuid,
    device_id: Uuid,
    times: SessionTimes,
    /// A password session while only Entra ID is allowed.
    is_password_session: bool,
}

/// A refresh token that a client presents.
struct Presented<'a> {
    token: &'a str,
    hash: [u8; 32],
    request_id: Option<Uuid>,
    /// How it came: in JSON or in a cookie.
    kind: SessionKind,
}

/// What rotated a token.
struct Rotation {
    successor: Vec<u8>,
    /// Within [`REFRESH_GRACE`].
    in_grace: bool,
    /// The request id and the salt, while the request may be repeated.
    request: Option<(Uuid, Vec<u8>)>,
}

impl Auth {
    /// [`Auth::renew`] for a client that sends no request id.
    pub async fn refresh(&self, refresh_token: &str) -> Result<Tokens, AuthError> {
        self.renew(refresh_token, None).await
    }

    /// `POST /v1/auth/refresh`: exchanges a refresh token for new tokens and retires it
    /// (rotation). Presenting a retired token again means it was copied: every refresh
    /// token of that device is revoked and the device must sign in again.
    ///
    /// There are two exceptions, for a client whose answer was lost. Both end as soon as
    /// the token that the rotation gave is used:
    ///
    /// - The same request again, known by its `request_id`, within [`REFRESH_REPEAT_WINDOW`]
    ///   gets the same refresh token. Nothing is rotated or cut off.
    ///   In a cookie session this holds until the session ends: a phone may close the page
    ///   before the new cookie came, and the person opens it again days later.
    /// - Any other request within [`REFRESH_GRACE`] gets a new pair, and the pair issued
    ///   before is cut off: its refresh token counts as retired, with no grace window of its
    ///   own, so only one branch lives. The window is not extended by such a retry, and the
    ///   request that rotated the token cannot be repeated any more.
    ///
    /// A thief gains nothing from the first exception. Who can repeat a request has seen the
    /// token and could have used it. When the thief and the owner both hold the successor,
    /// the second of them to use it comes with another request id, or after the successor's
    /// own successor was used: both are reuse as above, or are cut off by the grace rule.
    ///
    /// The device row is locked first, then the presented token's row and its successor's,
    /// so every change to a device's tokens is serialised, and a revocation cannot miss a
    /// token a concurrent refresh issues.
    pub async fn renew(
        &self,
        refresh_token: &str,
        request_id: Option<Uuid>,
    ) -> Result<Tokens, AuthError> {
        self.renew_as(SessionKind::Ordinary, refresh_token, request_id)
            .await
    }

    /// [`Auth::renew`] for a token that came the way of `kind`. The token of the other kind is
    /// refused as an unknown one is: that is no reuse and revokes nothing. A renewal moves
    /// the end of a cookie session.
    pub(crate) async fn renew_as(
        &self,
        kind: SessionKind,
        refresh_token: &str,
        request_id: Option<Uuid>,
    ) -> Result<Tokens, AuthError> {
        let presented = Presented {
            token: refresh_token,
            hash: refresh_hash(refresh_token),
            request_id,
            kind,
        };
        let mut tx = self.pool.begin().await?;
        let session = self.lock_session(&mut tx, &presented).await?;
        // Entra ID only: password sessions ended with the switch (spec D16). The sweep
        // may not have reached this device (it skips rows that are locked, as this one is
        // now), so it is revoked here, with `device.revoked` to close its connections.
        if session.is_password_session && !self.password_enabled() {
            revoke_devices(&mut tx, &[(session.user_id, session.device_id)]).await?;
            tx.commit().await?;
            return Err(AuthError::Unauthorized);
        }
        let tokens = match rotation(&mut tx, &presented, session.device_id).await? {
            None => Some(self.rotate(&mut tx, &session, &presented).await?),
            Some(rotation) => {
                self.rotated_before(&mut tx, &session, &presented, &rotation)
                    .await?
            }
        };
        if tokens.is_none() {
            tracing::warn!(
                target: "security",
                event = "auth.refresh.reuse",
                user_id = %session.user_id,
                device_id = %session.device_id,
                "a retired refresh token was used again; revoking the device's tokens"
            );
            revoke_refresh_tokens(&mut tx, session.device_id).await?;
        }
        tx.commit().await?;
        tokens.ok_or(AuthError::Unauthorized)
    }

    /// The device of the presented token: active, of an enabled account, of the right kind,
    /// its session not over. A cookie session has the times it gets by this renewal.
    async fn lock_session(
        &self,
        tx: &mut PgConnection,
        presented: &Presented<'_>,
    ) -> Result<Session, AuthError> {
        let identity: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT d.device_id, d.user_id FROM auth.refresh_token r \
                           JOIN auth.device d USING (device_id) WHERE r.token_hash = $1",
        )
        .bind(presented.hash.as_slice())
        .fetch_optional(&mut *tx)
        .await?;
        let (device_id, account_id) = identity.ok_or(AuthError::Unauthorized)?;
        self.lock_enabled_account(&mut *tx, account_id).await?;
        let device = sqlx::query(
            "SELECT device.user_id, device.session_expires_at, account.password_hash IS NOT NULL, \
             device.cookie_signed_in_at FROM auth.device AS device JOIN auth.user_account AS account USING (user_id) \
             WHERE device.device_id = $1 AND device.revoked_at IS NULL FOR UPDATE OF device",
        )
        .bind(device_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AuthError::Unauthorized)?;
        let times = SessionTimes {
            ends_at: device.get(1),
            cookie_signed_in_at: device.get(3),
        };
        if times.kind() != presented.kind {
            return Err(AuthError::Unauthorized);
        }
        // An Entra-backed device past its maximum age signs in with Entra ID again; the
        // device and its tokens stay as they are (spec D8).
        if times.ends_at.is_some_and(|end| end <= unix_now()) {
            return Err(AuthError::SessionExpired);
        }
        Ok(Session {
            user_id: device.get(0),
            device_id,
            times: self.renewed_session(times)?,
            is_password_session: device.get(2),
        })
    }

    /// `next` as the refresh token of a renewed session. The new end of a cookie session is
    /// stored.
    async fn issue_renewed(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        next: String,
    ) -> Result<Tokens, AuthError> {
        if session.times.kind() == SessionKind::Cookie {
            set_session(&mut *tx, session.device_id, session.times).await?;
        }
        let holder = (session.user_id, session.device_id);
        self.issue_as(tx, holder, session.times, next).await
    }

    /// The first use: a new pair, and what a repeat of this request needs.
    async fn rotate(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        presented: &Presented<'_>,
    ) -> Result<Tokens, AuthError> {
        let salt = presented.request_id.map(|_| {
            let mut salt = [0u8; 32];
            rand::rng().fill_bytes(&mut salt);
            salt
        });
        let next = match (presented.request_id, &salt) {
            (Some(id), Some(salt)) => derived_refresh_token(presented.token, id, salt),
            _ => crate::tokens::new_refresh_token(),
        };
        let tokens = self.issue_renewed(&mut *tx, session, next).await?;
        // The browser may still hold the old token when the answer is lost. So in a cookie
        // session the token stays known as long as its successor. Null changes nothing.
        let known_for = match presented.kind {
            SessionKind::Ordinary => None,
            SessionKind::Cookie => Some(tokens.refresh_expires_in_s as f64),
        };
        sqlx::query(
            "UPDATE auth.refresh_token SET rotated_to = $2, rotated_at = statement_timestamp(), \
             rotation_request_id = $3, rotation_salt = $4, \
             expires_at = greatest(expires_at, now() + make_interval(secs => $5)) \
             WHERE token_hash = $1",
        )
        .bind(presented.hash.as_slice())
        .bind(refresh_hash(&tokens.refresh_token).as_slice())
        .bind(presented.request_id)
        .bind(salt.as_ref().map(<[u8; 32]>::as_slice))
        .bind(known_for)
        .execute(&mut *tx)
        .await?;
        // The presented token is used now, so the request that gave it cannot be repeated.
        sqlx::query(
            "UPDATE auth.refresh_token SET rotation_request_id = NULL, rotation_salt = NULL \
             WHERE device_id = $1 AND rotated_to = $2",
        )
        .bind(session.device_id)
        .bind(presented.hash.as_slice())
        .execute(&mut *tx)
        .await?;
        Ok(tokens)
    }

    /// A token that was rotated already; `None` when presenting it is reuse.
    async fn rotated_before(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        presented: &Presented<'_>,
        rotation: &Rotation,
    ) -> Result<Option<Tokens>, AuthError> {
        let Some(seconds_left) = live_seconds(&mut *tx, &rotation.successor).await? else {
            return Ok(None);
        };
        if let Some(successor) = repeated(presented, rotation) {
            return self
                .answer_again(&mut *tx, session, successor, seconds_left)
                .await
                .map(Some);
        }
        if !rotation.in_grace {
            return Ok(None);
        }
        let next = crate::tokens::new_refresh_token();
        let tokens = self.issue_renewed(&mut *tx, session, next).await?;
        let new_hash = refresh_hash(&tokens.refresh_token);
        sqlx::query(
            "UPDATE auth.refresh_token SET rotated_to = $2, rotated_at = NULL \
             WHERE token_hash = $1",
        )
        .bind(&rotation.successor)
        .bind(new_hash.as_slice())
        .execute(&mut *tx)
        .await?;
        // The salt belongs to the successor that is cut off now.
        sqlx::query(
            "UPDATE auth.refresh_token SET rotated_to = $2, rotation_request_id = NULL, \
             rotation_salt = NULL WHERE token_hash = $1",
        )
        .bind(presented.hash.as_slice())
        .bind(new_hash.as_slice())
        .execute(&mut *tx)
        .await?;
        Ok(Some(tokens))
    }

    /// The answer to a repeated request: the refresh token that it gave, and a fresh access
    /// token.
    async fn answer_again(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        refresh_token: String,
        refresh_expires_in_s: i64,
    ) -> Result<Tokens, AuthError> {
        let (user_id, device_id) = (session.user_id, session.device_id);
        sqlx::query("UPDATE auth.device SET last_seen_at = now() WHERE device_id = $1")
            .bind(device_id)
            .execute(tx)
            .await?;
        tracing::info!(
            target: "security",
            event = "auth.refresh",
            %user_id,
            %device_id,
            repeated = true,
            "a renewal was repeated"
        );
        let (access_token, _) = self.tokens().issue(user_id, device_id, unix_now());
        Ok(Tokens {
            user_id,
            device_id,
            access_token,
            access_expires_in_s: ACCESS_TOKEN_TTL.as_secs() as i64,
            refresh_token,
            refresh_expires_in_s,
        })
    }
}

/// What rotated the presented token, if anything did. Read under the device lock: what the
/// first look saw may have changed. The clock is the statement's, not the transaction's: the
/// lock wait must not stretch a window.
async fn rotation(
    tx: &mut PgConnection,
    presented: &Presented<'_>,
    device_id: Uuid,
) -> Result<Option<Rotation>, AuthError> {
    let repeat_window = match presented.kind {
        SessionKind::Ordinary => REFRESH_REPEAT_WINDOW,
        // No session lives longer, so its own end is the limit.
        SessionKind::Cookie => Duration::from_secs(u64::from(MAX_LONGEST_HOURS) * 3600),
    };
    let row = sqlx::query(
        "SELECT rotated_to, \
         COALESCE(rotated_at > statement_timestamp() - make_interval(secs => $3), false), \
         COALESCE(rotated_at > statement_timestamp() - make_interval(secs => $4), false), \
         rotation_request_id, rotation_salt \
         FROM auth.refresh_token WHERE token_hash = $1 AND device_id = $2 \
         AND revoked_at IS NULL AND expires_at > statement_timestamp() FOR UPDATE",
    )
    .bind(presented.hash.as_slice())
    .bind(device_id)
    .bind(REFRESH_GRACE.as_secs() as f64)
    .bind(repeat_window.as_secs() as f64)
    .fetch_optional(tx)
    .await?
    .ok_or(AuthError::Unauthorized)?;
    let request = row.get::<Option<Uuid>, _>(3).zip(row.get(4));
    Ok(row.get::<Option<Vec<u8>>, _>(0).map(|successor| Rotation {
        successor,
        in_grace: row.get(1),
        request: request.filter(|_| row.get(2)),
    }))
}

/// How long the token with `hash` still lives; `None` when it was used, cut off, revoked or
/// is too old.
async fn live_seconds(tx: &mut PgConnection, hash: &[u8]) -> Result<Option<i64>, AuthError> {
    let seconds = sqlx::query_scalar(
        "SELECT floor(extract(epoch FROM expires_at - statement_timestamp()))::bigint \
         FROM auth.refresh_token WHERE token_hash = $1 AND rotated_to IS NULL \
         AND revoked_at IS NULL AND expires_at > statement_timestamp() FOR UPDATE",
    )
    .bind(hash)
    .fetch_optional(tx)
    .await?;
    Ok(seconds)
}

/// The refresh token that the same request got before; `None` when it is another request.
fn repeated(presented: &Presented<'_>, rotation: &Rotation) -> Option<String> {
    let (id, salt) = rotation.request.as_ref()?;
    if presented.request_id != Some(*id) {
        return None;
    }
    let successor = derived_refresh_token(presented.token, *id, salt);
    (refresh_hash(&successor).as_slice() == rotation.successor).then_some(successor)
}
