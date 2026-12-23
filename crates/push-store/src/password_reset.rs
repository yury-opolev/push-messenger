//! A password reset: the time from which on a sign-in counts, and the push subscriptions that
//! may come from before it.

use chrono::{DateTime, Utc};
use push_domain::{DomainError, DomainResult, UserId, push_subscriptions_reset_until};
use sqlx::PgConnection;

use crate::error::store_error;

/// Keeps the latest reset of `user` and deletes the subscriptions up to it. Returns the time
/// kept. The caller holds the user's lock, which storing a subscription takes too.
pub(crate) async fn record(
    conn: &mut PgConnection,
    user: UserId,
    at: DateTime<Utc>,
) -> DomainResult<DateTime<Utc>> {
    // greatest() skips a NULL, so the first reset is recorded as is.
    let kept: Option<DateTime<Utc>> = sqlx::query_scalar(
        "UPDATE messaging.known_user \
         SET password_reset_at = greatest(password_reset_at, $2) WHERE user_id = $1 \
         RETURNING password_reset_at",
    )
    .bind(user.0)
    .bind(at)
    .fetch_optional(&mut *conn)
    .await
    .map_err(store_error)?;
    let kept = kept.ok_or_else(|| {
        DomainError::Store("foreign key violation: user does not exist".to_owned())
    })?;
    sqlx::query(
        "DELETE FROM messaging.push_subscription s USING messaging.member_device d \
         WHERE d.device_id = s.device_id AND d.user_id = $1 AND s.renewed_at <= $2",
    )
    .bind(user.0)
    .bind(push_subscriptions_reset_until(kept))
    .execute(conn)
    .await
    .map_err(store_error)?;
    Ok(kept)
}

/// Fails when `now` is not clearly later than the last reset of `user`. The caller holds the
/// user's lock.
pub(crate) async fn require_after(
    conn: &mut PgConnection,
    user: UserId,
    now: DateTime<Utc>,
) -> DomainResult<()> {
    let reset_at: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT password_reset_at FROM messaging.known_user WHERE user_id = $1")
            .bind(user.0)
            .fetch_one(conn)
            .await
            .map_err(store_error)?;
    match reset_at {
        Some(reset_at) if now <= push_subscriptions_reset_until(reset_at) => {
            Err(DomainError::DeviceNotKnownYet)
        }
        _ => Ok(()),
    }
}
