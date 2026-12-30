//! The versions under a legal hold that push-audit knows of, in `messaging.audit_version_hold`.
//!
//! push-audit writes down a hold after it is set. When it stops between the two, the hold counts
//! as one that it did not set, and stays.

use chrono::{DateTime, NaiveDate, Utc};
use push_audit::record::Day;
use push_store::Connector;
use serde::Serialize;
use sqlx::PgConnection;

use super::hold::day_of;
use crate::drain::Drain;
use crate::sink::HoldLog;

/// How many rows one statement writes.
const ROWS: usize = 1_000;

const ALL: &str =
    "SELECT name, version, own, clearing, refused_at FROM messaging.audit_version_hold";
const NOTE_OWN: &str = "INSERT INTO messaging.audit_version_hold (name, version, day, own) \
    VALUES ($1, $2, $3, true) ON CONFLICT (name, version) DO UPDATE \
    SET own = true, clearing = false, refused_at = NULL";
/// A hold that was written down as push-audit's own meanwhile stays so. One whose clear was
/// interrupted does not.
const NOTE_OTHERS: &str = "INSERT INTO messaging.audit_version_hold (name, version, day, own) \
    SELECT name, version, day, false \
    FROM unnest($1::text[], $2::text[], $3::date[]) AS held (name, version, day) \
    ON CONFLICT (name, version) DO UPDATE \
    SET own = false, clearing = false, refused_at = NULL \
    WHERE audit_version_hold.clearing";
const CLEARING: &str = "UPDATE messaging.audit_version_hold SET clearing = true \
    WHERE name = $1 AND version = $2";
const REFUSED: &str = "UPDATE messaging.audit_version_hold \
    SET clearing = false, refused_at = now() WHERE name = $1 AND version = $2";
const KEPT: &str = "UPDATE messaging.audit_version_hold SET clearing = false \
    WHERE name = $1 AND version = $2";
const FORGET: &str = "UPDATE messaging.audit_version_hold SET refused_at = NULL \
    WHERE refused_at IS NOT NULL";
const GONE: &str = "DELETE FROM messaging.audit_version_hold AS known \
    USING unnest($1::text[], $2::text[]) AS gone (name, version) \
    WHERE known.name = gone.name AND known.version = gone.version";
const COUNT: &str = "SELECT count(*) FILTER (WHERE own), \
    count(*) FILTER (WHERE own AND refused_at IS NOT NULL), count(*) FILTER (WHERE NOT own) \
    FROM messaging.audit_version_hold";

/// One version of an archive object: its name and its version id.
pub type VersionKey = (String, String);

/// A hold in the book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Noted {
    pub key: VersionKey,
    /// push-audit set it.
    pub own: bool,
    /// push-audit began to clear it and did not get to the end.
    pub clearing: bool,
    pub refused_at: Option<DateTime<Utc>>,
}

/// How many versions are under a legal hold, as of the last pass.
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
pub trait HoldBook: Send {
    async fn all(&mut self) -> Result<Vec<Noted>, sqlx::Error>;

    /// push-audit just set this hold.
    async fn note_own(&mut self, key: &VersionKey, day: Day) -> Result<(), sqlx::Error>;

    /// These are held, and the book did not have them as push-audit's own.
    async fn note_others(&mut self, held: &[(VersionKey, Day)]) -> Result<(), sqlx::Error>;

    /// push-audit is about to clear this hold.
    async fn clearing(&mut self, key: &VersionKey) -> Result<(), sqlx::Error>;

    /// The archive refused to clear it.
    async fn refused(&mut self, key: &VersionKey) -> Result<(), sqlx::Error>;

    /// Clearing it failed, and it is still held.
    async fn kept(&mut self, key: &VersionKey) -> Result<(), sqlx::Error>;

    /// The hold is wanted again, so nothing waits to be cleared.
    async fn forget_refusals(&mut self) -> Result<(), sqlx::Error>;

    /// These are not held any more.
    async fn gone(&mut self, keys: &[VersionKey]) -> Result<(), sqlx::Error>;

    async fn counts(&mut self) -> Result<HoldCounts, sqlx::Error>;
}

type Row = (String, String, bool, bool, Option<DateTime<Utc>>);

#[async_trait::async_trait]
impl HoldBook for PgConnection {
    async fn all(&mut self) -> Result<Vec<Noted>, sqlx::Error> {
        let rows: Vec<Row> = sqlx::query_as(ALL).fetch_all(&mut *self).await?;
        let noted = rows
            .into_iter()
            .map(|(name, version, own, clearing, at)| Noted {
                key: (name, version),
                own,
                clearing,
                refused_at: at,
            });
        Ok(noted.collect())
    }

    async fn note_own(&mut self, key: &VersionKey, day: Day) -> Result<(), sqlx::Error> {
        let note = sqlx::query(NOTE_OWN).bind(&key.0).bind(&key.1).bind(day.0);
        note.execute(&mut *self).await.map(drop)
    }

    async fn note_others(&mut self, held: &[(VersionKey, Day)]) -> Result<(), sqlx::Error> {
        for held in held.chunks(ROWS) {
            let names: Vec<&str> = held.iter().map(|((name, _), _)| name.as_str()).collect();
            let versions: Vec<&str> = held.iter().map(|((_, id), _)| id.as_str()).collect();
            let days: Vec<NaiveDate> = held.iter().map(|(_, day)| day.0).collect();
            sqlx::query(NOTE_OTHERS)
                .bind(names)
                .bind(versions)
                .bind(days)
                .execute(&mut *self)
                .await?;
        }
        Ok(())
    }

    async fn clearing(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        let mark = sqlx::query(CLEARING).bind(&key.0).bind(&key.1);
        mark.execute(&mut *self).await.map(drop)
    }

    async fn refused(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        let mark = sqlx::query(REFUSED).bind(&key.0).bind(&key.1);
        mark.execute(&mut *self).await.map(drop)
    }

    async fn kept(&mut self, key: &VersionKey) -> Result<(), sqlx::Error> {
        let mark = sqlx::query(KEPT).bind(&key.0).bind(&key.1);
        mark.execute(&mut *self).await.map(drop)
    }

    async fn forget_refusals(&mut self) -> Result<(), sqlx::Error> {
        sqlx::query(FORGET).execute(&mut *self).await.map(drop)
    }

    async fn gone(&mut self, keys: &[VersionKey]) -> Result<(), sqlx::Error> {
        for keys in keys.chunks(ROWS) {
            let names: Vec<&str> = keys.iter().map(|key| key.0.as_str()).collect();
            let versions: Vec<&str> = keys.iter().map(|key| key.1.as_str()).collect();
            let delete = sqlx::query(GONE).bind(names).bind(versions);
            delete.execute(&mut *self).await?;
        }
        Ok(())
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
        let written = drain.connection.note_own(key, day).await;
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
