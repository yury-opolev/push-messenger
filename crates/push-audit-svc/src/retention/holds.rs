//! The versions under a legal hold that push-audit knows of, in `messaging.audit_version_hold`.
//!
//! Azure's hold names no owner. So push-audit writes down each hold that it sets, after it is
//! set: when it stops between the two, the hold counts as not its own and stays. It clears only
//! what is written down as its own.

use std::collections::BTreeSet;

use push_audit::record::Day;
use push_store::Connector;
use serde::Serialize;
use sqlx::PgConnection;

use super::hold::{HoldProgress, day_of};
use crate::drain::Drain;
use crate::sink::HoldLog;

const NOTE: &str = "INSERT INTO messaging.audit_version_hold (name, version, day, own) \
    VALUES ($1, $2, $3, $4) ON CONFLICT (name, version) DO UPDATE \
    SET own = EXCLUDED.own, refused_at = NULL, seen_at = now()";
const ON_DAY: &str = "SELECT name, version FROM messaging.audit_version_hold WHERE day = $1";
/// The ones that were refused before come last, the longest ago first.
const OWN: &str = "SELECT name, version FROM messaging.audit_version_hold WHERE own \
    ORDER BY refused_at NULLS FIRST, day, name, version LIMIT $1";
const OTHERS: &str = "SELECT name, version FROM messaging.audit_version_hold WHERE NOT own \
    ORDER BY seen_at, name, version LIMIT $1";
const REFUSED: &str = "UPDATE messaging.audit_version_hold SET refused_at = now() \
    WHERE name = $1 AND version = $2";
const SEEN: &str = "UPDATE messaging.audit_version_hold SET seen_at = now() \
    WHERE name = $1 AND version = $2";
const GONE: &str = "DELETE FROM messaging.audit_version_hold WHERE name = $1 AND version = $2";
const WITHIN: &str = "SELECT EXISTS (SELECT 1 FROM messaging.audit_version_hold \
    WHERE day BETWEEN $1 AND $2)";
const COUNT: &str = "SELECT count(*) FILTER (WHERE own), \
    count(*) FILTER (WHERE own AND refused_at IS NOT NULL), count(*) FILTER (WHERE NOT own) \
    FROM messaging.audit_version_hold";

/// One version of an archive object: its name and its version id.
pub type VersionKey = (String, String);

/// How many versions are under a legal hold, as far as push-audit knows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct HoldCounts {
    /// Those that push-audit set. With `retention.legalHold` off, it still has to clear them.
    pub own: i64,
    /// Those of its own that the archive refused to clear.
    pub refused: i64,
    /// Those that push-audit did not set. It never clears them.
    pub not_own: i64,
}

/// Where push-audit keeps the holds that it knows of.
#[async_trait::async_trait]
pub trait HoldBook: HoldProgress {
    /// Writes down a hold; `own` when push-audit set it.
    async fn note(&mut self, key: &VersionKey, day: Day, own: bool) -> Result<(), sqlx::Error>;

    /// The known holds on the objects of `day`.
    async fn on_day(&mut self, day: Day) -> Result<BTreeSet<VersionKey>, sqlx::Error>;

    /// At most `limit` holds of push-audit, or with `own` false of others.
    async fn known(&mut self, own: bool, limit: u64) -> Result<Vec<VersionKey>, sqlx::Error>;

    /// The archive refused to clear the hold.
    async fn refused(&mut self, key: &VersionKey) -> Result<(), sqlx::Error>;

    /// The hold was looked at and is still there.
    async fn seen(&mut self, key: &VersionKey) -> Result<(), sqlx::Error>;

    /// The hold is gone.
    async fn gone(&mut self, key: &VersionKey) -> Result<(), sqlx::Error>;

    /// Whether a hold is known on an object of `from` to `to`.
    async fn holds_within(&mut self, from: Day, to: Day) -> Result<bool, sqlx::Error>;

    async fn counts(&mut self) -> Result<HoldCounts, sqlx::Error>;
}

/// Runs a statement about one version.
async fn change(
    connection: &mut PgConnection,
    statement: &'static str,
    key: &VersionKey,
) -> Result<(), sqlx::Error> {
    sqlx::query(statement)
        .bind(&key.0)
        .bind(&key.1)
        .execute(connection)
        .await
        .map(drop)
}

#[async_trait::async_trait]
impl HoldBook for PgConnection {
    async fn note(&mut self, key: &VersionKey, day: Day, own: bool) -> Result<(), sqlx::Error> {
        sqlx::query(NOTE)
            .bind(&key.0)
            .bind(&key.1)
            .bind(day.0)
            .bind(own)
            .execute(&mut *self)
            .await
            .map(drop)
    }

    async fn on_day(&mut self, day: Day) -> Result<BTreeSet<VersionKey>, sqlx::Error> {
        let rows: Vec<VersionKey> = sqlx::query_as(ON_DAY)
            .bind(day.0)
            .fetch_all(&mut *self)
            .await?;
        Ok(rows.into_iter().collect())
    }

    async fn known(&mut self, own: bool, limit: u64) -> Result<Vec<VersionKey>, sqlx::Error> {
        sqlx::query_as(if own { OWN } else { OTHERS })
            .bind(i64::try_from(limit).unwrap_or(i64::MAX))
            .fetch_all(&mut *self)
            .await
    }

    async fn refused(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        change(self, REFUSED, key).await
    }

    async fn seen(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        change(self, SEEN, key).await
    }

    async fn gone(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        change(self, GONE, key).await
    }

    async fn holds_within(&mut self, from: Day, to: Day) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar(WITHIN)
            .bind(from.0)
            .bind(to.0)
            .fetch_one(&mut *self)
            .await
    }

    async fn counts(&mut self) -> Result<HoldCounts, sqlx::Error> {
        let (own, refused, not_own) = sqlx::query_as(COUNT).fetch_one(&mut *self).await?;
        Ok(HoldCounts {
            own,
            refused,
            not_own,
        })
    }
}

/// Writes down the holds that the archive sets on new objects.
#[derive(Clone)]
pub struct PgHoldLog(pub Connector);

impl std::fmt::Debug for PgHoldLog {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("PgHoldLog")
    }
}

impl PgHoldLog {
    async fn write(&self, key: &VersionKey, day: Day) -> anyhow::Result<()> {
        let mut drain = Drain::connect(&self.0.options()).await?;
        let written = drain.connection.note(key, day, true).await;
        drain.close().await?;
        Ok(written?)
    }
}

#[async_trait::async_trait]
impl HoldLog for PgHoldLog {
    async fn held(&self, name: &str, version: &str) {
        let Some(day) = day_of(name) else { return };
        let key = (name.to_string(), version.to_string());
        if let Err(error) = self.write(&key, day).await {
            tracing::warn!(
                object = name,
                error = %error,
                "a legal hold was set but not written down; push-audit will not clear it"
            );
        }
    }
}
