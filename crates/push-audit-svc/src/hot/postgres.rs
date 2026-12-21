//! The hot store in PostgreSQL. One login serves three pools, each acting as the group role
//! of its job (`SET ROLE` at connect): see [`super::schema`].

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use push_audit::Hash;
use push_audit::record::{Day, Timestamp};
use push_store::{Connector, StoreOptions};
use sqlx::PgPool;
use tokio::sync::OnceCell;
use uuid::Uuid;

use super::query::ActorRole;
use super::schema::HotRoles;
use super::{
    DayLock, Hot, HotDay, HotError, HotLine, HotMaintenance, HotReader, HotWriter, LoadedDay,
    Query, sql,
};
use crate::archive::family_size::{FamilySizes, family_name};

/// The most rows one INSERT carries.
const BATCH: usize = 500;

pub struct PgHot {
    writer: PgPool,
    export: PgPool,
    maintenance: PgPool,
    /// Connections that each hold the lock of a day until they are dropped.
    locks: PgPool,
}

impl PgHot {
    /// Opens the pools of the three roles. The login must be a member of each.
    pub async fn connect(connector: &Connector, roles: &HotRoles) -> Result<PgHot, HotError> {
        let writer = StoreOptions {
            max_connections: 2,
            ..StoreOptions::default()
        };
        let export = StoreOptions {
            max_connections: 4,
            statement_timeout: Duration::from_secs(300),
            ..StoreOptions::default()
        };
        let maintenance = StoreOptions {
            max_connections: 1,
            ..StoreOptions::default()
        };
        let locks = StoreOptions {
            max_connections: 4,
            ..StoreOptions::default()
        };
        Ok(PgHot {
            writer: open(connector, &roles.writer, writer).await?,
            export: open(connector, &roles.export, export).await?,
            maintenance: open(connector, &roles.maintenance, maintenance).await?,
            locks: open(connector, &roles.maintenance, locks).await?,
        })
    }
}

impl Hot {
    /// The hot store in PostgreSQL. The pools open on first use, so a database that is down
    /// when the service starts only leaves the hot store behind.
    pub fn postgres(connector: &Connector, roles: &HotRoles) -> Hot {
        let store = Arc::new(LazyPg {
            connector: connector.clone(),
            roles: roles.clone(),
            opened: OnceCell::new(),
            failed: Mutex::new(None),
        });
        Hot::new(store.clone(), store.clone(), store)
    }
}

/// How long an attempt to open the pools may take.
const OPEN_LIMIT: Duration = Duration::from_secs(10);

/// How long after a failed attempt the next one waits, so an outage costs the drain nothing.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// A hot store in PostgreSQL that opens its pools when first used, and again after a failure.
struct LazyPg {
    connector: Connector,
    roles: HotRoles,
    opened: OnceCell<PgHot>,
    failed: Mutex<Option<Instant>>,
}

impl LazyPg {
    async fn store(&self) -> Result<&PgHot, HotError> {
        let waiting = self
            .failed
            .lock()
            .unwrap()
            .is_some_and(|at| at.elapsed() < RETRY_AFTER);
        if waiting {
            return Err(HotError::Database(sqlx::Error::PoolTimedOut));
        }
        let opening = PgHot::connect(&self.connector, &self.roles);
        let opened = self.opened.get_or_try_init(|| async {
            tokio::time::timeout(OPEN_LIMIT, opening)
                .await
                .unwrap_or(Err(HotError::Database(sqlx::Error::PoolTimedOut)))
        });
        let result = opened.await;
        *self.failed.lock().unwrap() = result.is_err().then(Instant::now);
        result
    }
}

#[async_trait]
impl HotWriter for LazyPg {
    async fn insert(&self, lines: &[HotLine]) -> Result<(), HotError> {
        self.store().await?.insert(lines).await
    }

    async fn mark_loaded(&self, day: &LoadedDay) -> Result<(), HotError> {
        self.store().await?.mark_loaded(day).await
    }
}

#[async_trait]
impl HotReader for LazyPg {
    async fn candidates(&self, query: &Query) -> Result<Vec<HotLine>, HotError> {
        self.store().await?.candidates(query).await
    }

    async fn day_lines(&self, day: Day, shard: u32) -> Result<Vec<String>, HotError> {
        self.store().await?.day_lines(day, shard).await
    }

    async fn loaded_days(&self, from: Day, to: Day) -> Result<Vec<LoadedDay>, HotError> {
        self.store().await?.loaded_days(from, to).await
    }
}

#[async_trait]
impl HotMaintenance for LazyPg {
    async fn ensure_days(&self, from: Day, to: Day) -> Result<(), HotError> {
        self.store().await?.ensure_days(from, to).await
    }

    async fn days(&self) -> Result<Vec<HotDay>, HotError> {
        self.store().await?.days().await
    }

    async fn try_lock_day(&self, day: Day) -> Result<Option<DayLock>, HotError> {
        self.store().await?.try_lock_day(day).await
    }

    async fn reset_day(&self, day: Day) -> Result<(), HotError> {
        self.store().await?.reset_day(day).await
    }

    async fn extend_loan(&self, day: Day, until: Timestamp) -> Result<Option<Timestamp>, HotError> {
        self.store().await?.extend_loan(day, until).await
    }

    async fn drop_expired_loan(&self, day: Day) -> Result<bool, HotError> {
        self.store().await?.drop_expired_loan(day).await
    }

    async fn drop_day(&self, day: Day) -> Result<(), HotError> {
        self.store().await?.drop_day(day).await
    }

    async fn family_sizes(&self) -> Result<FamilySizes, HotError> {
        self.store().await?.family_sizes().await
    }

    async fn expire_subject(&self, subject: Uuid, before: Day) -> Result<u64, HotError> {
        self.store().await?.expire_subject(subject, before).await
    }
}
async fn open(connector: &Connector, role: &str, store: StoreOptions) -> Result<PgPool, HotError> {
    Ok(connector.clone().with_role(role).pool(&store).await?)
}

/// A day with a marker: day, shard, manifest, records and the end of its loan.
type LoadedRow = (NaiveDate, i32, String, i64, Option<DateTime<Utc>>);

/// A partition: day, bytes, manifest and the end of its loan.
type HeldRow = (NaiveDate, i64, Option<String>, Option<DateTime<Utc>>);

/// The columns of a batch, one array for each.
#[derive(Default)]
struct Columns {
    days: Vec<NaiveDate>,
    shards: Vec<i32>,
    seqs: Vec<i64>,
    ids: Vec<Uuid>,
    conversations: Vec<Option<Uuid>>,
    actors: Vec<Uuid>,
    kinds: Vec<String>,
    times: Vec<DateTime<Utc>>,
    members: Vec<Option<String>>,
    lines: Vec<String>,
}

impl Columns {
    fn of(lines: &[HotLine]) -> Result<Columns, HotError> {
        let mut columns = Columns::default();
        for line in lines {
            columns.days.push(line.day.0);
            columns.shards.push(number(line.shard)?);
            columns.seqs.push(number(line.seq)?);
            columns.ids.push(line.record_id);
            columns.conversations.push(line.conversation_id);
            columns.actors.push(line.actor_id);
            columns.kinds.push(line.kind.clone());
            columns.times.push(line.occurred_at);
            columns.members.push(line.members.as_deref().map(array));
            columns.lines.push(line.text.clone());
        }
        Ok(columns)
    }
}

fn number<T: TryInto<U>, U>(value: T) -> Result<U, HotError> {
    value
        .try_into()
        .map_err(|_| HotError::Unreadable("a number does not fit its column".into()))
}

/// A list of ids as the text of a PostgreSQL array.
fn array(members: &[Uuid]) -> String {
    let ids: Vec<String> = members.iter().map(Uuid::to_string).collect();
    format!("{{{}}}", ids.join(","))
}

#[async_trait]
impl HotWriter for PgHot {
    async fn insert(&self, lines: &[HotLine]) -> Result<(), HotError> {
        for batch in lines.chunks(BATCH) {
            let columns = Columns::of(batch)?;
            sqlx::query(sql::INSERT)
                .bind(columns.days)
                .bind(columns.shards)
                .bind(columns.seqs)
                .bind(columns.ids)
                .bind(columns.conversations)
                .bind(columns.actors)
                .bind(columns.kinds)
                .bind(columns.times)
                .bind(columns.members)
                .bind(columns.lines)
                .execute(&self.writer)
                .await?;
        }
        Ok(())
    }

    async fn mark_loaded(&self, day: &LoadedDay) -> Result<(), HotError> {
        sqlx::query(sql::MARK_LOADED)
            .bind(day.day.0)
            .bind(number::<_, i32>(day.shard)?)
            .bind(day.manifest.to_string())
            .bind(number::<_, i64>(day.records)?)
            .bind(day.rehydrated_until.map(|until| until.0))
            .execute(&self.writer)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl HotReader for PgHot {
    async fn candidates(&self, query: &Query) -> Result<Vec<HotLine>, HotError> {
        let (actor, role) = match query.actor {
            Some((actor, role)) => (Some(actor), role),
            None => (None, ActorRole::Both),
        };
        let texts: Vec<String> = sqlx::query_scalar(sql::CANDIDATES)
            .bind(query.from.0)
            .bind(query.to.0)
            .bind(query.conversation)
            .bind(actor)
            .bind(role != ActorRole::Member)
            .bind(role != ActorRole::Author)
            .fetch_all(&self.export)
            .await?;
        texts.iter().map(|text| HotLine::parse(text)).collect()
    }

    async fn day_lines(&self, day: Day, shard: u32) -> Result<Vec<String>, HotError> {
        Ok(sqlx::query_scalar(sql::DAY_LINES)
            .bind(day.0)
            .bind(number::<_, i32>(shard)?)
            .fetch_all(&self.export)
            .await?)
    }

    async fn loaded_days(&self, from: Day, to: Day) -> Result<Vec<LoadedDay>, HotError> {
        let rows: Vec<LoadedRow> = sqlx::query_as(sql::LOADED_DAYS)
            .bind(from.0)
            .bind(to.0)
            .fetch_all(&self.export)
            .await?;
        rows.into_iter()
            .map(|(day, shard, manifest, records, until)| {
                Ok(LoadedDay {
                    day: Day(day),
                    shard: number(shard)?,
                    manifest: manifest
                        .parse::<Hash>()
                        .map_err(|error| HotError::Unreadable(error.to_string()))?,
                    records: number(records)?,
                    rehydrated_until: until.map(Timestamp),
                })
            })
            .collect()
    }
}

#[async_trait]
impl HotMaintenance for PgHot {
    async fn ensure_days(&self, from: Day, to: Day) -> Result<(), HotError> {
        sqlx::query(sql::ENSURE_DAYS)
            .bind(from.0)
            .bind(to.0)
            .execute(&self.maintenance)
            .await?;
        Ok(())
    }

    async fn days(&self) -> Result<Vec<HotDay>, HotError> {
        let rows: Vec<HeldRow> = sqlx::query_as(sql::DAYS)
            .fetch_all(&self.maintenance)
            .await?;
        rows.into_iter()
            .map(|(day, bytes, manifest, until)| {
                let manifest = manifest
                    .map(|text| text.parse::<Hash>())
                    .transpose()
                    .map_err(|error| HotError::Unreadable(error.to_string()))?;
                Ok(HotDay {
                    day: Day(day),
                    bytes: number(bytes)?,
                    manifest,
                    rehydrated_until: until.map(Timestamp),
                })
            })
            .collect()
    }

    async fn try_lock_day(&self, day: Day) -> Result<Option<DayLock>, HotError> {
        // The lock belongs to the session, so the connection leaves the pool and keeps it
        // until it is dropped, which ends the session.
        let mut connection = self.locks.acquire().await?.detach();
        let held: bool = sqlx::query_scalar(sql::TRY_LOCK_DAY)
            .bind(day.0.num_days_from_ce())
            .fetch_one(&mut connection)
            .await?;
        Ok(held.then(|| DayLock::held(connection)))
    }

    async fn reset_day(&self, day: Day) -> Result<(), HotError> {
        sqlx::query(sql::RESET_DAY)
            .bind(day.0)
            .execute(&self.maintenance)
            .await?;
        Ok(())
    }

    async fn extend_loan(&self, day: Day, until: Timestamp) -> Result<Option<Timestamp>, HotError> {
        let end: Option<DateTime<Utc>> = sqlx::query_scalar(sql::EXTEND_LOAN)
            .bind(day.0)
            .bind(until.0)
            .fetch_one(&self.maintenance)
            .await?;
        Ok(end.map(Timestamp))
    }

    async fn drop_expired_loan(&self, day: Day) -> Result<bool, HotError> {
        Ok(sqlx::query_scalar(sql::DROP_EXPIRED_LOAN)
            .bind(day.0)
            .fetch_one(&self.maintenance)
            .await?)
    }

    async fn family_sizes(&self) -> Result<FamilySizes, HotError> {
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(sql::FAMILY_SIZES)
            .fetch_all(&self.maintenance)
            .await?;
        let mut sizes = FamilySizes::default();
        for (kind, bytes, records) in rows {
            sizes.add_counted(family_name(&kind), number(bytes)?, number(records)?);
        }
        Ok(sizes)
    }

    async fn expire_subject(&self, subject: Uuid, before: Day) -> Result<u64, HotError> {
        let removed: i64 = sqlx::query_scalar(sql::EXPIRE_SUBJECT)
            .bind(subject)
            .bind(before.0)
            .fetch_one(&self.maintenance)
            .await?;
        Ok(number(removed)?)
    }

    async fn drop_day(&self, day: Day) -> Result<(), HotError> {
        sqlx::query(sql::DROP_DAY)
            .bind(day.0)
            .execute(&self.maintenance)
            .await?;
        Ok(())
    }
}
