//! Push subscriptions in PostgreSQL (migrations 0036 and 0049).
//!
//! Every read joins `member_device`, so it finds only devices that are not revoked, and takes
//! the user from there. The values of a row are secrets: they are bound as parameters, which no
//! error and no log line repeats.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::{
    DeviceId, DomainError, DomainResult, PASSWORD_RESET_MARGIN, PushKind, PushKinds,
    PushSubscription, PushSubscriptionStore, PushTarget, SessionKinds, Store, Tx, UserId, WhoKey,
    push_subscriptions_expire_before,
};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::error::store_error;
use crate::locks;
use crate::password_reset;
use crate::store::PgStore;

/// The live subscriptions of the user `$1` renewed after `$2`, and more than `$3` after the last
/// password reset. A reset and a revocation delete the row, but an older version of the service
/// that runs beside this one does not know the table and leaves it.
const LIVE: &str = "SELECT s.device_id, d.user_id, s.endpoint, s.p256dh, s.auth, s.who_key, \
     s.calls, s.missed_calls, s.messages, s.session_questions, s.session_finished, \
     s.session_messages, coalesce(s.knows_session_kinds, false) AS knows_session_kinds \
     FROM messaging.push_subscription s JOIN messaging.member_device d USING (device_id) \
     JOIN messaging.known_user u USING (user_id) \
     WHERE d.user_id = $1 AND d.revoked_at IS NULL AND s.renewed_at > $2 \
     AND (u.password_reset_at IS NULL OR s.renewed_at > u.password_reset_at + $3)";

fn who_key(bytes: Vec<u8>) -> DomainResult<WhoKey> {
    let key = bytes.try_into();
    key.map(WhoKey)
        .map_err(|_| DomainError::Store("a stored key has the wrong length".to_owned()))
}

fn read_subscription(row: &PgRow) -> Result<(PushSubscription, Vec<u8>), sqlx::Error> {
    let subscription = PushSubscription {
        device: DeviceId(row.try_get("device_id")?),
        user: UserId(row.try_get("user_id")?),
        target: PushTarget {
            endpoint: row.try_get("endpoint")?,
            p256dh: row.try_get("p256dh")?,
            auth: row.try_get("auth")?,
        },
        who_key: WhoKey([0; 32]),
        kinds: PushKinds {
            calls: row.try_get("calls")?,
            missed_calls: row.try_get("missed_calls")?,
            messages: row.try_get("messages")?,
            sessions: SessionKinds {
                questions: row.try_get("session_questions")?,
                finished: row.try_get("session_finished")?,
                messages: row.try_get("session_messages")?,
                are_known: row.try_get("knows_session_kinds")?,
            },
        },
    };
    Ok((subscription, row.try_get("who_key")?))
}

fn subscription_of(row: &PgRow) -> DomainResult<PushSubscription> {
    let (subscription, key) = read_subscription(row).map_err(store_error)?;
    Ok(PushSubscription {
        who_key: who_key(key)?,
        ..subscription
    })
}

/// Fails unless `device` is an active device of `user`, whose account exists. The row stays
/// locked, so a revocation waits for this transaction and then deletes what it stored. The
/// caller holds the user's lock, which the deletion of an account takes too.
async fn require_active(
    conn: &mut PgConnection,
    device: DeviceId,
    user: UserId,
) -> DomainResult<()> {
    let active: Option<bool> = sqlx::query_scalar(
        "SELECT d.user_id = $2 AND d.revoked_at IS NULL AND NOT EXISTS \
             (SELECT 1 FROM messaging.deleted_user u WHERE u.user_id = d.user_id) \
         FROM messaging.member_device d WHERE d.device_id = $1 FOR SHARE OF d",
    )
    .bind(device.0)
    .bind(user.0)
    .fetch_optional(conn)
    .await
    .map_err(store_error)?;
    match active {
        None => Err(DomainError::DeviceNotKnownYet),
        Some(false) => Err(DomainError::UnknownDevice),
        Some(true) => Ok(()),
    }
}

/// Takes the endpoint away from every other device, without proof that the new one has the keys
/// of the browser. The trait says why. Two devices that store the same endpoint
/// wait for each other here, so the later one wins.
async fn claim_endpoint(
    conn: &mut PgConnection,
    device: DeviceId,
    endpoint: &str,
) -> DomainResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(locks::push_endpoint(endpoint))
        .execute(&mut *conn)
        .await
        .map_err(store_error)?;
    sqlx::query("DELETE FROM messaging.push_subscription WHERE endpoint = $1 AND device_id <> $2")
        .bind(endpoint)
        .bind(device.0)
        .execute(conn)
        .await
        .map_err(store_error)?;
    Ok(())
}

async fn upsert(
    conn: &mut PgConnection,
    subscription: &PushSubscription,
    now: DateTime<Utc>,
) -> DomainResult<WhoKey> {
    let PushSubscription { target, kinds, .. } = subscription;
    let key: Vec<u8> = sqlx::query_scalar(
        "INSERT INTO messaging.push_subscription AS s \
             (device_id, endpoint, p256dh, auth, who_key, calls, missed_calls, messages, \
              renewed_at, session_questions, session_finished, session_messages, \
              knows_session_kinds) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
         ON CONFLICT (device_id) DO UPDATE SET \
             who_key = CASE \
                 WHEN (s.endpoint, s.p256dh, s.auth) \
                      = (excluded.endpoint, excluded.p256dh, excluded.auth) \
                 THEN s.who_key ELSE excluded.who_key END, \
             endpoint = excluded.endpoint, p256dh = excluded.p256dh, auth = excluded.auth, \
             calls = excluded.calls, missed_calls = excluded.missed_calls, \
             messages = excluded.messages, renewed_at = excluded.renewed_at, \
             session_questions = coalesce(excluded.session_questions, s.session_questions), \
             session_finished = coalesce(excluded.session_finished, s.session_finished), \
             session_messages = coalesce(excluded.session_messages, s.session_messages), \
             knows_session_kinds = excluded.knows_session_kinds \
         RETURNING s.who_key",
    )
    .bind(subscription.device.0)
    .bind(&target.endpoint)
    .bind(&target.p256dh)
    .bind(&target.auth)
    .bind(subscription.who_key.0.as_slice())
    .bind(kinds.calls)
    .bind(kinds.missed_calls)
    .bind(kinds.messages)
    .bind(now)
    .bind(kinds.sessions.questions)
    .bind(kinds.sessions.finished)
    .bind(kinds.sessions.messages)
    .bind(kinds.sessions.are_known)
    .fetch_one(conn)
    .await
    .map_err(store_error)?;
    who_key(key)
}

/// Marks `device` revoked and deletes its subscription. Two statements, in this order: the
/// second one sees a subscription that was being stored while the first one waited for the row.
pub(crate) async fn revoke_device(conn: &mut PgConnection, device: DeviceId) -> DomainResult<()> {
    for statement in [
        "UPDATE messaging.member_device SET revoked_at = coalesce(revoked_at, now()) \
         WHERE device_id = $1",
        "DELETE FROM messaging.push_subscription WHERE device_id = $1",
    ] {
        run_for(&mut *conn, statement, device.0).await?;
    }
    Ok(())
}

/// Deletes the subscriptions of `user`, as the deletion of their account does.
pub(crate) async fn delete_of_user(conn: &mut PgConnection, user: UserId) -> DomainResult<()> {
    run_for(
        conn,
        "DELETE FROM messaging.push_subscription s USING messaging.member_device d \
         WHERE d.device_id = s.device_id AND d.user_id = $1",
        user.0,
    )
    .await
}

/// Runs a statement whose only parameter is the id of a device or a user.
async fn run_for(conn: &mut PgConnection, statement: &'static str, id: Uuid) -> DomainResult<()> {
    sqlx::query(statement)
        .bind(id)
        .execute(conn)
        .await
        .map_err(store_error)?;
    Ok(())
}

#[async_trait]
impl PushSubscriptionStore for PgStore {
    async fn put_push_subscription(
        &self,
        subscription: PushSubscription,
        now: DateTime<Utc>,
    ) -> DomainResult<WhoKey> {
        let mut tx = self.begin().await?;
        tx.lock_users(&[subscription.user]).await?;
        require_active(tx.conn(), subscription.device, subscription.user).await?;
        password_reset::require_after(tx.conn(), subscription.user, now).await?;
        let endpoint = &subscription.target.endpoint;
        claim_endpoint(tx.conn(), subscription.device, endpoint).await?;
        let key = upsert(tx.conn(), &subscription, now).await?;
        tx.commit().await?;
        Ok(key)
    }

    async fn push_subscription(
        &self,
        device: DeviceId,
        user: UserId,
        now: DateTime<Utc>,
    ) -> DomainResult<Option<PushSubscription>> {
        let row = sqlx::query(&format!("{LIVE} AND s.device_id = $4"))
            .bind(user.0)
            .bind(push_subscriptions_expire_before(now))
            .bind(PASSWORD_RESET_MARGIN)
            .bind(device.0)
            .fetch_optional(self.pool())
            .await
            .map_err(store_error)?;
        row.as_ref().map(subscription_of).transpose()
    }

    async fn delete_push_subscription(&self, device: DeviceId, user: UserId) -> DomainResult<()> {
        sqlx::query(
            "DELETE FROM messaging.push_subscription s USING messaging.member_device d \
             WHERE d.device_id = s.device_id AND d.device_id = $1 AND d.user_id = $2",
        )
        .bind(device.0)
        .bind(user.0)
        .execute(self.pool())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn delete_push_endpoint(&self, device: DeviceId, endpoint: &str) -> DomainResult<()> {
        sqlx::query(
            "DELETE FROM messaging.push_subscription WHERE device_id = $1 AND endpoint = $2",
        )
        .bind(device.0)
        .bind(endpoint)
        .execute(self.pool())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn push_subscriptions_for(
        &self,
        user: UserId,
        kind: PushKind,
        now: DateTime<Utc>,
    ) -> DomainResult<Vec<PushSubscription>> {
        let rows = sqlx::query(&format!("{LIVE} ORDER BY s.device_id"))
            .bind(user.0)
            .bind(push_subscriptions_expire_before(now))
            .bind(PASSWORD_RESET_MARGIN)
            .fetch_all(self.pool())
            .await
            .map_err(store_error)?;
        let mut found = rows
            .iter()
            .map(subscription_of)
            .collect::<DomainResult<Vec<_>>>()?;
        // An account has few devices, so the kind is not worth a condition in the query.
        found.retain(|subscription| subscription.kinds.include(kind));
        Ok(found)
    }

    async fn purge_push_subscriptions(&self, now: DateTime<Utc>) -> DomainResult<u64> {
        let deleted = sqlx::query("DELETE FROM messaging.push_subscription WHERE renewed_at <= $1")
            .bind(push_subscriptions_expire_before(now))
            .execute(self.pool())
            .await
            .map_err(store_error)?;
        Ok(deleted.rows_affected())
    }
}
